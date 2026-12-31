use super::{Client, Operation, Phase, Result, Value, invalid};
use crate::codex::threads::{Action, Call, Failure, Plan, Progress, Report, Success};
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
enum Archive {
    Confirmed,
    Missing,
}

#[derive(Default)]
pub(super) struct State {
    plan: Option<Box<Plan>>,
    archive: BTreeMap<String, Archive>,
}

impl State {
    pub(super) fn busy(&self) -> bool {
        self.plan.is_some()
    }

    fn remember(&mut self, thread: &str, state: Archive) {
        if self.archive.len() >= 1024 {
            self.archive.clear();
        }
        self.archive.insert(thread.into(), state);
    }

    pub(super) fn observe(&mut self, frame: &Value) {
        if let Some(plan) = &mut self.plan {
            plan.observe(frame);
        }
        let params = &frame["params"];
        let thread = if frame["method"] == "thread/started" {
            &params["thread"]["id"]
        } else {
            &params["threadId"]
        };
        let Some(thread) = thread.as_str().filter(|s| !s.is_empty() && s.len() <= 512) else {
            return;
        };
        match frame["method"].as_str() {
            Some("thread/archived") => self.remember(thread, Archive::Confirmed),
            Some("thread/unarchived" | "thread/started" | "turn/started") => {
                self.archive.remove(thread);
            }
            _ => {}
        }
    }

    pub(super) fn advance(
        &mut self,
        reply: std::result::Result<Value, &Value>,
    ) -> Result<Progress> {
        let mut plan = self.plan.take().ok_or_else(invalid)?;
        if let Some(thread) = plan.call.thread() {
            match (plan.call.action(), &reply) {
                (Action::Archive, Ok(_)) => self.remember(thread, Archive::Confirmed),
                (Action::Resume | Action::Unarchive, Ok(_)) => {
                    self.archive.remove(thread);
                }
                _ => {}
            }
        }
        let Some(result) = plan.advance(reply)? else {
            self.plan = Some(plan);
            return Ok(Progress::Review);
        };
        match &result {
            Ok(Success::AlreadyArchived) => {
                self.remember(
                    plan.archive_target().ok_or_else(invalid)?,
                    Archive::Confirmed,
                );
            }
            Err(Failure::MissingRollout) => {
                self.remember(plan.call.thread().ok_or_else(invalid)?, Archive::Missing);
            }
            _ => {}
        }
        Ok(Progress::Finished(plan.report(result)))
    }
}

impl Client {
    /// Begin one thread operation on an idle connection. An archive request
    /// can finish immediately from this connection's prior evidence. For
    /// each `Progress::Review` inspect `next_thread_call` before sending.
    ///
    /// # Errors
    /// Requires an initialized connection without outstanding operations.
    pub fn begin_thread(&mut self, plan: Plan) -> Result<Progress> {
        if !self.pending.is_empty() || !self.idle() || self.phase != Phase::Ready {
            return Err(invalid());
        }
        if let Some(state) = plan
            .archive_target()
            .and_then(|key| self.threads.archive.get(key))
        {
            let result = match state {
                Archive::Confirmed => Ok(Success::AlreadyArchived),
                Archive::Missing => Err(Failure::MissingRollout),
            };
            return Ok(Progress::Finished(plan.report(result)));
        }
        self.threads.plan = Some(Box::new(plan));
        Ok(Progress::Review)
    }

    /// The next proposed call. If an intervening notification invalidates
    /// the selection, decline the plan and check current history again.
    #[must_use]
    pub fn next_thread_call(&self) -> Option<&Call> {
        let plan = self.threads.plan.as_ref()?;
        (self.pending.is_empty() && !plan.changed()).then_some(&plan.call)
    }

    /// Remaining time for an opted-in closing-thread retry. Continue
    /// dispatching notifications while this returns a duration.
    #[must_use]
    pub fn thread_wait(&self) -> Option<std::time::Duration> {
        self.threads.plan.as_ref()?.wait()
    }

    /// Prepare the reviewed call exactly once. Await `Reply::Thread`.
    ///
    /// # Errors
    /// Rejects an absent or invalidated plan and a second outstanding call.
    pub fn send_thread(&mut self) -> Result<Value> {
        if self.thread_wait().is_some() {
            return Err(invalid());
        }
        let call = self.next_thread_call().ok_or_else(invalid)?;
        self.request(
            Operation::Thread(call.action()),
            Some(call.params().clone()),
        )
    }

    /// End the plan locally. Previously completed changes are preserved.
    ///
    /// # Errors
    /// Requires an active plan with no ambiguous, in-flight delivery.
    pub fn decline_thread(&mut self) -> Result<Report> {
        if !self.pending.is_empty() {
            return Err(invalid());
        }
        let plan = self.threads.plan.take().ok_or_else(invalid)?;
        let reason = if plan.changed() {
            Failure::Changed
        } else {
            Failure::Declined
        };
        Ok(plan.report(Err(reason)))
    }

    /// Forget this connection's archive evidence after out-of-band changes.
    /// The next `archive_once` will query the native index.
    pub fn forget_archive(&mut self, thread: &str) {
        self.threads.archive.remove(thread);
    }
}
