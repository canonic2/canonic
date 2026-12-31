//! Optional release policy for a provider session on the executing host.
//! The host serializes attachment and release and supplies a fresh,
//! authorized view on each attempt. No background timer is installed.
use super::{Binding, Phase, Roster, Run, stale};
use crate::{
    codex::threads::{Action, Call, Plan},
    dispatch::{
        Tasks,
        runs::{Decision, Runs, Settlement},
    },
    relay::Result,
};
use serde_json::json;

mod idle;
pub use idle::{Delegation, Idle, Parent};

/// Match the complete scheduled identity to the live provider connection.
/// Change the generation on every rebind, even for the same native ID.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Loaded<'a> {
    pub binding: &'a Binding,
    pub session: u64,
    pub native: &'a str,
    pub generation: u64,
}

/// Evidence in the application's delivery journal. A pending or ambiguous
/// handoff keeps the native conversation available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Pending,
    Claimed,
    Delivered,
    Acknowledged,
    Disposed,
}

/// Classify the current owner, including a later follow-up on a reused session.
#[derive(Clone, Copy)]
pub enum Owner<'a> {
    Conversation,
    /// The executing host owns this provider session. The sender reads
    /// results remotely and need not have a local task record here.
    Linked {
        sender: &'a str,
    },
    /// A host-verified settlement for this exact child and parent.
    Local {
        settlement: Settlement,
        tasks: &'a Tasks,
        delivery: Delivery,
    },
}

/// External session use that is not represented by the roster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    Idle,
    Attached,
    Listening,
    Pending,
}

/// An idle timer may also unload ordinary sessions. Shutdown cleanup
/// selects only archive work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Idle,
    ArchiveOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release<'a> {
    Wait,
    Skip,
    Unload(&'a str),
    Archive(&'a str),
}

impl Release<'_> {
    /// Prepare only on the executing Codex instance. Review each call
    /// against the live binding before sending, including after a probe.
    /// Reconcile an ambiguous archive before retrying.
    ///
    /// # Errors
    /// Refuses invalid native thread IDs and malformed requests.
    pub fn codex(self) -> Result<Option<Plan>> {
        match self {
            Self::Wait | Self::Skip => Ok(None),
            Self::Archive(thread) => Plan::archive_once(thread).map(Some),
            Self::Unload(thread) => Call::new(Action::Unsubscribe, json!({"threadId":thread}))
                .map(|call| Some(Plan::single(call))),
        }
    }
}

impl Roster {
    /// Recheck a release under the application's session lock. Supply
    /// the complete run history and current ownership. The application
    /// decides whether to apply this policy or keep the session open.
    ///
    /// # Errors
    /// Rejects changed identities, inconsistent run history, invalid sender
    /// bindings and stale local settlements without preparing a write.
    pub fn release<'a>(
        &self,
        scheduled: Loaded<'_>,
        live: Loaded<'a>,
        runs: &[Run],
        owner: Owner<'_>,
        usage: Use,
        mode: Mode,
    ) -> Result<Release<'a>> {
        if live != scheduled
            || live.session != self.session
            || live.binding != &self.binding
            || live.native.trim().is_empty()
        {
            return Err(stale());
        }
        if usage != Use::Idle {
            return Ok(Release::Wait);
        }
        let work = self.work(runs)?;
        let view = Runs::observe(runs, &work)?;
        let session = runs.iter().filter(|r| r.session == self.session);
        if view.in_use(self.session)
            || view.interrupted_sessions.contains(&self.session)
            || !work.is_empty()
            || session
                .clone()
                .any(|run| matches!(run.phase, Phase::Queued | Phase::Held))
        {
            return Ok(Release::Wait);
        }
        match owner {
            Owner::Conversation => Ok(match mode {
                Mode::Idle => Release::Unload(live.native),
                Mode::ArchiveOnly => Release::Skip,
            }),
            Owner::Linked { sender } => {
                if sender.trim().is_empty() || sender == live.binding.environment {
                    return Err(stale());
                }
                Ok(Release::Archive(live.native))
            }
            Owner::Local {
                settlement,
                tasks,
                delivery,
            } => {
                let latest = session
                    .filter(|run| run.phase != Phase::RolledBack)
                    .max_by_key(|run| run.ordinal);
                if latest.map(|r| r.ordinal) != Some(settlement.run)
                    || view.decision(settlement.task) != Some(Decision::Report(settlement.run))
                    || settlement.parent >= settlement.task
                {
                    return Err(stale());
                }
                if !tasks.released_child(settlement.task)?
                    || matches!(delivery, Delivery::Pending | Delivery::Claimed)
                {
                    return Ok(Release::Wait);
                }
                Ok(Release::Archive(live.native))
            }
        }
    }
}
