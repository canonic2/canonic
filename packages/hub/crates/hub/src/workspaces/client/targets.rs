//! Foreground target ownership, bounded log reads and final execution status.

use super::{
    Action, Arc, AtomicBool, BTreeMap, Duration, Error, Ordering, Path, Result, Value, Write,
    decode_output, inherited, json, model, request,
};
use std::time::Instant;

pub(in crate::workspaces) fn restart(
    root: &Path,
    workspace: &str,
    execution: &str,
    target: &str,
    timeout_ms: Option<u64>,
    request_id: Option<&str>,
) -> Result<(Value, u8)> {
    let interrupted = Arc::new(AtomicBool::new(false));
    let signal =
        signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupted))?;
    let result = wait_for_restart(
        root,
        workspace,
        execution,
        target,
        timeout_ms,
        request_id,
        || interrupted.load(Ordering::SeqCst),
    );
    signal_hook::low_level::unregister(signal);
    result
}

pub(crate) fn wait_for_restart(
    root: &Path,
    workspace: &str,
    execution: &str,
    target: &str,
    timeout_ms: Option<u64>,
    request_id: Option<&str>,
    interrupted: impl Fn() -> bool,
) -> Result<(Value, u8)> {
    let timeout = timeout_ms.unwrap_or(600_000);
    if !(1..=3_600_000).contains(&timeout) {
        return Err(Error::new(
            "invocation",
            "restart timeout must be 1 to 3600000 ms",
        ));
    }
    if interrupted() {
        return Err(Error::new(
            "cancelled",
            "restart cancelled before admission",
        ));
    }
    let id = request_id.map_or_else(model::id, |id| Ok(id.to_owned()))?;
    let mut result = request(
        root,
        Action::RestartTarget {
            workspace: workspace.into(),
            execution: execution.into(),
            target: target.into(),
            request_id: id.clone(),
        },
        false,
    )?;
    let deadline = Instant::now() + Duration::from_millis(timeout);
    let poll = Duration::from_millis(50);
    let mut delay = poll;
    let status = loop {
        match result["operation"]["phase"].as_str() {
            Some("succeeded") => break 0,
            Some("cancelled" | "failed" | "recovery_required") => break 1,
            _ if result["observation"] == "offline" => break 1,
            _ if interrupted() => break 130,
            _ if Instant::now() >= deadline => {
                result["wait_error"] = json!(Error::new(
                    "restart_wait_timeout",
                    format!("Restart is still pending. Inspect it with hub operation show {id}")
                ));
                break 1;
            }
            _ => {}
        }
        std::thread::sleep(delay.min(deadline.saturating_duration_since(Instant::now())));
        if Instant::now() >= deadline {
            continue;
        }
        match request(
            root,
            Action::OperationProgress {
                operation: id.clone(),
            },
            false,
        ) {
            Ok(next) => {
                delay = if super::super::waiting_changed(&result, &next) {
                    poll
                } else {
                    (delay * 2).min(Duration::from_secs(1))
                };
                result = next;
            }
            Err(error) => {
                result["wait_error"] = json!(error);
                break 1;
            }
        }
    };
    result["exit_status"] = json!(status);
    Ok((result, status))
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is one independent `process run` option"
)]
pub(in crate::workspaces) fn run(
    root: &Path,
    workspace: &str,
    targets: &[String],
    request_id: Option<&str>,
    detach: bool,
    overrides: &BTreeMap<String, String>,
    config: Option<&Path>,
    stream: bool,
    show_private: bool,
) -> Result<(Value, u8)> {
    let (execution, action) = run_action(
        root,
        workspace,
        targets,
        request_id,
        detach,
        show_private,
        overrides,
        config,
        None,
        None,
    )?;
    if detach {
        let mut result = request(root, action, true)?;
        super::owned::add_run_output(root, workspace, &mut result, show_private);
        return Ok((result, 0));
    }
    let (result, owner) = super::super::manager::transport::begin_execution(root, action)?;
    let (mut result, status) = follow(root, workspace, &execution, result, &owner, stream, true)?;
    super::owned::add_run_output(root, workspace, &mut result, show_private);
    Ok((result, status))
}

/// The execution ID and admission request for running `targets`, with the
/// inherited environment the manager allows. `overrides` are validated
/// `--set-env` values for the top-level env; `config` is the absolute
/// `--config` file the manager reads instead of the checkout's default.
#[expect(
    clippy::too_many_arguments,
    reason = "Each argument is a process run option"
)]
pub(in crate::workspaces) fn run_action(
    root: &Path,
    workspace: &str,
    targets: &[String],
    request_id: Option<&str>,
    detach: bool,
    show_private: bool,
    overrides: &BTreeMap<String, String>,
    config: Option<&Path>,
    image: Option<crate::workspaces::ManagerImage<'_>>,
    reviewed_startup: Option<&str>,
) -> Result<(String, Action)> {
    let config = config.map(Path::to_path_buf);
    let inputs = super::super::manager::transport::request_for_run(
        root,
        Action::TargetInputs {
            workspace: workspace.into(),
            targets: targets.to_vec(),
            config: config.clone(),
        },
        image,
    )?;
    let execution = request_id.map_or_else(model::id, |id| Ok(id.to_owned()))?;
    let action = Action::RunTargets {
        workspace: workspace.into(),
        targets: targets.to_vec(),
        request_id: execution.clone(),
        detach,
        show_private,
        environment: inherited(&inputs["keys"])?,
        overrides: overrides.clone(),
        config,
        reviewed_startup: reviewed_startup.map(str::to_owned),
    };
    Ok((execution, action))
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is one independent `process exec` option"
)]
pub(in crate::workspaces) fn ad_hoc(
    root: &Path,
    workspace: &str,
    argv: &[String],
    cwd: Option<&str>,
    timeout_ms: Option<u64>,
    request_id: Option<&str>,
    binding: Option<&str>,
    config: Option<&Path>,
    stream: bool,
    compose: Option<&crate::execution::compose::MemberRequest>,
) -> Result<(Value, u8)> {
    let (execution, action) = ad_hoc_action(
        root, workspace, argv, cwd, timeout_ms, request_id, binding, config, compose,
    )?;
    let (result, owner) = super::super::manager::transport::begin_execution(root, action)?;
    follow(root, workspace, &execution, result, &owner, stream, false)
}

/// The execution ID and admission request for one exact `exec` command.
#[expect(
    clippy::too_many_arguments,
    reason = "Each argument is one independent exec option"
)]
pub(in crate::workspaces) fn ad_hoc_action(
    root: &Path,
    workspace: &str,
    argv: &[String],
    cwd: Option<&str>,
    timeout_ms: Option<u64>,
    request_id: Option<&str>,
    binding: Option<&str>,
    config: Option<&Path>,
    compose: Option<&crate::execution::compose::MemberRequest>,
) -> Result<(String, Action)> {
    let config = config.map(Path::to_path_buf);
    let inputs = match compose.filter(|operation| operation.recreates()) {
        // The manager reads the target's configuration again, as for a run.
        Some(operation) => Action::TargetInputs {
            workspace: workspace.into(),
            targets: vec![operation.target.clone()],
            config: config.clone(),
        },
        None => Action::CommandInputs {
            workspace: workspace.into(),
            named_command: None,
            config: config.clone(),
        },
    };
    let inputs = request(root, inputs, true)?;
    let execution = request_id.map_or_else(model::id, |id| Ok(id.to_owned()))?;
    let mut environment = inherited(&inputs["keys"])?;
    crate::features::agents::shield::strip_launch_environment(&mut environment);
    let action = Action::AdHoc {
        input: model::AdHoc {
            codex_hook_review: false,
            agent_kind: None,
            secret_profile: None,
            compose: compose.cloned(),
            workspace: workspace.into(),
            request_id: execution.clone(),
            kind: if compose.is_some() { "compose" } else { "exec" }.into(),
            argv: argv.to_vec(),
            cwd: cwd.map(str::to_owned),
            timeout_ms,
            execution: binding.map(str::to_owned),
            environment,
            terminal: None,
            config,
        },
    };
    Ok((execution, action))
}

fn follow(
    root: &Path,
    workspace: &str,
    execution: &str,
    mut result: Value,
    owner: &std::os::unix::net::UnixStream,
    stream: bool,
    private_compose_logs: bool,
) -> Result<(Value, u8)> {
    let interrupted = Arc::new(AtomicBool::new(false));
    let signal =
        signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupted))?;
    let mut cancellation_sent = false;
    let mut offsets = BTreeMap::new();
    let mut owner_readable = false;
    let _waiting = crate::interface::trace::span("client.outcome");
    let outcome = (|| {
        loop {
            if interrupted.load(Ordering::SeqCst) && !cancellation_sent {
                request(
                    root,
                    Action::StopExecution {
                        execution: execution.to_owned(),
                        reason: Some("interrupt".into()),
                    },
                    false,
                )?;
                cancellation_sent = true;
            }
            let finished = super::terminal_phase(&result["execution"]);
            let drained = !stream
                || copy_logs(
                    root,
                    workspace,
                    &result,
                    &mut offsets,
                    private_compose_logs,
                    |stream, bytes| {
                        if stream == "stdout" {
                            std::io::stdout().lock().write_all(bytes)
                        } else {
                            std::io::stderr().lock().write_all(bytes)
                        }
                    },
                )?;
            if finished && drained {
                let status = exit_status(&result);
                result["exit_status"] = json!(status);
                return Ok((result, status));
            }
            super::owned::wait_for_outcome(owner, Duration::from_millis(30), &mut owner_readable);
            match super::owned::observe(root, execution, owner) {
                Ok(next) => result = next,
                Err(error) if error.code == "manager_handover" => {}
                Err(error) => return Err(error),
            }
        }
    })();
    signal_hook::low_level::unregister(signal);
    outcome
}

pub(super) fn copy_logs(
    root: &Path,
    workspace: &str,
    result: &Value,
    offsets: &mut BTreeMap<(String, String), u64>,
    private_compose_logs: bool,
    mut write: impl FnMut(&str, &[u8]) -> std::io::Result<()>,
) -> Result<bool> {
    let mut drained = true;
    for instance in result["instances"].as_array().into_iter().flatten() {
        if private_compose_logs && instance["adapter"] == "compose" {
            continue;
        }
        let generation = instance["id"]
            .as_str()
            .ok_or_else(|| Error::new("protocol_frame", "node generation missing"))?;
        for stream in ["stdout", "stderr"] {
            let offset = offsets
                .entry((generation.into(), stream.into()))
                .or_default();
            let chunk = request(
                root,
                Action::Read {
                    workspace: workspace.into(),
                    operation: Some(generation.into()),
                    service: None,
                    stream: stream.into(),
                    offset: *offset,
                },
                false,
            )?;
            let bytes = decode_output(chunk["bytes"].as_str().unwrap_or_default())?;
            write(stream, &bytes)?;
            *offset = chunk["offset"].as_u64().unwrap_or(*offset);
            drained &= *offset >= chunk["size"].as_u64().unwrap_or(*offset);
        }
    }
    Ok(drained)
}

/// The CLI exit status for a finished execution result. Only a single root
/// reports its own code, signal or timeout; any failure of several roots is 1.
pub(in crate::workspaces) fn exit_status(result: &Value) -> u8 {
    let single_root = result["execution"]["roots"]
        .as_object()
        .is_some_and(|roots| roots.len() == 1);
    match result["execution"]["phase"].as_str() {
        Some("succeeded") => 0,
        Some("cancelled") => 130,
        Some("recovery_required") => 1,
        _ if single_root
            && result["instances"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|instance| {
                    instance["failure_code"] == "job_timeout"
                        && instance["failure"] == result["execution"]["failure"]
                }) =>
        {
            124
        }
        _ => {
            let roots = result["execution"]["roots"].as_object();
            if let Some(roots) = roots.filter(|roots| roots.len() == 1) {
                let generation = roots.values().next().expect("one root");
                if let Some(signal) = result["instances"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|instance| instance["id"] == *generation)
                    .and_then(|instance| instance["signal"].as_i64())
                {
                    return u8::try_from((128 + signal).clamp(1, 255)).unwrap_or(1);
                }
                if let Some(code) = result["instances"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|instance| instance["id"] == *generation)
                    .and_then(|instance| instance["exit_code"].as_i64())
                {
                    return u8::try_from(code.clamp(1, 255)).unwrap_or(1);
                }
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_classification_uses_the_primary_nodes_code() {
        let mut result = json!({
            "execution":{"phase":"failed","failure":"timeout-check: job_failed","roots":{"timeout-check":"root"}},
            "instances":[{"id":"root","failure":"timeout-check: job_failed","failure_code":null,"exit_code":7}]
        });
        assert_eq!(exit_status(&result), 7);
        // A secondary timeout must not replace the execution's primary failure.
        result["instances"].as_array_mut().unwrap().push(json!({
            "id":"other","failure":"other: job_timeout","failure_code":"job_timeout"
        }));
        assert_eq!(exit_status(&result), 7);
        result["execution"]["failure"] = json!("the command exceeded its budget");
        result["instances"][0]["failure"] = result["execution"]["failure"].clone();
        result["instances"][0]["failure_code"] = json!("job_timeout");
        result["instances"][0]["signal"] = json!(15);
        assert_eq!(exit_status(&result), 124);
        // Several finite roots report any failure, a timeout included, as 1.
        result["execution"]["roots"]["second"] = json!("other");
        assert_eq!(exit_status(&result), 1);
        result["execution"]["roots"]
            .as_object_mut()
            .unwrap()
            .remove("second");
        result["execution"]["phase"] = json!("recovery_required");
        assert_eq!(exit_status(&result), 1);
        result["execution"]["phase"] = json!("cancelled");
        assert_eq!(exit_status(&result), 130);
    }
}
