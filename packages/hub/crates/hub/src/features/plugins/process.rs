//! Workflow/check processes reuse Hub's foreground execution owner and bounded logs.

use super::Operation;
use crate::workspaces::{Error, Result};
use serde_json::Value;
use std::path::Path;
#[cfg(unix)]
use std::time::{Duration, Instant};

pub(super) struct Report {
    pub(super) execution: Value,
    pub(super) stdout: Vec<u8>,
    pub(super) truncated: bool,
    pub(super) exit_code: u8,
}

pub(super) fn finished(value: &Value) -> bool {
    matches!(
        value["execution"]["phase"].as_str(),
        Some("succeeded" | "failed" | "cancelled")
    )
}

#[cfg(unix)]
pub(super) fn run(
    root: &Path,
    workspace: &str,
    operation: &Operation,
    mut admitted: impl FnMut() -> Result<()>,
    interrupted: &dyn Fn() -> bool,
) -> Result<Report> {
    use crate::workspaces::owned;
    let (mut result, owner) = if let Some(target) = &operation.target {
        owned::run(
            root,
            workspace,
            std::slice::from_ref(target),
            Some(&operation.id),
            false,
            &std::collections::BTreeMap::new(),
            None,
            None,
        )?
    } else {
        let (result, owner, _) = owned::exec(
            root,
            workspace,
            &operation.argv,
            None,
            Some(operation.timeout_ms),
            Some(&operation.id),
            None,
            None,
            None,
        )?;
        (result, owner)
    };
    #[cfg(debug_assertions)]
    admission_barrier(interrupted)?;
    admitted()?;
    let deadline = Instant::now() + Duration::from_millis(operation.timeout_ms);
    let mut delay = Duration::from_millis(50);
    while !finished(&result) {
        if interrupted() {
            return Err(Error::new(
                "cancelled",
                "plugin request ended; its foreground execution was released",
            ));
        }
        if Instant::now() >= deadline {
            return Err(Error::new(
                "plugin_timeout",
                "plugin execution deadline reached; reconcile its retained execution",
            ));
        }
        if result["live"] == false || result["execution"]["phase"] == "recovery_required" {
            return Err(Error::new(
                "plugin_outcome_unknown",
                "execution ownership was interrupted; reconcile without replaying",
            ));
        }
        let until = (Instant::now() + delay).min(deadline);
        while Instant::now() < until {
            if interrupted() {
                return Err(Error::new(
                    "cancelled",
                    "plugin request ended; its foreground execution was released",
                ));
            }
            std::thread::sleep(
                Duration::from_millis(50).min(until.saturating_duration_since(Instant::now())),
            );
        }
        let next = owned::execution(root, owner.execution())?;
        delay = if next == result {
            (delay * 2).min(Duration::from_secs(1))
        } else {
            Duration::from_millis(50)
        };
        result = next;
    }
    verify(&result, workspace, operation)?;
    let report = read_report(root, workspace, result, operation.target.is_none())?;
    drop(owner);
    Ok(report)
}

#[cfg(all(unix, debug_assertions))]
fn admission_barrier(interrupted: &dyn Fn() -> bool) -> Result<()> {
    let Some(directory) = std::env::var_os("HUB_TEST_PLUGIN_ADMISSION_DIR") else {
        return Ok(());
    };
    let directory = std::path::PathBuf::from(directory);
    std::fs::write(directory.join("ready"), b"admitted")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !directory.join("release").exists() {
        if interrupted() || Instant::now() >= deadline {
            return Err(Error::new(
                "plugin_test_barrier",
                "admission fixture was not released",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn run(
    _: &Path,
    _: &str,
    _: &Operation,
    _: impl FnMut() -> Result<()>,
    _: &dyn Fn() -> bool,
) -> Result<Report> {
    Err(Error::new(
        "unsupported_platform",
        "owned plugin execution requires Unix",
    ))
}

#[cfg(unix)]
pub(super) fn inspect(root: &Path, workspace: &str, operation: &Operation) -> Result<Report> {
    let result = crate::workspaces::owned::execution(root, &operation.id)?;
    verify(&result, workspace, operation)?;
    read_report(root, workspace, result, operation.target.is_none())
}

#[cfg(unix)]
fn verify(result: &Value, workspace: &str, operation: &Operation) -> Result<()> {
    let execution = &result["execution"];
    let kinds = &result["invocation"]["root_kinds"];
    let matches = if let Some(target) = &operation.target {
        execution["command_kind"].is_null()
            && kinds.as_object().is_some_and(|roots| {
                roots.len() == 1 && roots.get(target).is_some_and(|kind| kind == "command")
            })
    } else {
        execution["command_kind"] == "exec"
            && execution["binding"].is_null()
            && execution["timeout_ms"] == operation.timeout_ms
            && result["invocation"]["argv_digest"].as_str()
                == Some(crate::execution::process::digest(&operation.argv)?.as_str())
    };
    if execution["id"] != operation.id
        || execution["workspace_id"] != workspace
        || execution["detached"] != false
        || !matches
    {
        return Err(Error::new(
            "plugin_execution_mismatch",
            "retained execution does not match this plugin's accepted command or target",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn inspect(_: &Path, _: &str, _: &Operation) -> Result<Report> {
    Err(Error::new(
        "unsupported_platform",
        "owned plugin inspection requires Unix",
    ))
}

#[cfg(unix)]
fn read_report(root: &Path, workspace: &str, result: Value, capture: bool) -> Result<Report> {
    use crate::workspaces::owned;
    if result["execution"]["workspace_id"] != workspace {
        return Err(Error::new(
            "plugin_operation",
            "execution does not belong to this workspace",
        ));
    }
    let (stdout, truncated) = if capture && finished(&result) {
        let generation = result["execution"]["roots"]
            .as_object()
            .and_then(|roots| roots.values().next())
            .and_then(Value::as_str)
            .ok_or_else(|| {
                Error::new(
                    "plugin_outcome_unknown",
                    "execution has no retained command generation",
                )
            })?;
        owned::TailReader::new(root).tail(workspace, None, Some(generation), "stdout", 65536)?
    } else {
        (Vec::new(), false)
    };
    let exit_code = owned::exit_status(&result);
    Ok(Report {
        execution: result,
        stdout,
        truncated,
        exit_code,
    })
}
