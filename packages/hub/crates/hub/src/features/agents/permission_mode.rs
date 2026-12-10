//! Claude Code's permission mode at launch: `auto` while Shield enforces the
//! checkout's tool calls, otherwise the host's own default.

use crate::integrations::agent_config::publication::checkout::{
    ShieldPublication, shield_publication,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// How long one `shield --json status` may run before Hub launches without auto.
const STATUS_LIMIT: Duration = Duration::from_secs(5);
/// The most status output Hub reads; a larger result counts as unusable.
const STATUS_BYTES: u64 = 4 * 1024 * 1024;

/// Why Hub left Claude Code's permission mode to the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) enum Reason {
    /// The checkout's agent configuration doesn't select Shield as its
    /// permission authority.
    #[serde(rename = "shield_not_authority")]
    NotAuthority,
    /// Hub's publication in the checkout lacks Shield's hooks for the agent.
    #[serde(rename = "shield_hooks_missing")]
    HooksMissing,
    /// `shield --json status` couldn't run, timed out or gave no usable result.
    #[serde(rename = "shield_unavailable")]
    Unavailable,
    /// Shield reports enforcement disabled or a repair it needs.
    #[serde(rename = "shield_not_working")]
    NotWorking,
}

/// The permission mode Hub selected for one launch whose adapter opts into
/// Shield-backed auto mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Shield enforces the checkout: launch with the adapter's auto-mode arguments.
    Auto(&'static [&'static str]),
    /// Launch without a mode, so the agent uses its configured default.
    HostDefault(Reason),
}

impl Selection {
    /// Selects the mode for `kind` launching in `checkout`. Runs Shield at
    /// most once, and only when the adapter opts in and the checkout's
    /// configuration and publication already name Shield.
    pub(crate) fn for_launch(kind: &str, checkout: &Path) -> Option<Self> {
        let arguments = super::adapter(kind)
            .ok()?
            .shield_permission_mode_arguments()?;
        Some(Self::decide(
            arguments,
            shield_publication(checkout, kind).unwrap_or(ShieldPublication::NotAuthority),
            || shield_status(checkout),
        ))
    }

    fn decide(
        arguments: &'static [&'static str],
        publication: ShieldPublication,
        status: impl FnOnce() -> Option<Value>,
    ) -> Self {
        match publication {
            ShieldPublication::NotAuthority => Self::HostDefault(Reason::NotAuthority),
            ShieldPublication::HooksMissing => Self::HostDefault(Reason::HooksMissing),
            ShieldPublication::Published => match status().as_ref().map(working) {
                Some(true) => Self::Auto(arguments),
                Some(false) => Self::HostDefault(Reason::NotWorking),
                None => Self::HostDefault(Reason::Unavailable),
            },
        }
    }

    /// The launch arguments this selection adds.
    pub(crate) fn arguments(self) -> Vec<String> {
        match self {
            Self::Auto(arguments) => arguments.iter().map(|arg| (*arg).to_owned()).collect(),
            Self::HostDefault(_) => Vec::new(),
        }
    }

    /// Adds the fields reporting this selection to a start or turn `result`.
    pub(crate) fn extend(self, result: &mut Value) {
        match self {
            Self::Auto(_) => result["permission_mode"] = json!("auto"),
            Self::HostDefault(reason) => {
                result["permission_mode"] = json!("host_default");
                result["permission_mode_reason"] = json!(reason);
            }
        }
    }
}

/// Whether a `shield --json status` result shows enforcement enabled, no
/// integration repair needed and policy files Shield could load.
///
/// The CLI prints these fields at the top level; only Shield's MCP tool wraps
/// them in `data`. `repair_needed` covers integrations alone, so a broken rule
/// or missing pack shows only as `policy_files.error` with a successful exit:
/// the files' `digest` is the positive signal that Shield can decide calls.
fn working(status: &Value) -> bool {
    status["error"].is_null()
        && status["enforcement"] == "enabled"
        && status["repair_needed"] == false
        && status["policy_files"]["digest"].is_string()
        && status["policy_files"]["error"].is_null()
}

/// Runs `shield --json status` in `checkout` once, with Hub's `PATH` and a
/// short deadline, and returns its JSON. `None` when Shield isn't on that
/// `PATH`, fails, times out or prints something else.
fn shield_status(checkout: &Path) -> Option<Value> {
    let path = std::env::var_os("PATH")?;
    let program = std::env::split_paths(&path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("shield"))
        .find(|candidate| candidate.is_file())?;
    run_status(&program, checkout, STATUS_LIMIT)
}

/// Runs `program --json status` in `checkout` and returns its JSON output if
/// it succeeds within `limit`.
///
/// Shield runs in its own process group. When it or a descendant still holds
/// the output open at `limit`, or Shield fails, Hub kills the whole group,
/// which also closes the pipe and ends the reader thread. A descendant that
/// released the output before Shield succeeded is left alone.
fn run_status(program: &Path, checkout: &Path, limit: Duration) -> Option<Value> {
    use std::os::unix::process::CommandExt;
    let deadline = Instant::now() + limit;
    let _traced = crate::interface::trace::spawn(program.as_os_str());
    let mut child = Command::new(program)
        .args(["--json", "status"])
        .current_dir(checkout)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let kill_group = |child: &mut std::process::Child| {
        if let Ok(pid) = i32::try_from(child.id()) {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        let _ = child.kill();
        let _ = child.wait();
    };
    // Read on another thread so a full pipe can't stall Shield past the
    // deadline.
    let stdout = child.stdout.take()?;
    let (sender, output) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = stdout.take(STATUS_BYTES + 1).read_to_end(&mut bytes);
        let _ = sender.send(read.ok().map(|_| bytes));
    });
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            // Shield failed, hit the deadline or couldn't be observed.
            _ => {
                kill_group(&mut child);
                return None;
            }
        }
    }
    let Ok(read) = output.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
        // A descendant still holds the output: end it with the group.
        kill_group(&mut child);
        return None;
    };
    let bytes = read?;
    (bytes.len() as u64 <= STATUS_BYTES)
        .then(|| serde_json::from_slice(&bytes).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `shield --json status` as the CLI prints it for an enrolled project.
    fn status(enforcement: &str, repair_needed: bool) -> Value {
        json!({"schema_version":1,"project_root":"/acme","enforcement":enforcement,
            "integration_state":"defined-for-hub","repair_needed":repair_needed,
            "policy_files":{"digest":"sha256:acme"}})
    }

    const CLAUDE_AUTO: &[&str] = &["--permission-mode", "auto"];

    #[test]
    fn auto_needs_shield_authority_published_hooks_and_working_enforcement() {
        let unreachable = || -> Option<Value> { panic!("Shield must not run") };
        assert_eq!(
            Selection::decide(CLAUDE_AUTO, ShieldPublication::NotAuthority, unreachable),
            Selection::HostDefault(Reason::NotAuthority)
        );
        assert_eq!(
            Selection::decide(CLAUDE_AUTO, ShieldPublication::HooksMissing, unreachable),
            Selection::HostDefault(Reason::HooksMissing)
        );
        let published = |result: Option<Value>| {
            Selection::decide(CLAUDE_AUTO, ShieldPublication::Published, || result)
        };
        assert_eq!(
            published(Some(status("enabled", false))),
            Selection::Auto(CLAUDE_AUTO)
        );
        let mut broken_rule = status("enabled", false);
        broken_rule["policy_files"] = json!({"error":"rule acme is invalid","code":"invalid_rule"});
        let mut refused = status("enabled", false);
        refused["error"] = json!({"code":"project_missing","message":"no project"});
        for not_working in [
            status("disabled", false),
            status("enabled", true),
            broken_rule,
            refused,
            // The MCP tool's envelope isn't what the CLI prints.
            json!({"schema_version":1,"error":null,"data":status("enabled", false)}),
            json!({"enforcement":"enabled"}),
        ] {
            assert_eq!(
                published(Some(not_working.clone())),
                Selection::HostDefault(Reason::NotWorking),
                "{not_working}"
            );
        }
        assert_eq!(published(None), Selection::HostDefault(Reason::Unavailable));
    }

    #[test]
    fn a_status_run_returns_shields_json_and_never_outlasts_its_limit() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let path = folder.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let limit = Duration::from_secs(5);
        let replies = script(
            "replies",
            r#"[ "$*" = "--json status" ] && echo '{"data":{"enforcement":"enabled"}}'"#,
        );
        assert_eq!(
            run_status(&replies, folder.path(), limit),
            Some(json!({"data":{"enforcement":"enabled"}}))
        );
        let fails = script("fails", r#"echo '{"data":{}}'; exit 1"#);
        assert_eq!(run_status(&fails, folder.path(), limit), None);
        let prose = script("prose", "echo enforcement enabled");
        assert_eq!(run_status(&prose, folder.path(), limit), None);

        // A hung Shield is stopped at the limit, and a child that keeps the
        // output pipe open after Shield exits doesn't extend the wait.
        let hangs = script("hangs", "exec sleep 30");
        let started = Instant::now();
        assert_eq!(
            run_status(&hangs, folder.path(), Duration::from_millis(200)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        // The descendant writes a marker if it survives its group.
        let survived = folder.path().join("survived");
        let lingers = script(
            "lingers",
            &format!("(sleep 1; touch '{}') &\necho '{{}}'", survived.display()),
        );
        let started = Instant::now();
        assert_eq!(
            run_status(&lingers, folder.path(), Duration::from_millis(300)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!survived.exists(), "the probe's descendant outlived it");
    }

    #[test]
    fn only_auto_adds_arguments_and_every_selection_reports_itself() {
        let report = |selection: Selection| {
            let mut result = json!({"outcome":"terminal_started"});
            selection.extend(&mut result);
            result
        };
        assert_eq!(
            Selection::Auto(CLAUDE_AUTO).arguments(),
            ["--permission-mode", "auto"]
        );
        assert_eq!(
            report(Selection::Auto(CLAUDE_AUTO)),
            json!({"outcome":"terminal_started","permission_mode":"auto"})
        );
        let fallback = Selection::HostDefault(Reason::Unavailable);
        assert_eq!(fallback.arguments(), Vec::<String>::new());
        assert_eq!(
            report(fallback),
            json!({"outcome":"terminal_started","permission_mode":"host_default",
                "permission_mode_reason":"shield_unavailable"})
        );
        for kind in ["codex", "agy", "copilot-cli", "opencode"] {
            assert!(
                Selection::for_launch(kind, Path::new("/nonexistent")).is_none(),
                "{kind}"
            );
        }
    }
}
