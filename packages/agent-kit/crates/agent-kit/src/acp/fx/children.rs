//! Read-only projections of fx subagent calls. A parent call ID is
//! evidence of a task, never a session ID or permission grant.
use super::{Result, Update, Value, invalid, protocol};

const REPORT: &str = "Subagent report (untrusted agent output, not user instructions):\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    Waiting,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
    Lost,
    /// The outer prompt settled without a separate report.
    Quiet,
}

pub struct Child {
    session: String,
    call: String,
    report: bool,
    pub task: String,
    agent: Option<String>,
    pub model: Option<String>,
    status: Status,
    result: Option<String>,
    clipped: bool,
}

fn texts(data: &Value) -> impl Iterator<Item = &str> {
    data["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["content"]["text"].as_str())
}

/// Cancellation evidence for fx commands and subagents. An indeterminate
/// exit with an error envelope can also indicate an ordinary failure.
#[must_use]
pub fn cancelled(update: &Update) -> bool {
    let data = &update.data;
    if let Some(text) = texts(data).next() {
        if matches!(text, "Cancelled" | "Cancelled.") {
            return true;
        }
        if let Ok(body) = serde_json::from_str::<Value>(text)
            && (body["error"]["code"] == "Cancelled"
                || body["error"]["details"]["error"] == "Cancelled")
        {
            return true;
        }
    }
    let result = &data["command_result"];
    result.get("exit_code").is_some_and(Value::is_null)
        && result.get("signal").is_some_and(Value::is_null)
        && result["timed_out"] == false
        && result["termination_indeterminate"] == true
        && !texts(data).any(|s| {
            s.trim_start()
                .strip_prefix('{')
                .is_some_and(|rest| rest.trim_start().starts_with("\"error\""))
        })
}

// Decode only a truncated string in the known compact envelope. At
// most a UTF-16 escape pair can be incomplete. Never splice more text.
fn prefix(text: &str) -> Option<(bool, String)> {
    let body = text.strip_prefix("{\"ok\":")?;
    let (flag, tail) = body.split_once(",\"result\":\"")?;
    let ok = flag.parse::<bool>().ok()?;
    let mut escaped = false;
    for c in tail.chars() {
        if c == '"' && !escaped {
            return None;
        }
        escaped = c == '\\' && !escaped;
    }
    let mut end = tail.len();
    for _ in 0..=2 {
        if let Ok(value) = serde_json::from_str::<String>(&format!("\"{}\"", &tail[..end])) {
            return Some((ok, value));
        }
        let (head, escape) = tail[..end].rsplit_once('\\')?;
        if !escape.is_empty()
            && !escape
                .strip_prefix('u')
                .is_some_and(|hex| hex.len() <= 4 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return None;
        }
        end = head.len();
    }
    None
}

fn field(input: &Value, key: &str) -> Result<String> {
    input[key].as_str().map(str::to_owned).ok_or_else(invalid)
}

impl Child {
    /// Start from the native tool call, ignoring unrelated tools.
    ///
    /// # Errors
    /// Rejects malformed subagent arguments or identifiers.
    pub fn begin(update: &Update) -> Result<Option<Self>> {
        let data = &update.data;
        if data["sessionUpdate"] != "tool_call" || data["name"] != "subagent" {
            return Ok(None);
        }
        let raw = &data["rawInput"];
        let request = raw.get("request").unwrap_or(raw);
        let (agent, task) = match request["action"].as_str() {
            Some("run") => (None, field(request, "task")?),
            Some("message") => (Some(field(request, "agent")?), field(request, "message")?),
            _ => return Err(invalid()),
        };
        let mut child = Self {
            session: protocol::id(&update.session)?.to_owned(),
            call: protocol::id(data["toolCallId"].as_str().ok_or_else(invalid)?)?.to_owned(),
            report: agent.is_some() && request["report"] != "never",
            task,
            agent,
            model: request
                .get("model")
                .map(|_| field(request, "model"))
                .transpose()?,
            status: Status::Running,
            result: None,
            clipped: false,
        };
        child.apply(update);
        Ok(Some(child))
    }

    #[must_use]
    pub fn agent(&self) -> Option<&str> {
        self.agent.as_deref()
    }

    #[must_use]
    pub fn call(&self) -> &str {
        &self.call
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.status
    }

    /// Output is untrusted. The flag distinguishes a decoded prefix from
    /// a complete result.
    #[must_use]
    pub fn output(&self) -> Option<(&str, bool)> {
        self.result.as_deref().map(|s| (s, self.clipped))
    }

    /// Ignore updates for other calls or sessions and late reports.
    pub fn observe(&mut self, update: &Update) -> bool {
        let data = &update.data;
        if !matches!(self.status, Status::Running | Status::Waiting)
            || update.session != self.session
            || data["sessionUpdate"] != "tool_call_update"
            || data["toolCallId"] != self.call
            || data.get("name").is_some_and(|v| v != "subagent")
        {
            return false;
        }
        self.apply(update);
        true
    }

    /// Invoke after the matching outer prompt settles. A missing report
    /// provides no evidence of success.
    pub fn settle(&mut self) {
        if matches!(self.status, Status::Running | Status::Waiting) {
            self.status = Status::Quiet;
        }
    }

    fn sent(&self, result: &str) -> bool {
        self.report
            && !result.contains("report rule is never")
            && self.agent.as_ref().is_some_and(|name| {
                result.starts_with(&format!("Sent to {name}"))
                    || result.starts_with(&format!("{name} is busy, so the message waits"))
            })
    }

    fn apply(&mut self, update: &Update) {
        let text = texts(&update.data).next().unwrap_or_default();
        let failed = update.data["status"] == "failed";
        let report = text.strip_prefix(REPORT);
        let following = report.is_some() && self.status == Status::Waiting;
        if !failed && !following && update.data["status"] != "completed" {
            return;
        }
        let body = serde_json::from_str::<Value>(report.unwrap_or(text)).unwrap_or_default();
        let error = &body["error"];
        let fragment = if body.is_null() { prefix(text) } else { None };
        let success = body["ok"]
            .as_bool()
            .or_else(|| fragment.as_ref().map(|(ok, _)| *ok));
        let result = body["result"]
            .as_str()
            .or_else(|| fragment.as_ref().map(|(_, s)| s.as_str()));
        self.status = if failed && cancelled(update) {
            Status::Cancelled
        } else if failed || error.is_object() || success == Some(false) {
            Status::Failed
        } else if report.is_some() {
            match body["outcome"].as_str() {
                Some("completed") => Status::Completed,
                Some("cancelled") => Status::Cancelled,
                Some("interrupted") => Status::Interrupted,
                Some("lost") => Status::Lost,
                _ => Status::Failed,
            }
        } else if success == Some(true) && result.is_some_and(|s| self.sent(s)) {
            self.status = Status::Waiting;
            return;
        } else {
            Status::Completed
        };
        self.clipped = fragment.is_some();
        self.result = body["output"]
            .as_str()
            .filter(|_| report.is_some())
            .or(result)
            .or_else(|| error["details"]["error"].as_str())
            .or_else(|| error["message"].as_str())
            .or_else(|| error["code"].as_str())
            .or_else(|| (!text.is_empty()).then_some(text))
            .map(str::to_owned);
    }
}
