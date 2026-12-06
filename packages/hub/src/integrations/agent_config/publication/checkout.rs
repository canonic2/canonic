//! Automatic publication for a newly managed checkout. The project review
//! authorizes only the native entries it approved, with fresh local ownership.

use super::{Environment, Result, state, unresolved};
use crate::integrations::{
    agent_config::{discovery, layout::Root, managed_catalog::Route, resolve, sources::Snapshot},
    mcp_project,
};
use serde::{Deserialize, Serialize};
#[cfg(target_os = "macos")]
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

#[cfg(target_os = "macos")]
pub(crate) use super::claude_approvals::{
    UserConfigDir as ClaudeUserConfigDir, user_config_dir as claude_user_config_dir,
};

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
    // Preexisting approvals need the project's current Claude settings as
    // evidence. When those can't be read, the checkout gets none of them; the
    // approvals Hub owns don't depend on those files.
    let mut authorized =
        super::claude_approvals::with_preexisting(&project, &approved, &environment.agent_homes)
            .unwrap_or_else(|_| {
                let mut owned = approved.clone();
                owned.entries.retain(|_, receipt| !receipt.preexisting);
                owned
            });
    let purpose = if effective.snapshot.recorded {
        super::Purpose::Setup
    } else {
        super::Purpose::Checkout(&authorized)
    };
    let candidate = match super::prepare(
        &effective,
        &super::Selection::default(),
        false,
        purpose,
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
        if candidate.changes_publication() {
            return Ok(Some(Outcome::CheckoutReviewRequired));
        }
        if candidate.changes() {
            candidate.apply(&environment)?;
        }
        return Ok(Some(Outcome::Configured));
    }
    // A preexisting approval the checkout doesn't publish, whether recorded or
    // derived, isn't required of it: one for a registration no Claude
    // projection here wants, or one the checkout's own settings reject.
    // Leaving it out grants nothing.
    authorized.entries.retain(|id, receipt| {
        !receipt.preexisting || candidate.receipts_after.entries.contains_key(id)
    });
    if !candidate.unreconciled_hooks.is_empty()
        || !authorized.matches_checkout(&candidate.receipts_after)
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

/// The project MCP servers Hub published in a checkout, split by whether the
/// user still approves their connection.
#[cfg(target_os = "macos")]
#[derive(Debug, Default)]
pub(crate) struct ClaudeServers {
    pub(crate) approved: BTreeSet<String>,
    pub(crate) withheld: BTreeSet<String>,
}

/// The project MCP servers Hub published in `checkout`, when every Claude
/// entry Hub published there is still in place.
///
/// A server is approved only while the checkout holds Hub's approval for it
/// and the project still approves it as of its current Claude settings. A
/// registration alone approves nothing, a preexisting approval the user
/// withdrew at the project root is revoked, and a rejection in the root's
/// settings or the user settings applies to every checkout. Every other
/// server Hub published is withheld. The checkout's own settings file still
/// holds the approval Hub copied at creation, and Claude counts it, so the
/// caller must disable the withheld servers, not only leave them out.
#[cfg(target_os = "macos")]
pub(crate) fn claude_reviewed_servers(project: &Path, checkout: &Path) -> Result<ClaudeServers> {
    use super::claude_approvals::{
        is_project_connection_approval, native_file, rejections, user_config_dir, with_preexisting,
    };

    let review = || {
        super::Error::OwnershipConflict(
            "Review the current Claude workspace publication with hub setup".into(),
        )
    };
    let project = discovery::classify(project)?
        .project_root(project)
        .ok_or_else(review)?;
    let checkout = discovery::classify(checkout)?
        .project_root(checkout)
        .ok_or_else(review)?;
    let (_, approved) = state::receipts(&project)?;
    let (_, published) = state::receipts(&checkout)?;
    if !approved.approves_workspaces()?
        || unresolved(&project).is_err()
        || unresolved(&checkout).is_err()
        || paused_grant(&project, &approved)
        || paused_grant(&checkout, &published)
        || !approved.matches_checkout_without_claude_mcp_approvals(&published)
        || !published.agents.iter().any(|agent| agent == "claude")
    {
        return Err(review());
    }
    let file = native_file();
    let mut servers = BTreeSet::new();
    let mut texts = BTreeMap::new();
    for receipt in published.entries.values().filter(|receipt| {
        receipt.surfaces.iter().any(|surface| surface == "claude")
            && !is_project_connection_approval(receipt)
            && !receipt.is_attribution()
    }) {
        if super::drift(&checkout, receipt, &mut texts) != "in_sync" {
            return Err(review());
        }
        if receipt.destination == file.path
            && receipt.key == [file.key]
            && !receipt.list
            && !servers.insert(receipt.alias.clone())
        {
            return Err(review());
        }
    }
    let homes = BTreeMap::from([("claude".to_owned(), user_config_dir()?.settings_dir())]);
    let current = with_preexisting(&project, &approved, &homes)?;
    let rejected = rejections(&project, &mut BTreeMap::new(), &homes)?;
    let holds_approval = |receipts: &state::Receipts, alias: &str| {
        receipts
            .entries
            .values()
            .any(|receipt| is_project_connection_approval(receipt) && receipt.alias == alias)
    };
    let (approved, withheld) = servers.into_iter().partition(|alias| {
        holds_approval(&published, alias)
            && holds_approval(&current, alias)
            && !rejected.contains(alias)
    });
    Ok(ClaudeServers { approved, withheld })
}

/// Whether Hub's current reviewed publication accounts for everything Codex
/// loads from `checkout`'s project configuration file: the project approved
/// it for workspaces, no grant is paused, Codex is selected, every Codex entry
/// Hub published there is in place, and `.codex/config.toml` holds nothing
/// but Hub's own MCP servers. Codex then loads no unreviewed project setting
/// when the checkout is trusted for a launch. Hooks have their own review.
#[cfg(target_os = "macos")]
pub(crate) fn codex_launch_reviewed(project: &Path, checkout: &Path) -> bool {
    codex_reviewed(project, checkout).unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn codex_reviewed(project: &Path, checkout: &Path) -> Result<bool> {
    const CONFIG: &str = ".codex/config.toml";
    let (Some(project), Some(checkout)) = (
        discovery::classify(project)?.project_root(project),
        discovery::classify(checkout)?.project_root(checkout),
    ) else {
        return Ok(false);
    };
    let (_, approved) = state::receipts(&project)?;
    let (_, published) = state::receipts(&checkout)?;
    if !approved.approves_workspaces()?
        || unresolved(&project).is_err()
        || unresolved(&checkout).is_err()
        || paused_grant(&project, &approved)
        || paused_grant(&checkout, &published)
        || !approved.matches_checkout_without_claude_mcp_approvals(&published)
        || !published.agents.iter().any(|agent| agent == "codex")
    {
        return Ok(false);
    }
    let mut texts = BTreeMap::new();
    let mut servers = std::collections::BTreeSet::new();
    for receipt in published
        .entries
        .values()
        .filter(|receipt| receipt.surfaces.iter().any(|surface| surface == "codex"))
    {
        if super::drift(&checkout, receipt, &mut texts) != "in_sync" {
            return Ok(false);
        }
        if receipt.destination == CONFIG {
            if receipt.key != ["mcp_servers"] || receipt.list {
                return Ok(false);
            }
            servers.insert(receipt.alias.as_str());
        }
    }
    let Some(text) = super::files::read(&checkout.path.join(CONFIG), false)? else {
        return Ok(true);
    };
    let Ok(document) = text.parse::<toml_edit::DocumentMut>() else {
        return Ok(false);
    };
    Ok(document.iter().all(|(key, item)| {
        key == "mcp_servers"
            && item
                .as_table_like()
                .is_some_and(|table| table.iter().all(|(alias, _)| servers.contains(alias)))
    }))
}

/// Codex launch review needs the native hook inventory Hub checks on macOS.
#[cfg(not(target_os = "macos"))]
pub(crate) fn codex_launch_reviewed(_: &Path, _: &Path) -> bool {
    false
}

/// Native Codex hook identities, keyed by the published receipt ID.
/// Each identity names the actual slot in the current native file.
#[cfg(target_os = "macos")]
#[derive(Default)]
pub(crate) struct CodexHookSlots {
    pub(crate) published: BTreeMap<String, String>,
    pub(crate) corresponding: BTreeMap<String, String>,
    pub(crate) can_inherit: bool,
}

#[cfg(target_os = "macos")]
pub(crate) fn codex_hook_slots(project: &Path, checkout: &Path) -> Result<CodexHookSlots> {
    let Some(checkout) = discovery::classify(checkout)?.project_root(checkout) else {
        return Ok(CodexHookSlots::default());
    };
    let (_, checkout_receipts) = state::receipts(&checkout)?;
    let published = native_codex_hook_slots(&checkout.path, &checkout_receipts, true)?;
    if published.is_empty() {
        return Ok(CodexHookSlots::default());
    }

    // Linked Git worktrees can load hooks directly from the main checkout.
    // Match those declarations even when Hub cannot transfer a new approval.
    // Main-checkout drift must not hide the target's own native approvals.
    let corresponding =
        native_codex_hook_slots(project, &checkout_receipts, false).unwrap_or_default();
    let can_inherit = !corresponding.is_empty()
        && project_approves_hook_inheritance(project, &checkout_receipts).unwrap_or(false);
    Ok(CodexHookSlots {
        published,
        corresponding,
        can_inherit,
    })
}

#[cfg(target_os = "macos")]
fn project_approves_hook_inheritance(
    project: &Path,
    checkout_receipts: &state::Receipts,
) -> Result<bool> {
    let Some(project) = discovery::classify(project)?.project_root(project) else {
        return Ok(false);
    };
    let (_, project_receipts) = state::receipts(&project)?;
    Ok(project_receipts.approves_workspaces()?
        && project_receipts.matches_checkout_without_claude_mcp_approvals(checkout_receipts)
        && unresolved(&project).is_ok()
        && !paused_grant(&project, &project_receipts))
}

#[cfg(target_os = "macos")]
fn native_codex_hook_slots(
    root: &Path,
    receipts: &state::Receipts,
    require_all: bool,
) -> Result<BTreeMap<String, String>> {
    const DESTINATION: &str = ".codex/hooks.json";
    let mut owned = receipts
        .entries
        .iter()
        .filter(|(_, receipt)| receipt.destination == DESTINATION && receipt.list)
        .peekable();
    if owned.peek().is_none() {
        return Ok(BTreeMap::new());
    }
    let source = root.canonicalize()?.join(DESTINATION);
    let invalid =
        || super::Error::OwnershipConflict("A published Codex hook is missing or ambiguous".into());
    let text = super::files::read(&source, false)?.ok_or_else(invalid)?;
    let document: serde_json::Value = serde_json::from_str(&text).map_err(|_| invalid())?;
    let slot = |receipt: &state::Receipt| {
        let [container, event] = receipt.key.as_slice() else {
            return None;
        };
        let group: serde_json::Value = serde_json::from_str(&receipt.alias).ok()?;
        let mut matches = document[container][event]
            .as_array()?
            .iter()
            .enumerate()
            .filter(|(_, value)| **value == group);
        let (index, _) = matches.next().filter(|_| matches.next().is_none())?;
        // Codex indexes command handlers within each native event's matcher list.
        // Hub publishes one handler per matcher group.
        let mut key = String::new();
        for (index, letter) in event.chars().enumerate() {
            if index != 0 && letter.is_ascii_uppercase() {
                key.push('_');
            }
            key.push(letter.to_ascii_lowercase());
        }
        Some(format!("{}:{key}:{index}:0", source.display()))
    };
    let mut slots = BTreeMap::new();
    for (id, receipt) in owned {
        if let Some(key) = slot(receipt) {
            slots.insert(id.clone(), key);
        } else if require_all {
            return Err(invalid());
        }
    }
    Ok(slots)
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

    #[cfg(target_os = "macos")]
    #[test]
    fn verifies_checkout_hook_slots_independently_of_main_checkout() {
        use serde_json::json;
        use std::fs;

        let temp = tempfile::tempdir().unwrap();
        let root = |name: &str| {
            let path = temp.path().join(name);
            fs::create_dir_all(path.join(".hub")).unwrap();
            fs::write(path.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
            fs::create_dir(path.join(".codex")).unwrap();
            Root::new(path.canonicalize().unwrap(), Scope::Project)
        };
        let (project, checkout) = (root("acme"), root("acme-a"));
        let check = json!({"hooks": [{"type": "command", "command": "acme check"}]});
        let log = json!({"hooks": [{"type": "command", "command": "acme log"}]});
        let other = json!({"hooks": [{"type": "command", "command": "acme other"}]});
        let hook = |event: &str, group: &serde_json::Value| {
            json!({
                "destination": ".codex/hooks.json",
                "format": "json",
                "key": ["hooks", event],
                "alias": group.to_string(),
                "list": true,
                "server": "acme",
                "surfaces": ["codex"],
                "value": group,
                "identity": "",
                "catalog": "",
                "operation": "",
            })
        };
        let checkout_receipts: state::Receipts = serde_json::from_value(json!({
            "schema_version": 1,
            "next_sequence": 1,
            "agents": ["codex"],
            "entries": {
                "check": hook("PreToolUse", &check),
                "log": hook("UserPromptSubmit", &log),
            },
        }))
        .unwrap();
        let mut project_receipts = checkout_receipts.clone();
        project_receipts.workspace_approval = Some(project_receipts.workspace_digest().unwrap());
        state::save_receipts(&project, &project_receipts).unwrap();
        state::save_receipts(&checkout, &checkout_receipts).unwrap();
        let write_hooks = |root: &Root, pre_tool_use| {
            fs::write(
                root.path.join(".codex/hooks.json"),
                json!({"hooks": {"PreToolUse": pre_tool_use, "UserPromptSubmit": [&log]}})
                    .to_string(),
            )
            .unwrap();
        };
        write_hooks(&checkout, [&other, &check]);
        write_hooks(&project, [&check, &other]);
        let key = |root: &Root, event: &str, index| {
            format!(
                "{}:{event}:{index}:0",
                root.path.join(".codex/hooks.json").display()
            )
        };
        let slots = codex_hook_slots(&project.path, &checkout.path).unwrap();
        assert_eq!(slots.published["check"], key(&checkout, "pre_tool_use", 1));
        assert_eq!(
            slots.corresponding["check"],
            key(&project, "pre_tool_use", 0)
        );
        assert!(slots.can_inherit);

        write_hooks(&project, [&check, &check]);
        let slots = codex_hook_slots(&project.path, &checkout.path).unwrap();
        assert_eq!(slots.published["check"], key(&checkout, "pre_tool_use", 1));
        assert!(!slots.corresponding.contains_key("check"));
        assert_eq!(
            slots.corresponding["log"],
            key(&project, "user_prompt_submit", 0)
        );
        assert!(slots.can_inherit);

        project_receipts.entries.extend(receipts("a").entries);
        project_receipts.workspace_approval = Some(project_receipts.workspace_digest().unwrap());
        state::save_receipts(&project, &project_receipts).unwrap();
        let slots = codex_hook_slots(&project.path, &checkout.path).unwrap();
        assert_eq!(
            slots.corresponding["log"],
            key(&project, "user_prompt_submit", 0)
        );
        assert!(!slots.can_inherit);

        write_hooks(&checkout, [&check, &check]);
        assert!(matches!(
            codex_hook_slots(&project.path, &checkout.path),
            Err(super::super::Error::OwnershipConflict(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn codex_launch_review_covers_the_whole_checkout_configuration() {
        use serde_json::json;
        use std::fs;

        let temp = tempfile::tempdir().unwrap();
        let root = |name: &str| {
            let path = temp.path().join(name);
            fs::create_dir_all(path.join(".hub")).unwrap();
            fs::write(path.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
            fs::create_dir(path.join(".codex")).unwrap();
            Root::new(path.canonicalize().unwrap(), Scope::Project)
        };
        let (project, checkout) = (root("acme"), root("acme-a"));
        let mut checkout_receipts: state::Receipts = serde_json::from_value(json!({
            "schema_version": 1,
            "next_sequence": 1,
            "agents": ["codex"],
            "entries": {".codex/config.toml|mcp_servers|acme": {
                "destination": ".codex/config.toml",
                "format": "toml",
                "key": ["mcp_servers"],
                "alias": "acme",
                "server": "acme",
                "surfaces": ["codex"],
                "value": {"command": "acme", "args": ["mcp", "serve"]},
                "identity": "",
                "catalog": "",
                "operation": "",
            }},
        }))
        .unwrap();
        let mut project_receipts = checkout_receipts.clone();
        project_receipts.workspace_approval = Some(project_receipts.workspace_digest().unwrap());
        state::save_receipts(&project, &project_receipts).unwrap();
        state::save_receipts(&checkout, &checkout_receipts).unwrap();
        let config = checkout.path.join(".codex/config.toml");
        let published = "[mcp_servers.acme]\ncommand = \"acme\"\nargs = [\"mcp\", \"serve\"]\n";
        let reviewed = || codex_launch_reviewed(&project.path, &checkout.path);

        fs::write(&config, published).unwrap();
        assert!(reviewed());
        // Anything else Codex would load from the file is unreviewed.
        for extra in [
            "[mcp_servers.other]\ncommand = \"other\"\n",
            "notify = [\"acme-notify\"]\n",
        ] {
            fs::write(&config, format!("{extra}{published}")).unwrap();
            assert!(!reviewed(), "{extra}");
        }
        // Hub's own entry must be in place, as published.
        fs::write(&config, published.replace("\"acme\"\n", "\"other\"\n")).unwrap();
        assert!(!reviewed());
        fs::write(&config, published).unwrap();
        // Codex must be selected for the checkout.
        checkout_receipts.agents = vec!["claude".into()];
        state::save_receipts(&checkout, &checkout_receipts).unwrap();
        assert!(!reviewed());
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
