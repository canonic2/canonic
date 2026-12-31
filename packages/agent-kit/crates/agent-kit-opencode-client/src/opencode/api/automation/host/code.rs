//! Run one approved Code Mode action with a durable workflow claim.
//! The host controls isolation, time, access to tools and prompt delivery.
use super::{Error, Kind, Plan, Run, Store, Trigger, Value, json};
use crate::{
    dispatch::workflow::Outcome,
    opencode::api::{automation::tools, session::Session},
};

/// Unix milliseconds for the run and the number of earlier runs.
/// For events use the timestamp of the authenticated event, even on retry.
pub struct Context<'a> {
    pub session: &'a Value,
    pub project: &'a str,
    pub now: u64,
    pub runs: u64,
    pub event_timestamp: Option<&'a str>,
}

pub struct Invocation<'a> {
    pub operation: &'a str,
    pub code: &'a str,
    pub timeout: Option<&'a str>,
    pub bindings: Value,
}

/// The JSON result and captured logs from a confined interpreter.
/// Represent a missing return value as JSON null.
pub struct Report {
    pub value: Value,
    pub logs: Vec<String>,
}

pub enum Destination<'a> {
    Creator(&'a str),
    Child {
        parent: &'a str,
        agent: &'a str,
        model: Option<&'a str>,
    },
}

/// Exactly one handoff per successful run. Use the operation ID to
/// reconcile a lost receipt before considering another delivery.
pub struct Handoff<'a> {
    pub operation: &'a str,
    pub prompt: &'a str,
    pub destination: Destination<'a>,
}

const OUTPUT_BYTES: usize = 32 * 1024;

/// Clip captured text at a Unicode boundary, including the final ellipsis.
#[must_use]
pub fn bounded(text: &str) -> String {
    if text.len() <= OUTPUT_BYTES {
        return text.into();
    }
    let end = text.floor_char_boundary(OUTPUT_BYTES - "…".len());
    format!("{}…", &text[..end])
}

impl Context<'_> {
    fn bindings(&self, action: &Value, run: &Run) -> Result<Value, Error> {
        const JS_MAX: u64 = (1 << 53) - 1;
        if self.now > JS_MAX || self.runs > JS_MAX {
            return Err(Error::Parameters);
        }
        let mut input = json!({"state":run.input()["state"],"now":self.now,
            "runs":self.runs,"args":action["args"]});
        match (run.trigger(), self.event_timestamp) {
            (Trigger::McpEvent, Some(timestamp)) if !timestamp.trim().is_empty() => {
                let id = run
                    .key()
                    .strip_prefix("event:")
                    .filter(|s| !s.is_empty())
                    .ok_or(Error::Parameters)?;
                input["event"] = json!({"id":id,"timestamp":timestamp,"data":run.input()["event"]});
            }
            (Trigger::Manual, None) => {}
            (Trigger::Scheduled { due_ms }, None) if *due_ms <= self.now => {}
            _ => return Err(Error::Parameters),
        }
        let mut bindings = input.clone();
        bindings["input"] = input;
        bindings["sessionID"].clone_from(&self.session["id"]);
        Ok(bindings)
    }
}

impl Report {
    /// Reduce a validated return to a workflow outcome. The callback must
    /// reauthorize the target and recheck the creating session. Return false
    /// on a definite refusal and an error for unknown delivery. Never call
    /// twice for the same claim without reconciling the previous result.
    ///
    /// # Errors
    /// Propagates uncertain delivery. Malformed returns and rejected sends
    /// produce a failed outcome with no new state or completion flag.
    pub fn outcome(
        &self,
        operation: &str,
        creator: &str,
        send: impl FnOnce(Handoff<'_>) -> Result<bool, Error>,
    ) -> Result<Outcome, Error> {
        if operation.is_empty()
            || !creator.starts_with("ses")
            || creator.chars().any(char::is_control)
        {
            return Err(Error::Parameters);
        }
        let value = &self.value;
        if !value.is_null()
            && (value.to_string().len() > OUTPUT_BYTES || !tools::valid_result(value)?)
        {
            return Ok(Outcome::Failed);
        }
        if let Some(request) = value.get("send") {
            let destination = if let Some(to) = request.get("to") {
                Destination::Child {
                    parent: creator,
                    agent: to["subagent"].as_str().ok_or(Error::Response)?,
                    model: to["model"].as_str(),
                }
            } else {
                Destination::Creator(creator)
            };
            let handoff = Handoff {
                operation,
                prompt: request["prompt"].as_str().ok_or(Error::Response)?,
                destination,
            };
            if !send(handoff)? {
                return Ok(Outcome::Failed);
            }
        }
        let mut output = json!({});
        for key in ["state", "done"] {
            if let Some(update) = value.get(key) {
                output[key].clone_from(update);
            }
        }
        if !self.logs.is_empty() {
            output["lastOutput"] = bounded(&self.logs.join("\n")).into();
        }
        Ok(Outcome::Complete(output))
    }
}

impl Plan {
    /// Claim an occurrence before evaluating it. Serialize state changes
    /// per automation. Use an authenticated, local owner and the original
    /// project, independent of any script input. The evaluator must honor
    /// timeouts, apply the current tool policy and return none on a definite
    /// failure. An uncertain result must return an error.
    ///
    /// # Errors
    /// Refuses expired or unrelated runs, missing and moved owners and
    /// stale claims. Evaluation, handoff or save errors can leave a running
    /// claim. Reconcile it via the store before scheduling another action.
    pub fn run_code(
        &self,
        store: &Store,
        run: &Run,
        context: &Context<'_>,
        evaluate: impl FnOnce(Invocation<'_>) -> Result<Option<Report>, Error>,
        send: impl FnOnce(Handoff<'_>) -> Result<bool, Error>,
    ) -> Result<Run, Error> {
        let step = run.current().ok_or(Error::Parameters)?;
        let payload = &step.arguments;
        let creator = payload["sessionID"].as_str().ok_or(Error::Parameters)?;
        Session::check_owner(context.session, Some(creator))?;
        let due = if let Trigger::Scheduled { due_ms } = run.trigger() {
            Some(*due_ms)
        } else {
            None
        };
        if run.definition() != &self.definition
            || !matches!(step.kind, Kind::Code)
            || self.expiry.elapsed(due, context.now, self.expires)
            || context.project.is_empty()
            || context.session["projectID"] != context.project
            || context.session["location"].get("workspaceID").is_some()
        {
            return Err(Error::Parameters);
        }
        let action = &payload["action"];
        let code = action["code"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(Error::Parameters)?;
        let bindings = context.bindings(action, run)?;
        let claim = store.claim(run).map_err(|_| Error::Transport)?;
        let operation = claim.operation_id();
        let report = evaluate(Invocation {
            operation: &operation,
            code,
            timeout: payload["timeout"].as_str(),
            bindings,
        })?;
        let outcome = match report {
            Some(result) => result.outcome(&operation, creator, send)?,
            None => Outcome::Failed,
        };
        store
            .finish(&claim, outcome, context.now)
            .map_err(|_| Error::Transport)
    }
}
