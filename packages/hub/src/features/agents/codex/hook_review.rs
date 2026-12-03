//! Check the same native hook inventory Codex presents for startup review.
//! An inherited approval is scoped to one native key and one unchanged hash.

use super::super::protocol::Proxy;
use super::trust;
use crate::execution::process::plan::MAX_ARGUMENT_BYTES;
use crate::execution::process::{self, model::Command as Launch};
use crate::integrations::agent_config::publication::checkout::{CodexHookSlots, codex_hook_slots};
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

pub(crate) fn prepare(
    root: &Path,
    workspace: &str,
    launch: &mut Launch,
    inherited: &BTreeMap<String, String>,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let root = project::root_of(root);
    let checkout = &launch.cwd.path;
    if root == checkout {
        return Ok(());
    }
    let selected = profile(&launch.environment);
    let profile_override = selected != profile(inherited);
    let grant = selected.filter(|_| !profile_override).and_then(|profile| {
        trust::grant(&profile, root, checkout, || trust::reviewed(root, checkout))
    });
    let mut args = grant.map_or_else(Vec::new, |_| trust::project_arguments(&[checkout]));
    let program = launch.executable.path.to_string_lossy();
    let slots = codex_hook_slots(root, checkout).map_err(|_| {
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
    let root = root.canonicalize()?;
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
    let inventory = process::command(&probe)
        .and_then(|mut command| list(&mut command, &root, &checkout, deadline, cancelled))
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
    let root = inventory
        .data
        .iter()
        .find(|entry| entry.cwd == root && entry.errors.is_empty());
    let overrides = approvals(target, root, &slots, !profile_override).map_err(|reason| {
        refuse(
            reason,
            "Review the workspace hooks in Codex, then retry agent_start.",
        )
    })?;
    if !overrides.is_empty() {
        let override_arg = format!("hooks.state={overrides}");
        if override_arg.len() > MAX_ARGUMENT_BYTES {
            return Err(refuse(
                "The Codex hook review exceeds the launch argument limit",
                "Open an attended terminal to review the workspace hooks.",
            ));
        }
        args.extend(["-c".into(), override_arg]);
    }
    launch.arguments.splice(..0, args);
    Ok(())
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
    root: &Path,
    checkout: &Path,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<Inventory> {
    if cancelled() {
        return Err(Error::new(
            "request_cancelled",
            "terminal request was cancelled",
        ));
    }
    let mut rpc = Proxy::spawn_probe(command)?;
    rpc.call_probe(
        "initialize",
        json!({"clientInfo":{"name":"canonic-hub","version":env!("CARGO_PKG_VERSION")}}),
        deadline,
        cancelled,
    )?;
    rpc.notify_probe("initialized", json!({}), deadline, cancelled)?;
    Ok(serde_json::from_value(rpc.call_probe(
        "hooks/list",
        json!({"cwds":[checkout,root]}),
        deadline,
        cancelled,
    )?)?)
}

fn approvals(
    target: &CheckoutHooks,
    root: Option<&CheckoutHooks>,
    slots: &CodexHookSlots,
    shared_profile: bool,
) -> std::result::Result<InlineTable, &'static str> {
    let target_hooks: BTreeMap<_, _> = target.hooks.iter().map(|hook| (&hook.key, hook)).collect();
    let root_hooks: BTreeMap<_, _> = root
        .into_iter()
        .flat_map(|entry| &entry.hooks)
        .map(|hook| (&hook.key, hook))
        .collect();
    let mut inherited = BTreeMap::new();
    for (id, key) in &slots.published {
        let source = slots
            .corresponding
            .get(id)
            .and_then(|key| root_hooks.get(key));
        let target = target_hooks
            .get(key)
            .or_else(|| {
                // A linked Git worktree can use the root declaration and its key.
                let source = source?;
                target_hooks
                    .get(&source.key)
                    .filter(|hook| hook.current_hash == source.current_hash)
            })
            .filter(|hook| hook.enabled)
            .ok_or("Codex did not load every published hook as enabled")?;
        if slots.can_inherit
            && shared_profile
            && let Some(source) = source
            && source.enabled
            && source.trust_status == "trusted"
        {
            inherited.insert(&target.key, source);
        }
    }
    let mut overrides = InlineTable::new();
    for hook in target.hooks.iter().filter(|hook| hook.enabled) {
        match hook.trust_status.as_str() {
            "trusted" | "managed" => {}
            "untrusted"
                if inherited.get(&hook.key).is_some_and(|source| {
                    valid_hash(&hook.current_hash) && source.current_hash == hook.current_hash
                }) =>
            {
                let mut entry = InlineTable::new();
                entry.insert("trusted_hash", hook.current_hash.as_str().into());
                overrides.insert(&hook.key, Value::InlineTable(entry));
            }
            _ => return Err("Codex has new or changed hooks that need review"),
        }
    }
    Ok(overrides)
}

fn valid_hash(hash: &str) -> bool {
    hash.strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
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

    fn hook(key: &str, status: &str, byte: char) -> Hook {
        Hook {
            key: key.into(),
            enabled: true,
            current_hash: format!("sha256:{}", byte.to_string().repeat(64)),
            trust_status: status.into(),
        }
    }

    #[test]
    fn only_matching_reviewed_hooks_get_a_launch_override() {
        let mut slots = CodexHookSlots {
            published: BTreeMap::from([("receipt".into(), "checkout-hook".into())]),
            corresponding: BTreeMap::from([("receipt".into(), "root-hook".into())]),
            can_inherit: true,
        };
        let root = CheckoutHooks {
            cwd: "/main".into(),
            hooks: vec![hook("root-hook", "trusted", 'a')],
            errors: vec![],
        };
        let mut target = CheckoutHooks {
            cwd: "/checkout".into(),
            hooks: vec![hook("checkout-hook", "untrusted", 'a')],
            errors: vec![],
        };
        let overrides = approvals(&target, Some(&root), &slots, true).unwrap();
        assert_eq!(
            overrides["checkout-hook"].as_inline_table().unwrap()["trusted_hash"].as_str(),
            Some(root.hooks[0].current_hash.as_str()),
        );

        target.hooks.push(hook("foreign-hook", "untrusted", 'a'));
        assert!(approvals(&target, Some(&root), &slots, true).is_err());
        target.hooks.pop();
        assert!(approvals(&target, None, &slots, true).is_err());
        assert!(approvals(&target, Some(&root), &slots, false).is_err());
        target.hooks[0] = hook("checkout-hook", "untrusted", 'b');
        assert!(approvals(&target, Some(&root), &slots, true).is_err());
        target.hooks[0] = hook("checkout-hook", "modified", 'a');
        assert!(approvals(&target, Some(&root), &slots, true).is_err());
        target.hooks[0].enabled = false;
        assert!(approvals(&target, Some(&root), &slots, true).is_err());

        target.hooks = vec![hook("checkout-hook", "trusted", 'b')];
        assert!(approvals(&target, None, &slots, true).unwrap().is_empty());
        target.hooks = vec![hook("root-hook", "trusted", 'a')];
        slots.can_inherit = false;
        assert!(
            approvals(&target, Some(&root), &slots, true)
                .unwrap()
                .is_empty()
        );
    }
}
