//! Read-only prerequisite and capability inspection for this host and project.
//!
//! Doctor runs no project commands, installs nothing, never starts a manager and
//! changes no trust or engine state. Docker is probed only for contexts the
//! `hub.yml` at `--project` selects, so host-only projects never need Docker.

use crate::execution::process;
use crate::features::configuration;
use crate::workspaces;
use serde_json::{Value, json};
use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(in crate::workspaces) fn manager_status(state: Option<&Path>) -> Value {
    #[cfg(unix)]
    if let Some(state) = state {
        use crate::workspaces::manager::transport;
        match transport::built_in(state, "identity", None) {
            Ok(identity) => return manager_report(state, &identity),
            Err(error) if error.code == "manager_unavailable" => {
                return json!({"running":false,"state":"absent","code":error.code});
            }
            Err(error) => {
                return json!({"running":null,"state":"unknown","code":error.code,"message":error.message});
            }
        }
    }
    #[cfg(not(unix))]
    let _ = state;
    json!({"running":false,"state":"absent"})
}

pub(in crate::workspaces) fn gateway_status(state: &Path, manager: &Value) -> Option<Value> {
    if manager["running"] == true && manager["protocol"] == workspaces::model::IPC_VERSION {
        workspaces::request(state, workspaces::Action::GatewayStatus, false).ok()
    } else {
        None
    }
}

#[cfg(unix)]
fn manager_report(state: &Path, identity: &Value) -> Value {
    let build = identity["build"].as_str().unwrap_or_default();
    let version = env!("CARGO_PKG_VERSION");
    let protocol = &identity["protocol"];
    let supported = workspaces::model::IPC_VERSION;
    let order = protocol
        .as_u64()
        .map(|protocol| protocol.cmp(&u64::from(supported)));
    let lifecycle = &identity["lifecycle"];
    let mut report = json!({"running":true,"state":"running","binary_version":build,"protocol":protocol,
        "supported_protocol":supported,"lifecycle":lifecycle});
    if workspaces::manager::newer_build(version, build) || order == Some(std::cmp::Ordering::Less) {
        report["outdated"] = json!(true);
        report["code"] = json!("manager_outdated");
        report["message"] = json!(format!(
            "The running manager ({build}) predates this Hub build ({version}). Let its work finish, or drain it to upgrade."
        ));
        if lifecycle != "draining" && lifecycle != "exiting" {
            report["recovery_command"] =
                json!(workspaces::project::command(state, "manager drain"));
        }
    } else if order == Some(std::cmp::Ordering::Greater) {
        report["code"] = json!("protocol_version");
        report["message"] = json!(format!(
            "The running manager ({build}) uses a newer protocol. Use that Hub build."
        ));
    }
    report
}

/// Runs a tool with a ten-second bound and returns its trimmed first output line.
fn version(program: &str, args: &[&str]) -> Option<String> {
    let _traced = crate::interface::trace::spawn(program.as_ref());
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut text).ok()?;
    text.lines().next().map(|line| line.trim().to_owned())
}

fn on_path(name: &str) -> Option<std::path::PathBuf> {
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(&name))
        .find(|candidate| candidate.is_file())
}

fn docker(config: Option<&configuration::Configuration>) -> Value {
    let Some(config) = config else {
        return json!({"required":false,"reason":"no valid hub.yml at --project"});
    };
    let contexts: std::collections::BTreeSet<_> = config
        .recipe
        .services
        .values()
        .filter_map(|service| service.docker_context.clone())
        .collect();
    if contexts.is_empty() {
        return json!({"required":false});
    }
    let Some(path) = on_path("docker") else {
        return json!({"required":true,"installed":false,"ok":false});
    };
    let Ok(executable) = process::plan::executable_receipt(&path) else {
        return json!({"required":true,"installed":false,"ok":false});
    };
    let located = path.clone();
    let command = process::model::Command {
        executable,
        arguments: Vec::new(),
        cwd: match crate::workspaces::storage::binding(Path::new("/")) {
            Ok(binding) => binding,
            Err(_) => return json!({"required":true,"ok":false}),
        },
        environment: ["PATH", "HOME"]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
            .collect(),
        program: None,
        sandbox: None,
    };
    let probes: Vec<_> = contexts
        .iter()
        .map(|context| crate::execution::compose::probe(&command, context))
        .collect();
    let ok = probes.iter().all(|probe| probe["ok"] == true);
    json!({"required":true,"installed":true,"path":located,"contexts":probes,"ok":ok})
}

/// Reports what this host and the discovered project can run, without effects.
pub(crate) fn inspect(cli: &crate::interface::cli::Cli) -> Value {
    let platform = process::native::supported();
    let location = workspaces::project::locate(&cli.root, cli.root_explicit);
    // The project configuration is the selected directory's own, which in a linked checkout
    // differs from the project's.
    let root = cli.root.as_path();
    let state = location
        .as_ref()
        .ok()
        .map(|location| location.state.clone());
    let initialized = state
        .as_ref()
        .is_some_and(|path| path.join("format.json").exists());
    let manager = manager_status(state.as_deref().filter(|_| initialized));
    let gateway = state
        .as_ref()
        .and_then(|path| gateway_status(path, &manager));
    let readability = state.as_ref().filter(|_| initialized).map(|path| {
        match workspaces::storage::Store::snapshot(path) {
            Ok(state) => {
                let resources: Vec<_> = state.workspaces.values().filter(|workspace| workspace.removal.is_none()).flat_map(|workspace| workspaces::storage::assessment::workspace(path,workspace, state.operations.get(&workspace.operation_id).and_then(|operation| state.arguments(operation)))).collect();
                let leftovers = workspaces::manager::processes::leftovers(&state);
                let listener_warnings: Vec<_> = state.runs.values()
                    .filter(|run| !matches!(run.state, workspaces::model::RuntimeState::Stopped))
                    .filter_map(|run| {
                        let warnings = super::listener_warnings(run);
                        (!warnings.is_empty()).then(|| json!({"execution_generation":run.id,"ports":warnings}))
                    }).take(128).collect();
                json!({"ok":true,"format":state.version,"workspaces":state.workspaces.len(),"resources":resources,"leftover_processes":leftovers,"listener_warnings":listener_warnings})
            }
            Err(error) => json!({"ok":false,"code":error.code,"message":error.message}),
        }
    });
    let diagnostics = state.as_ref().filter(|_| initialized).map(|path| {
        match workspaces::storage::assessment::diagnostics(path) {
            Ok(findings) => json!(findings),
            Err(error) => json!([{"code":error.code,"scope":"project","assessment":"unavailable","message":error.message}]),
        }
    });
    let git = version("git", &["--version"]);
    let configuration = configuration::load_at(
        root,
        cli.config.as_deref(),
        &std::collections::BTreeMap::new(),
    );
    json!({
        "hub_version": env!("CARGO_PKG_VERSION"),
        "native_runtime": {
            "supported": platform.is_ok(),
            "reason": platform.err().map(|error| error.message),
            "listener_inspection": Path::new("/usr/sbin/lsof").is_file(),
        },
        "project": {
            "root": location.as_ref().ok().map(|location| &location.root),
            "state": state,
            "discovery": match &location {
                Ok(_) => json!({"ok":true}),
                Err(error) => json!({"ok":false,"code":error.code,"message":error.message}),
            },
            "initialized": initialized,
            "readability":readability,
            "diagnostics":diagnostics,
            "manager": manager,
            "gateway": gateway,
        },
        "git": {"installed": git.is_some(), "path": on_path("git"), "version": git},
        "agent_hosts": agent_hosts(),
        "configuration": match &configuration {
            Ok(config) => json!({"valid":true,"location":config.location.as_ref().map(configuration::location::Location::view),"services":config.recipe.services.len(),"commands":config.recipe.commands.len(),
                "relaxed_targets":config.recipe.services.iter().filter(|(_, service)| service.isolation == Some(configuration::model::Isolation::Relaxed)).map(|(name, _)| name).collect::<Vec<_>>() }),
            Err(error) if configuration::location::configured(root, cli.config.as_deref()) => json!({"valid":false,"error":error.to_string()}),
            Err(_) => json!({"present":false}),
        },
        "process_secrets": crate::execution::secrets::inspect_settings(),
        "docker": docker(configuration.as_ref().ok()),
    })
}

pub(crate) fn inspect_selected(cli: &crate::interface::cli::Cli, execution: Option<&str>) -> Value {
    let mut report = inspect(cli);
    if let Some(execution) = execution {
        #[cfg(unix)]
        let outcome = workspaces::state_root(cli)
            .and_then(|root| {
                workspaces::check_compose_replacement(&root, execution, cli.config.as_deref())
            })
            .unwrap_or_else(|error| json!({"execution":execution,"ok":false,"error":error}));
        #[cfg(not(unix))]
        let outcome = json!({
            "execution": execution,
            "ok": false,
            "error": workspaces::Error::new(
                "unsupported_platform",
                "Compose replacement checks require a Unix host",
            ),
        });
        report["compose_replacement"] = outcome;
    }
    report
}

/// Every agent host in the catalog and whether its CLI is installed, found on
/// `PATH` without running it.
fn agent_hosts() -> Value {
    use crate::integrations::hosts::Scope;
    use canonic_agent_kit::detection::Unavailable;
    let paths = canonic_agent_kit::search_path();
    Value::Array(
        crate::integrations::agent_setup::detection::observations(&paths)
            .map(|(surface, observation)| {
                let status = match observation {
                    Ok(()) => "detected",
                    Err(Unavailable::Missing) => "missing",
                    Err(Unavailable::NotExecutable) => "not_executable",
                    Err(Unavailable::Unverified) => "unverified",
                    Err(Unavailable::NoCommand) => "no_command",
                    Err(Unavailable::Incompatible) => "incompatible",
                };
                json!({
                    "id": surface.id,
                    "name": surface.name,
                    "detected": observation.is_ok(),
                    "cli_status":status,
                    "project_selection_reason": surface.automatic_refusal(Scope::Project),
                    "user_selection_reason": surface.automatic_refusal(Scope::User),
                })
            })
            .collect::<Vec<_>>(),
    )
}
