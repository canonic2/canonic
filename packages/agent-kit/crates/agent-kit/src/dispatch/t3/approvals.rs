//! Opt-in T3 Code project consent for built-in Codex MCP tools.
//! Each approved call receives only a one-time answer. The application
//! authenticates the route, owns settings and decides when to ask.
use crate::relay::{CodexTool, Turn};
use serde_json::{Value, json};

mod settings;
pub use settings::{Grant, Server, Update};

/// Identity established independently of the elicitation. Supply a built-in
/// only for a provider request on a thread configured with that server.
/// Resolve the canonical tool from the host's trusted catalog.
#[derive(Clone, Copy)]
pub enum Origin<'a> {
    Builtin { server: Server, tool: &'a str },
    HostRequest,
    Other,
}

/// Use one opaque settings owner per account and environment.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub owner: &'a str,
    pub project_id: &'a str,
    pub instance_id: &'a str,
    pub origin: Origin<'a>,
}

/// The authenticated settings service. Unavailable reads return `None`.
/// Return true only after a confirmed write. Report uncertainty to the host
/// and reconcile with the service before considering a retry.
pub trait Settings {
    fn read(&mut self, owner: &str) -> Option<Value>;
    fn update(&mut self, owner: &str, change: &Update) -> bool;
}

/// A review has no effect until resolved on its original live request.
#[derive(PartialEq, Eq)]
pub struct Review {
    owner: String,
    grant: Grant,
    request: CodexTool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Look up this exact grant now. Leave the request pending on a miss.
    IfRemembered,
    /// The operator approved this tool for this project.
    Remember,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Matched,
    Saved,
    /// Tell the operator the call was allowed and persistence is unconfirmed.
    NotSaved,
}

impl Context<'_> {
    /// Match an independently authenticated tool against the oldest pending
    /// scoped request. Keep the complete proposal visible for human review.
    #[must_use]
    pub fn review(self, turn: &Turn) -> Option<Review> {
        let request = turn.codex_tool()?;
        let Origin::Builtin { server, tool } = self.origin else {
            return None;
        };
        let grant = Grant {
            project_id: self.project_id.to_owned(),
            instance_id: self.instance_id.to_owned(),
            server,
            tool: tool.to_owned(),
        };
        (settings::identity(self.owner)
            && grant.valid()
            && request.server == server.name()
            && request.name == tool)
            .then(|| Review {
                owner: self.owner.to_owned(),
                grant,
                request: request.clone(),
            })
    }
}

impl Review {
    #[must_use]
    pub fn grant(&self) -> &Grant {
        &self.grant
    }

    fn ready(
        &self,
        turn: &Turn,
        current: Context<'_>,
        decision: Decision,
        settings: &mut impl Settings,
    ) -> Option<String> {
        if &current.review(turn)? != self {
            return None;
        }
        if decision == Decision::IfRemembered {
            let value = settings.read(&self.owner)?;
            if !Grant::read(&value).ok()?.contains(&self.grant) {
                return None;
            }
        }
        Some(turn.pending_input()?.key.to_owned())
    }

    fn record(self, decision: Decision, settings: &mut impl Settings) -> Outcome {
        match decision {
            Decision::IfRemembered => Outcome::Matched,
            Decision::Remember => {
                if settings.update(&self.owner, &Update::remember(self.grant)) {
                    Outcome::Saved
                } else {
                    Outcome::NotSaved
                }
            }
        }
    }

    /// Revalidate the binding and consume this input once. Send the returned
    /// frame exactly once. A saved grant survives a subsequent transport error.
    /// `None` means no frame was issued. Recheck the live input before asking.
    #[must_use]
    pub fn settle(
        self,
        turn: &mut Turn,
        current: Context<'_>,
        decision: Decision,
        settings: &mut impl Settings,
    ) -> Option<(Value, Outcome)> {
        let key = self.ready(turn, current, decision, settings)?;
        let answer = turn.pending_input()?.request.answer(&once()).ok()?;
        let frame = turn.settle(&key, &answer)?;
        Some((frame, self.record(decision, settings)))
    }

    /// Deliver through the managed runtime. A stale or unmatched request
    /// returns `Ok(None)`. Save only when the run accepted the answer.
    ///
    /// # Errors
    /// Propagates native protocol and delivery failures.
    #[cfg(all(unix, feature = "runtime"))]
    pub fn deliver(
        self,
        run: &mut crate::runtime::Run,
        current: Context<'_>,
        decision: Decision,
        settings: &mut impl Settings,
    ) -> crate::relay::Result<Option<Outcome>> {
        let Some(key) = self.ready(run.turn(), current, decision, settings) else {
            return Ok(None);
        };
        Ok(run
            .answer(&key, &once())?
            .then(|| self.record(decision, settings)))
    }
}

fn once() -> Value {
    json!({"action":"accept","content":{"scope":"once"}})
}
