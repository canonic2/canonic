//! Automatic publication for a newly managed checkout. The project review
//! authorizes only the native entries it approved, with fresh local ownership.

use super::{Environment, Result, plan, state, unresolved};
use crate::integrations::{
    agent_config::{discovery, resolve, sources::Snapshot},
    mcp_project,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

/// Creations of different workspaces run concurrently in one manager. Queue
/// their publications so they never refuse each other's nonblocking project
/// locks; another process holding them still makes this publication fail.
static PUBLICATION: Mutex<()> = Mutex::new(());

/// The outcome of setup at checkout creation, independent of checkout readiness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Configured,
    ProjectReviewRequired,
    CheckoutReviewRequired,
    PublicationFailed,
}

impl Outcome {
    /// What setup must still settle for the checkout; `None` once configured.
    pub(crate) fn message(self) -> Option<&'static str> {
        match self {
            Self::Configured => None,
            Self::ProjectReviewRequired | Self::CheckoutReviewRequired => {
                Some("Review agent configuration for this checkout")
            }
            Self::PublicationFailed => Some("Inspect and finish agent setup for this checkout"),
        }
    }
}

/// The `setup` action, as an MCP call and a CLI command, for the folder `path`.
pub(crate) fn setup_action(path: &Path) -> serde_json::Value {
    let quoted = crate::interface::output::shell_quote(&path.to_string_lossy());
    serde_json::json!({"tool":"setup", "arguments":{"project":path},
        "command":format!("hub --project {quoted} setup")})
}

pub(crate) fn configure(project: &Path, checkout: &Path) -> Option<Outcome> {
    publish(project, checkout).unwrap_or(Some(Outcome::PublicationFailed))
}

/// What setup must settle before an agent of `kind` starts in `checkout`, from
/// the current publication rather than the outcome recorded at creation.
/// `None` when the checkout's publication for `kind` is in place, or when Hub
/// publishes nothing for `kind` there: the project or the checkout has no
/// agent configuration, or the setup selection leaves `kind` out. The
/// checkout's own recorded selection decides when it has one, else the
/// project's.
pub(crate) fn readiness(project: &Path, checkout: &Path, kind: &str) -> Option<Outcome> {
    ready(project, checkout, kind).unwrap_or(Some(Outcome::PublicationFailed))
}

fn ready(project: &Path, checkout: &Path, kind: &str) -> Result<Option<Outcome>> {
    let Some(project) = discovery::classify(project)?.project_root(project) else {
        return Ok(None);
    };
    let Some(checkout) = discovery::classify(checkout)?.project_root(checkout) else {
        return Ok(None);
    };
    let selects = |receipts: &state::Receipts| receipts.agents.iter().any(|agent| agent == kind);
    let (bytes, receipts) = state::receipts(&checkout)?;
    if bytes.is_some() {
        if !selects(&receipts) {
            return Ok(None);
        }
        return Ok(
            super::incomplete(&checkout, &receipts, kind)?.then_some(Outcome::PublicationFailed)
        );
    }
    let (bytes, approved) = state::receipts(&project)?;
    if bytes.is_none() {
        return Ok(Some(Outcome::ProjectReviewRequired));
    }
    if !selects(&approved) {
        return Ok(None);
    }
    Ok(Some(if approved.approves_workspaces()? {
        Outcome::CheckoutReviewRequired
    } else {
        Outcome::ProjectReviewRequired
    }))
}

fn publish(project: &Path, checkout: &Path) -> Result<Option<Outcome>> {
    let Some(project) = discovery::classify(project)?.project_root(project) else {
        return Ok(None);
    };
    let (bytes, approved) = state::receipts(&project)?;
    if bytes.is_none() {
        return Ok(Some(Outcome::ProjectReviewRequired));
    }
    if approved.agents.is_empty() {
        return Ok(None);
    }
    if !approved.approves_workspaces()? {
        return Ok(Some(Outcome::ProjectReviewRequired));
    }
    let Some(checkout) = discovery::classify(checkout)?.project_root(checkout) else {
        return Ok(Some(Outcome::CheckoutReviewRequired));
    };
    let environment = Environment::native()?;
    let mut snapshot = Snapshot::capture(&checkout)?.with_hub();
    if !snapshot.recorded {
        snapshot.agents.clone_from(&approved.agents);
    }
    let effective = resolve::resolve(snapshot)?;

    // Hold the project's approval stable until the checkout's publication is
    // accepted. The normal publisher takes its own checkout and file locks.
    let _queued = PUBLICATION.lock().unwrap_or_else(PoisonError::into_inner);
    let _entries = mcp_project::lock_entries(&project.path)?;
    let _lease = mcp_project::lease(&project.path)?;
    if bytes != state::receipts(&project)?.0 || unresolved(&project).is_err() {
        return Ok(Some(Outcome::ProjectReviewRequired));
    }
    let candidate = match plan(
        &effective,
        &super::Selection::default(),
        false,
        &environment,
    ) {
        Ok(candidate) => candidate,
        Err(
            super::Error::OwnershipConflict(_)
            | super::Error::OwnedHooksRemoved { .. }
            | super::Error::CapabilityUnavailable(_)
            | super::Error::SelectionEmpty(_),
        ) => {
            return Ok(Some(Outcome::CheckoutReviewRequired));
        }
        Err(error) => return Err(error),
    };
    // An explicitly configured checkout keeps its own choices. New publication
    // can only add entries, never alter or adopt native settings.
    if effective.snapshot.recorded {
        return Ok(Some(if candidate.changes() {
            Outcome::CheckoutReviewRequired
        } else {
            Outcome::Configured
        }));
    }
    if !candidate.unreconciled_hooks.is_empty()
        || !approved.matches_checkout(&candidate.receipts_after)
        || candidate
            .effects
            .iter()
            .any(|effect| effect.before.is_some())
    {
        return Ok(Some(Outcome::CheckoutReviewRequired));
    }
    candidate.apply(&environment)?;
    Ok(Some(Outcome::Configured))
}
