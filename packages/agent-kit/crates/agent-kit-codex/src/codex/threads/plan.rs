use super::{
    Action, Call, Failure, Report, Result, Rewind, Success, Value, id, identity, invalid, json,
    rewind::Scan, wire,
};
use std::time::{Duration, Instant};

/// Select a fork point. Prefer an exact native turn reference.
pub enum Boundary {
    Latest,
    /// Native inclusive boundary, verified on the new thread.
    Through(String),
    /// A host-derived count for older checkpoints without a native turn ID.
    /// Only the newly created thread may be shortened.
    OmitNewest(usize),
}

pub(super) enum Next {
    Call(Call),
    Done(std::result::Result<Success, Failure>),
}

enum Mode {
    Single,
    Archive,
    Load,
    CheckFork {
        expected: String,
        reply: Option<Value>,
    },
    Rewind {
        scan: Box<Scan>,
        options: Value,
    },
}

enum Close {
    Disabled,
    Armed(Duration),
    Observed,
    Waiting(Instant),
}

/// A private plan for one operation. Only [`Plan::single`] forbids follow-up
/// calls entirely. Review each subsequent call when driving a plan.
pub struct Plan {
    pub(in crate::codex) call: Call,
    mode: Mode,
    retry: Option<Call>,
    created: Option<String>,
    unarchived: Option<String>,
    changed: bool,
    close: Close,
}

fn options(mut params: Value) -> Result<Value> {
    let map = params.as_object_mut().ok_or_else(invalid)?;
    if ["threadId", "lastTurnId", "path", "history"]
        .iter()
        .any(|k| map.contains_key(*k))
    {
        return Err(invalid());
    }
    map.entry("excludeTurns").or_insert(Value::Bool(true));
    Ok(params)
}

fn load(action: Action, thread: &str, mut params: Value) -> Result<Call> {
    params["threadId"] = json!(thread);
    Call::new(action, params)
}

impl Plan {
    fn new(call: Call, mode: Mode) -> Self {
        Self {
            call,
            mode,
            retry: None,
            created: None,
            unarchived: None,
            changed: false,
            close: Close::Disabled,
        }
    }

    /// Dispatch one native request without automatic recovery or probing.
    #[must_use]
    pub fn single(call: Call) -> Self {
        Self::new(call, Mode::Single)
    }

    /// On an explicit closing-thread refusal, offer a single resume retry
    /// after a matching close notification or this host-selected window.
    /// Applies only to plans that may resume a thread.
    #[must_use]
    pub fn retry_closing(mut self, window: Duration) -> Self {
        if !matches!(self.mode, Mode::Single) {
            self.close = Close::Armed(window);
        }
        self
    }

    pub(in crate::codex) fn wait(&self) -> Option<Duration> {
        if let Close::Waiting(until) = self.close {
            return until
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero());
        }
        None
    }

    /// Check the archived index before offering to archive. A filter that
    /// returns only other threads does not establish that this one is archived.
    ///
    /// # Errors
    /// Requires a valid native thread ID.
    pub fn archive_once(thread: &str) -> Result<Self> {
        let params = json!({"archived":true,"includedThreadIds":[id(thread)?],
            "modelProviders":[],"useStateDbOnly":true,"limit":1});
        Ok(Self::new(Call::new(Action::List, params)?, Mode::Archive))
    }

    /// Resume by ID. An explicit archived-session rejection can offer
    /// unarchive followed by one retry with the original options.
    ///
    /// # Errors
    /// Rejects alternate routing fields and invalid thread options.
    pub fn resume(thread: &str, params: Value) -> Result<Self> {
        Ok(Self::new(
            load(Action::Resume, thread, options(params)?)?,
            Mode::Load,
        ))
    }

    /// Fork with host-selected native options. Count fallback reads the
    /// child's metadata and requires a paginated, idle history.
    ///
    /// # Errors
    /// Rejects invalid boundaries, options and alternate routing fields.
    pub fn fork(thread: &str, boundary: Boundary, params: Value) -> Result<Self> {
        let mut fields = options(params)?;
        let mode = match boundary {
            Boundary::Latest => Mode::Load,
            Boundary::Through(turn) => {
                fields["lastTurnId"] = json!(id(&turn)?);
                Mode::CheckFork {
                    expected: turn,
                    reply: None,
                }
            }
            Boundary::OmitNewest(n) => Mode::Rewind {
                scan: Box::new(Scan::fork(n)?),
                options: options(json!({}))?,
            },
        };
        Ok(Self::new(load(Action::Fork, thread, fields)?, mode))
    }

    /// Propose a durable history change. This does not restore files.
    /// Only an unloaded target needs the supplied native resume options.
    ///
    /// # Errors
    /// Rejects invalid thread IDs, anchors or alternate routing fields.
    pub fn rewind(thread: &str, target: Rewind, resume: Value) -> Result<Self> {
        let call = Call::new(Action::Read, wire::read(thread, false))?;
        Ok(Self::new(
            call,
            Mode::Rewind {
                scan: Box::new(Scan::new(target)?),
                options: options(resume)?,
            },
        ))
    }

    pub(in crate::codex) fn archive_target(&self) -> Option<&str> {
        if matches!(self.mode, Mode::Archive) && self.call.action == Action::List {
            self.call.params["includedThreadIds"][0].as_str()
        } else {
            None
        }
    }

    pub(in crate::codex) fn report(self, result: std::result::Result<Success, Failure>) -> Report {
        Report {
            created: self.created,
            unarchived: self.unarchived,
            result,
        }
    }

    // Only a definitive rejection can lead to recovery. A missing reply,
    // transport error or arbitrary diagnostic must never retry a fork.
    fn rejected(&mut self, error: &Value) -> Result<Next> {
        let message = error["message"].as_str().unwrap_or_default();
        let reason = if let Some(thread) = self.call.thread()
            && matches!(self.call.action, Action::Fork | Action::Resume)
            && (message.contains(&format!("session {thread} is archived"))
                || message
                    .split_once(&format!("codex unarchive {thread}"))
                    .is_some_and(|(_, rest)| {
                        rest.is_empty() || rest.starts_with([' ', '`', '\'', '"', '\n'])
                    })) {
            if !matches!(self.mode, Mode::Single) && self.unarchived.is_none() {
                self.retry = Some(self.call.clone());
                return Call::new(Action::Unarchive, wire::target(thread)).map(Next::Call);
            }
            Failure::Archived
        } else if self.call.action == Action::Archive && message.contains("no rollout found") {
            Failure::MissingRollout
        } else if self.call.action == Action::Resume
            && self
                .call
                .thread()
                .is_some_and(|t| message.contains(&format!("thread {t} is closing")))
        {
            self.close = match self.close {
                Close::Armed(window) => {
                    Close::Waiting(Instant::now().checked_add(window).ok_or_else(invalid)?)
                }
                Close::Observed => Close::Disabled,
                _ => return Ok(Next::Done(Err(Failure::Closing))),
            };
            return Ok(Next::Call(self.call.clone()));
        } else {
            Failure::Native(error["code"].as_i64())
        };
        Ok(Next::Done(Err(reason)))
    }

    fn accepted(&mut self, data: Value) -> Result<Next> {
        self.call.check_response(&data)?;
        let action = self.call.action;
        if action == Action::Unarchive {
            self.unarchived = Some(identity(&data["thread"]["id"])?.into());
            if let Some(retry) = self.retry.take() {
                return Ok(Next::Call(retry));
            }
        }
        if matches!(action, Action::Start | Action::Fork) {
            self.created = Some(identity(&data["thread"]["id"])?.into());
        }
        if let Some(thread) = self.archive_target() {
            if data["data"]
                .as_array()
                .ok_or_else(invalid)?
                .iter()
                .any(|row| row["id"] == thread)
            {
                return Ok(Next::Done(Ok(Success::AlreadyArchived)));
            }
            return Call::new(Action::Archive, wire::target(thread)).map(Next::Call);
        }
        match &mut self.mode {
            Mode::CheckFork { expected, reply } => {
                if action == Action::Fork {
                    let thread = self.created.as_deref().ok_or_else(invalid)?;
                    *reply = Some(data);
                    return Call::new(Action::Turns, wire::turns(thread, 1, "notLoaded"))
                        .map(Next::Call);
                }
                if data["data"][0]["id"].as_str() != Some(expected.as_str()) {
                    return Ok(Next::Done(Err(Failure::MissingBoundary)));
                }
                return Ok(Next::Done(Ok(Success::Native {
                    action: Action::Fork,
                    body: reply.take().ok_or_else(invalid)?,
                })));
            }
            Mode::Rewind { scan, options } => {
                let thread = self.call.thread().ok_or_else(invalid)?;
                match action {
                    Action::Fork => {
                        let child = self.created.as_deref().ok_or_else(invalid)?;
                        return Call::new(Action::Read, wire::read(child, false)).map(Next::Call);
                    }
                    Action::Read => {
                        let meta = &data["thread"];
                        if meta["historyMode"] != "paginated" {
                            return Ok(Next::Done(Err(Failure::LegacyHistory)));
                        }
                        return match meta["status"]["type"].as_str() {
                            Some("idle") => scan.request(thread, None),
                            Some("notLoaded") => {
                                load(Action::Resume, thread, options.take()).map(Next::Call)
                            }
                            _ => Ok(Next::Done(Err(Failure::Busy))),
                        };
                    }
                    Action::Resume => {
                        if data["thread"]["status"]["type"] != "idle" {
                            return Ok(Next::Done(Err(Failure::Busy)));
                        }
                        return scan.request(thread, None);
                    }
                    Action::Turns => return scan.page(thread, &data),
                    Action::Revert => {}
                    _ => return Err(invalid()),
                }
            }
            _ => {}
        }
        Ok(Next::Done(Ok(Success::Native { action, body: data })))
    }

    pub(in crate::codex) fn observe(&mut self, frame: &Value) {
        if self.call.action == Action::Resume
            && frame["method"] == "thread/closed"
            && self
                .call
                .thread()
                .is_some_and(|t| frame["params"]["threadId"] == t)
        {
            self.close = match self.close {
                Close::Armed(_) | Close::Observed => Close::Observed,
                Close::Disabled | Close::Waiting(_) => Close::Disabled,
            };
        }
        let target = self.archive_target().or_else(|| self.call.thread());
        if target.is_none_or(|t| frame["params"]["threadId"] != t) {
            return;
        }
        if matches!(
            self.call.action,
            Action::GoalGet | Action::GoalSet | Action::GoalClear
        ) && matches!(
            frame["method"].as_str(),
            Some(
                "thread/goal/updated" | "thread/goal/cleared" | "thread/closed" | "thread/archived"
            )
        ) {
            self.changed = true;
        }
        let guard = match self.mode {
            Mode::Archive => matches!(self.call.action, Action::List | Action::Archive),
            Mode::Rewind { .. } | Mode::CheckFork { .. } => {
                matches!(
                    self.call.action,
                    Action::Turns | Action::Read | Action::Revert
                )
            }
            _ => false,
        };
        if guard
            && (matches!(
                frame["method"].as_str(),
                Some(
                    "thread/closed"
                        | "thread/archived"
                        | "thread/unarchived"
                        | "turn/started"
                        | "turn/completed"
                )
            ) || (frame["method"] == "thread/status/changed"
                && frame["params"]["status"]["type"] == "active"))
        {
            self.changed = true;
        }
    }

    pub(in crate::codex) fn changed(&self) -> bool {
        self.changed
    }

    pub(in crate::codex) fn advance(
        &mut self,
        result: std::result::Result<Value, &Value>,
    ) -> Result<Option<std::result::Result<Success, Failure>>> {
        if self.changed && self.call.action.read_only() {
            return Ok(Some(Err(Failure::Changed)));
        }
        let next = match result {
            Ok(data) => self.accepted(data)?,
            Err(error) => self.rejected(error)?,
        };
        match next {
            Next::Call(call) => {
                self.call = call;
                Ok(None)
            }
            Next::Done(outcome) => Ok(Some(outcome)),
        }
    }
}
