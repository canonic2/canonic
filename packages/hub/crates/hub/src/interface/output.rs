//! Human terminal output: results in words, copyable `project#name` addresses,
//! a two-space indent with a nine-cell label column, color only on a terminal
//! with ASCII fallbacks, and the confirmation prompt for destructive requests.
//! `--json` output never passes through this module.

use crate::interface::cli::WorkspaceCommand;
use crate::interface::cli::{
    Command, GatewayCommand, ManagerCommand, OperationCommand, ProcessCommand,
};
use canonic_tui_kit::output::Role;
use serde_json::Value;
use std::{collections::BTreeMap, fmt::Write as _, io::IsTerminal};

mod configuration;
mod reports;
mod workspace;
pub(crate) use crate::interface::output::configuration::render as config;
pub(crate) use reports::status as report_status;
pub(crate) use workspace::Style;
use workspace::{
    address, and_list, creation_base_details, deleted_resources, detail, endpoints, instance_notes,
    list, project_status, records, repositories, secret_details, text, urls, workspace_show,
};

impl Style {
    /// Color only on a terminal; `NO_COLOR` or `TERM=dumb` also select ASCII symbols.
    pub(crate) fn detect() -> Self {
        let plain = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
            || std::env::var("TERM").is_ok_and(|term| term == "dumb");
        Self {
            profile: (!plain && std::io::stdout().is_terminal())
                .then(canonic_tui_kit::runtime::profile::detect),
            unicode: !plain,
        }
    }

    /// Text without color, for confirmation messages and tests.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) const fn plain(unicode: bool) -> Self {
        Self {
            profile: None,
            unicode,
        }
    }
}

pub(crate) fn is_logs(command: &Command) -> bool {
    matches!(
        command,
        Command::Process {
            command: ProcessCommand::Logs { .. }
        }
    )
}

/// One page of raw log bytes, or an older tail's text.
fn log_text(data: &Value) -> String {
    data["bytes"]
        .as_str()
        .and_then(|bytes| crate::workspaces::base64::decode(bytes).ok())
        .map_or_else(
            || text(&data["text"]).to_owned(),
            |bytes| String::from_utf8_lossy(&bytes).into_owned(),
        )
}

/// The next-page command for `process logs`, which goes to standard error so
/// redirected output holds only log bytes.
pub(crate) fn log_continuation(command: &Command, data: &Value) -> Option<String> {
    let cursor = data["next_cursor"].as_str().filter(|_| is_logs(command))?;
    Some(format!(
        "Next: {}",
        crate::features::pagination::next_command(std::env::args().skip(1), cursor)
    ))
}

/// Include a concrete terminal handoff even when creation used the CLI fallback.
pub(crate) fn render_result(
    cli: &crate::interface::cli::Cli,
    command: &Command,
    data: &Value,
    style: Style,
) -> (String, u8) {
    let (mut output, code) = render(command, data, style);
    if data["confirmation_required"] == true
        && let Some(workspace) = data["workspace_id"].as_str()
        && let Some(details) = cleanup_command(cli, command, &[workspace], true)
    {
        let _ = write!(output, "\nDetails: {details}");
        if !interactive()
            && let Some(digest) = data["digest"].as_str()
            && let Some(apply) = cleanup_command(cli, command, &[workspace], false)
        {
            let _ = write!(output, "\nApply: {apply} --confirm {}", shell_quote(digest));
        }
    }
    if let Some(cursor) = data["next_cursor"]
        .as_str()
        .filter(|_| !matches!(command, Command::Docs { .. }) && !is_logs(command))
    {
        output.push_str("\nNext: ");
        output.push_str(&crate::features::pagination::next_command(
            std::env::args().skip(1),
            cursor,
        ));
    }
    if let Command::Workspace {
        command:
            WorkspaceCommand::Create {
                shell: false,
                command,
                ..
            },
    } = command
        && command.is_empty()
        && data["operation"]["phase"] == "succeeded"
        && let Some(address) = data["workspace"]["address"].as_str()
    {
        // A discovered project is selected again from this terminal's directory.
        let mut launch = String::from("hub");
        if cli.root_explicit {
            let Ok(project) = crate::workspaces::project::locate(&cli.root, true) else {
                return (output, code);
            };
            launch.push_str(" --project ");
            launch.push_str(&shell_argument(&project.root.to_string_lossy()));
        }
        launch.push_str(" -w ");
        launch.push_str(&shell_argument(address));
        output.push_str("\n\nStart a new agent session in this checkout:\n");
        detail(&mut output, "Claude", &format!("{launch} -- claude"));
        detail(&mut output, "Codex", &format!("{launch} -- codex"));
        output.truncate(output.trim_end().len());
    }
    (output, code)
}

fn shell_argument(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Shortens a path under the home directory to `~/...`.
fn home(path: &str) -> String {
    std::env::var("HOME")
        .ok()
        .filter(|home| !home.is_empty() && path.starts_with(home.as_str()))
        .map_or_else(
            || path.to_owned(),
            |home| format!("~{}", &path[home.len()..]),
        )
}

pub(crate) fn restart_summary(result: &Value) -> String {
    let operation = &result["operation"];
    let id = text(&operation["id"]);
    let target = text(&result["target"]);
    match text(&operation["phase"]) {
        "succeeded" => format!("Restarted {target}"),
        "accepted" | "effect_pending" => {
            let summary = if result["wait_error"]["code"] == "restart_wait_timeout" {
                "Restart pending after wait timed out"
            } else if result["observation"] == "offline" || result["wait_error"].is_object() {
                "Restart outcome unavailable"
            } else {
                "Restart pending"
            };
            format!("{summary} for {target}\nInspect with hub operation show {id}")
        }
        phase => {
            let detail = operation["detail"].as_str().unwrap_or(phase);
            format!("Restart of {target} ended with {detail}\nInspect with hub operation show {id}")
        }
    }
}

/// Renders a workspace command's result and its exit status.
pub(crate) fn render(command: &Command, data: &Value, style: Style) -> (String, u8) {
    if data["batch"] == true {
        return crate::interface::batch::render(data);
    }
    let (mut output, code) = render_body(command, data, style);
    if let Some(summary) = crate::checkout::preparation::view::summary(data) {
        output = format!("{summary}\n{output}");
    }
    if let Some(diagnostics) = data["diagnostics"].as_array() {
        for diagnostic in diagnostics {
            let _ = write!(
                output,
                "\nWarning: {} at {}. {}",
                text(&diagnostic["code"]),
                text(&diagnostic["path"]),
                diagnostic_action(diagnostic)
            );
        }
    }
    for workspace in data["workspaces"].as_array().into_iter().flatten() {
        for diagnostic in workspace["diagnostics"].as_array().into_iter().flatten() {
            let _ = write!(
                output,
                "\nWarning: {}: {} ({}).",
                address(workspace),
                text(&diagnostic["assessment"]),
                text(&diagnostic["path"])
            );
        }
    }
    (output, code)
}

fn diagnostic_action(diagnostic: &Value) -> &str {
    diagnostic["next_actions"][0]["command"]
        .as_str()
        .or_else(|| diagnostic["next_actions"][0]["message"].as_str())
        .unwrap_or("Inspect with hub doctor.")
}

#[expect(
    clippy::too_many_lines,
    reason = "An exhaustive dispatch pairs each command's presentation with its exit status"
)]
fn render_body(command: &Command, data: &Value, style: Style) -> (String, u8) {
    match command {
        Command::Plugin { .. } => (
            crate::features::plugins::render(data),
            u8::try_from(data["exit_status"].as_u64().unwrap_or(0)).unwrap_or(1),
        ),
        Command::Planning(_)
        | Command::Agent {
            command: crate::features::agents::api::Command::Report { .. },
        } => (crate::features::task::presentation::render(data), 0),
        Command::Agent {
            command: crate::features::agents::api::Command::Read { .. },
        } => (
            crate::features::agents::presentation::terminal_read(data),
            0,
        ),
        Command::Agent { .. } => (crate::features::agents::presentation::render(data), 0),
        Command::Operation { .. } if data["operation"]["agent_id"].is_string() => {
            (crate::features::agents::presentation::operation(data), 0)
        }
        Command::Operation { .. } if data["operation"]["runtime_command"] == "restart_target" => (
            restart_summary(data),
            u8::from(matches!(
                data["operation"]["phase"].as_str(),
                Some("cancelled" | "failed" | "recovery_required")
            )),
        ),
        Command::Report { command } => reports::render(command, data, style),
        Command::Setup(_) => (config(data), 0),
        Command::Update { .. } => (canonic_cli_update::human(data), 0),
        Command::Mcp {
            command: crate::interface::cli::McpCommand::Catalog { .. },
        } => (crate::integrations::agent_config::catalog::human(data), 0),
        Command::Mcp { .. } => (crate::integrations::agent_setup::human(data), 0),
        Command::Workspace {
            command: WorkspaceCommand::List { removed, .. },
        } => (list(data, *removed, style), 0),
        Command::Status => (project_status(data, style), 0),
        Command::Docs { command } => {
            let (tool, arguments) = command.tool();
            (
                canonic_mcp_kit::docs::human(
                    &format!("hub docs {}", tool.trim_start_matches("docs_")),
                    &arguments,
                    data,
                ),
                0,
            )
        }
        Command::Workspace {
            command: WorkspaceCommand::Show { .. },
        } => (workspace_show(data, style), 0),
        Command::Workspace {
            command: WorkspaceCommand::Remove { dry_run: true, .. },
        } => (
            serde_json::to_string_pretty(data).expect("assessment serialization"),
            0,
        ),
        Command::Process {
            command: ProcessCommand::Url { .. },
        } => (urls(data, style), 0),
        Command::Process {
            command: ProcessCommand::Stats { .. },
        } => (stats(data), 0),
        Command::Process {
            command: ProcessCommand::Forget { execution, .. },
        } => (
            if data["forgotten"] == true {
                format!("Released execution {execution}. Receipts are retained.")
            } else {
                format!(
                    "{}\n\nAfter handling the leftovers, confirm with hub process forget {} --confirm {}",
                    config(data),
                    shell_quote(execution),
                    text(&data["digest"])
                )
            },
            0,
        ),
        _ if is_logs(command) => (log_text(data), 0),
        Command::Process {
            command: ProcessCommand::Stop { .. },
        } if data.get("stop_outcome").is_some() => {
            let outcome = text(&data["stop_outcome"]);
            let target = data["execution_id"]
                .as_str()
                .or_else(|| data["execution"]["id"].as_str())
                .or_else(|| data["address"].as_str())
                .or_else(|| data["workspace_id"].as_str())
                .unwrap_or("execution");
            (
                format!(
                    "{} {target}",
                    match outcome {
                        "stopped" => "Stopped",
                        "recovery_required" => "Cleanup is blocked for",
                        _ => "Stop requested for",
                    }
                ),
                u8::from(outcome == "recovery_required"),
            )
        }
        Command::Doctor { .. } => (doctor(data, style), 0),
        Command::Lint(_) => lint(data, style),
        Command::Process {
            command: ProcessCommand::List { .. },
        }
        | Command::Operation {
            command: OperationCommand::List { .. },
        }
        | Command::Manager {
            command: ManagerCommand::Blocker { .. },
        } => (records(data, style), 0),
        Command::Manager { command } => (manager(command, data, style), 0),
        Command::Process {
            command: ProcessCommand::Gateway { command },
        } => (gateway(command, data, style), 0),
        Command::Workspace {
            command: WorkspaceCommand::Remove { .. } | WorkspaceCommand::DataReset { .. },
        } if data["confirmation_required"] == true => (cleanup_review(command, data, style), 0),
        Command::Workspace {
            command: WorkspaceCommand::Remove { .. },
        } if data["closing"] == true => (closing(data, style), 0),
        Command::Workspace {
            command: WorkspaceCommand::Remove { .. },
        } if data["operation"]["cleanup"]["kind"] == "cleanup" => {
            cleanup_result(command, data, style)
        }
        Command::Hook { .. }
        | Command::Workspace {
            command: WorkspaceCommand::Create { .. } | WorkspaceCommand::Prepare { .. },
        } if data["cancelled_by_user"] == true => ("Nothing was changed.".into(), 0),
        _ if data["cancelled_by_user"] == true => ("Nothing was deleted.".into(), 0),
        _ if data["execution"].is_object() => execution(data, style),
        _ if data.get("operation").is_some() => operation(command, data, style),
        _ => (
            serde_json::to_string_pretty(data).expect("serializing a JSON value cannot fail"),
            0,
        ),
    }
}

fn lint(data: &Value, style: Style) -> (String, u8) {
    let passed = data["passed"].as_bool().unwrap_or(false);
    let summary = &data["summary"];
    let files = summary["files_scanned"].as_u64().unwrap_or(0);
    let errors = summary["errors"].as_u64().unwrap_or(0);
    let warnings = summary["warnings"].as_u64().unwrap_or(0);
    let agents: Vec<&str> = data["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();

    let (badge, role) = if !passed {
        (style.fail(), Role::Error)
    } else if warnings > 0 {
        (style.dot(), Role::Warning)
    } else {
        (style.ok(), Role::Success)
    };

    let mut out = format!(
        "{} Lint {} ({files} files, {errors} errors, {warnings} warnings",
        style.paint(role, badge),
        if passed { "passed" } else { "failed" }
    );
    if !agents.is_empty() {
        let _ = write!(out, "; agents: {}", agents.join(", "));
    }
    out.push(')');

    if summary["truncated"] == true {
        out.push_str("\n  note: discovery reached the maximum file limit; narrow with --path");
    }

    if let Some(findings) = data["findings"].as_array() {
        for finding in findings {
            let severity = text(&finding["severity"]);
            let sev_role = match severity {
                "error" => Role::Error,
                "warning" => Role::Warning,
                _ => Role::Muted,
            };
            let code = text(&finding["code"]);
            let path = crate::escape_controls(text(&finding["path"]));
            let message = crate::escape_controls(text(&finding["message"]));
            let location = if let Some(line) = finding["line"].as_u64() {
                format!("{path}:{line}")
            } else {
                path
            };
            let agent_tag = finding["agent"]
                .as_str()
                .map_or_else(String::new, |agent| format!(" [{agent}]"));
            let _ = write!(
                out,
                "\n  {}  {}{agent_tag}  {location}\n           {message}",
                style.paint(sev_role, &format!("{severity:<7}")),
                style.paint(Role::Muted, code),
            );
        }
    }

    (out, u8::from(!passed))
}

fn stats(data: &Value) -> String {
    let mut out = String::from("SERVICE  CPU  MEMORY / LIMIT  PIDS\n");
    for (service, row) in data["containers"].as_object().into_iter().flatten() {
        let _ = writeln!(
            out,
            "{service}  {}  {}  {}",
            text(&row["cpu_percent"]),
            text(&row["memory"]),
            text(&row["pids"])
        );
    }
    for id in data["missing"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "{}: no stats returned (container may be stopped)",
            text(id)
        );
    }
    out.trim_end().into()
}

fn execution(data: &Value, style: Style) -> (String, u8) {
    let execution = &data["execution"];
    let phase = text(&execution["phase"]);
    let mut out = format!(
        "Execution {}  {}\n",
        text(&execution["id"]),
        style.state(phase)
    );
    detail(&mut out, "workspace", text(&execution["workspace_id"]));
    detail(
        &mut out,
        "owner",
        if execution["detached"] == true {
            "detached"
        } else {
            "foreground"
        },
    );
    detail(
        &mut out,
        "startup",
        &format!(
            "{}  {}",
            text(&data["startup_operation_id"]),
            style.state(text(&data["operation"]["phase"]))
        ),
    );
    for instance in data["instances"].as_array().into_iter().flatten() {
        let reuse = if instance["reused"] == true {
            "  shared"
        } else {
            ""
        };
        detail(
            &mut out,
            "instance",
            &format!(
                "{}  {}  {}{reuse}",
                text(&instance["target"]),
                text(&instance["id"]),
                style.state(text(&instance["phase"]))
            ),
        );
        for waiting in instance["waiting_for"].as_array().into_iter().flatten() {
            detail(
                &mut out,
                "waiting",
                &format!(
                    "{} {} ({})",
                    text(&waiting["target"]),
                    text(&waiting["condition"]),
                    text(&waiting["generation_id"])
                ),
            );
        }
        secret_details(&mut out, instance);
        instance_notes(&mut out, instance);
    }
    if let Some(failure) = execution["failure"].as_str() {
        detail(&mut out, "failure", failure);
    }
    if let Some(message) = data["failure_diagnostic"]["message"].as_str() {
        detail(&mut out, "detail", message);
    }
    if let Some(command) = data["failure_diagnostic"]["next"]["command"].as_str() {
        detail(&mut out, "next", command);
    }
    (
        out.trim_end().to_owned(),
        u8::from(matches!(phase, "failed" | "recovery_required")),
    )
}

/// A `remove` run from inside the workspace: what stopped now and what happens
/// when the session exits.
fn closing(data: &Value, style: Style) -> String {
    let target = text(&data["address"]);
    let target = if target.is_empty() {
        text(&data["workspace"])
    } else {
        target
    };
    let mut out = format!(
        "{} closing {}\n",
        style.paint(Role::Success, style.ok()),
        style.paint(Role::Heading, target)
    );
    let stopped = data["stopped_executions"].as_array().map_or(0, Vec::len);
    if stopped > 0 {
        let outcome = text(&data["stop_outcome"]);
        detail(
            &mut out,
            "stopped",
            &format!(
                "{stopped} {} ({outcome})",
                if stopped == 1 {
                    "execution"
                } else {
                    "executions"
                }
            ),
        );
    }
    let effect = match deleted_resources(data).as_slice() {
        [] => "removes the workspace and keeps its checkout, branches and data".to_owned(),
        deleted => format!(
            "removes the workspace and deletes its {}",
            and_list(deleted)
        ),
    };
    if data["signal_errors"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        let _ = write!(
            out,
            "{} Closure accepted, but signaling the session failed. Hub waits for it to exit before it {effect}; inspect status for the outcome.",
            style.arrow()
        );
    } else if data["ends_session"] == true {
        let _ = write!(
            out,
            "{} This session is ending now; Hub then {effect}.",
            style.arrow()
        );
    } else {
        let _ = write!(
            out,
            "{} Automatic graceful agent exit is unavailable. Hub waits for this session to exit, then {effect}. No removal retry is needed.",
            style.arrow()
        );
    }
    out
}

fn forgotten(data: &Value, style: Style) -> String {
    let mut out = format!(
        "{} forgot {}",
        style.paint(Role::Success, style.ok()),
        style.paint(Role::Heading, text(&data["address"]))
    );
    if data["data_root_kept"] == true {
        let _ = write!(
            out,
            "\n{} Hub's records were kept at {}",
            style.paint(Role::Warning, "!"),
            text(&data["data_root"])
        );
    }
    out
}

/// The verb for a command's completed operation.
fn verb(command: &Command, data: &Value) -> &'static str {
    match command {
        Command::Workspace {
            command: WorkspaceCommand::Attach { .. },
        } => "attached",
        Command::Workspace {
            command: WorkspaceCommand::Create { .. },
        } => "created",
        Command::Process {
            command: ProcessCommand::Stop { .. },
        } => "stopped",
        Command::Workspace {
            command: WorkspaceCommand::Remove { .. },
        } if data["workspace"]["removal"]["checkout"] == "deleted" => "removed checkout of",
        Command::Workspace {
            command: WorkspaceCommand::Remove { .. },
        } => "removed",
        Command::Workspace {
            command: WorkspaceCommand::DataReset { .. },
        } => "reset data of",
        Command::Operation {
            command: OperationCommand::Cancel { .. },
        } => "requested cancellation of",
        _ => "finished",
    }
}

/// A summary of copied checkout paths, then each match that was not copied.
fn copies(out: &mut String, workspace: &Value) {
    let Some(copies) = workspace["copies"]
        .as_array()
        .filter(|copies| !copies.is_empty())
    else {
        return;
    };
    // A path several patterns match is one copy with one outcome, so the
    // summary counts and lists it once; the JSON keeps every pattern's row.
    let mut seen = std::collections::BTreeSet::new();
    let copies: Vec<_> = copies
        .iter()
        .filter(|copy| copy["path"].as_str().is_none_or(|path| seen.insert(path)))
        .collect();
    let placed = |copy: &&&Value| matches!(copy["outcome"].as_str(), Some("cloned" | "copied"));
    let done = copies.iter().filter(placed).count();
    let cloned = copies
        .iter()
        .filter(|copy| copy["outcome"] == "cloned")
        .count();
    let note = if cloned > 0 {
        format!(" ({cloned} cloned)")
    } else {
        String::new()
    };
    detail(
        out,
        "copied",
        &format!("{done} of {} paths{note}", copies.len()),
    );
    // Every copied path carries the same note about its source's revision,
    // except the dependency folders the summary already names.
    if let Some(message) = copies
        .iter()
        .filter(placed)
        .filter_map(|copy| copy["message"].as_str())
        .find(|message| !message.starts_with(crate::checkout::copy_coordination::INSTALL_NEEDED))
    {
        detail(out, "warning", &format!("copied paths {message}"));
    }
    for copy in copies.iter().filter(|copy| !placed(copy)) {
        let path = copy["path"]
            .as_str()
            .unwrap_or_else(|| text(&copy["pattern"]));
        let reason = text(&copy["outcome"]).replace('_', " ");
        let message = copy["message"]
            .as_str()
            .map_or_default(|message| format!(": {message}"));
        detail(out, "", &format!("{path}: {reason}{message}"));
    }
}

fn operation(command: &Command, data: &Value, style: Style) -> (String, u8) {
    let workspace = &data["workspace"];
    let name = address(workspace);
    let phase = text(&data["operation"]["phase"]);
    let target = style.paint(Role::Accent, &name);
    let mut out = String::new();
    let code = match phase {
        "succeeded" => {
            let _ = writeln!(
                out,
                "{} {} {target}",
                style.paint(Role::Success, style.ok()),
                verb(command, data)
            );
            root_workspace(&mut out, data);
            registration_details(&mut out, command, data, style);
            left_behind(&mut out, data, style);
            0
        }
        "cancelled" => {
            let _ = writeln!(
                out,
                "{} cancelled {target}",
                style.paint(Role::Warning, "!")
            );
            root_workspace(&mut out, data);
            0
        }
        "failed" | "recovery_required" => {
            let reason = data["operation"]["detail"].as_str().unwrap_or(phase);
            let _ = writeln!(
                out,
                "{} {target} {} {}",
                style.paint(Role::Error, style.fail()),
                style.state(phase),
                style.paint(Role::Muted, &format!("({reason})"))
            );
            root_workspace(&mut out, data);
            if let Some(message) = data["operation"]["message"].as_str() {
                detail(&mut out, "failure", &style.paint(Role::Error, message));
            }
            if workspace.get("runtime").is_some_and(Value::is_object) {
                endpoints(&mut out, workspace, style);
            }
            recovery_details(&mut out, &data["recovery"]);
            let next = workspace["retry_command"]
                .as_str()
                .map_or_else(|| format!("hub workspace show -w {name}"), str::to_owned);
            let _ = writeln!(
                out,
                "{} {}",
                style.arrow(),
                style.paint(Role::Accent, &next)
            );
            1
        }
        _ => {
            let note = if data["detached"] == true {
                "stopped waiting; still"
            } else {
                "still"
            };
            let _ = writeln!(
                out,
                "{} {note} {} {target}",
                style.arrow(),
                phase.replace('_', " ")
            );
            root_workspace(&mut out, data);
            let _ = writeln!(
                out,
                "{} {}",
                style.arrow(),
                style.paint(Role::Accent, &format!("hub workspace show -w {name}"))
            );
            0
        }
    };
    if !matches!(phase, "failed" | "recovery_required")
        && matches!(
            data["recovery"]["status"].as_str(),
            Some("blocked" | "recovery_failed")
        )
    {
        recovery_details(&mut out, &data["recovery"]);
    }
    recovery_activity(&mut out, data);
    (out.trim_end().to_owned(), code)
}

/// The checkout folder a removal could not fully delete, because a process
/// still running in it kept writing; the removal itself succeeded.
fn left_behind(out: &mut String, data: &Value, style: Style) {
    for result in data["operation"]["cleanup"]["results"]
        .as_object()
        .into_iter()
        .flat_map(|results| results.values())
    {
        let left = &result["remaining"];
        if !left.is_object() {
            continue;
        }
        let names: Vec<&str> = left["names"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        detail(
            out,
            "left behind",
            &style.paint(
                Role::Warning,
                &format!(
                    "{} ({} entries, such as {}), usually because a process still running there \
                     keeps writing; delete it once that process exits",
                    text(&left["path"]),
                    left["entries"],
                    names.join(", ")
                ),
            ),
        );
    }
}

/// What a finished creation or attachment adds to its outcome.
fn registration_details(out: &mut String, command: &Command, data: &Value, style: Style) {
    let Command::Workspace { command } = command else {
        return;
    };
    match command {
        WorkspaceCommand::Create { .. } => creation_details(out, &data["workspace"], style),
        WorkspaceCommand::Attach { .. } => {
            if let Some(step) = crate::checkout::preparation::view::shield_step(data) {
                let _ = writeln!(out, "{step}");
            }
        }
        _ => {}
    }
}

fn creation_details(out: &mut String, workspace: &Value, style: Style) {
    creation_base_details(out, workspace);
    if workspace.get("runtime").is_some_and(Value::is_object) {
        endpoints(out, workspace, style);
    } else {
        detail(out, "checkout", &home(text(&workspace["checkout"]["path"])));
    }
    repositories(out, workspace);
    copies(out, workspace);
}

fn root_workspace(out: &mut String, data: &Value) {
    if let Some(root) = data.get("root_workspace") {
        let outcome = text(&root["outcome"]);
        let id = root["workspace_id"].as_str().unwrap_or("none");
        detail(out, "root workspace", &format!("{outcome} ({id})"));
    }
}

/// A preview that shows an already confirmed removal still unfinished.
fn unfinished_removal(out: &mut String, data: &Value) {
    if let Some(pending) = data["pending_operation"].as_str() {
        detail(
            out,
            "unfinished",
            &format!("removal {pending} was already confirmed; confirming again continues it"),
        );
    }
}

pub(crate) fn cleanup_review(command: &Command, data: &Value, style: Style) -> String {
    let reset = matches!(
        command,
        Command::Workspace {
            command: WorkspaceCommand::DataReset { .. }
        }
    );
    let title = if reset {
        "data reset"
    } else {
        "remove workspace"
    };
    let mut out = format!(
        "{}  {}\n",
        style.paint(Role::Heading, title),
        style.paint(
            Role::Accent,
            &crate::escape_controls(text(&data["address"]))
        )
    );
    unfinished_removal(&mut out, data);
    let targets = &data["targets"];
    let (deletes, keeps) = cleanup_resources(data, reset);
    if !deletes.is_empty() {
        detail(&mut out, "delete", &deletes.join(", "));
    }
    if !keeps.is_empty() {
        detail(&mut out, "keeps", &keeps.join(", "));
    }
    let next = &data["next_actions"][0];
    if let Some(command) = next["command"].as_str() {
        let kept = if next["arguments"]["remove_branch"] == true {
            "checkout and its branches"
        } else {
            "checkout"
        };
        detail(
            &mut out,
            "after",
            &format!("to delete the kept {kept} too, run {command}"),
        );
    }
    if targets["checkout"]["discard_changes"] == true {
        let warning = targets["checkout"]["changes"]["count"]
            .as_u64()
            .map_or_else(
                || "Uncommitted changes will be permanently lost.".to_owned(),
                |count| format!("Uncommitted changes will be permanently lost ({count} paths)."),
            );
        detail(&mut out, "warning", &warning);
    }
    if let Some(count) = targets["checkout"]["unassigned_count"]
        .as_u64()
        .filter(|count| *count > 0)
    {
        detail(
            &mut out,
            "warning",
            &format!(
                "{count} paths outside repository ownership will be deleted with the checkout."
            ),
        );
    }
    checkout_users(&mut out, &data["checkout_users"]);
    unreadable_task_warning(&mut out, &data["agent_usage"]);
    if let Some(hooks) = data["hooks"]["before_remove"]
        .as_array()
        .filter(|hooks| !hooks.is_empty())
    {
        detail(
            &mut out,
            "hooks",
            &format!(
                "Runs {} configured before-remove hooks. Inspect details for the commands.",
                hooks.len()
            ),
        );
    }
    if data["ends_session"] == true {
        detail(
            &mut out,
            "session",
            "ends now; Hub then removes the workspace",
        );
    } else if data["closes_after_session"] == true {
        detail(
            &mut out,
            "session",
            "keeps running; Hub removes the workspace when it exits",
        );
    }
    if data["stops_running_work"] == true {
        detail(
            &mut out,
            "running work",
            "confirming stops the workspace's services and commands first",
        );
    }
    out.trim_end().to_owned()
}

/// Warning text when a workspace's committed task could not be read during
/// removal planning, shared by single-workspace and batch reviews.
pub(crate) fn unreadable_task_message(agent_usage: &Value) -> Option<String> {
    let unreadable = agent_usage["observations"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| entry["task_unreadable"] == true)?;
    let check = unreadable["check"]
        .as_str()
        .or_else(|| unreadable["reason"].as_str())
        .unwrap_or("corrupt_state");
    Some(format!(
        "Committed task record could not be read ({check}); verify no agent is using this checkout before deleting."
    ))
}

/// Warns when the workspace's committed task could not be read during removal
/// planning, so agent usage could not be verified automatically.
fn unreadable_task_warning(out: &mut String, agent_usage: &Value) {
    if let Some(message) = unreadable_task_message(agent_usage) {
        detail(out, "warning", &message);
    }
}

/// The processes working in a checkout that is about to be deleted.
fn checkout_users(out: &mut String, users: &Value) {
    let Some(processes) = users["processes"].as_array() else {
        return;
    };
    let named: Vec<_> = processes
        .iter()
        .map(|process| {
            format!(
                "{} (pid {})",
                crate::escape_controls(text(&process["name"])),
                process["pid"]
            )
        })
        .collect();
    let more = users["count"]
        .as_u64()
        .and_then(|count| count.checked_sub(named.len() as u64))
        .filter(|more| *more > 0)
        .map_or_default(|more| format!(" and {more} more"));
    detail(
        out,
        "warning",
        &format!(
            "In use as a working directory by {}{more}. {}",
            named.join(", "),
            text(&users["recovery"])
        ),
    );
}

/// Count inventory categories and name branches, without putting individual
/// paths into the review.
fn cleanup_resources(data: &Value, reset: bool) -> (Vec<String>, Vec<String>) {
    let targets = &data["targets"];
    let mut deletes = Vec::new();
    if !reset {
        deletes.push("workspace registration".to_owned());
    }
    if let Some(checkout) = targets.get("checkout") {
        deletes.push(if checkout["present"] == false {
            "checkout registration (folder already absent)".into()
        } else {
            "checkout folder, including ignored files".into()
        });
    }
    let entries = ["data", "config", "cache", "temporary"]
        .iter()
        .filter_map(|kind| targets[kind]["entries"].as_u64())
        .reduce(u64::saturating_add);
    if let Some(entries) = entries {
        deletes.push(format!(
            "workspace data ({entries} {})",
            if entries == 1 { "entry" } else { "entries" }
        ));
    }
    let volumes = targets["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|volume| volume["state"] == "present")
        .count();
    if volumes != 0 {
        deletes.push(format!(
            "{volumes} owned {}",
            if volumes == 1 { "volume" } else { "volumes" }
        ));
    }
    let unobserved = targets["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|volume| volume["state"] == "unobserved")
        .count();
    if unobserved != 0 {
        deletes.push(format!(
            "{unobserved} owned {} if Docker answers; Docker is unreachable now, so a failed deletion keeps {} for a repeated removal",
            if unobserved == 1 { "volume" } else { "volumes" },
            if unobserved == 1 { "it" } else { "them" }
        ));
    }
    let (kept_branches, deleted_branches): (Vec<_>, Vec<_>) = targets["branches"]
        .as_array()
        .into_iter()
        .flatten()
        .partition(|branch| branch["retained_reason"].is_string());
    // A Gate workspace has the same branch name in each repository.
    let describe = |branches: &[&Value]| {
        let names: std::collections::BTreeSet<_> = branches
            .iter()
            .filter_map(|branch| branch["branch"].as_str())
            .collect();
        (
            if branches.len() == 1 {
                "branch"
            } else {
                "branches"
            },
            crate::escape_controls(&names.into_iter().collect::<Vec<_>>().join(", ")),
        )
    };
    if !deleted_branches.is_empty() {
        let (noun, names) = describe(&deleted_branches);
        deletes.push(format!("{} owned {noun} ({names})", deleted_branches.len()));
    }
    if targets["history"]["delete"] == true {
        deletes.push("workspace record and history".into());
    }
    let mut keeps: Vec<_> = data["retained"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if !kept_branches.is_empty() {
        let (noun, names) = describe(&kept_branches);
        keeps.push(format!(
            "{} {noun} protected by branch checks ({names})",
            kept_branches.len()
        ));
    }
    (deletes, keeps)
}

/// Reproduce the reviewed workspace(s) and options. JSON without a digest
/// inspects the selected inventory; the terminal form asks again before
/// applying it.
pub(crate) fn cleanup_command(
    cli: &crate::interface::cli::Cli,
    command: &Command,
    workspaces: &[impl AsRef<str>],
    json: bool,
) -> Option<String> {
    if workspaces.is_empty() {
        return None;
    }
    let (verb, flags, request, no_wait) = match command {
        Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    removal,
                    request_id,
                    no_wait,
                    allow_self_stop,
                    ..
                },
        } => (
            "remove",
            format!(
                "{}{}",
                removal_flags(removal),
                if *allow_self_stop && !json {
                    " --allow-self-stop"
                } else {
                    ""
                }
            ),
            request_id.as_deref(),
            *no_wait,
        ),
        Command::Workspace {
            command:
                WorkspaceCommand::DataReset {
                    request_id,
                    no_wait,
                    ..
                },
        } => ("data-reset", String::new(), request_id.as_deref(), *no_wait),
        _ => return None,
    };
    let root = if cli.root_explicit {
        std::path::absolute(&cli.root).ok()?
    } else {
        crate::workspaces::project::locate(&cli.root, false)
            .ok()?
            .root
    };
    let format = if json { " --json" } else { "" };
    let target = if workspaces.len() == 1 {
        format!("-w {}", shell_quote(workspaces[0].as_ref()))
    } else {
        workspaces
            .iter()
            .map(|workspace| shell_quote(workspace.as_ref()))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut command = format!(
        "hub --project {}{format} workspace {verb} {target}{flags}",
        shell_quote(&root.to_string_lossy()),
    );
    if !json {
        if no_wait {
            command.push_str(" --no-wait");
        }
        if let Some(request) = request {
            let _ = write!(command, " --request-id {}", shell_quote(request));
        }
    }
    Some(command)
}

/// The removal options as CLI flags, each with a leading space.
pub(crate) fn removal_flags(removal: &crate::interface::cli::RemovalOptions) -> String {
    let mut flags = String::new();
    for resource in &removal.keep {
        let _ = write!(flags, " --keep {}", resource.name());
    }
    if removal.discard_changes {
        flags.push_str(" --discard-changes");
    }
    if removal.forget {
        flags.push_str(" --forget");
    }
    flags
}

fn recovery_details(out: &mut String, recovery: &Value) {
    if let Some(next) = recovery["next_action"].as_str() {
        detail(out, "next", next);
    }
    if let Some(message) = recovery["error"]["message"].as_str() {
        detail(out, "failure", message);
    }
    for target in recovery["targets"].as_array().into_iter().flatten() {
        if let Some(message) = target["cleanup_error"]["message"]
            .as_str()
            .or_else(|| target["error"]["message"].as_str())
        {
            detail(out, "failure", message);
        }
        if let Some(next) = target["next_action"].as_str() {
            detail(out, "next", next);
        }
        recovery_processes(out, target);
    }
}

fn recovery_activity(out: &mut String, data: &Value) {
    let attempt = &data["cleanup_attempt"];
    if let (Some(id), Some(stage)) = (attempt["id"].as_str(), attempt["stage"].as_str()) {
        let stage = stage.replace('_', " ");
        detail(out, "cleanup", &format!("{stage} (attempt {id})"));
    } else if data["cleanup_worker"] == "runtime_worker" {
        detail(out, "cleanup", "runtime worker active");
    } else if data["cleanup_in_progress"] == true {
        detail(out, "cleanup", "in progress");
    }
    if let Some(retry) = data["next_retry_at"].as_u64() {
        let seconds = retry.saturating_sub(crate::workspaces::model::now());
        detail(out, "next retry", &format!("in {seconds}s"));
    }
}

/// A target's processes, one line each with program and terminal, and each
/// distinct next action once. Exited processes are never listed, so a
/// `<defunct>` entry in `ps` needs no wait; one note says so.
fn recovery_processes(out: &mut String, target: &Value) {
    let processes = target["processes"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let mut actions: Vec<&str> = Vec::new();
    let mut ending = false;
    for process in processes {
        let status = text(&process["status"]);
        ending |= status.starts_with("termination_");
        let described = &process["process"];
        let who = if described.is_object() {
            let mut who = format!("pid {} {}", described["pid"], text(&described["command"]));
            if let Some(terminal) = described["terminal"].as_str() {
                let _ = write!(who, " on {terminal}");
            }
            who
        } else if process["identity"].is_object() {
            format!("pid {}", process["identity"]["pid"])
        } else {
            process["identities"]
                .as_array()
                .map_or_else(String::new, |identities| {
                    identities
                        .iter()
                        .map(|identity| format!("pid {}", identity["pid"]))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
        };
        detail(out, text(&target["target"]), &format!("{who} {status}"));
        if let Some(next) = process["next_action"].as_str()
            && !actions.contains(&next)
        {
            actions.push(next);
        }
    }
    for next in actions {
        detail(out, "next", next);
    }
    if ending {
        detail(
            out,
            "note",
            "a process ps shows as <defunct> has already exited; it disappears when its parent ends, and recovery does not wait for it",
        );
    }
}

fn manager(command: &ManagerCommand, data: &Value, style: Style) -> String {
    if matches!(command, ManagerCommand::Stop) && data["running"] == false {
        return format!("{} manager stopped", style.paint(Role::Success, style.ok()));
    }
    if matches!(command, ManagerCommand::Stop) {
        return format!(
            "{} manager stopped; {} workspaces kept",
            style.paint(Role::Success, style.ok()),
            data["retained_workspaces"]
        );
    }
    if matches!(command, ManagerCommand::Drain) {
        if data["drained"] == true {
            return format!(
                "{} manager drained and stopped",
                style.paint(Role::Success, style.ok())
            );
        }
        let mut out = format!(
            "{} manager is still draining",
            style.paint(Role::Warning, style.dot())
        );
        manager_waiting(&mut out, &data["waiting"]);
        manager_blockers(&mut out, &data["blockers"], style);
        let _ = write!(
            out,
            "\nit stops once its work ends; run hub manager status to follow its cleanup"
        );
        return out;
    }
    if data["outdated"] == true {
        let mut out = format!(
            "{} manager from an older Hub build ({}, IPC protocol {}) {}",
            style.paint(Role::Warning, style.dot()),
            text(&data["binary_version"]),
            data["protocol"],
            if data["draining"] == true {
                "is draining"
            } else {
                "running"
            }
        );
        manager_waiting(&mut out, &data["waiting"]);
        if let Some(command) = data["recovery_command"].as_str() {
            let _ = write!(out, "\nrun {command} to stop its work and replace it");
        } else {
            let _ = write!(
                out,
                "\nit exits once its work ends; the next hub command then starts this build's manager"
            );
        }
        return out;
    }
    let mut out = format!("{} manager running", style.paint(Role::Success, style.ok()));
    if let Some(phase) = data["handover"]["phase"].as_str() {
        detail(
            &mut out,
            if data["handover"]["current"] == false {
                "last handover"
            } else {
                "handover"
            },
            phase,
        );
        if let Some(message) = data["handover"]["error"]["message"].as_str() {
            detail(&mut out, "blocker", message);
        }
    }
    manager_blockers(&mut out, &data["blockers"], style);
    out
}

/// The unfinished executions a manager waits for: workspace, live processes
/// with their terminals, and how to end them.
fn manager_waiting(out: &mut String, waiting: &Value) {
    if let Some(message) = waiting["error"]["message"].as_str() {
        let _ = write!(out, "\nwaiting for: unknown ({message})");
        return;
    }
    let Some(items) = waiting["items"]
        .as_array()
        .filter(|items| !items.is_empty())
    else {
        return;
    };
    let _ = write!(out, "\nwaiting for {} executions", waiting["total"]);
    for item in items {
        let mut line = format!("execution {}", text(&item["execution_id"]));
        if let Some(kind) = item["kind"].as_str() {
            let _ = write!(line, " ({kind})");
        }
        if let Some(workspace) = item["workspace"].as_str() {
            let _ = write!(line, "  {workspace}");
        }
        if item["checkout_missing"] == true {
            line.push_str("  checkout missing");
        }
        let _ = write!(out, "\n  {line}");
        let processes = item["processes"].as_array().map_or(&[][..], Vec::as_slice);
        if processes.is_empty() {
            let _ = write!(out, "\n    no live processes");
        } else {
            let _ = write!(
                out,
                "\n{}",
                process_lines(processes, &item["processes_total"])
            );
        }
        if let Some(next) = item["next_action"].as_str() {
            let _ = write!(out, "\n    next: {next}");
        }
    }
    let shown = u64::try_from(items.len()).unwrap_or(u64::MAX);
    if let Some(hidden) = waiting["total"]
        .as_u64()
        .and_then(|total| total.checked_sub(shown))
        .filter(|hidden| *hidden > 0)
    {
        let _ = write!(out, "\n  {hidden} more not shown");
    }
}

/// `pid N command on TERMINAL (child of pid M)` per listed live process,
/// indented under its owner, and a count of those not listed. Empty when
/// none are listed.
fn process_lines(processes: &[Value], total: &Value) -> String {
    let pids: Vec<_> = processes.iter().map(|process| &process["pid"]).collect();
    let mut lines = Vec::new();
    for process in processes {
        let mut line = format!("    pid {} {}", process["pid"], text(&process["command"]));
        if let Some(terminal) = process["terminal"].as_str() {
            let _ = write!(line, " on {terminal}");
        }
        if process["guard"] == true {
            line.push_str(" (Hub guard)");
        }
        if pids.contains(&&process["parent_pid"]) {
            let _ = write!(line, " (child of pid {})", process["parent_pid"]);
        }
        lines.push(line);
    }
    if let Some(hidden) = total
        .as_u64()
        .and_then(|total| total.checked_sub(u64::try_from(processes.len()).unwrap_or(u64::MAX)))
        .filter(|hidden| *hidden > 0)
    {
        lines.push(format!("    {hidden} more processes not listed"));
    }
    lines.join("\n")
}

/// One line per blocker in the bounded page, with the IDs that select it.
fn manager_blockers(out: &mut String, blockers: &Value, style: Style) {
    if let Some(code) = blockers["error"]["code"].as_str() {
        let _ = write!(
            out,
            "\n{} blockers unavailable: {code}",
            style.paint(Role::Error, style.fail())
        );
        return;
    }
    let Some(items) = blockers["items"].as_array() else {
        return;
    };
    if items.is_empty() {
        let _ = write!(out, "\n{}", style.paint(Role::Muted, "no blockers"));
        return;
    }
    let _ = write!(out, "\nblockers ({})", blockers["items_total"]);
    for item in items {
        let mut line = format!("{} {}", text(&item["kind"]), text(&item["id"]));
        let _ = write!(line, "  workspace {}", text(&item["workspace_id"]));
        if let Some(generation) = item["generation_id"].as_str() {
            let _ = write!(line, "  generation {generation}");
        }
        if let Some(phase) = item["phase"].as_str().or(item["state"].as_str()) {
            let _ = write!(line, "  {phase}");
        }
        let _ = write!(out, "\n  {line}");
    }
    let shown = u64::try_from(items.len()).unwrap_or(u64::MAX);
    if let Some(hidden) = blockers["items_total"]
        .as_u64()
        .and_then(|total| total.checked_sub(shown))
        .filter(|hidden| *hidden > 0)
    {
        let _ = write!(
            out,
            "\n  {}",
            style.paint(
                Role::Muted,
                &format!("{hidden} more not shown; use hub manager blocker list")
            )
        );
    }
}

fn gateway(command: &GatewayCommand, data: &Value, style: Style) -> String {
    let listening = data["listening"].as_str();
    let mut out = match (command, listening) {
        (GatewayCommand::Disable, _) => {
            format!(
                "{} gateway disabled",
                style.paint(Role::Success, style.ok())
            )
        }
        (_, Some(address)) => format!(
            "{} gateway on {}  {}",
            style.paint(Role::Success, style.ok()),
            style.paint(Role::Accent, address),
            style.paint(
                Role::Muted,
                &format!("{} routes, {} published", data["routes"], data["published"])
            )
        ),
        // A configured port survives an empty manager's exit; say so rather
        // than reporting the gateway as off.
        (_, None) => match data["configured_port"].as_u64() {
            Some(port) => format!(
                "{} gateway enabled on port {port}, not listening",
                style.paint(Role::Muted, "-")
            ),
            None => format!("{} gateway off", style.paint(Role::Muted, "-")),
        },
    };
    if let Some(error) = data["error"].as_object() {
        let _ = write!(
            out,
            "\n{} port {} refused: {}",
            style.paint(Role::Error, style.fail()),
            error["port"],
            text(&error["code"])
        );
    }
    out
}

/// The doctor's project configuration line: the selected file, its targets
/// and any default location it shadows.
fn configuration_line(configuration: &Value, style: Style) -> String {
    let location = &configuration["location"];
    if configuration["present"] == false {
        return format!(
            "{} no hub.yml or .config/hub.yml here",
            style.paint(Role::Muted, "-")
        );
    }
    if configuration["valid"] != true {
        return format!(
            "{} {}",
            style.paint(Role::Error, style.fail()),
            text(&configuration["error"])
        );
    }
    let shadowed = location["shadowed"]
        .as_array()
        .filter(|files| !files.is_empty())
        .map_or_default(|files| {
            let files: Vec<_> = files.iter().filter_map(Value::as_str).collect();
            format!("; {} not used", files.join(", "))
        });
    format!(
        "{} {}: {} services, {} commands{shadowed}",
        style.paint(Role::Success, style.ok()),
        location["file"].as_str().unwrap_or("hub.yml"),
        configuration["services"],
        configuration["commands"]
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "The report renders the ordered doctor findings and their corresponding recovery actions"
)]
fn doctor(data: &Value, style: Style) -> String {
    let mut out = format!("hub {}\n", text(&data["hub_version"]));
    let check = |ok: bool| {
        if ok {
            style.paint(Role::Success, style.ok())
        } else {
            style.paint(Role::Error, style.fail())
        }
    };
    let runtime = &data["native_runtime"];
    detail(
        &mut out,
        "runtime",
        &format!(
            "{} {}",
            check(runtime["supported"] == true),
            runtime["reason"]
                .as_str()
                .unwrap_or("native processes supported")
        ),
    );
    let project = &data["project"];
    detail(
        &mut out,
        "project",
        &if project["discovery"]["ok"] == true {
            format!("{} {}", check(true), text(&project["root"]))
        } else {
            format!(
                "{} {}",
                check(false),
                text(&project["discovery"]["message"])
            )
        },
    );
    let manager = &project["manager"];
    detail(
        &mut out,
        "manager",
        &format!(
            "{} {}",
            check(
                (manager["running"] == true && manager["code"].is_null())
                    || project["initialized"] != true
            ),
            if let Some(message) = manager["message"].as_str() {
                crate::escape_controls(message)
            } else if let Some(version) = manager["binary_version"].as_str() {
                format!("running ({})", crate::escape_controls(version))
            } else if manager["running"] == true {
                "running".into()
            } else if manager["state"] == "unknown" {
                "unknown".into()
            } else {
                "not running".into()
            }
        ),
    );
    if let Some(command) = manager["recovery_command"].as_str() {
        detail(
            &mut out,
            "manager recovery",
            &crate::escape_controls(command),
        );
    }
    project_diagnostics(&mut out, project);
    for run in project["readability"]["listener_warnings"]
        .as_array()
        .into_iter()
        .flatten()
    {
        for (port, message) in run["ports"].as_object().into_iter().flatten() {
            detail(
                &mut out,
                "listener warning",
                &format!(
                    "{port} ({}) {}",
                    text(&run["execution_generation"]),
                    text(message)
                ),
            );
        }
    }
    detail(
        &mut out,
        "git",
        &format!(
            "{} {}",
            check(data["git"]["installed"] == true),
            data["git"]["version"].as_str().unwrap_or("not found")
        ),
    );
    detail(
        &mut out,
        "agents",
        &agent_hosts(&data["agent_hosts"], style),
    );
    detail(
        &mut out,
        "config",
        &configuration_line(&data["configuration"], style),
    );
    let secrets = &data["process_secrets"];
    if let Some(message) = secrets["message"].as_str() {
        let marker = if secrets["state"] == "missing" {
            style.paint(Role::Muted, "-")
        } else {
            check(secrets["ok"] == true)
        };
        detail(&mut out, "process secrets", &format!("{marker} {message}"));
    }
    for target in data["configuration"]["relaxed_targets"]
        .as_array()
        .into_iter()
        .flatten()
    {
        detail(&mut out, "relaxed Compose isolation", text(target));
    }
    let docker = &data["docker"];
    let docker_line = if docker["required"] == true {
        format!(
            "{} {}",
            check(docker["ok"] == true),
            if docker["ok"] == true {
                "ready"
            } else {
                "required by hub.yml but not ready"
            }
        )
    } else {
        format!("{} not required", style.paint(Role::Muted, "-"))
    };
    detail(&mut out, "docker", &docker_line);
    compose_replacement_details(&mut out, &data["compose_replacement"]);
    out.trim_end().to_owned()
}

fn compose_replacement_details(out: &mut String, replacement: &Value) {
    let error = &replacement["error"];
    if let Some(message) = error["message"].as_str() {
        detail(out, "Compose replacement", message);
    }
    if let Some(command) = error["next"]["command"].as_str() {
        detail(out, "next", &crate::escape_controls(command));
    }
    for group in replacement["groups"].as_array().into_iter().flatten() {
        for volume in group["volumes"].as_array().into_iter().flatten() {
            detail(
                out,
                text(&group["target"]),
                &format!(
                    "{} ({}) {}. Expected {}, observed {}.",
                    text(&volume["logical_name"]),
                    text(&volume["docker_name"]),
                    if volume["required"] == true {
                        "required"
                    } else {
                        "unused"
                    },
                    text(&volume["expected"]),
                    text(&volume["observed"])
                ),
            );
        }
    }
}

/// Doctor's line naming the agent hosts it found installed.
fn agent_hosts(hosts: &Value, style: Style) -> String {
    let detected: Vec<&str> = hosts
        .as_array()
        .into_iter()
        .flatten()
        .filter(|host| host["detected"] == true)
        .filter_map(|host| host["id"].as_str())
        .collect();
    if detected.is_empty() {
        format!("{} none detected", style.paint(Role::Muted, "-"))
    } else {
        format!(
            "{} {}",
            style.paint(Role::Success, style.ok()),
            detected.join(", ")
        )
    }
}

fn project_diagnostics(out: &mut String, profile: &Value) {
    for finding in profile["diagnostics"].as_array().into_iter().flatten() {
        detail(
            out,
            "state",
            &format!(
                "{}: {} — {}",
                text(&finding["code"]),
                text(&finding["assessment"]),
                diagnostic_action(finding)
            ),
        );
    }
    if profile["readability"]["ok"] == false {
        detail(out, "records", text(&profile["readability"]["message"]));
    }
    for finding in profile["readability"]["resources"]
        .as_array()
        .into_iter()
        .flatten()
    {
        detail(
            out,
            "workspace",
            &format!(
                "{}: {} at {} — {}",
                text(&finding["workspace_id"]),
                text(&finding["assessment"]),
                text(&finding["path"]),
                diagnostic_action(finding)
            ),
        );
    }
    for leftover in profile["readability"]["leftover_processes"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let reason = if leftover["reason"] == "workspace_removed" {
            "removed workspace"
        } else {
            "checkout missing"
        };
        detail(
            out,
            "leftover",
            &format!(
                "{} ({reason}) generation {} still runs",
                text(&leftover["workspace"]),
                text(&leftover["generation_id"])
            ),
        );
        let processes = leftover["processes"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let _ = writeln!(
            out,
            "{}",
            process_lines(processes, &leftover["processes_total"])
        );
        if let Some(next) = leftover["next_action"].as_str() {
            detail(out, "next", next);
        }
        detail(out, "then", "the next hub command settles the generation");
    }
}

/// The next command to try for a known error code.
fn hint(code: &str) -> Option<&'static str> {
    Some(match code {
        "workspace_selection" => "name a workspace; hub workspace list shows them",
        "workspace_removed" => {
            "the workspace is removed; hub workspace list --removed shows what it kept"
        }
        "recovery_required" => {
            "hub workspace show -w WORKSPACE names what blocks cleanup; the next hub command retries once it is cleared"
        }
        "runtime_active" => "stop it with hub process stop, or exit its shell or exec",
        "cleanup_pending" => {
            "repeat the unfinished hub workspace remove or data-reset to continue it"
        }
        "inventory_changed" => "run it again without --confirm to review the new inventory",
        "checkout_dirty" => "commit, move or delete those files, then try again",
        "checkout_borrowed" => "attached folders stay yours when their workspace is removed",
        "checkout_retained" => {
            "delete the kept checkout first with hub workspace remove -w WORKSPACE_ID, which also forgets the record unless --keep record is given"
        }
        "registration_active" => "cancel preparation and wait for its outcome before cleanup",
        "manager_unavailable" | "manager_busy" => "hub doctor checks the manager",
        "nothing_to_recover" => "hub workspace show -w WORKSPACE shows its state",
        "runtime_configuration" => "hub config check validates hub.yml and hub.local.yml",
        "gate_source_busy" => "retry this workspace when the checkout or project is free",
        "git_repository" => {
            "this folder is not a Git working tree; use hub workspace attach NAME PATH to register a directory"
        }
        _ => return None,
    })
}

/// One literal argument for a Unix shell, for commands Hub prints to run.
pub(crate) fn shell_quote(text: &str) -> String {
    if !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./:-".contains(&byte))
    {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// An error line, the next step when one is known, and the stable code.
pub(crate) fn error(error: &crate::workspaces::Error, style: Style) -> String {
    let mut out = format!("{} {}", style.paint(Role::Error, "hub:"), error.message);
    let next = error
        .context
        .get("next")
        .and_then(|next| next["command"].as_str());
    if let Some(command) = next {
        let command = crate::escape_controls(command);
        let _ = write!(out, "\n{} {command}", style.arrow());
    } else if error.code == "workspace_selection" && error.context.contains_key("matches") {
        // The message already lists the IDs to choose from.
    } else if let Some(hint) = hint(&error.code) {
        let _ = write!(out, "\n{} {hint}", style.arrow());
    }
    let _ = write!(out, "\n  {}", style.paint(Role::Muted, &error.code));
    out
}

/// Prints each service once as it reaches a state worth reporting.
pub(crate) struct Progress {
    style: Style,
    seen: BTreeMap<String, String>,
    /// The path of the last reported copy.
    copying: Option<String>,
    /// The last reported removal step.
    removal: Option<&'static str>,
}

impl Progress {
    pub(crate) fn new(style: Style) -> Self {
        Self {
            style,
            seen: BTreeMap::new(),
            copying: None,
            removal: None,
        }
    }

    /// Lines for a newly started copy or removal step and for services whose
    /// phase changed since the last observation.
    pub(crate) fn update(&mut self, data: &Value) -> Vec<String> {
        if let Some(message) = drain_progress(data) {
            return vec![message];
        }
        let mut lines = Vec::new();
        if let Some(step) = crate::workspaces::removal_step(data)
            && self.removal != Some(step)
        {
            self.removal = Some(step);
            lines.push(format!("  {step}"));
        }
        if let Some((done, total, path)) = crate::workspaces::copy_position(data)
            && self.copying.as_deref() != Some(path)
        {
            self.copying = Some(path.to_owned());
            lines.push(format!(
                "  {:<9}{path} ({} of {total})",
                self.style.state("copying"),
                done + 1
            ));
        }
        for (name, service) in data["workspace"]["runtime"]["services"]
            .as_object()
            .into_iter()
            .flatten()
        {
            let phase = text(&service["phase"]);
            if !matches!(
                phase,
                "running" | "ready" | "completed" | "failed" | "exited" | "unhealthy"
            ) {
                continue;
            }
            if self.seen.insert(name.clone(), phase.to_owned()).as_deref() != Some(phase) {
                lines.push(format!("  {:<9}{}", self.style.state(phase), name));
            }
        }
        lines
    }
}

pub(crate) fn drain_progress(data: &Value) -> Option<String> {
    match data["manager_drain"].as_str()? {
        "waiting" => Some("Waiting for the project manager to finish draining".into()),
        "cleanup" => {
            let seconds = data["elapsed_seconds"].as_u64()?;
            let mut message = format!("Manager still draining after {seconds}s");
            if let Some(count) = data["blockers_total"].as_u64() {
                let noun = if count == 1 { "blocker" } else { "blockers" };
                let _ = write!(message, " ({count} {noun})");
            }
            if let Some(code) = data["cleanup_error"].as_str() {
                let _ = write!(
                    message,
                    ". Cleanup reports {}",
                    crate::escape_controls(code)
                );
            }
            Some(message)
        }
        _ => None,
    }
}

/// Asks the person to choose Delete for a reviewed `plan`. Cancel is the
/// default, so Enter alone deletes nothing.
pub(crate) fn confirm(command: &Command, plan: &Value) -> std::io::Result<bool> {
    use canonic_tui_kit::runtime::prompts::{Selection, select};
    let subject = if plan["batch"] == true {
        crate::interface::batch::workspace_count(plan["count"].as_u64().unwrap_or(0))
    } else {
        crate::escape_controls(text(&plan["address"]))
    };
    let reset = matches!(
        command,
        Command::Workspace {
            command: WorkspaceCommand::DataReset { .. }
        }
    );
    let question = if reset {
        format!("Delete the data of {subject}?")
    } else {
        format!("Remove {subject}?")
    };
    let answer = select(&question, vec!["Cancel".into(), "Delete".into()], Some(0))?;
    Ok(answer == Selection::Selected(1))
}

/// Asks where a new checkout goes. Enter accepts the suggestion; `~` and relative
/// paths resolve against the home and current directories.
pub(crate) fn ask_path(
    suggested: Option<&std::path::Path>,
    _style: Style,
) -> std::io::Result<Option<std::path::PathBuf>> {
    let mut answer = String::new();
    let label = suggested.map_or_else(
        || "Checkout path".to_owned(),
        |path| format!("Checkout path [{}]", home(&path.to_string_lossy())),
    );
    if canonic_tui_kit::runtime::prompts::read(&label, &mut answer, false, 8192, &mut |_| Ok(()))?
        != canonic_tui_kit::runtime::prompts::Answer::Submitted
    {
        return Ok(None);
    }
    let answer = answer.trim();
    if answer.is_empty() {
        return Ok(suggested.map(std::path::Path::to_path_buf));
    }
    let path = match answer.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(rest.trim_start_matches('/'))
        }
        _ => std::env::current_dir()?.join(answer),
    };
    Ok(Some(path))
}

/// Whether a person can answer a prompt here.
pub(crate) fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Whether the command is a destructive request awaiting confirmation.
pub(crate) fn needs_confirmation(command: &Command) -> bool {
    match command {
        Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    removal,
                    confirm: None,
                    dry_run: false,
                    ..
                },
        } => !removal.selection().is_empty(),
        Command::Workspace {
            command: WorkspaceCommand::DataReset { confirm: None, .. },
        } => true,
        _ => false,
    }
}

fn cleanup_result(command: &Command, data: &Value, style: Style) -> (String, u8) {
    let (mut out, mut code) = operation(command, data, style);
    for resource in ["registration", "checkout", "data", "history"] {
        if let Some(outcome) = data["outcomes"][resource].as_str() {
            detail(&mut out, resource, &outcome.replace('_', " "));
        }
    }
    let cleanup = &data["operation"]["cleanup"];
    for (name, result) in cleanup["results"].as_object().into_iter().flatten() {
        if let Some(reason) = result["kept"].as_str() {
            detail(&mut out, &format!("{name} kept"), reason);
            continue;
        }
        detail(
            &mut out,
            name,
            &format!("{} deleted, {} absent", result["deleted"], result["absent"]),
        );
        for failure in result["failed"].as_array().into_iter().flatten() {
            detail(&mut out, "kept", text(failure));
        }
    }
    if data["operation"]["phase"] != "succeeded" {
        left_behind(&mut out, data, style);
    }
    if matches!(
        data["operation"]["detail"].as_str(),
        Some("cleanup_partial" | "cleanup_cancelled")
    ) {
        detail(
            &mut out,
            "removal",
            &format!(
                "some resources were kept; inspect the results and repeat hub workspace remove -w {}",
                text(&data["workspace"]["id"])
            ),
        );
        code = 1;
    }
    if data["forgotten"].is_object() {
        let _ = write!(out, "\n{}", forgotten(&data["forgotten"], style));
    }
    if data["forget_error"].is_object() {
        detail(
            &mut out,
            "history kept",
            text(&data["forget_error"]["message"]),
        );
        code = 1;
    }
    // The removal is complete; the profile record left behind is harmless.
    if data["claude_profile_error"].is_object() {
        detail(
            &mut out,
            "Claude record kept",
            text(&data["claude_profile_error"]["message"]),
        );
    }
    (out, code)
}

#[cfg(test)]
mod tests;
