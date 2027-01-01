//! Shield's CLI as Hub runs it: detecting Shield in a folder, running its
//! setup as part of Hub's and observing whether it enforces the folder. Hub
//! reads only Shield's structured `--json` output, never Shield's own state.

use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(unix)]
use std::{
    ffi::OsStr,
    io::Read,
    process::{Command, Stdio},
    time::Instant,
};

/// How long one `shield --json status` may run when Hub only reports it.
const STATUS_LIMIT: Duration = Duration::from_secs(5);
/// How long it may run before an agent launch, which can't go on without an
/// answer. Shield compiles a changed policy first, and stopping that leaves
/// the next status to start over.
#[cfg(target_os = "macos")]
const LAUNCH_STATUS_LIMIT: Duration = Duration::from_secs(30);
/// How long one `shield --json setup` may run. Setup can restore packs from
/// the project's lock files before it publishes, so it gets longer.
#[cfg(unix)]
const SETUP_LIMIT: Duration = Duration::from_mins(2);
/// The most output Hub reads; a larger result counts as unusable.
#[cfg(unix)]
const OUTPUT_BYTES: u64 = 4 * 1024 * 1024;
/// Why [`run`] stopped a Shield that reached its limit, and the error code a
/// report gives for it.
#[cfg(unix)]
const SLOW: &str = "Shield didn't answer in time. Try again";
#[cfg(unix)]
const TIMEOUT: &str = "shield_timeout";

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
    let name = format!("shield{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(&name))
        .find(|candidate| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                candidate
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            }
            #[cfg(not(unix))]
            candidate.is_file()
        })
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
    /// Why Shield's setup didn't repair the folder, beside the status that
    /// asked for it.
    setup_error: Option<(String, String)>,
    recovery: Option<Value>,
    /// What Shield's status recommends in a folder it already enforces, such
    /// as reviewing Codex prefix rules nobody has published there.
    advisories: Vec<String>,
    /// Whether Shield had no compiled policy to look for advisories with, as
    /// after an upgrade. Its setup compiles one.
    unchecked: bool,
}

impl Report {
    fn new(outcome: Outcome) -> Self {
        Self {
            outcome,
            error: None,
            setup_error: None,
            recovery: None,
            advisories: Vec::new(),
            unchecked: false,
        }
    }

    /// Whether Shield's setup applied the folder's configuration, enforcing
    /// it or leaving it turned off as a person chose.
    pub(crate) fn applied(&self) -> bool {
        matches!(self.outcome, Outcome::Configured | Outcome::Disabled)
    }

    /// The result fields for the folder `root`: the outcome and, unless
    /// Shield is configured with nothing to recommend, the step that settles it.
    pub(crate) fn view(&self, root: &Path) -> Value {
        let mut value = json!({"status": self.outcome});
        if let Some((code, message)) = &self.error {
            value["error"] = json!({"code": code, "message": message});
        }
        if let Some((code, message)) = &self.setup_error {
            value["setup_error"] = json!({"code": code, "message": message});
        }
        if !self.advisories.is_empty() {
            value["advisories"] = json!(self.advisories);
        }
        let advice = self.advisories.join(" ");
        let (message, tool) = match self.outcome {
            Outcome::Configured if advice.is_empty() => return value,
            Outcome::Configured => (advice.trim_end_matches('.'), "setup"),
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
                "Hub couldn't verify Shield. Check that the Hub process can run shield on its PATH",
                "doctor",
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
        || unavailable("Hub found no shield on its PATH"),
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
    setup_within(root, STATUS_LIMIT)
}

/// [`setup`], with `limit` for the status that follows a refusal.
fn setup_within(root: &Path, limit: Duration) -> Option<Report> {
    with_program(root, |program, root| {
        run_reported_setup(program, root, limit)
    })
}

/// A healthy status cannot tell us which optional questions Shield will
/// offer a person. Give it the terminal even on an unchanged publication.
pub(crate) fn after_publication(
    root: &Path,
    changed: bool,
    terminal: bool,
) -> Option<(Report, bool)> {
    #[cfg(unix)]
    if terminal {
        // Shield can itself ask Hub to publish while its setup is open.
        // That parent owns the review. Never start a second setup here.
        if std::env::var_os("SHIELD_SETUP_PROJECT").as_deref() == Some(root.as_os_str()) {
            return readiness(root).map(|report| (report, false));
        }
        let before = if changed {
            None
        } else {
            let current = readiness(root)?;
            if current.outcome == Outcome::Disabled {
                return Some((current, false));
            }
            Some(current)
        };
        let report = with_program(root, terminal_setup)?;
        return Some(finish_setup(before, report, || readiness(root)));
    }
    #[cfg(not(unix))]
    let _ = terminal;
    reconcile(changed, || readiness(root), || setup(root))
}

/// Unattended publication and launch share the same readiness shortcut.
fn reconcile(
    changed: bool,
    mut observe: impl FnMut() -> Option<Report>,
    apply: impl FnOnce() -> Option<Report>,
) -> Option<(Report, bool)> {
    let mut before = None;
    if !changed {
        let current = observe()?;
        if current.applied() && current.advisories.is_empty() && !current.unchecked
            || current.outcome == Outcome::Unavailable
        {
            return Some((current, false));
        }
        before = Some(current);
    }
    Some(finish_setup(before, apply()?, observe))
}

/// Only report a repair after verification. When setup can't repair the
/// folder, keep the status that asked for it as the reported cause.
fn finish_setup(
    before: Option<Report>,
    report: Report,
    observe: impl FnOnce() -> Option<Report>,
) -> (Report, bool) {
    if matches!(
        report.outcome,
        Outcome::SetupRequired | Outcome::Unavailable
    ) {
        let Some(mut status) = before.filter(|status| status.outcome == Outcome::SetupRequired)
        else {
            return (report, false);
        };
        // Doctor only inspects. Where the status names no repair, the refused
        // setup is the one a person can run.
        if report.outcome == Outcome::SetupRequired
            && status
                .recovery
                .as_ref()
                .is_some_and(|next| next["tool"] == "doctor")
        {
            status.recovery = report.recovery;
        }
        status.setup_error = report.error;
        return (status, false);
    }
    if report.outcome != Outcome::Configured {
        return (report, false);
    }
    let verified = observe().unwrap_or_else(|| Report::new(Outcome::Unavailable));
    let repaired = verified.outcome == Outcome::Configured
        && before.is_some_and(|before| {
            before.outcome != verified.outcome
                || !before.unchecked
                    && !verified.unchecked
                    && before.advisories != verified.advisories
        });
    (verified, repaired)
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
fn run_reported_setup(program: &Path, root: &Path, limit: Duration) -> Report {
    report_refusal(program, root, run_setup(program, root), limit)
}

/// Inherit the foreground terminal so Shield owns the review. Waiting for a
/// person is separate from the time limit on unattended JSON requests.
#[cfg(unix)]
fn terminal_setup(program: &Path, root: &Path) -> Report {
    let _traced = crate::interface::trace::spawn(program.as_os_str());
    let result = Command::new(program)
        .arg("--project")
        .arg(root)
        .arg("setup")
        .current_dir(root)
        .env_remove("CLAUDE_PROJECT_DIR")
        .env("SHIELD_SETUP_PROJECT", root)
        .status();
    let Ok(status) = result else {
        return unavailable("Hub couldn't start shield");
    };
    if status.success() {
        // finish_setup verifies this with a fresh, project-bound status.
        return Report::new(Outcome::Configured);
    }
    let mut report = Report::new(Outcome::SetupRequired);
    report.error = Some(if status.code() == Some(130) {
        (
            "shield_setup_cancelled".into(),
            "Shield setup was cancelled".into(),
        )
    } else {
        (
            "shield_setup_failed".into(),
            format!("Shield setup stopped with {status}"),
        )
    });
    report_refusal(program, root, report, STATUS_LIMIT)
}

fn report_refusal(program: &Path, root: &Path, mut report: Report, limit: Duration) -> Report {
    if report.error.is_some()
        && let Ok(status) = run_status(program, root, limit)
        && status["enforcement_evidence"]["published_hooks"] == "configured"
    {
        let observed = status_report(&status, root);
        if observed.outcome == Outcome::Configured {
            report.outcome = Outcome::ReviewRequired;
            report.advisories = observed.advisories;
        }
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
        Err(reason) => unavailable(reason),
        // A successful setup leaves enforcement as the folder chose it: its
        // receipt says `disabled` when a person turned Shield off, and only
        // Shield's reviewed `enable` changes that.
        Ok((true, Some(value))) if value["error"].is_null() && matches_project(&value, root) => {
            Report::new(enforcement(&value, Outcome::Configured))
        }
        Ok((_, value)) => Report {
            recovery: value.as_ref().and_then(|value| recovery(value, root)),
            error: value.as_ref().and_then(refusal),
            ..Report::new(Outcome::SetupRequired)
        },
    }
}

#[cfg(not(unix))]
fn run_setup(_: &Path, _: &Path) -> Report {
    Report::new(Outcome::SetupRequired)
}

/// Shield's own error in a `--json` result.
#[cfg(unix)]
fn refusal(value: &Value) -> Option<(String, String)> {
    let error = &value["error"];
    Some((
        error["code"].as_str()?.to_owned(),
        error["message"].as_str().unwrap_or_default().to_owned(),
    ))
}

#[cfg(unix)]
fn unavailable(reason: &str) -> Report {
    let code = if reason == SLOW {
        TIMEOUT
    } else {
        "shield_unavailable"
    };
    let mut report = Report::new(Outcome::Unavailable);
    report.error = Some((code.into(), reason.into()));
    report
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
    readiness_within(root, STATUS_LIMIT)
}

fn readiness_within(root: &Path, limit: Duration) -> Option<Report> {
    with_program(root, |program, root| {
        run_status(program, root, limit)
            .map_or_else(|report| *report, |status| status_report(&status, root))
    })
}

/// Required policy never falls back to the host on missing evidence.
#[cfg(target_os = "macos")]
pub(crate) fn prepare_agent(checkout: &Path) -> crate::workspaces::Result<()> {
    // An advisory is for a person to settle later, so it never delays a launch.
    let observe = || {
        readiness_within(checkout, LAUNCH_STATUS_LIMIT).map(|report| Report {
            advisories: Vec::new(),
            unchecked: false,
            ..report
        })
    };
    let apply = || setup_within(checkout, LAUNCH_STATUS_LIMIT);
    let report = reconcile(false, observe, apply)
        .map_or_else(|| Report::new(Outcome::Unavailable), |(report, _)| report);
    // A refused setup where Shield's status reports working enforcement
    // leaves a review for later, not an unprotected agent.
    if matches!(
        report.outcome,
        Outcome::Configured | Outcome::ReviewRequired
    ) {
        return Ok(());
    }
    Err(not_ready(&report, checkout))
}

/// Refuses an agent start for `report`, with the step that settles it.
#[cfg(target_os = "macos")]
fn not_ready(report: &Report, checkout: &Path) -> crate::workspaces::Error {
    let mut view = report.view(checkout);
    let command = view["next_action"]["command"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let step = if view["error"]["code"] == TIMEOUT {
        // Shield reported nothing wrong, so there is nothing to repair.
        view["next_action"] = json!({"actor":"agent","action":"retry"});
        String::new()
    } else if view["next_action"]["server"] == "shield"
        && !crate::workspaces::project::runs_in(checkout)
    {
        // The caller's Shield connection serves the checkout its session runs
        // in, as this process does. Its tools can't act on another one.
        view["next_action"] = json!({"actor":"operator","project":checkout,"command":command});
        format!(
            "Ask the user to run this in a terminal; Shield's MCP tools here can't act on another checkout: {command}"
        )
    } else {
        command
    };
    let mut error = crate::workspaces::Error::new(
        "agent_shield_not_ready",
        format!(
            "Agent not started. {}. {step}",
            view["error"]["message"]
                .as_str()
                .or_else(|| view["message"].as_str())
                .unwrap_or("Shield is unavailable")
                .trim_end_matches('.'),
        )
        .trim_end(),
    );
    error
        .context
        .insert("next".into(), view["next_action"].clone());
    error.context.insert("shield".into(), view);
    error
}

/// `shield --json status` in `checkout`, or why it gave no usable status
/// within `limit`.
#[cfg(unix)]
fn run_status(program: &Path, checkout: &Path, limit: Duration) -> Result<Value, Box<Report>> {
    match run(
        program,
        &[OsStr::new("--json"), OsStr::new("status")],
        checkout,
        limit,
    ) {
        Ok((true, Some(value))) => Ok(value),
        Ok((success, value)) => {
            let mut report = unavailable(if success {
                "shield status returned no JSON Hub can read"
            } else {
                "shield status failed"
            });
            if let Some(error) = value.as_ref().and_then(refusal) {
                report.error = Some(error);
            }
            Err(Box::new(report))
        }
        Err(reason) => Err(Box::new(unavailable(reason))),
    }
}

#[cfg(not(unix))]
fn run_status(_: &Path, _: &Path, _: Duration) -> Result<Value, Box<Report>> {
    Err(Box::new(Report::new(Outcome::Unavailable)))
}

/// Whether a `shield --json status` result shows enforcement enabled, no
/// integration repair needed and policy files Shield could load.
///
/// The CLI prints these fields at the top level; only Shield's MCP tool wraps
/// them in `data`. `repair_needed` covers integrations alone, so a broken rule
/// or missing pack shows only as `policy_files.error` with a successful exit:
/// the files' `digest` is the positive signal that Shield can decide calls.
fn working(status: &Value) -> bool {
    let no_repair = |value: &Value| value.get("repair_needed").is_none_or(|flag| flag == false);
    let configured = if let Some(evidence) = status.get("enforcement_evidence") {
        evidence.is_object()
            && evidence["published_hooks"] == "configured"
            && evidence
                .get("saved_policy")
                .unwrap_or(&status["enforcement"])
                == "enabled"
            && status
                .get("enforcement")
                .is_none_or(|value| value == "enabled")
            && no_repair(status)
    } else {
        // Without hook evidence the older status must explicitly rule out repair.
        status["enforcement"] == "enabled" && status["repair_needed"] == false
    };
    status["error"].is_null()
        && configured
        && no_repair(&status["coverage"])
        && status["policy_files"]["digest"]
            .as_str()
            .is_some_and(|digest| !digest.trim().is_empty())
        && status["policy_files"]["error"].is_null()
}

/// Whether a Shield reply belongs to `root`. Older replies omit
/// `project_root`; when supplied it must identify this checkout, never an
/// enclosing project or a caller's workspace.
fn matches_project(value: &Value, root: &Path) -> bool {
    value
        .get("project_root")
        .is_none_or(|project| project.as_str().is_some_and(|path| Path::new(path) == root))
}

/// Keep Shield's reason and project-bound repair instead of routing every
/// refusal back to setup, which can already be complete and change nothing.
fn status_report(status: &Value, root: &Path) -> Report {
    if !matches_project(status, root) {
        let mut report = Report::new(Outcome::Unavailable);
        report.error = Some(("shield_project_mismatch".into(),
            "Shield reported a different project. Check the Shield executable and configuration in this checkout".into()));
        return report;
    }
    if working(status) {
        let advisories = status["coverage"]["advisories"].as_array();
        return Report {
            advisories: advisories
                .into_iter()
                .flatten()
                .filter_map(|advisory| advisory.as_str().map(str::to_owned))
                .collect(),
            unchecked: status["coverage"]["policy_inspection"]["availability"] == "unchecked",
            ..Report::new(Outcome::Configured)
        };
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
        error,
        recovery,
        ..Report::new(outcome)
    }
}

fn recovery(status: &Value, root: &Path) -> Option<Value> {
    let next = &status["next"];
    let server = next["server"].as_str()?;
    let tool = next["tool"].as_str()?;
    let command: &[&str] = match (server, tool) {
        ("hub" | "shield", "setup") => &["setup"],
        ("shield", "doctor") => &["doctor"],
        ("shield", "mcp_setup") => &["mcp", "setup"],
        ("shield", "pack_restore") => &["pack", "restore"],
        ("shield", "enable") => &["enable"],
        _ => return None,
    };
    if next["project"] != json!(root)
        || next["arguments"]
            .get("project")
            .is_some_and(|project| *project != next["project"])
    {
        return None;
    }
    let argv = next["argv"].as_array()?;
    let arguments = argv.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?;
    let ["--project", project, rest @ ..] = arguments.as_slice() else {
        return None;
    };
    let selection = &next["arguments"];
    let suffix = rest.strip_prefix(command)?;
    let permitted = match (server, tool, suffix) {
        (_, _, []) => true,
        ("shield", "mcp_setup", ["--pending", "review"]) => selection["pending"] == "review",
        ("shield", "mcp_setup", options) => {
            let options = if selection["repair"] == true {
                options.strip_suffix(&["--repair"])?
            } else {
                options
            };
            let options = if selection["remove"] == true {
                options.strip_prefix(&["--remove"])?
            } else {
                options
            };
            matches_agents(options, selection)
        }
        ("hub", "setup", options) if selection["servers"] == json!(["shield"]) => match options {
            ["--server", "shield"] => true,
            ["--adopt", "--server", "shield"] => selection["adopt"] == true,
            ["--repair-hooks", "--server", "shield", agents @ ..] => {
                selection["repair_hooks"] == true && matches_agents(agents, selection)
            }
            _ => false,
        },
        _ => false,
    };
    if Path::new(project) != root || !permitted {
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

/// Preserve the agents in a reviewed repair without accepting extra options.
fn matches_agents(args: &[&str], selection: &Value) -> bool {
    selection["agents"].as_array().is_some_and(|agents| {
        !agents.is_empty()
            && args.len() == 2 * agents.len()
            && args
                .as_chunks::<2>()
                .0
                .iter()
                .zip(agents)
                .all(|([flag, id], agent)| {
                    *flag == "--agent" && !id.starts_with('-') && agent == id
                })
    })
}

/// Runs `program` with `arguments` in `directory` and returns whether it
/// exited successfully within `limit`, with its JSON output when it printed
/// JSON. Otherwise, says why it couldn't start or finish.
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
) -> Result<(bool, Option<Value>), &'static str> {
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
        .map_err(|_| "Hub couldn't start shield")?;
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
    let stdout = child.stdout.take().expect("piped output");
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
                return Err(SLOW);
            }
        }
    };
    let Ok(read) = output.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
        // A descendant still holds the output: end it with the group.
        kill_group(&mut child);
        return Err(SLOW);
    };
    let value = read
        .filter(|bytes| bytes.len() as u64 <= OUTPUT_BYTES)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    Ok((success, value))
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
    fn preparation_skips_redundant_setup_and_requires_fresh_evidence() {
        for outcome in [Outcome::Configured, Outcome::Disabled, Outcome::Unavailable] {
            let (report, changed) = reconcile(
                false,
                || Some(Report::new(outcome)),
                || panic!("settled or unavailable status cannot justify another setup"),
            )
            .unwrap();
            assert_eq!(report.outcome, outcome);
            assert!(!changed);
        }
        for after in [
            Outcome::Configured,
            Outcome::SetupRequired,
            Outcome::Unavailable,
        ] {
            let mut reads = [Outcome::SetupRequired, after].into_iter();
            let (report, repaired) = reconcile(
                false,
                || reads.next().map(Report::new),
                || Some(Report::new(Outcome::Configured)),
            )
            .unwrap();
            assert_eq!(report.outcome, after);
            assert_eq!(repaired, after == Outcome::Configured);
            assert!(reads.next().is_none());
        }
        let (report, repaired) = reconcile(
            false,
            || Some(Report::new(Outcome::SetupRequired)),
            || Some(Report::new(Outcome::ReviewRequired)),
        )
        .unwrap();
        assert_eq!(report.outcome, Outcome::ReviewRequired);
        assert!(!repaired);
    }

    /// Shield works without its optional Codex rules, so Hub keeps
    /// `configured`, says what is missing and retries only as part of setup.
    #[test]
    fn an_advisory_is_reported_and_retried_without_claiming_a_repair() {
        let root = Path::new("/acme");
        let advisory = "Acme rules are not published. Review them with shield setup.";
        let status = |advisories: Value| {
            status_report(
                &json!({"enforcement":"enabled","repair_needed":false,
                    "policy_files":{"digest":"sha256:acme"},
                    "coverage":{"advisories":advisories}}),
                root,
            )
        };
        let waiting = || status(json!([advisory]));
        let view = waiting().view(root);
        assert_eq!(view["status"], "configured");
        assert_eq!(view["advisories"], json!([advisory]));
        assert_eq!(
            view["message"],
            "Acme rules are not published. Review them with shield setup"
        );
        assert_eq!(
            view["next_action"]["command"],
            "shield --project /acme setup"
        );
        assert_eq!(view["next_action"]["actor"], "operator");

        for (after, repaired) in [(waiting(), false), (status(Value::Null), true)] {
            let mut reads = [waiting(), after.clone()].into_iter();
            let mut setups = 0;
            let result = reconcile(
                false,
                || reads.next(),
                || {
                    setups += 1;
                    Some(Report::new(Outcome::Configured))
                },
            );
            assert_eq!(result, Some((after, repaired)));
            assert_eq!(setups, 1);
        }

        // A retry that finds the folder no longer working reports that.
        let refused = Report {
            error: Some(("invalid-review".into(), "Acme hooks changed".into())),
            ..Report::new(Outcome::SetupRequired)
        };
        for newer in [refused, unavailable("shield setup took too long")] {
            let result = reconcile(false, || Some(waiting()), || Some(newer.clone()));
            assert_eq!(result, Some((newer, false)));
        }
    }

    /// Shield can't look for advisories before it has compiled the policy, so
    /// an unchecked folder isn't settled. Setup compiles it.
    #[test]
    fn unchecked_advisories_run_setup_without_claiming_a_repair() {
        let status = |availability: &str| {
            status_report(
                &json!({"enforcement":"enabled","repair_needed":false,
                    "policy_files":{"digest":"sha256:acme"},
                    "coverage":{"policy_inspection":{"availability":availability}}}),
                Path::new("/acme"),
            )
        };
        let mut reads = [status("unchecked"), status("current")].into_iter();
        let mut setups = 0;
        let result = reconcile(
            false,
            || reads.next(),
            || {
                setups += 1;
                Some(Report::new(Outcome::Configured))
            },
        );
        assert_eq!(result, Some((status("current"), false)));
        assert_eq!(setups, 1);

        // Losing sight of an advisory doesn't settle it.
        let mut waiting = status("current");
        waiting.advisories = vec!["Acme rules are not published.".into()];
        let mut reads = [waiting, status("unchecked")].into_iter();
        let configured = || Some(Report::new(Outcome::Configured));
        let result = reconcile(false, || reads.next(), configured);
        assert_eq!(result, Some((status("unchecked"), false)));
    }

    #[test]
    fn a_setup_that_cannot_repair_keeps_the_status_that_asked_for_it() {
        let root = Path::new("/acme");
        let status = json!({"policy_files":{"error":"Locked Acme pack is missing","code":"missing_pack"},
            "next":{"server":"shield","tool":"pack_restore","project":root,"arguments":{},"argv":["--project","/acme","pack","restore"]}});
        let mut refused = Report::new(Outcome::SetupRequired);
        refused.error = Some(("invalid-review".into(), "JSON is read-only".into()));
        let (report, repaired) = reconcile(
            false,
            || Some(status_report(&status, root)),
            || Some(refused),
        )
        .unwrap();
        assert!(!repaired);
        let view = report.view(root);
        assert_eq!(view["status"], "setup_required");
        assert_eq!(view["error"]["code"], "missing_pack");
        assert_eq!(view["setup_error"]["code"], "invalid-review");
        assert_eq!(view["next_action"]["tool"], "pack_restore");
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
        assert!(
            run_status(&replies, folder.path(), STATUS_LIMIT).is_ok_and(|status| working(&status))
        );
        let fails = script(folder.path(), "fails", r#"echo '{"data":{}}'; exit 1"#);
        let reason = |program: &Path| {
            let report = run_status(program, folder.path(), STATUS_LIMIT).unwrap_err();
            assert_eq!(report.outcome, Outcome::Unavailable);
            report.error.unwrap().1
        };
        assert_eq!(reason(&fails), "shield status failed");
        let refuses = script(
            folder.path(),
            "refuses",
            r#"echo '{"error":{"code":"missing_pack","message":"Acme pack is missing"}}'; exit 1"#,
        );
        assert_eq!(reason(&refuses), "Acme pack is missing");
        assert_eq!(
            reason(&folder.path().join("absent")),
            "Hub couldn't start shield"
        );
        let prose = script(folder.path(), "prose", "echo enforcement enabled");
        assert_eq!(
            reason(&prose),
            "shield status returned no JSON Hub can read"
        );

        // A hung Shield is stopped at the limit, and a child that keeps the
        // output pipe open after Shield exits doesn't extend the wait.
        let hangs = script(folder.path(), "hangs", "exec sleep 30");
        let started = Instant::now();
        let status = [OsStr::new("--json"), OsStr::new("status")];
        assert_eq!(
            run(&hangs, &status, folder.path(), Duration::from_millis(200)).ok(),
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
            run(&lingers, &status, folder.path(), Duration::from_millis(300)).ok(),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!survived.exists(), "the probe's descendant outlived it");
    }

    /// A launch needs Shield's answer, so running out of time refuses it. The
    /// step is another start, not a repair.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_launch_shield_was_too_slow_for_can_be_retried_as_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let hangs = script(folder.path(), "hangs", "exec sleep 30");
        let limit = Duration::from_millis(200);
        let report = run_status(&hangs, folder.path(), limit).unwrap_err();
        let error = not_ready(&report, folder.path());
        assert_eq!(error.code, "agent_shield_not_ready");
        assert_eq!(
            error.message,
            "Agent not started. Shield didn't answer in time. Try again."
        );
        let retry = json!({"actor":"agent","action":"retry"});
        assert_eq!(error.context["next"], retry);
        assert_eq!(error.context["shield"]["error"]["code"], "shield_timeout");

        // Any other reason keeps the step that settles it.
        let error = not_ready(&unavailable("shield status failed"), folder.path());
        assert_eq!(error.context["next"]["actor"], "operator");
        assert!(error.message.ends_with(" doctor"), "{error}");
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
            let report = run_reported_setup(&shield, root, STATUS_LIMIT);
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
    fn a_foreign_or_contradictory_status_cannot_authorize_launch_or_repair() {
        let root = Path::new("/acme");
        let foreign = json!({"project_root":"/other","enforcement":"enabled","repair_needed":false,
            "policy_files":{"digest":"sha256:loaded"}});
        let report = status_report(&foreign, root).view(root);
        assert_eq!(report["error"]["code"], "shield_project_mismatch");
        assert_eq!(report["next_action"]["project"], json!(root));
        assert_eq!(report["next_action"]["tool"], "doctor");
        let mut status = json!({"enforcement":"disabled","policy_files":{"digest":"sha256:loaded"},
            "enforcement_evidence":{"saved_policy":"enabled","published_hooks":"configured"}});
        assert!(!working(&status));
        status["enforcement"] = json!("enabled");
        status["coverage"]["repair_needed"] = json!("unknown");
        assert!(!working(&status));
        status["coverage"]["repair_needed"] = json!(false);
        assert!(working(&status));
        status["policy_files"]["digest"] = json!("");
        assert!(!working(&status));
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
    fn preserves_the_hub_target_in_shields_registration_repair() {
        let root = Path::new("/acme");
        let mut status = json!({"next":{"server":"shield","tool":"mcp_setup","project":root,
            "arguments":{"agents":["hub"]},"argv":["--project","/acme","mcp","setup","--agent","hub"]}});
        let step = recovery(&status, root).unwrap();
        assert!(
            step["command"]
                .as_str()
                .unwrap()
                .ends_with("mcp setup --agent hub")
        );
        status["next"]["argv"][5] = json!("other");
        assert!(recovery(&status, root).is_none());
        let mut hooks = json!({"next":{"server":"hub","tool":"setup","project":root,
            "arguments":{"project":root,"agents":["claude"],"servers":["shield"],"repair_hooks":true},
            "argv":["--project","/acme","setup","--repair-hooks","--server","shield","--agent","claude"]}});
        assert_eq!(
            recovery(&hooks, root).unwrap()["arguments"],
            hooks["next"]["arguments"]
        );
        hooks["next"]["argv"]
            .as_array_mut()
            .unwrap()
            .push(json!("--yes"));
        assert!(recovery(&hooks, root).is_none());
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
