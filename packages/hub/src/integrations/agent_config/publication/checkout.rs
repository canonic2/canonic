//! Automatic publication for a newly managed checkout. The project review
//! authorizes only the native entries it approved, with fresh local ownership.

use super::{Environment, Result, plan, state, unresolved};
use crate::integrations::{
    agent_config::{discovery, layout::Root, managed_catalog::Route, resolve, sources::Snapshot},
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
    /// What setup must still settle for the checkout, and why; `None` once
    /// configured.
    pub(crate) fn message(self) -> Option<&'static str> {
        match self {
            Self::Configured => None,
            Self::ProjectReviewRequired => Some(
                "Review agent configuration for this checkout: the project's setup hasn't approved it for new workspaces, it changed since, or an approved tool grant is paused",
            ),
            Self::CheckoutReviewRequired => Some(
                "Review agent configuration for this checkout: Hub didn't set it up because it differs from what the project approved, has its own setup choices, would change native files Hub doesn't own, or was created before the project's approval",
            ),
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
    configure_with(project, checkout, Environment::native)
}

/// [`configure`] with the agents' homes and lock folder `environment` names.
pub(super) fn configure_with(
    project: &Path,
    checkout: &Path,
    environment: impl FnOnce() -> Result<Environment>,
) -> Option<Outcome> {
    publish(project, checkout, environment).unwrap_or(Some(Outcome::PublicationFailed))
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

fn publish(
    project: &Path,
    checkout: &Path,
    environment: impl FnOnce() -> Result<Environment>,
) -> Result<Option<Outcome>> {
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
    let environment = environment()?;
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
    if bytes != state::receipts(&project)?.0
        || unresolved(&project).is_err()
        || paused_grant(&project, &approved)
    {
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
    let published = candidate.receipts_after.clone();
    candidate.apply(&environment)?;
    Ok(Some(
        if follow_pause(&project, &approved, &checkout, &published)? {
            Outcome::ProjectReviewRequired
        } else {
            Outcome::Configured
        },
    ))
}

/// The relay records a pause without the project locks held above, so one can
/// land after the check before planning and before the checkout journals its
/// grants under their fresh generation, which no pause names. Checking again
/// once they are accepted orders the two: a pause seen now also pauses every
/// grant the checkout just published, and a later one finds an accepted
/// checkout, as it would any older checkout. Returns whether it paused them.
fn follow_pause(
    project: &Root,
    approved: &state::Receipts,
    checkout: &Root,
    published: &state::Receipts,
) -> Result<bool> {
    if !paused_grant(project, approved) {
        return Ok(false);
    }
    for (entry, receipt) in &published.entries {
        if let Some(grant) = &receipt.managed_grant {
            Route::new(checkout, entry, grant).revoke(&receipt.server)?;
        }
    }
    Ok(true)
}

/// Catalog drift pauses a grant without changing the receipts. A checkout
/// derives a fresh generation, so it must not resume approvals the project
/// paused before the project's review records fresh evidence. An unreadable
/// pause record counts as paused.
fn paused_grant(project: &Root, approved: &state::Receipts) -> bool {
    approved.entries.iter().any(|(entry, receipt)| {
        receipt
            .managed_grant
            .as_ref()
            .is_some_and(|grant| Route::new(project, entry, grant).revoked().unwrap_or(true))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::agent_config::layout::Scope;

    fn receipts(generation: &str) -> state::Receipts {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "next_sequence": 1,
            "entries": {"entry": {
                "destination": ".codex/config.toml",
                "format": "toml",
                "key": ["mcp_servers", "acme-db"],
                "alias": "acme-db",
                "server": "acme-db",
                "surfaces": ["codex"],
                "value": {},
                "identity": "",
                "catalog": "",
                "managed_grant": {
                    "generation": generation,
                    "approved": {},
                    "default_allow": false,
                    "exceptions": [],
                },
                "operation": "",
            }},
        }))
        .unwrap()
    }

    fn route(root: &Root, receipts: &state::Receipts) -> Route {
        let grant = receipts.entries["entry"].managed_grant.as_ref().unwrap();
        Route::new(root, "entry", grant)
    }

    /// The pause lands after the check before planning: accepting the
    /// checkout's grants must not leave them running.
    #[test]
    fn a_pause_recorded_before_acceptance_pauses_the_checkout_s_new_grants() {
        let temp = tempfile::tempdir().unwrap();
        let root = |name: &str| {
            let path = temp.path().join(name);
            std::fs::create_dir(&path).unwrap();
            Root::new(path.canonicalize().unwrap(), Scope::Project)
        };
        let (project, checkout) = (root("acme"), root("acme-a"));
        let (approved, published) = (receipts("a"), receipts("b"));

        assert!(!follow_pause(&project, &approved, &checkout, &published).unwrap());
        assert!(!route(&checkout, &published).revoked().unwrap());

        route(&project, &approved).revoke("acme-db").unwrap();
        assert!(follow_pause(&project, &approved, &checkout, &published).unwrap());
        assert!(route(&checkout, &published).revoked().unwrap());
    }
}
