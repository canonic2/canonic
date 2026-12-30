//! Host-authorized background subagent sessions. The application assigns
//! IDs, retains admission receipts and decides what to share with a parent.
//! Model selection uses the configured role then the parent for new children.
use super::{Delivery, Error, Input, Journal, Request, Response, Session, Value, json};
use crate::opencode::{
    approval::Check,
    definitions::{Catalog, Resource},
};
use std::collections::BTreeSet;

pub mod completion;
mod invocation;
pub mod restart;
pub use invocation::{Invocation, Route};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub agent: String,
    pub description: String,
    pub prompt: String,
    #[serde(rename = "sessionID")]
    pub session: Option<String>,
}

pub struct Options<'a> {
    /// A new ID for creation. On a continuation use the requested child ID.
    pub child: &'a str,
    pub message: &'a str,
    /// Use one for a single generation of children.
    pub max_depth: usize,
    pub agents: &'a Catalog,
}

/// Atomically admit each identity once on the same authenticated server.
/// Retain private requests for reconciliation on uncertain delivery.
pub enum Claim<'a> {
    Create {
        parent: &'a str,
        body: &'a Value,
    },
    Prompt(&'a Journal),
    Result {
        child: &'a str,
        idle: u64,
        journal: &'a Journal,
    },
}

fn valid(text: &str) -> bool {
    !text.trim().is_empty() && !text.contains('\0')
}

fn identifier(s: &str, prefix: &str) -> bool {
    s.starts_with(prefix) && super::super::segment(s)
}

fn eligible(agent: &Value) -> bool {
    matches!(agent["mode"].as_str(), Some("subagent" | "all")) && agent["disabled"] != true
}

impl Task {
    /// Visible child-capable roles only. Filter by the acting parent's
    /// grants before advertising descriptions. Visibility grants no access.
    pub fn available(agents: &Catalog) -> impl Iterator<Item = (&str, Option<&str>)> {
        agents
            .agents()
            .filter(|(_, info)| eligible(info) && info["hidden"] != true)
            .map(|(id, info)| (id, info["description"].as_str()))
    }

    #[must_use]
    pub fn schema() -> Value {
        let text = json!({"type":"string","minLength":1});
        json!({"type":"object","additionalProperties":false,
            "required":["agent","description","prompt"],
            "properties":{"agent":text,"description":text,"prompt":text,"sessionID":text}})
    }

    /// # Errors
    /// Refuses incomplete launches, invalid session IDs and unexpected fields.
    pub fn parse(value: Value) -> Result<Self, Error> {
        if value.get("sessionID").is_some_and(Value::is_null) {
            return Err(Error::Parameters);
        }
        let task: Self = serde_json::from_value(value).map_err(|_| Error::Parameters)?;
        if !valid(&task.agent)
            || !valid(&task.description)
            || !valid(&task.prompt)
            || task
                .session
                .as_deref()
                .is_some_and(|s| !identifier(s, "ses"))
        {
            return Err(Error::Parameters);
        }
        Ok(task)
    }

    #[must_use]
    pub fn check(&self) -> Check<'_> {
        Check {
            action: "subagent",
            resource: Resource::Literal(&self.agent),
            remember: None,
        }
    }
}

/// A child belongs to one parent, role, project and server. Keep the
/// parent's and child's IDs with each pending prompt journal.
pub struct Child<'a> {
    session: Session<'a>,
    parent: String,
    project: String,
    agent: String,
}

fn current(info: &Value) -> bool {
    info["time"].get("archived").is_none() && info["projectID"].as_str().is_some_and(valid)
}

fn confirm(session: &Session<'_>, parent: &str, project: &str, agent: &str) -> Result<(), Error> {
    let info = session.info();
    if !current(info)
        || info["parentID"] != parent
        || info["projectID"] != project
        || info["agent"] != agent
    {
        return Err(Error::Response);
    }
    Ok(())
}

impl<'a> Session<'a> {
    pub(super) fn ancestry(
        &self,
        child: &str,
        max_depth: usize,
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let mut seen = BTreeSet::from([child.to_owned()]);
        let mut id = self.id().to_owned();
        for _ in 0..max_depth {
            if !seen.insert(id.clone()) {
                return Err(Error::Parameters);
            }
            let next = self.api.open_session(&id, &mut send)?;
            let info = next.info();
            if !current(info) || info["projectID"] != self.info()["projectID"] {
                return Err(Error::Response);
            }
            if id == self.id() {
                super::unchanged(self, &next)?;
            }
            let Some(parent) = info["parentID"].as_str() else {
                return Ok(());
            };
            parent.clone_into(&mut id);
        }
        Err(Error::Parameters)
    }

    /// Reattach a known child without starting work or resending a prompt.
    ///
    /// # Errors
    /// Refuses changed ownership, role, project or unavailable sessions.
    pub fn child(
        &self,
        id: &str,
        agent: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Child<'a>, Error> {
        if id == self.id() || !valid(agent) {
            return Err(Error::Parameters);
        }
        let session = self.api.open_session(id, send)?;
        self.bind_child(session, agent)
    }

    pub(super) fn bind_created(
        &self,
        session: Session<'a>,
        agent: &str,
        model: &Value,
    ) -> Result<Child<'a>, Error> {
        if session.info()["location"] != self.info()["location"]
            || (!model.is_null() && !super::same_model(&session.info()["model"], model))
        {
            return Err(Error::Response);
        }
        self.bind_child(session, agent)
    }

    fn bind_child(&self, session: Session<'a>, agent: &str) -> Result<Child<'a>, Error> {
        let project = self.info()["projectID"].as_str().ok_or(Error::Response)?;
        confirm(&session, self.id(), project, agent)?;
        Ok(Child {
            session,
            parent: self.id().into(),
            project: project.into(),
            agent: agent.into(),
        })
    }

    /// Submit the exact task text and return the confirmed child immediately.
    /// Use the child ID on follow-up calls. Steering joins an active turn.
    /// The host must check agent visibility and all relevant grants before
    /// admission, including access to an explicitly named child.
    ///
    /// # Errors
    /// Rejects unavailable roles, excessive nesting, stale sessions, denied
    /// admission and inconsistent receipts. Never repeat a lost submission.
    pub fn delegate(
        &self,
        task: &Task,
        options: &Options<'_>,
        approve: impl FnOnce(&Task) -> bool,
        claim: impl FnMut(Claim<'_>) -> bool,
        send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<(Child<'a>, Journal), Error> {
        invocation::Plan::standard(task).run(self, task, options, || approve(task), claim, send)
    }
}

/// Supply the terminal event's timestamp and the last confirmed intake
/// time. The caller reconciles the associated turn journal first.
pub struct Report<'a> {
    pub idle: u64,
    pub received: u64,
    pub message: &'a str,
    pub text: &'a str,
    pub resume: bool,
}

impl Child<'_> {
    #[must_use]
    pub fn session(&self) -> &Session<'_> {
        &self.session
    }

    /// An optional text wrapper for a caller that has approved both the
    /// content and its presentation. Treat all child output as untrusted.
    #[must_use]
    pub fn tagged(&self, content: &str) -> String {
        let escape = |text: &str| {
            text.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;")
                .replace('\'', "&apos;")
        };
        format!(
            "<subagent sessionID=\"{}\">{}</subagent>",
            escape(self.session.id()),
            escape(content)
        )
    }

    fn latest(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Session<'_>, Error> {
        let child = self.session.api.open_session(self.session.id(), send)?;
        confirm(&child, &self.parent, &self.project, &self.agent)?;
        Ok(child)
    }

    /// Interrupt only a confirmed direct child. The host authorizes the
    /// interruption and explicitly chooses whether the session should resume.
    ///
    /// # Errors
    /// Refuses changed ownership, a stale role or an invalid receipt.
    pub fn interrupt(
        &self,
        resume: bool,
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<bool, Error> {
        self.latest(&mut send)?.interrupt(resume, send)
    }

    /// Send one approved result for an observed idle round only on hosts
    /// that do not already forward child results. Atomically claim
    /// the child and idle timestamp as well as the parent message ID. Retain
    /// that claim on reply loss. A later round needs a new message ID.
    ///
    /// # Errors
    /// Rejects changed sessions, a stale or busy round, duplicate admission,
    /// invalid messages and mismatched parent receipts.
    pub fn report(
        &self,
        report: &Report<'_>,
        claim: impl FnOnce(Claim<'_>) -> bool,
        send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<Journal, Error> {
        self.deliver(report, None, claim, send)
    }

    /// Steer the parent with approved text and the notice's native
    /// metadata. Check the work snapshot and generation atomically
    /// during the claim. Never combine with automatic forwarding.
    ///
    /// # Errors
    /// Also refuses a notice for another child, idle round or outcome.
    pub fn forward(
        &self,
        notice: &completion::Notice<'_>,
        report: &Report<'_>,
        claim: impl FnOnce(Claim<'_>) -> bool,
        send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<Journal, Error> {
        self.deliver(report, Some(notice), claim, send)
    }

    fn deliver(
        &self,
        report: &Report<'_>,
        notice: Option<&completion::Notice<'_>>,
        claim: impl FnOnce(Claim<'_>) -> bool,
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<Journal, Error> {
        if report.idle < report.received
            || !identifier(report.message, "msg_")
            || !valid(report.text)
        {
            return Err(Error::Parameters);
        }
        let parent = self.session.api.open_session(&self.parent, &mut send)?;
        if !current(parent.info())
            || parent.info()["projectID"] != self.project
            || parent.info().get("revert").is_some()
        {
            return Err(Error::Response);
        }
        let child = self.latest(&mut send)?;
        let time = &child.info()["time"];
        if time["idle"].as_u64() != Some(report.idle)
            || time
                .get("busy")
                .is_some_and(|v| v.as_u64().is_none_or(|busy| busy >= report.idle))
        {
            return Err(Error::Response);
        }
        let delivery = if notice.is_some() { "steer" } else { "queue" };
        let mut body = json!({
            "id":report.message,"text":report.text,"delivery":delivery,"resume":report.resume
        });
        if let Some(notice) = notice {
            if notice.idle() != report.idle || !notice.matches(self, child.info()) {
                return Err(Error::Response);
            }
            body["metadata"] = notice.metadata();
        }
        let submission = parent.submission(Input::Synthetic, body)?;
        let (journal, receipt) = submission.submit(
            |journal| {
                claim(Claim::Result {
                    child: self.session.id(),
                    idle: report.idle,
                    journal,
                })
            },
            send,
        )?;
        if receipt["payload"]["text"] != report.text
            || receipt["delivery"] != delivery
            || notice.is_some_and(|n| receipt["payload"]["metadata"] != n.metadata())
        {
            return Err(Error::Response);
        }
        Ok(journal)
    }
}
