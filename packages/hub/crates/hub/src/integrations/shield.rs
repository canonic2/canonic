//! Shield's CLI as Hub runs it: detecting Shield in a folder, running its
//! setup as part of Hub's and observing whether it enforces the folder. Hub
//! reads only Shield's structured `--json` output, never Shield's own state.

use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::{
    ffi::OsStr,
    io::Read,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// How long one `shield --json status` may run.
#[cfg(unix)]
const STATUS_LIMIT: Duration = Duration::from_secs(5);
/// How long one `shield --json setup` may run. Setup can restore packs from
/// the project's lock files before it publishes, so it gets longer.
#[cfg(unix)]
const SETUP_LIMIT: Duration = Duration::from_mins(2);
/// The most output Hub reads; a larger result counts as unusable.
#[cfg(unix)]
const OUTPUT_BYTES: u64 = 4 * 1024 * 1024;

/// Shield's project configuration files, in its discovery order.
const CONFIGURATION: [&str; 2] = [".shield/config.yml", ".config/shield/config.yml"];

/// Whether `root` holds Shield's project configuration.
fn configured(root: &Path) -> bool {
    CONFIGURATION.iter().any(|file| root.join(file).is_file())
}

/// Whether the agent configuration in `root` selects Shield as its permission
/// authority. An unreadable configuration selects nothing.
fn authority(root: &Path) -> bool {
    use crate::integrations::agent_config::{
        discovery, model::Authority, resolve, sources::Snapshot,
    };
    let requested = || -> crate::integrations::agent_config::Result<bool> {
        let Some(root) = discovery::classify(root)?.project_root(root) else {
            return Ok(false);
        };
        let effective = resolve::resolve(Snapshot::capture(&root)?.with_hub())?;
        Ok(effective.authority.requested == Authority::Shield)
    };
    requested().unwrap_or(false)
}

/// The `shield` executable on Hub's `PATH`, ignoring relative entries.
fn program() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("shield"))
        .find(|candidate| candidate.is_file())
}

/// Where Shield stands in a folder, after Hub ran its setup or observed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    /// Shield set up the folder and enforces it.
    Configured,
    /// Shield needs its own setup in the folder, which may ask a person to
    /// review its changes.
    SetupRequired,
    /// Shield refused its setup, usually because a person must review its
    /// changes, while its status still reports working enforcement.
    ReviewRequired,
    /// Shield is set up, but its enforcement is turned off in the folder;
    /// Shield's own `enable`, which a person reviews, turns it back on.
    Disabled,
    /// The folder selects Shield, but Hub found no `shield` on its `PATH`, or
    /// Shield didn't answer in time.
    Unavailable,
}

/// One Shield setup or observation for a folder, with Shield's own refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Report {
    outcome: Outcome,
    /// Shield's error code and message, when it refused.
    error: Option<(String, String)>,
}

impl Report {
    fn new(outcome: Outcome) -> Self {
        Self {
            outcome,
            error: None,
        }
    }

    /// The result fields for the folder `root`: the outcome and, unless
    /// Shield is configured, the step that settles it.
    pub(crate) fn view(&self, root: &Path) -> Value {
        let mut value = json!({"status": self.outcome});
        if let Some((code, message)) = &self.error {
            value["error"] = json!({"code": code, "message": message});
        }
        let (message, tool) = match self.outcome {
            Outcome::Configured => return value,
            Outcome::SetupRequired => (
                "Shield needs its setup in this folder before it enforces agents' tool calls; Shield may ask you to review its changes",
                "setup",
            ),
            Outcome::ReviewRequired => (
                "Shield is installed and its status reports enforcement working, but its setup stopped, usually because it has changes for you to review",
                "setup",
            ),
            Outcome::Disabled => (
                "Shield enforcement is turned off in this folder; Shield asks you to review turning it back on",
                "enable",
            ),
            Outcome::Unavailable => (
                "This folder uses Shield, but Hub couldn't run `shield` or it didn't answer. Install Shield on Hub's PATH or check `shield status` in the folder, then run setup again",
                "setup",
            ),
        };
        value["message"] = json!(message);
        // Shield's step for the folder, as a Shield MCP call and a terminal
        // command. Only a person answers Shield's review, so Hub never
        // confirms it.
        let quoted = crate::interface::output::shell_quote(&root.to_string_lossy());
        value["next_action"] = json!({"server":"shield", "tool": tool, "project": root,
            "command": format!("shield --project {quoted} {tool}")});
        value
    }
}

/// Whether Hub detects Shield in `root`: the folder holds Shield's
/// configuration, and Shield is installed on Hub's `PATH` or is the folder's
/// permission authority. Setup previews, setup and readiness all use this one
/// test, so a preview never promises a step that setup then skips.
pub(crate) fn detected(root: &Path) -> bool {
    configured(root) && (program().is_some() || authority(root))
}

/// Runs `run` with the `shield` program for `root` when Hub detects Shield
/// there. `None` when it doesn't; [`Outcome::Unavailable`] when the folder
/// needs Shield but Hub can't find it.
#[cfg(unix)]
fn with_program(root: &Path, run: impl FnOnce(&Path, &Path) -> Report) -> Option<Report> {
    if !detected(root) {
        return None;
    }
    Some(program().map_or_else(
        || Report::new(Outcome::Unavailable),
        |program| run(&program, root),
    ))
}

/// Shield's Hub publisher requires POSIX commands, so Hub runs no Shield
/// here: a folder that uses Shield needs Shield's own direct setup.
#[cfg(not(unix))]
fn with_program(root: &Path, _: impl FnOnce(&Path, &Path) -> Report) -> Option<Report> {
    configured(root).then(|| Report::new(Outcome::SetupRequired))
}

/// Runs `shield --json setup` for `root` when Hub detects Shield there, and
/// reports the outcome. `None` when the folder doesn't use Shield. Shield
/// settles routine owned updates on its own; changes that need a person's
/// review come back with Shield's refusal, as `review_required` where Shield
/// already works and `setup_required` elsewhere.
pub(crate) fn setup(root: &Path) -> Option<Report> {
    with_program(root, run_reported_setup)
}

/// Runs Shield's setup as [`setup`] does, for a caller that reports Shield's
/// live [`readiness`] later instead of this outcome.
pub(crate) fn setup_unreported(root: &Path) {
    with_program(root, run_setup);
}

/// [`run_setup`], telling a refusal where Shield already works apart from one
/// where it doesn't. Only a refusal costs the extra status run.
///
/// A refused first setup can leave a status that is enabled and needs no
/// repair with no agent connected, so this also wants Shield's own evidence
/// that its hooks are published.
fn run_reported_setup(program: &Path, root: &Path) -> Report {
    let mut report = run_setup(program, root);
    if report.error.is_some()
        && run_status(program, root).is_some_and(|status| {
            working(&status) && status["enforcement_evidence"]["published_hooks"] == "configured"
        })
    {
        report.outcome = Outcome::ReviewRequired;
    }
    report
}

#[cfg(unix)]
fn run_setup(program: &Path, root: &Path) -> Report {
    let arguments = [
        OsStr::new("--json"),
        OsStr::new("--project"),
        root.as_os_str(),
        OsStr::new("setup"),
    ];
    match run(program, &arguments, root, SETUP_LIMIT) {
        None => Report::new(Outcome::Unavailable),
        // A successful setup leaves enforcement as the folder chose it: its
        // receipt says `disabled` when a person turned Shield off, and only
        // Shield's reviewed `enable` changes that.
        Some((true, Some(value))) if value["error"].is_null() => {
            Report::new(enforcement(&value, Outcome::Configured))
        }
        Some((_, value)) => Report {
            outcome: Outcome::SetupRequired,
            error: value.as_ref().and_then(|value| {
                let error = &value["error"];
                Some((
                    error["code"].as_str()?.to_owned(),
                    error["message"].as_str().unwrap_or_default().to_owned(),
                ))
            }),
        },
    }
}

#[cfg(not(unix))]
fn run_setup(_: &Path, _: &Path) -> Report {
    Report::new(Outcome::SetupRequired)
}

/// `otherwise`, unless Shield's JSON says enforcement is turned off.
fn enforcement(value: &Value, otherwise: Outcome) -> Outcome {
    if value["enforcement"] == "disabled" {
        Outcome::Disabled
    } else {
        otherwise
    }
}

/// Whether Shield enforces `root` now, from one `shield --json status`.
/// `None` when the folder doesn't use Shield.
pub(crate) fn readiness(root: &Path) -> Option<Report> {
    with_program(root, |program, root| {
        Report::new(match run_status(program, root) {
            Some(status) if working(&status) => Outcome::Configured,
            Some(status) => enforcement(&status, Outcome::SetupRequired),
            None => Outcome::Unavailable,
        })
    })
}

/// Whether Shield reports working enforcement in `checkout`. `None` when
/// the status command is missing, fails, times out or gives no usable JSON.
#[cfg(target_os = "macos")]
pub(crate) fn enforcing(checkout: &Path) -> Option<bool> {
    run_status(&program()?, checkout).map(|status| working(&status))
}

/// `shield --json status` in `checkout`, when it succeeds with JSON.
#[cfg(unix)]
fn run_status(program: &Path, checkout: &Path) -> Option<Value> {
    match run(
        program,
        &[OsStr::new("--json"), OsStr::new("status")],
        checkout,
        STATUS_LIMIT,
    )? {
        (true, value) => value,
        (false, _) => None,
    }
}

#[cfg(not(unix))]
fn run_status(_: &Path, _: &Path) -> Option<Value> {
    None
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

/// Runs `program` with `arguments` in `directory` and returns whether it
/// exited successfully within `limit`, with its JSON output when it printed
/// JSON. `None` when it couldn't start or didn't finish in time.
///
/// Shield runs in its own process group. When it or a descendant still holds
/// the output open at `limit`, Hub kills the whole group, which also closes
/// the pipe and ends the reader thread. A descendant that released the output
/// before Shield exited is left alone.
#[cfg(unix)]
fn run(
    program: &Path,
    arguments: &[&OsStr],
    directory: &Path,
    limit: Duration,
) -> Option<(bool, Option<Value>)> {
    use std::os::unix::process::CommandExt;
    let deadline = Instant::now() + limit;
    let _traced = crate::interface::trace::spawn(program.as_os_str());
    let mut child = Command::new(program)
        .args(arguments)
        .current_dir(directory)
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
        let read = stdout.take(OUTPUT_BYTES + 1).read_to_end(&mut bytes);
        let _ = sender.send(read.ok().map(|_| bytes));
    });
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            // Shield hit the deadline or couldn't be observed.
            _ => {
                kill_group(&mut child);
                return None;
            }
        }
    };
    let Ok(read) = output.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
        // A descendant still holds the output: end it with the group.
        kill_group(&mut child);
        return None;
    };
    let value = read
        .filter(|bytes| bytes.len() as u64 <= OUTPUT_BYTES)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    Some((success, value))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(folder: &Path, name: &str, body: &str) -> PathBuf {
        let path = folder.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write fixture script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .expect("make fixture script executable");
        path
    }

    #[test]
    fn a_status_run_interprets_shields_json_and_never_outlasts_its_limit() {
        let folder = tempfile::tempdir().unwrap();
        let replies = script(
            folder.path(),
            "replies",
            r#"[ "$*" = "--json status" ] && echo '{"enforcement":"enabled","repair_needed":false,"policy_files":{"digest":"sha256:acme"}}'"#,
        );
        assert!(run_status(&replies, folder.path()).is_some_and(|status| working(&status)));
        let fails = script(folder.path(), "fails", r#"echo '{"data":{}}'; exit 1"#);
        assert_eq!(run_status(&fails, folder.path()), None);
        let prose = script(folder.path(), "prose", "echo enforcement enabled");
        assert_eq!(run_status(&prose, folder.path()), None);

        // A hung Shield is stopped at the limit, and a child that keeps the
        // output pipe open after Shield exits doesn't extend the wait.
        let hangs = script(folder.path(), "hangs", "exec sleep 30");
        let started = Instant::now();
        let status = [OsStr::new("--json"), OsStr::new("status")];
        assert_eq!(
            run(&hangs, &status, folder.path(), Duration::from_millis(200)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        // The descendant writes a marker if it survives its group.
        let survived = folder.path().join("survived");
        let lingers = script(
            folder.path(),
            "lingers",
            &format!("(sleep 1; touch '{}') &\necho '{{}}'", survived.display()),
        );
        let started = Instant::now();
        assert_eq!(
            run(&lingers, &status, folder.path(), Duration::from_millis(300)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!survived.exists(), "the probe's descendant outlived it");
    }

    #[test]
    fn setup_reports_shields_outcome_and_the_step_that_settles_it() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let done = script(
            root,
            "done",
            &format!(
                r#"[ "$*" = "--json --project {} setup" ] && echo '{{"schema_version":1,"enforcement":"enabled"}}'"#,
                root.display()
            ),
        );
        assert_eq!(
            run_setup(&done, root).view(root),
            json!({"status":"configured"})
        );

        let review = script(
            root,
            "review",
            r#"echo '{"schema_version":1,"error":{"code":"invalid","message":"JSON is read-only; run this command interactively"}}'; exit 1"#,
        );
        let report = run_setup(&review, root);
        assert_eq!(report.outcome, Outcome::SetupRequired);
        let view = report.view(root);
        assert_eq!(view["error"]["code"], "invalid");
        assert_eq!(view["next_action"]["tool"], "setup");
        assert_eq!(view["next_action"]["server"], "shield");
        assert!(
            view["next_action"]["command"]
                .as_str()
                .unwrap()
                .ends_with(" setup")
        );

        // A setup that succeeds where a person turned Shield off doesn't
        // enforce anything: its step is Shield's reviewed enable.
        let disabled = script(
            root,
            "disabled",
            r#"echo '{"setup_status":"unchanged","enforcement":"disabled"}'"#,
        );
        let view = run_setup(&disabled, root).view(root);
        assert_eq!(view["status"], "disabled", "{view}");
        assert_eq!(view["next_action"]["tool"], "enable", "{view}");
        assert!(
            view["next_action"]["command"]
                .as_str()
                .unwrap()
                .ends_with(" enable")
        );

        let crashes = script(root, "crashes", "exit 3");
        assert_eq!(
            run_setup(&crashes, root),
            Report::new(Outcome::SetupRequired)
        );
    }

    #[test]
    fn a_refused_setup_is_a_review_only_where_shields_status_is_working() {
        const REFUSED: &str =
            r#"echo '{"error":{"code":"invalid-review","message":"JSON is read-only"}}'; exit 1"#;
        const WORKING: &str = r#"echo '{"enforcement":"enabled","repair_needed":false,"policy_files":{"digest":"sha256:acme"},"enforcement_evidence":{"published_hooks":"configured"}}'"#;
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let calls = root.join("calls");
        for (setup, status, outcome, runs) in [
            (REFUSED, WORKING, Outcome::ReviewRequired, 2),
            (
                REFUSED,
                r#"echo '{"enforcement":"enabled","repair_needed":true,"policy_files":{"digest":"sha256:acme"},"enforcement_evidence":{"published_hooks":"needs_attention"}}'"#,
                Outcome::SetupRequired,
                2,
            ),
            // No agent is connected, or only over MCP: nothing is enforced.
            (
                REFUSED,
                r#"echo '{"enforcement":"enabled","repair_needed":false,"policy_files":{"digest":"sha256:acme"},"enforcement_evidence":{"published_hooks":"absent"}}'"#,
                Outcome::SetupRequired,
                2,
            ),
            (REFUSED, "exit 1", Outcome::SetupRequired, 2),
            // Without a refusal from Shield, its status isn't asked for.
            ("exit 3", WORKING, Outcome::SetupRequired, 1),
            (WORKING, WORKING, Outcome::Configured, 1),
        ] {
            let shield = script(
                root,
                "shield",
                &format!(
                    "echo run >> '{}'\ncase \"$*\" in *' setup') {setup} ;; *) {status} ;; esac",
                    calls.display()
                ),
            );
            let report = run_reported_setup(&shield, root);
            assert_eq!(report.outcome, outcome, "{setup} / {status}");
            assert_eq!(report.error.is_some(), setup == REFUSED);
            let ran = std::fs::read_to_string(&calls).unwrap().lines().count();
            assert_eq!(ran, runs, "{setup} / {status}");
            std::fs::remove_file(&calls).unwrap();
        }
    }

    #[test]
    fn hub_detects_shield_from_its_configuration_files() {
        let folder = tempfile::tempdir().unwrap();
        assert!(!configured(folder.path()));
        assert!(setup(folder.path()).is_none());
        assert!(readiness(folder.path()).is_none());
        for file in CONFIGURATION {
            let root = folder.path().join(file.replace('/', "_"));
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "schema_version: 1\n").unwrap();
            assert!(configured(&root), "{file}");
        }
    }

    #[test]
    fn working_needs_enforcement_no_repair_and_loaded_policy() {
        let status = |enforcement: &str, repair_needed: bool| {
            json!({"schema_version":1,"project_root":"/acme","enforcement":enforcement,
                "integration_state":"defined-for-hub","repair_needed":repair_needed,
                "policy_files":{"digest":"sha256:acme"}})
        };
        assert!(working(&status("enabled", false)));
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
            assert!(!working(&not_working), "{not_working}");
        }
    }
}
