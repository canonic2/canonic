//! Shield-owned agent prefix rules files, derived from the active policy.
use super::{Context, Error, Plan, Registration, State, files, registration};
use crate::{
    agents::{self, hub_workspace::ManagedRoots},
    policy::rules::agent_outputs::CodexPrefix,
};
use serde_json::Value;
use std::path::Path;

mod index;
mod narrowing;
mod retained;
mod workspace;
pub(in crate::review) use index::{ignored, require_untracked};
pub(crate) use retained::Retained;
pub(in crate::review) use retained::retain;

/// Shield never replaces a file it did not write; only moving it repairs this.
const UNOWNED: &str =
    "agent prefix rules file is not Shield's; move it aside, then run shield mcp setup";
pub(in crate::review) const CODEX_RULES_IGNORE: &str = ".codex/rules/.gitignore";
/// The ignore file Shield creates when none exists.
pub(in crate::review) const CODEX_RULES_IGNORE_NEW: &str = "/shield.rules\n";

/// Install the ignore entry before publishing machine-specific rules. Retain
/// existing entries and append after any patterns that could re-include it.
fn home_prefix_ignore(root: &Path) -> Result<Option<files::Change>, Error> {
    let before = files::read(root, CODEX_RULES_IGNORE)?;
    let source = before.as_deref().unwrap_or_default();
    if source
        .lines()
        .rev()
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        == Some(CODEX_RULES_IGNORE_NEW.trim_end())
    {
        return Ok(None);
    }
    let separator = if source.is_empty() || source.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let after = format!("{source}{separator}{CODEX_RULES_IGNORE_NEW}");
    Ok(Some(files::Change {
        path: CODEX_RULES_IGNORE.into(),
        before,
        after: Some(after),
    }))
}

/// Shield maintains the prefix rules file for covered agents, including agents
/// whose hooks are publisher-owned. Preview and publication both decide here.
fn installed(registration: Option<&Registration>, agent: &str) -> bool {
    registration.is_some_and(|r| r.covers(agent))
}

/// Each registered adapter's file with its desired contents; None removes it.
pub(in crate::review) fn plan(
    root: &Path,
    meta: &Value,
    prefixes: &[CodexPrefix],
) -> Result<Vec<files::Change>, Error> {
    plan_for(root, meta, prefixes, None)
}

/// Limit setup maintenance to the agents covered by its confirmed plan.
pub(in crate::review) fn plan_for(
    root: &Path,
    meta: &Value,
    prefixes: &[CodexPrefix],
    scope: Option<&Plan>,
) -> Result<Vec<files::Change>, Error> {
    let registered = registration(meta)?;
    let mut changes = Vec::new();
    for adapter in agents::ADAPTERS {
        if scope.is_some_and(|plan| !plan.affects(adapter.spec().id)) {
            continue;
        }
        let Some(path) = adapter.spec().prefix_rules_path else {
            continue;
        };
        let installed = installed(registered.as_ref(), adapter.spec().id);
        let before = files::read(root, path)?;
        if before
            .as_deref()
            .is_some_and(|s| !adapter.owns_prefix_rules(s))
        {
            if installed {
                return Err(Error::Invalid(UNOWNED));
            }
            continue;
        }
        let after = installed.then(|| adapter.prefix_rules(prefixes)).flatten();
        if after.is_some()
            && adapter.spec().id == "codex"
            && prefixes.iter().any(CodexPrefix::has_home_executable)
        {
            require_untracked(root, path)?;
            changes.extend(home_prefix_ignore(root)?);
        }
        if !adapter.same_prefix_rules(before.as_deref(), after.as_deref()) {
            changes.push(files::Change {
                path: path.into(),
                before,
                after,
            });
        }
    }
    Ok(changes)
}

/// Write, update or remove each adapter's prefix rules for the given policy.
/// The caller holds the projection-publication lease and supplies the checked mode.
#[cfg(test)]
pub(in crate::review) fn sync(
    root: &Path,
    meta: &Value,
    prefixes: &[CodexPrefix],
    enabled: bool,
) -> Result<(), Error> {
    sync_for(root, meta, prefixes, enabled, None)
}

/// Setup uses its reviewed scope; policy and mode changes use all agents.
pub(in crate::review) fn sync_for(
    root: &Path,
    meta: &Value,
    prefixes: &[CodexPrefix],
    enabled: bool,
    scope: Option<&Plan>,
) -> Result<(), Error> {
    let prefixes = if enabled { prefixes } else { &[] };
    files::publish(root, &plan_for(root, meta, prefixes, scope)?)
}

/// Bind the host access a person saw to both sides of the Codex projection.
/// A previously reviewed policy can still need publication review if its file
/// was missing or stale, including after an upgrade.
pub(in crate::review) fn review_key(before: Option<&str>, after: &str) -> String {
    crate::json::fingerprint(&(before, after)).expect("prefix review strings serialize")
}

/// The Codex prefix rules file, the one projection that grants host access.
pub(in crate::review) fn codex_path() -> Option<&'static str> {
    agents::find("codex").and_then(|adapter| adapter.spec().prefix_rules_path)
}

impl Plan {
    pub(in crate::review) fn bind_prefix_review(&mut self, review: &Value) {
        self.prefix_review = (|| {
            let path = codex_path()?;
            let file = review["files"]
                .as_array()?
                .iter()
                .find(|file| file["path"] == path)?;
            Some(review_key(file["before"].as_str(), file["after"].as_str()?))
        })();
    }
}

pub(in crate::review) fn sync_effective(
    context: &super::Context,
    meta: &Value,
    evaluator: &crate::configuration::Evaluator,
    enabled: bool,
    scope: Option<&Plan>,
    key: Option<&str>,
) -> Result<(), Error> {
    let root = Path::new(&context.project_root);
    let prefixes = evaluator.codex_prefixes();
    if !evaluator.effective().explicit_access() {
        return sync_for(root, meta, prefixes, enabled, scope);
    }
    let prefixes = if enabled { prefixes } else { &[] };
    let changes = plan_for(root, meta, prefixes, scope)?;
    let codex_path = codex_path();
    for change in &changes {
        if Some(change.path.as_str()) == codex_path
            && let Some(after) = &change.after
            && key != Some(review_key(change.before.as_deref(), after).as_str())
        {
            return Err(Error::Invalid(
                "Codex prefix publication changed outside this review; run shield mcp setup",
            ));
        }
    }
    retain(context, &changes, scope)?;
    files::publish(root, &changes)
}

/// Bring each registered adapter's prefix rules file to `evaluator`'s policy
/// at the maintenance point. Legacy policy publishes unreviewed, as its
/// activation does. Explicit policy publishes only what gives Codex no host
/// access a person hasn't reviewed: an edit that takes prefixes away, or the
/// rules a Hub workspace's main project already publishes. Everything else
/// waits for reviewed `shield mcp setup`. The caller holds the
/// projection-publication lease.
pub(super) fn maintain(
    context: &Context,
    state: &State,
    evaluator: &crate::configuration::Evaluator,
) -> Result<(), Error> {
    let root = Path::new(&context.project_root);
    let enabled = state.settings.enabled();
    let prefixes = evaluator.codex_prefixes();
    if !evaluator.effective().explicit_access() {
        return sync_for(root, &state.operator, prefixes, enabled, None);
    }
    let prefixes = if enabled { prefixes } else { &[] };
    // A file Shield can't read or doesn't own needs a person.
    let Ok(changes) = plan(root, &state.operator, prefixes) else {
        return Ok(());
    };
    let main = if narrowing::narrows(&state.operator, &changes) {
        None
    } else {
        let Some(main) = workspace::publishing_project(root, state, &changes) else {
            return Ok(());
        };
        Some(main)
    };
    files::validate_before(root, &changes)?;
    retain(context, &changes, None)?;
    // Git probes and the checkpoint write can outlive the original binding.
    if main.is_some_and(|main| !ManagedRoots::verifies_workspace(root, &main)) {
        return Err(Error::StaleSnapshot);
    }
    files::publish(root, &changes)
}

/// Whether `changes` only publish an explicit policy's missing Codex prefix
/// rules file, with the ignore entry a home-relative executable prefix adds
/// beside it. That file grants nothing until a reviewed setup writes it, so
/// coverage reports it as advice rather than a repair. Any other change, such
/// as a stale or edited file, still needs repair.
fn unpublished(changes: &[files::Change]) -> bool {
    let path = codex_path();
    let created = |change: &files::Change| {
        Some(change.path.as_str()) == path && change.before.is_none() && change.after.is_some()
    };
    changes.iter().any(created)
        && changes
            .iter()
            .all(|change| created(change) || change.path == CODEX_RULES_IGNORE)
}

/// The prefixes of the current activation, from its prepared snapshot.
pub(in crate::review) fn active(root: &Path) -> Result<Vec<CodexPrefix>, Error> {
    let snapshot = crate::runtime::Project::open_without_maintenance(root)
        .and_then(|project| project.snapshot())
        .map_err(|_| Error::Invalid("active policy is unavailable"))?;
    Ok(snapshot.codex_prefixes().to_vec())
}

/// Add the prefix rules files an integration review leads to, and the prefixes
/// they hold, to its preview. They are written after the confirmed plan
/// applies, from `prefixes`, for each agent its `desired` registration covers.
/// The caller validates the mode; first enrollment explicitly starts enabled.
pub(in crate::review) fn preview(
    root: &Path,
    review: &mut Value,
    desired: Option<&Registration>,
    prefixes: &[CodexPrefix],
    enabled: bool,
) {
    preview_for(root, review, desired, prefixes, enabled, None);
}

/// Preview only prefix files included in the setup plan's maintenance scope.
pub(in crate::review) fn preview_for(
    root: &Path,
    review: &mut Value,
    desired: Option<&Registration>,
    prefixes: &[CodexPrefix],
    enabled: bool,
    scope: Option<&Plan>,
) {
    let prefixes = if enabled { prefixes } else { &[] };
    for adapter in agents::ADAPTERS {
        if scope.is_some_and(|plan| !plan.affects(adapter.spec().id)) {
            continue;
        }
        let Some(path) = adapter.spec().prefix_rules_path else {
            continue;
        };
        let mut after = if installed(desired, adapter.spec().id) {
            adapter.prefix_rules(prefixes)
        } else {
            None
        };
        // An unreadable or unowned file refuses when the plan finishes.
        let before = files::read(root, path).ok().flatten();
        if before.is_none() && after.is_none() {
            continue;
        }
        if adapter.same_prefix_rules(before.as_deref(), after.as_deref()) {
            after.clone_from(&before);
        } else {
            review["prefix_files_changed"] = serde_json::json!(true);
        }
        let ignore = if after.is_some()
            && adapter.spec().id == "codex"
            && prefixes.iter().any(CodexPrefix::has_home_executable)
        {
            home_prefix_ignore(root).ok().flatten()
        } else {
            None
        };
        if ignore.is_some() {
            review["prefix_files_changed"] = serde_json::json!(true);
        }
        if let Some(files) = review["files"].as_array_mut() {
            files.extend(ignore.map(|change| serde_json::json!(change)));
            files.push(serde_json::json!({"path":path,"before":before,"after":after}));
        }
        if after.is_some() {
            review["codex_prefixes"] = serde_json::json!(prefixes);
        }
    }
}

/// Whether an agent's prefix rules file holds anything other than what this
/// policy would write. Codex may then skip its sandbox for commands the policy
/// does not know about, so the caller cannot rely on policy prefixes alone.
/// A missing file grants nothing; an unreadable one counts as drift.
pub(crate) fn drifted(root: &Path, prefixes: &[CodexPrefix]) -> bool {
    agents::ADAPTERS.iter().any(|adapter| {
        adapter
            .spec()
            .prefix_rules_path
            .is_some_and(|path| match files::read(root, path) {
                Ok(None) => false,
                Ok(Some(text)) => !adapter
                    .same_prefix_rules(Some(&text), adapter.prefix_rules(prefixes).as_deref()),
                Err(_) => true,
            })
    })
}

/// The advisory for an explicit policy's unpublished Codex prefix rules.
pub(in crate::review) const UNPUBLISHED: &str =
    "Codex prefix rules are not published. Review them with shield setup.";

/// Report prefix rules repairs and return any advisory for a missing file
/// under explicit policy.
pub(in crate::review) fn diagnose(
    root: &Path,
    meta: &Value,
    prefixes: &[CodexPrefix],
    enabled: bool,
    explicit: bool,
    diagnostics: &mut Vec<&'static str>,
) -> Option<&'static str> {
    let prefixes = if enabled { prefixes } else { &[] };
    let repair = match plan(root, meta, prefixes) {
        Ok(changes) if changes.is_empty() => return None,
        Ok(changes) if explicit && unpublished(&changes) => return Some(UNPUBLISHED),
        Ok(_) => "agent prefix rules differ from the active policy; run shield mcp setup",
        Err(Error::Invalid(message)) => message,
        Err(_) => "agent prefix rules file is unreadable",
    };
    diagnostics.push(repair);
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    #[cfg(not(windows))]
    #[test]
    fn sparse_codex_index_refuses_to_expand_an_unavailable_tree() {
        let project = assert_fs::TempDir::new().unwrap();
        let root = project.path();
        let path = codex_path().unwrap();
        let destination = root.join(path);
        let git = |args: &[&str]| {
            let result = crate::test_support::git()
                .current_dir(root)
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success(), "{args:?}: {result:?}");
            String::from_utf8(result.stdout).unwrap()
        };
        git(&["init", "--quiet"]);
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        std::fs::write(&destination, "portable rules fixture").unwrap();
        git(&["add", "--", path]);
        git(&[
            "-c",
            "user.name=Acme",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "Acme rules",
        ]);
        git(&[
            "sparse-checkout",
            "set",
            "--cone",
            "--sparse-index",
            "included",
        ]);
        let listing = git(&["ls-files", "--sparse", "--stage"]);
        let entry = listing
            .lines()
            .find(|line| line.ends_with("\t.codex/"))
            .unwrap();
        let oid = entry.split_ascii_whitespace().nth(1).unwrap();
        let tree = root.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
        std::fs::remove_file(&tree).unwrap();
        let index = root.join(".git/index");
        let before = std::fs::read(&index).unwrap();

        let error = require_untracked(root, path).unwrap_err();
        assert!(
            error.to_string().contains("Cannot verify the Git index"),
            "{error}"
        );
        assert_eq!(std::fs::read(index).unwrap(), before);
        assert!(!tree.exists());
        assert!(!destination.exists());
    }

    #[cfg(not(windows))]
    #[test]
    fn tracked_codex_rules_refuse_home_projection_without_changing_index() {
        for layout in ["git", "gitfile", "gate"] {
            let project = assert_fs::TempDir::new().unwrap();
            let root = project.path();
            let git_dir = match layout {
                "gitfile" => root.join("git-metadata"),
                "gate" => root.join(".gate/repos/acme/.git"),
                _ => root.join(".git"),
            };
            std::fs::create_dir_all(git_dir.parent().unwrap()).unwrap();
            let git = |args: &[&str]| {
                let result = crate::test_support::git()
                    .current_dir(root)
                    .arg("--git-dir")
                    .arg(&git_dir)
                    .arg("--work-tree")
                    .arg(root)
                    .args(args)
                    .output()
                    .unwrap();
                assert!(result.status.success(), "{args:?}: {result:?}");
            };
            git(&["init", "--quiet"]);
            if layout == "gitfile" {
                std::fs::write(root.join(".git"), "gitdir: git-metadata\n").unwrap();
            }

            let setup = super::super::setup::prepare_initial(
                root,
                super::super::IntegrationChoice::agent("codex"),
            )
            .unwrap()
            .unwrap();
            let meta = serde_json::json!({"integration":setup.desired});
            let prefix = |executable: &str| -> CodexPrefix {
                serde_json::from_value(serde_json::json!({
                    "owner":"acme/tools", "rule":"codex_executable_prefixes", "pattern":[[executable]],
                }))
                .unwrap()
            };
            let basename = prefix("git");
            sync(root, &meta, std::slice::from_ref(&basename), true).unwrap();
            let path = codex_path().unwrap();
            let rules = std::fs::read(root.join(path)).unwrap();
            git(&["add", "--", path]);
            let index = git_dir.join("index");
            let before = std::fs::read(&index).unwrap();

            let prefixes = [basename, prefix("~/bin/acme")];
            let error = sync(root, &meta, &prefixes, true).unwrap_err();
            assert!(
                error.to_string().contains("from the Git index"),
                "{layout}: {error}"
            );
            assert_eq!(std::fs::read(&index).unwrap(), before);
            assert_eq!(std::fs::read(root.join(path)).unwrap(), rules);
            assert!(!root.join(CODEX_RULES_IGNORE).exists());

            git(&["rm", "--cached", "--", path]);
            sync(root, &meta, &prefixes, true).unwrap();
            git(&["check-ignore", "--", path]);
            let published = std::fs::read_to_string(root.join(path)).unwrap();
            assert!(published.contains("~/bin/acme"), "{published}");
        }
    }

    #[test]
    fn targeted_prefix_maintenance_skips_unowned_and_unreadable_omitted_files() {
        for unreadable in [false, true] {
            let root = assert_fs::TempDir::new().unwrap();
            let mut setup = super::super::setup::prepare_initial(
                root.path(),
                super::super::IntegrationChoice::agent("codex"),
            )
            .unwrap()
            .unwrap();
            setup.targets = Some(vec!["claude".into()]);
            let meta = serde_json::json!({"integration":setup.desired});
            let path = root.path().join(".codex/rules/shield.rules");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if unreadable {
                std::fs::create_dir(&path).unwrap();
            } else {
                std::fs::write(&path, "foreign rules remain untouched").unwrap();
            }
            let mut review = serde_json::json!({"files":[]});
            preview_for(
                root.path(),
                &mut review,
                setup.desired.as_ref(),
                &[],
                true,
                Some(&setup),
            );
            assert_eq!(review, serde_json::json!({"files":[]}));
            assert!(
                plan_for(root.path(), &meta, &[], Some(&setup))
                    .unwrap()
                    .is_empty()
            );
            sync_for(root.path(), &meta, &[], true, Some(&setup)).unwrap();
            assert!(plan(root.path(), &meta, &[]).is_err());
            setup.targets = Some(vec!["codex".into()]);
            assert!(plan_for(root.path(), &meta, &[], Some(&setup)).is_err());
            if unreadable {
                assert!(path.is_dir());
            } else {
                assert_eq!(
                    std::fs::read_to_string(path).unwrap(),
                    "foreign rules remain untouched"
                );
            }
        }
    }

    #[test]
    fn shield_mode_initial_prefix_preview_requires_no_enrollment() {
        let root = assert_fs::TempDir::new().unwrap();
        let plan = super::super::setup::prepare_initial(
            root.path(),
            super::super::IntegrationChoice::agent("codex"),
        )
        .unwrap()
        .unwrap();
        let prefixes: Vec<CodexPrefix> = serde_json::from_value(serde_json::json!([{
            "owner": "custom",
            "rule": "logs",
            "pattern": [["acme"], ["logs"]],
        }]))
        .unwrap();
        for enabled in [true, false] {
            let mut review = super::super::setup::preview(root.path(), Some(&plan));
            preview(
                root.path(),
                &mut review,
                plan.desired.as_ref(),
                &prefixes,
                enabled,
            );
            let file = review["files"]
                .as_array()
                .unwrap()
                .iter()
                .find(|file| file["path"] == ".codex/rules/shield.rules");
            if enabled {
                assert!(file.unwrap()["after"].as_str().unwrap().contains("acme"));
            } else {
                assert!(file.is_none());
            }
        }
        assert!(!root.path().join(".shield/state").exists());
        assert!(!root.path().join(".codex/rules/shield.rules").exists());
    }

    #[test]
    fn shield_mode_prefix_sync_reuses_the_locked_checkpoint() {
        let root = assert_fs::TempDir::new().unwrap();
        let bundle =
            crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None)
                .unwrap();
        let context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
        let logs = assert_fs::TempDir::new().unwrap();
        let cli = crate::cli::Cli::parse_from([
            "shield",
            "--debug-log-dir",
            logs.path().to_str().unwrap(),
            "status",
        ]);
        let log = std::sync::Arc::new(crate::diagnostics::Log::open(&cli));
        for enabled in [true, false] {
            crate::review::mode::Prepared::new(&context, enabled)
                .unwrap()
                .commit(&context, &|| Ok(()))
                .unwrap();
            let request = log.request("command", "mcp_setup", None, None).unwrap();
            {
                let _scope = request.enter();
                crate::review::storage::Store::open(root.path())
                    .unwrap()
                    .inspect_checkpoint(&context, &|| Ok(()), |state| {
                        sync(root.path(), &state.operator, &[], state.settings.enabled())
                    })
                    .unwrap();
                assert_eq!(
                    request.recorded_count("state.checkpoint_reads"),
                    1,
                    "enabled={enabled}"
                );
            }
            request.finish("success");
        }
    }
}
