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
pub(crate) fn configured(root: &Path) -> bool {
    CONFIGURATION.iter().any(|file| root.join(file).is_file())
}

/// Whether the agent configuration in `root` selects Shield as its permission
/// authority. An unreadable configuration selects nothing.
pub(crate) fn authority(root: &Path) -> bool {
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
    recovery: Option<Value>,
}

impl Report {
    fn new(outcome: Outcome) -> Self {
        Self {
            outcome,
            error: None,
            recovery: None,
        }
    }

    /// Whether Shield's setup applied the folder's configuration, enforcing
    /// it or leaving it turned off as a person chose.
    pub(crate) fn applied(&self) -> bool {
        matches!(self.outcome, Outcome::Configured | Outcome::Disabled)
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
                "Shield has not reported ready agent enforcement in this folder; inspect the reported reason and next action",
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
        if let Some(recovery) = &self.recovery {
            value["next_action"] = recovery.clone();
        }
        if value["next_action"]["server"] == "shield" {
            // Shield's normal tools are bound to their connection's project.
            value["next_action"]["actor"] = json!("operator");
            value["next_action"]["requires_matching_project"] = json!(true);
        }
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

/// A quiet repeat observes the same evidence as preview and agent startup.
/// New publication still needs Shield to reconcile its own settings.
pub(crate) fn after_publication(root: &Path, changed: bool) -> Option<(Report, bool)> {
    if !changed {
        let current = readiness(root)?;
        if matches!(current.outcome, Outcome::Configured | Outcome::Disabled) {
            return Some((current, false));
        }
    }
    let report = setup(root)?;
    if report.outcome == Outcome::Configured {
        let verified = readiness(root).unwrap_or_else(|| Report::new(Outcome::Unavailable));
        let repaired = !changed && verified.outcome == Outcome::Configured;
        return Some((verified, repaired));
    }
    Some((report, false))
}

/// Runs Shield's setup as [`setup`] does, for a caller that reports Shield's
/// live [`readiness`] later. Only an applied setup counts as a handover.
pub(crate) fn setup_unreported(root: &Path) -> bool {
    with_program(root, run_setup).is_some_and(|report| report.applied())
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
            recovery: value.as_ref().and_then(|value| recovery(value, root)),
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
    if value["enforcement"] == "disabled"
        || value["enforcement_evidence"]["saved_policy"] == "disabled"
    {
        Outcome::Disabled
    } else {
        otherwise
    }
}

/// Whether Shield enforces `root` now, from one `shield --json status`.
/// `None` when the folder doesn't use Shield.
pub(crate) fn readiness(root: &Path) -> Option<Report> {
    with_program(root, |program, root| {
        run_status(program, root).map_or_else(
            || Report::new(Outcome::Unavailable),
            |status| status_report(&status, root),
        )
    })
}

/// Finish routine Shield setup before launching an agent that requires it.
/// Shield owns all reviews; a refusal is returned without starting the agent.
#[cfg(target_os = "macos")]
pub(crate) fn prepare_agent(checkout: &Path) -> crate::workspaces::Result<()> {
    let report = prepare_agent_report(|| readiness(checkout), || setup(checkout));
    if report.outcome == Outcome::Configured {
        return Ok(());
    }
    let view = report.view(checkout);
    let mut error = crate::workspaces::Error::new(
        "agent_shield_not_ready",
        "Shield enforcement is not ready in this checkout; finish the reported repair before starting the agent",
    );
    error
        .context
        .insert("next".into(), view["next_action"].clone());
    error.context.insert("shield".into(), view);
    Err(error)
}

#[cfg(any(all(test, unix), target_os = "macos"))]
fn prepare_agent_report(
    mut readiness: impl FnMut() -> Option<Report>,
    setup: impl FnOnce() -> Option<Report>,
) -> Report {
    let or_unavailable =
        |report: Option<Report>| report.unwrap_or_else(|| Report::new(Outcome::Unavailable));
    let current = or_unavailable(readiness());
    // Never change an explicit disable, or republish healthy configuration.
    if matches!(current.outcome, Outcome::Configured | Outcome::Disabled) {
        return current;
    }
    let applied = or_unavailable(setup());
    if applied.outcome != Outcome::Configured {
        return applied;
    }
    // A successful setup exit alone does not establish policy/hook readiness.
    or_unavailable(readiness())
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
    let configured = if status["enforcement_evidence"].is_object() {
        status["enforcement_evidence"]
            .get("saved_policy")
            .unwrap_or(&status["enforcement"])
            == "enabled"
            && status["enforcement_evidence"]["published_hooks"] == "configured"
            && status["repair_needed"] != true
            && status["coverage"]["repair_needed"] != true
    } else {
        status["enforcement"] == "enabled" && status["repair_needed"] == false
    };
    status["error"].is_null()
        && configured
        && status["policy_files"]["digest"].is_string()
        && status["policy_files"]["error"].is_null()
}

/// Keep Shield's reason and project-bound repair instead of routing every
/// refusal back to setup, which can already be complete and change nothing.
fn status_report(status: &Value, root: &Path) -> Report {
    if working(status) {
        return Report::new(Outcome::Configured);
    }
    let outcome = enforcement(status, Outcome::SetupRequired);
    let error = if let Some(message) = status["policy_files"]["error"].as_str() {
        Some((
            status["policy_files"]["code"]
                .as_str()
                .unwrap_or("policy_unavailable")
                .into(),
            message.into(),
        ))
    } else if outcome == Outcome::SetupRequired {
        Some(("shield_not_ready".into(), status["summary"].as_str().unwrap_or("Shield did not report enabled policy and configured hooks; inspect Shield doctor for the missing setup evidence").into()))
    } else {
        None
    };
    let recovery = recovery(status, root).or_else(|| {
        (outcome == Outcome::SetupRequired).then(|| {
            let quoted = crate::interface::output::shell_quote(&root.to_string_lossy());
            json!({"server":"shield","tool":"doctor","project":root,"arguments":{},"command":format!("shield --project {quoted} doctor")})
        })
    });
    Report {
        outcome,
        error,
        recovery,
    }
}

fn recovery(status: &Value, root: &Path) -> Option<Value> {
    let next = &status["next"];
    let server = next["server"].as_str()?;
    if !matches!(server, "hub" | "shield") || next["project"] != json!(root) {
        return None;
    }
    if next["arguments"]
        .get("project")
        .is_some_and(|project| *project != json!(root))
    {
        return None;
    }
    let tool = next["tool"].as_str()?;
    if !matches!(
        tool,
        "setup" | "doctor" | "mcp_setup" | "pack_restore" | "enable"
    ) {
        return None;
    }
    let argv = next["argv"].as_array()?;
    let arguments: Option<Vec<_>> = argv.iter().map(Value::as_str).collect();
    let arguments = arguments?;
    let ["--project", project, rest @ ..] = arguments.as_slice() else {
        return None;
    };
    if Path::new(project) != root {
        return None;
    }
    let prefix: &[&str] = match (server, tool) {
        ("hub" | "shield", "setup") => &["setup"],
        ("shield", "doctor") => &["doctor"],
        ("shield", "mcp_setup") => &["mcp", "setup"],
        ("shield", "pack_restore") => &["pack", "restore"],
        ("shield", "enable") => &["enable"],
        _ => return None,
    };
    if !rest.starts_with(prefix) {
        return None;
    }
    let words = arguments
        .iter()
        .map(|word| crate::interface::output::shell_quote(word))
        .collect::<Vec<_>>()
        .join(" ");
    Some(
        json!({"server":server,"tool":tool,"project":root,"arguments":next["arguments"],"command":format!("{server} {words}")}),
    )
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
        // Status and setup inspect this checkout outside the calling Claude
        // session. Its project directory may name a different workspace.
        .env_remove("CLAUDE_PROJECT_DIR")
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

    /// A setup that leaves Shield turned off, as a person chose, still applied
    /// the folder's configuration, so Hub doesn't rerun it at every launch.
    #[test]
    fn setup_applied_only_when_shield_configured_or_left_disabled() {
        for (outcome, applied) in [
            (Outcome::Configured, true),
            (Outcome::Disabled, true),
            (Outcome::SetupRequired, false),
            (Outcome::ReviewRequired, false),
            (Outcome::Unavailable, false),
        ] {
            assert_eq!(Report::new(outcome).applied(), applied, "{outcome:?}");
        }
    }

    #[test]
    fn agent_preparation_preserves_ready_disabled_and_review_required_setups() {
        for outcome in [Outcome::Configured, Outcome::Disabled] {
            let report = prepare_agent_report(
                || Some(Report::new(outcome)),
                || panic!("healthy or disabled policy must not be republished"),
            );
            assert_eq!(report.outcome, outcome);
        }
        let calls = std::cell::Cell::new(0);
        let report = prepare_agent_report(
            || {
                calls.set(calls.get() + 1);
                Some(Report::new(Outcome::SetupRequired))
            },
            || {
                Some(Report {
                    outcome: Outcome::ReviewRequired,
                    error: Some((
                        "review_needed".into(),
                        "Review the new configuration".into(),
                    )),
                    recovery: None,
                })
            },
        );
        assert_eq!(report.outcome, Outcome::ReviewRequired);
        assert_eq!(report.error.unwrap().0, "review_needed");
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn agent_preparation_requires_fresh_readiness_after_setup() {
        for after in [
            Outcome::Configured,
            Outcome::SetupRequired,
            Outcome::Unavailable,
        ] {
            let reads = std::cell::Cell::new(0);
            let setups = std::cell::Cell::new(0);
            let report = prepare_agent_report(
                || {
                    reads.set(reads.get() + 1);
                    Some(Report::new(if reads.get() == 1 {
                        Outcome::SetupRequired
                    } else {
                        after
                    }))
                },
                || {
                    setups.set(setups.get() + 1);
                    Some(Report::new(Outcome::Configured))
                },
            );
            assert_eq!(report.outcome, after);
            assert_eq!(reads.get(), 2);
            assert_eq!(setups.get(), 1);
        }
    }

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

    #[test]
    fn current_status_evidence_clears_setup_and_never_claims_live_host_verification() {
        let status = json!({"schema_version":1,"policy_files":{"digest":"sha256:acme"},
            "enforcement_evidence":{"saved_policy":"enabled","published_hooks":"configured","host_loading":"unchecked","interception":"unchecked"}});
        assert_eq!(
            status_report(&status, Path::new("/acme")).view(Path::new("/acme")),
            json!({"status":"configured"})
        );
        for (field, value) in [
            ("saved_policy", "disabled"),
            ("saved_policy", "unavailable"),
            ("published_hooks", "needs_attention"),
            ("published_hooks", "absent"),
            ("published_hooks", "unchecked"),
        ] {
            let mut rejected = status.clone();
            rejected["enforcement_evidence"][field] = json!(value);
            assert!(!working(&rejected), "{rejected}");
        }
        let mut rejected = status.clone();
        rejected["repair_needed"] = json!(true);
        assert!(!working(&rejected));
        rejected = status.clone();
        rejected["coverage"]["repair_needed"] = json!(true);
        assert!(!working(&rejected));
        rejected = status;
        rejected["policy_files"] = json!({"error":"missing Acme pack","code":"missing_pack"});
        assert!(!working(&rejected));
    }

    #[test]
    fn setup_readiness_preserves_the_actual_policy_failure_and_repair() {
        let root = Path::new("/acme");
        let status = json!({"policy_files":{"error":"Locked Acme pack is missing","code":"missing_pack"},
            "next":{"server":"shield","tool":"pack_restore","project":root,"arguments":{},"argv":["--project","/acme","pack","restore"]}});
        let report = status_report(&status, root).view(root);
        assert_eq!(report["error"]["code"], "missing_pack");
        assert_eq!(report["error"]["message"], "Locked Acme pack is missing");
        assert_eq!(report["next_action"]["tool"], "pack_restore");
        assert!(
            report["next_action"]["command"]
                .as_str()
                .unwrap()
                .ends_with("pack restore")
        );

        let mut foreign = status;
        foreign["next"]["project"] = json!("/other");
        let report = status_report(&foreign, root).view(root);
        assert_eq!(report["next_action"]["tool"], "doctor");
        assert_eq!(report["next_action"]["project"], json!(root));
        foreign["next"]["project"] = json!(root);
        foreign["next"]["arguments"]["project"] = json!("/other");
        assert_eq!(
            status_report(&foreign, root).view(root)["next_action"]["tool"],
            "doctor"
        );
    }
}
