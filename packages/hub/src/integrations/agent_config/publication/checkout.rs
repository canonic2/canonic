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

pub(crate) fn configure(project: &Path, checkout: &Path) -> Option<Outcome> {
    publish(project, checkout).unwrap_or(Some(Outcome::PublicationFailed))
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
