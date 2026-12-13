//! Approve a checkout's Codex hooks for one launch, so Codex starts with every
//! enabled hook active instead of stopping at its startup review.
//! Hub writes no Codex trust; each launch approves the hooks it finds.

use super::super::protocol::Proxy;
use super::trust;
use crate::execution::process::plan::MAX_ARGUMENT_BYTES;
use crate::execution::process::{self, model::Command as Launch};
use crate::integrations::agent_config::publication::checkout::{
    CodexHookSlots, codex_hook_slots, setup_action,
};
use crate::interface::output::shell_quote;
use crate::workspaces::{Error, Result, project};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use toml_edit::{InlineTable, Value};

const BYPASS: &str = "--dangerously-bypass-hook-trust";

/// A Codex release; a prerelease sorts before its release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    number: (u64, u64, u64),
    release: bool,
}

impl Version {
    const fn release(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            number: (major, minor, patch),
            release: true,
        }
    }

    /// Reads `<client>/<version> (<platform>) ...` from Codex's handshake.
    fn from_user_agent(user_agent: &str) -> Option<Self> {
        let version = user_agent.split_once('/')?.1.split_whitespace().next()?;
        let (number, release) = match version.split_once('-') {
            Some((number, _)) => (number, false),
            None => (version, true),
        };
        let mut parts = number.split('.').map(|part| part.parse().ok());
        let number = (parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(Self { number, release })
    }
}

/// How a launch tells Codex to run hooks its user hasn't reviewed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Approval {
    /// The CLI's own flag, which covers every enabled hook.
    Flag,
    /// `hooks.state` entries, each naming one hook and its current hash.
    State,
}

/// The approval each Codex release supports, newest first. An entry applies to
/// its version and later ones; add one when a release changes the interface.
const ADAPTERS: [Adapter; 2] = [
    // `codex app-server`, which runs relayed turns, doesn't document the flag.
    Adapter {
        since: Version::release(0, 177, 4),
        terminal: Approval::Flag,
        relay: Approval::State,
    },
    Adapter {
        since: Version::release(0, 0, 0),
        terminal: Approval::State,
        relay: Approval::State,
    },
];

struct Adapter {
    since: Version,
    terminal: Approval,
    relay: Approval,
}

impl Approval {
    /// An unreadable version gets the oldest entry.
    fn select(version: Option<Version>, relayed: bool) -> Self {
        let adapter = ADAPTERS
            .iter()
            .find(|adapter| version.is_some_and(|version| version >= adapter.since))
            .unwrap_or(&ADAPTERS[ADAPTERS.len() - 1]);
        if relayed {
            adapter.relay
        } else {
            adapter.terminal
        }
    }

    /// Codex arguments that approve `hooks`, or none when it needs none.
    fn arguments(self, hooks: &[&Hook]) -> std::result::Result<Vec<String>, &'static str> {
        if hooks.is_empty() {
            return Ok(Vec::new());
        }
        if self == Self::Flag {
            return Ok(vec![BYPASS.into()]);
        }
        let mut state = InlineTable::new();
        for hook in hooks {
            let mut entry = InlineTable::new();
            entry.insert("trusted_hash", hook.current_hash.as_str().into());
            state.insert(&hook.key, Value::InlineTable(entry));
        }
        let state = format!("hooks.state={state}");
        if state.len() > MAX_ARGUMENT_BYTES {
            return Err("The Codex hook approvals exceed the launch argument limit");
        }
        Ok(vec!["-c".into(), state])
    }
}

#[derive(Deserialize)]
struct Inventory {
    data: Vec<CheckoutHooks>,
}

#[derive(Deserialize)]
struct CheckoutHooks {
    cwd: PathBuf,
    hooks: Vec<Hook>,
    errors: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hook {
    key: String,
    enabled: bool,
    current_hash: String,
    trust_status: String,
}

/// Adds the arguments that start Codex with its hooks approved. `relayed` says
/// the launch is an `agent_run` turn through `codex app-server`.
pub(crate) fn prepare(
    root: &Path,
    workspace: &str,
    launch: &mut Launch,
    inherited: &BTreeMap<String, String>,
    relayed: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let root = project::root_of(root);
    let checkout = &launch.cwd.path;
    let selected = profile(&launch.environment);
    let profile_override = selected != profile(inherited);
    let grant = selected
        .as_deref()
        .filter(|_| !profile_override)
        .and_then(|profile| {
            trust::grant(profile, root, checkout, || trust::reviewed(root, checkout))
        });
    let mut args = grant.map_or_else(Vec::new, |_| trust::project_arguments(&[checkout]));
    let program = launch.executable.path.to_string_lossy();
    // Codex reads a linked Git worktree's hooks from its main checkout, which
    // isn't this project's for an attached worktree of another repository.
    let linked = linked_checkout(checkout);
    let source = linked.as_deref().unwrap_or(root);
    let slots = codex_hook_slots(source, checkout).map_err(|_| {
        review_required(
            root,
            workspace,
            &program,
            &args,
            "Hub could not verify the published Codex hooks",
            "Check the checkout's Hub publication before retrying.",
        )
    })?;
    if slots.published.is_empty() {
        launch.arguments.splice(..0, args);
        return Ok(());
    }
    if grant == Some(true) && !slots.corresponding.is_empty() {
        // Codex may use the already trusted root's hook file for a Git worktree.
        // Keep that project layer visible in both the inventory and the launch;
        // a root the user doesn't trust stays out of it.
        args = trust::project_arguments(&[root, checkout]);
    }
    let refuse = |reason, action| review_required(root, workspace, &program, &args, reason, action);
    let checkout = checkout.canonicalize()?;
    let mut probe = launch.clone();
    probe.arguments.clone_from(&args);
    probe
        .arguments
        .extend(["app-server".into(), "--listen".into(), "stdio://".into()]);
    let unavailable = || {
        refuse(
            "Codex could not verify the hook inventory",
            "Check that this Codex installation supports hook inventory in the workspace environment, or open an attended terminal.",
        )
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let (version, inventory) = process::command(&probe)
        .and_then(|mut command| list(&mut command, &checkout, deadline, cancelled))
        .map_err(|error| {
            if error.code == "request_cancelled" {
                error
            } else {
                unavailable()
            }
        })?;
    let target = inventory
        .data
        .iter()
        .find(|entry| entry.cwd == checkout && entry.errors.is_empty())
        .ok_or_else(unavailable)?;
    let approval = Approval::select(version, relayed);
    if !loads_published(target, &slots) {
        // Codex cannot load a hook that only the linked worktree publishes.
        let unpublished = |id| !slots.corresponding.contains_key(id);
        if linked.is_some() && slots.published.keys().any(unpublished) {
            return Err(root_setup_required(source));
        }
        // Without a decision about the folder, Codex loads none of its hooks.
        let undecided = grant.is_none()
            && selected
                .is_some_and(|profile| trust::undecided(&profile, &[root, source, &checkout]));
        if undecided && relayed {
            return Err(refuse(
                "Codex doesn't load this folder's hooks until you trust the folder",
                "Start Codex here with agent_start or hub agent start, answer its folder question, then retry.",
            ));
        }
        if !undecided {
            return Err(refuse(
                "Codex did not load every published hook as enabled",
                "Check in Codex that the folder is trusted and its hooks are enabled, then retry the launch.",
            ));
        }
        // The terminal shows Codex's folder question. Only the flag can cover
        // the hooks Codex loads once the user trusts the folder.
        if approval == Approval::Flag {
            args.push(BYPASS.into());
        }
        launch.arguments.splice(..0, args);
        return Ok(());
    }
    let approval = approval
        .arguments(&unreviewed(target))
        .map_err(|reason| refuse(reason, "Review the workspace hooks in Codex, then retry."))?;
    args.extend(approval);
    launch.arguments.splice(..0, args);
    Ok(())
}

/// The main checkout of the linked Git worktree at `checkout`, whose `.git`
/// file names `<main>/.git/worktrees/<name>`.
fn linked_checkout(checkout: &Path) -> Option<PathBuf> {
    let link = std::fs::read_to_string(checkout.join(".git")).ok()?;
    let gitdir = checkout
        .join(link.strip_prefix("gitdir:")?.trim())
        .canonicalize()
        .ok()?;
    let worktrees = gitdir.parent()?;
    let main = worktrees.parent()?;
    (worktrees.ends_with("worktrees") && main.ends_with(".git"))
        .then(|| main.parent().map(Path::to_path_buf))
        .flatten()
}

fn profile(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    environment
        .get("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            environment
                .get("HOME")
                .map(|home| Path::new(home).join(".codex"))
        })
}

fn list(
    command: &mut Command,
    checkout: &Path,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<(Option<Version>, Inventory)> {
    if cancelled() {
        return Err(Error::new(
            "request_cancelled",
            "terminal request was cancelled",
        ));
    }
    let mut rpc = Proxy::spawn_probe(command)?;
    let initialized = rpc.call_probe(
        "initialize",
        json!({"clientInfo":{"name":"canonic-hub","version":env!("CARGO_PKG_VERSION")}}),
        deadline,
        cancelled,
    )?;
    let version = initialized["userAgent"]
        .as_str()
        .and_then(Version::from_user_agent);
    rpc.notify_probe("initialized", json!({}), deadline, cancelled)?;
    let inventory = serde_json::from_value(rpc.call_probe(
        "hooks/list",
        json!({"cwds":[checkout]}),
        deadline,
        cancelled,
    )?)?;
    Ok((version, inventory))
}

/// Whether Codex loaded every hook Hub published, and has it enabled.
fn loads_published(target: &CheckoutHooks, slots: &CodexHookSlots) -> bool {
    let enabled = |key: &String| {
        target
            .hooks
            .iter()
            .any(|hook| hook.enabled && hook.key == *key)
    };
    slots.published.iter().all(|(id, key)| {
        // A linked Git worktree can use the root declaration and its key.
        enabled(key) || slots.corresponding.get(id).is_some_and(enabled)
    })
}

/// The enabled hooks Codex would stop to review.
fn unreviewed(target: &CheckoutHooks) -> Vec<&Hook> {
    target
        .hooks
        .iter()
        .filter(|hook| hook.enabled && !matches!(hook.trust_status.as_str(), "trusted" | "managed"))
        .collect()
}

fn root_setup_required(root: &Path) -> Error {
    let mut error = Error::new(
        "workspace_not_ready",
        "Codex reads this Git worktree's hooks from the main checkout, whose setup doesn't publish all of them. Run setup there, then retry the launch.",
    );
    error.context.insert("next".into(), setup_action(root));
    error
}

fn review_required(
    root: &Path,
    workspace: &str,
    program: &str,
    arguments: &[String],
    reason: &str,
    action: &str,
) -> Error {
    let mut command = project::command(
        root,
        &format!("-w {} -- {}", shell_quote(workspace), shell_quote(program)),
    );
    for argument in arguments {
        command.push(' ');
        command.push_str(&shell_quote(argument));
    }
    let mut error = Error::new("agent_hook_review_required", format!("{reason}. {action}"));
    error
        .context
        .insert("next".into(), json!({"command":command}));
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook(key: &str, status: &str) -> Hook {
        Hook {
            key: key.into(),
            enabled: true,
            current_hash: format!("sha256:{key}"),
            trust_status: status.into(),
        }
    }

    #[test]
    fn the_codex_version_selects_how_each_launch_approves_hooks() {
        let select = |version: &str, relayed| {
            let agent = format!("canonic-hub/{version} (Mac OS 15.8.3; x86_64) (canonic-hub; 1)");
            Approval::select(Version::from_user_agent(&agent), relayed)
        };
        for version in ["0.177.4", "0.178.0-alpha.1", "0.178.0", "1.0.0"] {
            assert_eq!(select(version, false), Approval::Flag, "{version}");
            assert_eq!(select(version, true), Approval::State, "{version}");
        }
        for version in ["0.177.3", "0.177.4-alpha.2", "0.99.9", "0.177", "next"] {
            assert_eq!(select(version, false), Approval::State, "{version}");
            assert_eq!(select(version, true), Approval::State, "{version}");
        }
        assert_eq!(Approval::select(None, false), Approval::State);
    }

    #[test]
    fn a_linked_worktree_reads_hooks_from_its_own_repository() {
        let temp = tempfile::tempdir().unwrap();
        let temp = temp.path().canonicalize().unwrap();
        let (main, worktree) = (temp.join("main"), temp.join("feature"));
        let gitdir = main.join(".git/worktrees/feature");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::create_dir(&worktree).unwrap();
        assert_eq!(linked_checkout(&worktree), None);
        assert_eq!(linked_checkout(&main), None);
        for link in [gitdir.to_str().unwrap(), "../main/.git/worktrees/feature"] {
            std::fs::write(worktree.join(".git"), format!("gitdir: {link}\n")).unwrap();
            assert_eq!(linked_checkout(&worktree), Some(main.clone()), "{link}");
        }
        // A submodule's `.git` file names a repository of its own.
        std::fs::create_dir_all(main.join(".git/modules/feature")).unwrap();
        std::fs::write(
            worktree.join(".git"),
            "gitdir: ../main/.git/modules/feature\n",
        )
        .unwrap();
        assert_eq!(linked_checkout(&worktree), None);
    }

    #[test]
    fn every_enabled_unreviewed_hook_is_approved() {
        let mut target = CheckoutHooks {
            cwd: "/checkout".into(),
            hooks: ["trusted", "managed", "untrusted", "modified", "disabled"]
                .map(|status| hook(status, status))
                .into(),
            errors: vec![],
        };
        target.hooks[4].enabled = false;
        let pending = unreviewed(&target);
        assert_eq!(
            Approval::State.arguments(&pending).unwrap(),
            [
                "-c",
                r#"hooks.state={ untrusted = { trusted_hash = "sha256:untrusted" }, modified = { trusted_hash = "sha256:modified" } }"#
            ]
        );
        assert_eq!(
            Approval::Flag.arguments(&pending).unwrap(),
            ["--dangerously-bypass-hook-trust"]
        );
        for approval in [Approval::Flag, Approval::State] {
            assert_eq!(approval.arguments(&[]).unwrap(), Vec::<String>::new());
        }
    }

    #[test]
    fn codex_must_load_every_published_hook_as_enabled() {
        let slots = CodexHookSlots {
            published: BTreeMap::from([("receipt".into(), "checkout-hook".into())]),
            corresponding: BTreeMap::from([("receipt".into(), "root-hook".into())]),
        };
        let mut target = CheckoutHooks {
            cwd: "/checkout".into(),
            hooks: vec![hook("checkout-hook", "untrusted")],
            errors: vec![],
        };
        assert!(loads_published(&target, &slots));
        target.hooks[0].enabled = false;
        assert!(!loads_published(&target, &slots));
        target.hooks = vec![hook("foreign-hook", "trusted")];
        assert!(!loads_published(&target, &slots));
        target.hooks = vec![hook("root-hook", "trusted")];
        assert!(loads_published(&target, &slots));
    }
}
