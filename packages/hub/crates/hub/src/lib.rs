//! Isolated coding workspaces with ordinary Git worktrees.
//!
//! Modules are grouped by family: the front door (`interface`), the workspace
//! core (`workspaces`), checkout providers (`checkout`), execution
//! (`execution`), project-level features (`features`) and agent configuration
//! with MCP integrations (`integrations`). This file dispatches commands.
//! The execution crate supplies graph state and native process effects.

mod checkout;
mod execution;
mod features;
pub mod integrations;
pub mod interface;
mod workspaces;

use crate::features::{configuration, plugins};
use crate::integrations::{agent_setup, mcp_options};
#[cfg(any(unix, windows))]
use crate::interface::mcp;
use crate::interface::{cli, output, trace};
use crate::workspaces::inspection::doctor;

use crate::interface::cli::{Cli, Command, WorkspaceCommand};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::{self, IsTerminal, Write},
    process::ExitCode,
};

#[derive(Debug, thiserror::Error, serde::Serialize)]
#[serde(untagged)]
enum CommandError {
    #[error(transparent)]
    Configuration(#[from] configuration::Error),
    #[error(transparent)]
    Workspace(#[from] workspaces::Error),
}

/// Parses this process's arguments and runs them, with the `HUB_TRACE`
/// clock already started so argument parsing is attributed.
pub fn main() -> ExitCode {
    trace::start();
    let cli = {
        let _parse = trace::span("cli.parse");
        Cli::from_args()
    };
    run(&cli)
}

/// Runs a Hub command and writes its human or machine-readable result, then
/// its `HUB_TRACE` report when tracing is on.
pub fn run(cli: &Cli) -> ExitCode {
    #[cfg(any(unix, windows))]
    let _image = match mcp::hold_installation_image() {
        Ok(image) => image,
        Err(error) => {
            if cli.json && matches!(cli.command, Command::ProcessGuard { .. }) {
                let error = workspaces::Error::new("guard_image", error.to_string());
                return write_output(&failure(&error.into()).to_string(), false, 1);
            }
            eprintln!("hub: {error}");
            return ExitCode::FAILURE;
        }
    };
    trace::start();
    let code = dispatch(cli);
    // A workspace change reconciles directory access on a thread; finish it
    // before this process exits.
    integrations::agent_config::directory_access::finish_background();
    trace::finish();
    code
}

/// Set by `hub mcp serve`, which runs many commands in one long-lived process, so
/// command code keeps process-wide state such as signal handling unchanged.
static SERVING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Keep manager replacement policy independent from replaceable MCP workers.
pub(crate) static MCP_MANAGER_IMAGE: std::sync::OnceLock<(String, std::path::PathBuf)> =
    std::sync::OnceLock::new();
#[cfg(unix)]
pub(crate) fn mcp_manager_image() -> Option<(&'static str, &'static std::path::Path)> {
    MCP_MANAGER_IMAGE
        .get()
        .map(|(build, path)| (build.as_str(), path.as_path()))
}

/// Whether this process is the long-lived MCP server rather than one command.
pub(crate) fn serving() -> bool {
    SERVING.load(std::sync::atomic::Ordering::Relaxed)
}

fn dispatch(cli: &Cli) -> ExitCode {
    #[cfg(target_os = "macos")]
    if let Command::TraceHook { host } = cli.command {
        let result =
            workspaces::state_root(cli).and_then(|root| features::tracing::observe(&root, host));
        if let Err(error) = result {
            eprintln!("hub: native trace event unavailable ({})", error.code);
        }
        // Capture never returns a native hook decision.
        return ExitCode::SUCCESS;
    }
    #[cfg(target_os = "macos")]
    if let Command::AgentTerminalOwner { state } = &cli.command {
        let result = workspaces::client::agent_terminal::detached::serve(state);
        return ExitCode::from(u8::from(result.is_err()));
    }
    if let Some(code) = dispatch_mcp(cli).or_else(|| dispatch_agent_terminal(cli)) {
        return code;
    }
    if let Command::Config {
        command: cli::ConfigCommand::Schema { local },
    } = cli.command
    {
        return write_output(&configuration::schema(local).to_string(), false, 0);
    }
    if streams(&cli.command) {
        return interactive(cli);
    }
    match execute_cli(cli) {
        Ok((data, shown)) => {
            #[cfg(target_os = "macos")]
            if let Some(code) = foreground_agent_start(cli, &data) {
                return code;
            }
            if let Some(command) = shown.as_ref().filter(|command| command.is_shell()) {
                return interactive(&Cli {
                    command: command.clone(),
                    ..cli.clone()
                });
            }
            let command = shown.as_ref().unwrap_or(&cli.command);
            let (output, code) = if data["cancelled_by_user"] == true && !cli.json {
                let (text, _) = output::render_result(cli, command, &data, output::Style::detect());
                (text, CANCELLED)
            } else if cli.json {
                (
                    json!({"version":2,"ok":true,"data":data}).to_string(),
                    u8::from(
                        data["stop_outcome"] == "recovery_required"
                            || matches!(
                                data["operation"]["detail"].as_str(),
                                Some("cleanup_partial" | "cleanup_cancelled")
                            )
                            || (matches!(
                                command,
                                Command::Workspace {
                                    command: WorkspaceCommand::Remove { .. }
                                }
                            ) && data["operation"]["cleanup"]["kind"] == "cleanup"
                                && matches!(
                                    data["operation"]["phase"].as_str(),
                                    Some("failed" | "recovery_required")
                                ))
                            || data["forget_error"].is_object()
                            || matches!(command, Command::Plugin { .. })
                                && data["exit_status"]
                                    .as_u64()
                                    .is_some_and(|status| status != 0)
                            || matches!(command, Command::Lint(_)) && data["passed"] == false
                            || matches!(command, Command::Report { .. })
                                && output::report_status(&data) != 0
                            || (data["batch"] == true && data["failed"].as_u64().unwrap_or(0) > 0),
                    ),
                )
            } else if configuration_command(command) {
                (human(command, &data), 0)
            } else {
                output::render_result(cli, command, &data, output::Style::detect())
            };
            if cli.json || !output::is_logs(command) {
                return write_output(&output, false, code);
            }
            // Log pages are the service's exact bytes; the next-page hint goes
            // to standard error so redirected output holds only the log.
            let written = io::stdout().lock().write_all(output.as_bytes());
            if let Some(hint) = output::log_continuation(command, &data) {
                eprintln!("{hint}");
            }
            match written {
                Err(error) if error.kind() != io::ErrorKind::BrokenPipe => ExitCode::FAILURE,
                _ => ExitCode::from(code),
            }
        }
        Err(error) => write_command_error(error, cli.json),
    }
}

#[cfg(target_os = "macos")]
fn foreground_agent_start(cli: &Cli, data: &Value) -> Option<ExitCode> {
    if !matches!(
        &cli.command,
        Command::Agent {
            command: features::agents::api::Command::Start {
                background: false,
                host: None,
                ..
            },
        }
    ) || data["outcome"] != "terminal_started"
    {
        return None;
    }
    let execution = data["execution"].as_str()?;
    if let Some(prompt) = data["pending_prompt"].as_str() {
        eprintln!(
            "Pending prompt (not delivered):\n{}",
            escape_controls(prompt)
        );
    }
    let result = workspaces::state_root(cli)
        .and_then(|root| workspaces::client::agent_terminal::attach_started(&root, execution));
    Some(match result {
        Ok(status) => ExitCode::from(status),
        Err(error) => write_command_error(error.into(), cli.json),
    })
}

fn write_command_error(mut error: CommandError, json: bool) -> ExitCode {
    if let CommandError::Workspace(error) = &mut error {
        add_cli_recovery(error);
    }
    let code = match &error {
        CommandError::Workspace(error) => error.exit_code(),
        CommandError::Configuration(error) if error.source_file == "invocation" => 2,
        CommandError::Configuration(_) => 1,
    };
    let output = if json {
        failure(&error).to_string()
    } else if let CommandError::Workspace(error) = &error {
        let message = output::error(error, output::Style::detect());
        if error.code == "compose_configuration" {
            format!(
                "{message}\n{}",
                output::config(&json!({
                    "errors":error.context["errors"], "warnings":error.context["warnings"],
                }))
            )
        } else {
            message
        }
    } else {
        escape_controls(&format!("hub: {error}"))
    };
    write_output(&output, !json, code)
}

fn execute_cli(cli: &Cli) -> Result<(Value, Option<Command>), CommandError> {
    #[cfg(target_os = "macos")]
    if let Command::Agent { command } = &cli.command
        && let features::agents::api::Command::Start {
            kind,
            host: None,
            background,
            tags,
            resume,
            end_on_done,
            ..
        } = command
        && workspaces::client::agent_terminal::detached::supported(kind)
    {
        use workspaces::client::agent_terminal::{Start, detached};
        let (_, input) = command.input()?;
        if !background && (cli.json || !io::stdin().is_terminal() || !io::stdout().is_terminal()) {
            return Err(workspaces::Error::new(
                "terminal_required",
                "hub agent start attaches by default; use an interactive terminal or add --background (required with --json)",
            ).into());
        }
        let root = workspaces::state_root(cli)?;
        let workspace = workspaces::select_id(
            &root,
            (!input.workspace.is_empty()).then_some(input.workspace.as_str()),
        )?;
        let result = detached::start(
            &root,
            &Start {
                workspace,
                kind: kind.clone(),
                model: input.model,
                prompt: input.prompt,
                request_id: input.request_id,
                config: cli.config.clone(),
                tags: features::tracing::tags_from_flags(tags)?,
                resume: resume.clone(),
                end_on_done: *end_on_done,
            },
        )?;
        return Ok((result, None));
    }
    #[cfg(target_os = "macos")]
    if let Command::Agent {
        command:
            features::agents::api::Command::Read {
                execution,
                cursor,
                limit,
                rendered,
                tail,
            },
    } = &cli.command
    {
        let mut request = json!({"rendered": rendered});
        if let Some(cursor) = cursor {
            request["cursor"] = json!(cursor);
        }
        if let Some(limit) = limit {
            request["limit"] = json!(limit);
        }
        if let Some(tail) = tail {
            request["tail"] = json!(tail);
        }
        let root = workspaces::state_root(cli)?;
        let page = workspaces::client::agent_terminal::read(&root, execution, &request)?;
        return Ok((page, None));
    }
    execute(cli)
}

/// The agent commands that hold the terminal: attach, watch and wait.
fn dispatch_agent_terminal(cli: &Cli) -> Option<ExitCode> {
    let Command::Agent {
        command:
            crate::features::agents::api::Command::Attach {
                execution,
                resume_capture,
            },
    } = &cli.command
    else {
        return dispatch_agent_wait(cli);
    };
    if cli.json {
        return None;
    }
    #[cfg(target_os = "macos")]
    let result = workspaces::state_root(cli).and_then(|root| {
        workspaces::client::agent_terminal::attach(&root, execution, *resume_capture)
    });
    #[cfg(not(target_os = "macos"))]
    let result: workspaces::Result<u8> = {
        let _ = (execution, resume_capture);
        Err(workspaces::Error::new(
            "unsupported_platform",
            "live agent terminals require macOS",
        ))
    };
    Some(match result {
        Ok(status) => ExitCode::from(status),
        Err(mut error) => {
            add_cli_recovery(&mut error);
            write_output(
                &output::error(&error, output::Style::detect()),
                true,
                error.exit_code(),
            )
        }
    })
}

/// `hub agent wait` and `hub agent watch`, which follow an agent's
/// milestones from their own process. Exit statuses: 0 ended normally, 2
/// needs input (wait), 1 an error or failure, 124 timeout.
fn dispatch_agent_wait(cli: &Cli) -> Option<ExitCode> {
    use features::agents::{
        api::Command as Agent,
        wait::{Mode, Request},
    };
    let Command::Agent { command } = &cli.command else {
        return None;
    };
    let request = match command {
        Agent::Wait {
            execution,
            states,
            events,
            since,
            timeout_ms,
        } => Request::new(
            Mode::Wait,
            execution,
            states,
            events,
            since.as_deref(),
            *timeout_ms,
        ),
        Agent::Watch {
            execution,
            events,
            since,
            timeout_ms,
        } => Request::new(
            Mode::Watch,
            execution,
            &[],
            events,
            since.as_deref(),
            *timeout_ms,
        ),
        _ => return None,
    };
    let result = request.and_then(|request| follow_agent(cli, &request));
    Some(match result {
        Ok(code) => ExitCode::from(code),
        Err(mut error) => {
            add_cli_recovery(&mut error);
            // Status 2 means the agent needs input here, so every error,
            // including an invalid cursor, exits 1.
            let output = if cli.json {
                failure(&CommandError::Workspace(error)).to_string()
            } else {
                output::error(&error, output::Style::detect())
            };
            write_output(&output, !cli.json, features::agents::wait::FAILURE_EXIT)
        }
    })
}

#[cfg(target_os = "macos")]
fn follow_agent(cli: &Cli, request: &features::agents::wait::Request) -> workspaces::Result<u8> {
    use features::agents::wait::Mode;
    use workspaces::client::agent_terminal::wait;
    let root = workspaces::state_root(cli)?;
    if request.mode == Mode::Wait {
        let (mut data, code) = wait::wait(&root, request, |_| {}, || false)?;
        if data["outcome"] == "timeout" {
            data["resume"] = json!(request.resume(
                workspaces::project::root_of(&root),
                cli.json,
                data["cursor"].as_str(),
            ));
        }
        let output = if cli.json {
            json!({"version":2,"ok":true,"data":data}).to_string()
        } else {
            wait_text(&data)
        };
        let written = writeln!(io::stdout().lock(), "{output}");
        return Ok(match written {
            Err(error) if error.kind() != io::ErrorKind::BrokenPipe => 1,
            _ => code,
        });
    }
    // Each line is flushed as it happens, for a reader such as Monitor that
    // acts on every line. A closed output ends the watch.
    let closed = std::cell::Cell::new(false);
    let code = wait::watch(
        &root,
        request,
        cli.json,
        |milestone| {
            let line = if cli.json {
                milestone.to_string()
            } else {
                milestone_text(milestone)
            };
            let mut stdout = io::stdout().lock();
            if writeln!(stdout, "{line}")
                .and_then(|()| stdout.flush())
                .is_err()
            {
                closed.set(true);
            }
        },
        || closed.get(),
    )?;
    Ok(code)
}

#[cfg(not(target_os = "macos"))]
fn follow_agent(_: &Cli, _: &features::agents::wait::Request) -> workspaces::Result<u8> {
    Err(workspaces::Error::new(
        "unsupported_platform",
        "live agent terminals require macOS",
    ))
}

/// One milestone as a line for a person.
#[cfg(target_os = "macos")]
fn milestone_text(milestone: &Value) -> String {
    let text = |name: &str| escape_lines(milestone[name].as_str().unwrap_or_default());
    let kind = milestone["type"].as_str().unwrap_or("unknown");
    let detail = match kind {
        "agent.turn_settled" => text("outcome"),
        "agent.needs_input" => format!("{}: {}", text("kind"), text("excerpt")),
        "agent.report" => format!("{}: {}", text("kind"), text("text")),
        "agent.stalled" => format!("no output for {} seconds", milestone["silent_seconds"]),
        "agent.unknown" => text("reason"),
        "task.step_changed" => format!("{} {}", text("title"), text("status")),
        "task.check_changed" => format!("{} {}", text("text"), text("state")),
        "agent.message" | "task.note_added" => text("text"),
        "agent.exited" => format!("exit status {}", milestone["exit_status"]),
        "watch.dropped" => format!("{} milestones collapsed", milestone["total"]),
        "watch.started" => format!("(continue with --since {})", text("cursor")),
        "watch.ended" => {
            let ended = format!("{} (exit {})", text("reason"), milestone["exit_code"]);
            resume_text(milestone).map_or(ended.clone(), |resume| format!("{ended}\n{resume}"))
        }
        _ => String::new(),
    };
    format!("{kind} {detail}").trim_end().to_owned()
}

/// The command that continues a follow that can go on.
#[cfg(target_os = "macos")]
fn resume_text(data: &Value) -> Option<String> {
    let words = data["resume"].as_array()?;
    let command: Vec<_> = words
        .iter()
        .filter_map(Value::as_str)
        .map(output::shell_quote)
        .collect();
    Some(format!("Continue with: {}", command.join(" ")))
}

/// A wait result for a person: the state, the milestone and what to run next.
#[cfg(target_os = "macos")]
fn wait_text(data: &Value) -> String {
    let state = data["state"].as_str().unwrap_or("unknown");
    let mut lines = vec![if data["outcome"] == "timeout" {
        format!("Timed out while waiting. Last observed state: {state}")
    } else {
        format!("The agent is {state}")
    }];
    if data["milestone"].is_object() {
        lines.push(milestone_text(&data["milestone"]));
    }
    if let Some(reason) = data["reason"].as_str() {
        lines.push(format!("Reason: {reason}"));
    }
    if let Some(hint) = data["observation_hint"].as_str() {
        lines.push(hint.to_owned());
    }
    if let Some(command) = data["attach_command"].as_str() {
        lines.push(format!("Attach command: {}", escape_controls(command)));
    }
    if let Some(resume) = resume_text(data) {
        lines.push(resume);
    } else if let Some(cursor) = data["cursor"].as_str() {
        lines.push(format!("Stream continuation: --since {cursor}"));
    }
    lines.join("\n")
}

fn dispatch_mcp(cli: &Cli) -> Option<ExitCode> {
    #[cfg(any(unix, windows))]
    if let Some(code) = mcp_internal(cli) {
        return Some(code);
    }
    if let Some(code) =
        integrations::workspace_mcp::dispatch(cli).or_else(|| mcp_options::dispatch(cli))
    {
        return Some(code);
    }
    let Command::Mcp {
        command: cli::McpCommand::Serve { check },
    } = cli.command
    else {
        return None;
    };
    SERVING.store(true, std::sync::atomic::Ordering::Relaxed);
    #[cfg(any(unix, windows))]
    {
        Some(mcp::serve(cli, check))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = check;
        Some(write_output(
            "hub: the MCP server requires a Unix host",
            true,
            1,
        ))
    }
}

#[cfg(any(unix, windows))]
fn mcp_internal(cli: &Cli) -> Option<ExitCode> {
    match &cli.command {
        Command::McpWorker { bootstrap } => {
            SERVING.store(true, std::sync::atomic::Ordering::Relaxed);
            Some(mcp::worker_main(bootstrap))
        }
        Command::McpInstallation { executable } => Some(mcp::publish_installation(executable)),
        _ => None,
    }
}

pub(crate) fn escape_controls(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                character.escape_default().to_string()
            } else {
                character.to_string()
            }
        })
        .collect()
}

/// Escapes controls within each line while keeping the line breaks.
pub(crate) fn escape_lines(text: &str) -> String {
    text.lines()
        .map(escape_controls)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The exit status when the user cancels at a prompt.
const CANCELLED: u8 = 130;

/// Adds recovery advice when rendering an unsent OS denial on the CLI.
fn add_cli_recovery(error: &mut workspaces::Error) {
    if error.manager_access_denied {
        error.message.push_str(if error.message.ends_with('.') {
            " "
        } else {
            ". "
        });
        error.message.push_str(
            "For workspace tasks, use the configured Hub MCP tools task_show and task_note_add. \
             For CLI commands, retry from the same checkout in a terminal with access to the Hub manager.",
        );
    }
}

/// The version 2 failure envelope for a command error.
fn failure(error: &CommandError) -> Value {
    let code = match error {
        CommandError::Configuration(_) => "configuration_error",
        CommandError::Workspace(error) => &error.code,
    };
    json!({"version":2,"ok":false,"error":{"code":code,"context":error}})
}

/// Process commands that run on this terminal or stream their own output:
/// `shell`, `process run`, `exec`, and `logs` with `--follow`.
fn streams(command: &Command) -> bool {
    if command.is_shell() {
        return true;
    }
    let Command::Process { command } = command else {
        return false;
    };
    match command {
        cli::ProcessCommand::Run { .. }
        | cli::ProcessCommand::Exec { .. }
        | cli::ProcessCommand::Restart { .. }
        | cli::ProcessCommand::Recreate { .. }
        | cli::ProcessCommand::Pause { .. }
        | cli::ProcessCommand::Resume { .. } => true,
        cli::ProcessCommand::Logs { follow, .. } => *follow,
        _ => false,
    }
}

/// The versioned JSON envelope `--json` prints for a command with one result,
/// for in-process callers. It never prompts or prints. Streaming and terminal
/// commands (`process run`, `exec`, `shell`, `logs --follow`, `mcp`) are refused.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn envelope(cli: &Cli) -> Value {
    if let Command::Config {
        command: cli::ConfigCommand::Schema { local },
    } = cli.command
    {
        return json!({"version":2,"ok":true,"data":configuration::schema(local)});
    }
    if streams(&cli.command)
        || matches!(
            cli.command,
            Command::Mcp { .. }
                | Command::Plugin {
                    command: plugins::api::Command::Launch { .. }
                }
        )
    {
        return failure(&CommandError::Workspace(workspaces::Error::new(
            "invocation",
            "this command streams its output and has no single result",
        )));
    }
    let cli = Cli {
        json: true,
        ..cli.clone()
    };
    match execute(&cli) {
        Ok((data, _)) => json!({"version":2,"ok":true,"data":data}),
        Err(error) => failure(&error),
    }
}

/// Run and exec stream their own output and exit with the command's status.
fn interactive(cli: &Cli) -> ExitCode {
    match workspaces::interactive(cli) {
        // Streams already wrote their own output; only the status remains.
        Ok((data, code)) if data.get("streamed").is_some() => ExitCode::from(code),
        // Human output already streamed the command's own stdout and stderr.
        Ok((data, code)) if cli.json => write_output(
            &json!({"version":2,"ok":true,"data":data}).to_string(),
            false,
            code,
        ),
        Ok((data, code)) if data["operation"]["runtime_command"] == "restart_target" => {
            write_output(&output::restart_summary(&data), false, code)
        }
        Ok((data, _)) if data.get("exit_status").is_none() => write_output(
            &serde_json::to_string_pretty(&data).expect("operation serialization"),
            false,
            0,
        ),
        Ok((data, code)) => {
            let failure = &data["failure_diagnostic"];
            if let Some(observed) = failure["observed"]
                .as_str()
                .filter(|observed| !observed.is_empty())
            {
                let target = failure["target"]
                    .as_str()
                    .map_or_else(String::new, |target| {
                        format!("{}: ", escape_controls(target))
                    });
                eprintln!("hub: {target}{}", escape_lines(observed));
            }
            print_private_output(&failure["private_output"]);
            if let Some(command) = failure["next"]["command"].as_str() {
                eprintln!("Next: {}", escape_controls(command));
            }
            ExitCode::from(code)
        }
        Err(mut error) => {
            add_cli_recovery(&mut error);
            let output = if cli.json {
                json!({"version":2,"ok":false,"error":{"code":error.code,"context":error}})
                    .to_string()
            } else {
                let mut message = format!("hub: {}: {}", error.code, escape_lines(&error.message));
                if let Some(command) = error
                    .context
                    .get("next")
                    .and_then(|next| next["command"].as_str())
                {
                    message.push_str("\nNext: ");
                    message.push_str(&escape_controls(command));
                }
                message
            };
            let code = write_output(&output, !cli.json, error.exit_code());
            if !cli.json
                && let Some(private) = error.context.get("private_output")
            {
                print_private_output(private);
            }
            code
        }
    }
}

fn print_private_output(output: &Value) {
    for stream in ["stdout", "stderr"] {
        if let Some(text) = output[stream]["text"]
            .as_str()
            .filter(|text| !text.is_empty())
        {
            eprintln!("Private {stream}:\n{}", escape_lines(text));
            if output[stream]["truncated"] == true {
                eprintln!("[output truncated]");
            }
        }
    }
}

/// Commands whose results use the configuration text formats.
fn configuration_command(command: &Command) -> bool {
    matches!(
        command,
        Command::Init { .. }
            | Command::Config { .. }
            | Command::Secret { .. }
            | Command::Hook { .. }
    )
}

/// The result, and the command to render it as when that differs.
fn execute(cli: &Cli) -> Result<(Value, Option<Command>), CommandError> {
    #[cfg(any(unix, windows))]
    if let Command::Proxy { command } = &cli.command {
        return Ok((crate::integrations::proxy::run(cli, command)?, None));
    }
    if let Command::Plugin { command } = &cli.command {
        return Ok(plugins::execute(cli, command)?);
    }
    if let Command::Mcp {
        command: cli::McpCommand::Add(options),
    } = &cli.command
    {
        let result = integrations::agent_config::workspace_server::add(cli, options)
            .map_err(|error| workspaces::Error::new(error.code(), error.to_string()))?;
        return Ok((result, Some(Command::Setup(cli::SetupArgs::default()))));
    }
    if let Command::Mcp {
        command: cli::McpCommand::Setup(options),
    } = &cli.command
    {
        return Ok((setup_mcp(cli, options)?, None));
    }
    if let Command::Mcp {
        command: cli::McpCommand::Catalog { command, scope },
    } = &cli.command
    {
        use integrations::agent_config::catalog::{self, Probe};
        let result = match command {
            cli::CatalogCommand::Import {
                server,
                agent,
                from,
            } => catalog::record(cli, *scope, server, agent.as_deref(), from),
            cli::CatalogCommand::Probe { server, agent } => {
                Probe::prepare(cli, *scope, server, agent.as_deref())
                    .and_then(|probe| probe.run_cli(cli.json))
            }
            cli::CatalogCommand::Show {
                server,
                agent,
                page,
            } => catalog::inspect(
                cli,
                *scope,
                server,
                agent.as_deref(),
                page.cursor.as_deref(),
                page.limit,
            ),
        }
        .map_err(|error| workspaces::Error::new(error.code(), error.to_string()))?;
        return Ok((result, None));
    }
    if let Command::TerminalChild {
        receipt,
        program,
        profile,
        command,
    } = &cli.command
    {
        // Only returns when exec fails.
        crate::execution::process::terminal::child(
            program.as_deref(),
            profile.as_deref(),
            receipt.as_deref(),
            command,
        )?;
        return Ok((json!({"exec":false}), None));
    }
    if let Command::SandboxChild {
        profile,
        program,
        command,
    } = &cli.command
    {
        // Only returns when confinement or exec fails.
        crate::execution::process::sandbox::child(profile, program.as_deref(), command)?;
        return Ok((json!({"exec":false}), None));
    }
    if let Command::ProcessGuard { plan, service } = &cli.command {
        crate::execution::process::guard(plan, service)?;
        return Ok((json!({"guard_stopped":true}), None));
    }
    match &cli.command {
        Command::HookChild => {
            crate::execution::hooks::worker()?;
            return Ok((json!({"hook_stopped":true}), None));
        }
        Command::ProcessGateway { root } => {
            crate::execution::routing::gateway::worker::serve(root)?;
            return Ok((json!({"gateway_stopped":true}), None));
        }
        Command::Docs { command } => return Ok((docs(command)?, None)),
        Command::Doctor { execution } => {
            return Ok((doctor::inspect_selected(cli, execution.as_deref()), None));
        }
        Command::Lint(args) => return Ok((execute_lint(cli, args)?, None)),
        _ => {}
    }
    if configuration_command(&cli.command) {
        return Ok((execute_configuration(cli)?, None));
    }
    workspace(cli, None, None)
}

fn execute_lint(cli: &Cli, args: &crate::features::lint::api::Args) -> Result<Value, CommandError> {
    let root = if cli.root_explicit {
        cli.root.clone()
    } else {
        // Inside a linked Hub workspace, `location.root` points at the main repo while
        // `linked_checkout.path` is the active workspace checkout the caller is editing.
        workspaces::project::locate(&cli.root, false).map_or_else(
            |_| cli.root.clone(),
            |location| {
                location
                    .linked_checkout
                    .map_or(location.root, |checkout| checkout.path)
            },
        )
    };
    Ok(crate::features::lint::api::run(&root, args)?)
}

#[expect(
    clippy::too_many_lines,
    reason = "All configuration commands share discovery and apply their own validation and output contract"
)]
fn execute_configuration(cli: &Cli) -> Result<Value, CommandError> {
    match &cli.command {
        Command::Secret {
            command: cli::SecretsCommand::Approve(options),
        } => Ok(crate::interface::secret_approval::run(cli, options)?),
        Command::Hook {
            command: cli::HookCommand::Approve,
        } => Ok(crate::interface::hook_approval::run(cli)?),
        Command::Config {
            command: cli::ConfigCommand::Check { secrets: true, .. },
        } => Ok(crate::execution::secrets::check_settings()?),
        Command::Config {
            command:
                cli::ConfigCommand::SecretsSync {
                    target,
                    file,
                    workspace,
                },
        } => Ok(workspaces::sync_secrets(
            cli,
            workspace.as_deref(),
            target,
            file,
        )?),
        Command::Init { local, provider } => Ok(configuration::initialize(
            &cli.root,
            cli.config.as_deref(),
            *local,
            provider.as_deref(),
        )
        .map(|files| {
            let mut arguments = json!({"project":cli.root});
            if *local && let Some(config) = &cli.config {
                arguments["config"] = json!(configuration::location::absolute(config, &cli.root));
            }
            json!({"created":files,"next":{
                "tool":if *local { "config_check" } else { "workspace_list" },
                "arguments":arguments,
            }})
        })?),
        Command::Config {
            command:
                cli::ConfigCommand::Check { set_env, .. } | cli::ConfigCommand::Plan { set_env, .. },
        } => {
            let config =
                configuration::load_at(&cli.root, cli.config.as_deref(), &overrides(set_env)?)?;
            let location = config
                .location
                .as_ref()
                .map(configuration::location::Location::view);
            if let Command::Config {
                command: cli::ConfigCommand::Plan { targets, .. },
            } = &cli.command
            {
                let mut inspection = config.inspection();
                inspection["location"] = json!(location);
                if !targets.is_empty() {
                    let selected = config.recipe.select(targets, false).map_err(|error| {
                        configuration::Error::new("invocation", &error.field, error.message)
                    })?;
                    inspection["selection"] =
                        serde_json::to_value(selected).expect("selection serialization");
                }
                return Ok(inspection);
            }
            let disabled_command_hooks = checkout::hooks::approval::unapproved(&config);
            let mut result = json!({"location":location,"inputs":config.inputs,"services":config.recipe.services.len(),"commands":config.recipe.commands.len(),"valid":true,"disabled_command_hooks":disabled_command_hooks});
            if matches!(
                cli.command,
                Command::Config {
                    command: cli::ConfigCommand::Check { lenient: true, .. }
                }
            ) {
                #[cfg(unix)]
                {
                    result["warnings"] =
                        json!(execution::compose::check_configuration(&cli.root, &config)?);
                }
                #[cfg(not(unix))]
                {
                    if config
                        .recipe
                        .services
                        .values()
                        .any(|service| service.kind == configuration::model::Kind::Compose)
                    {
                        return Err(workspaces::Error::new(
                            "unsupported_platform",
                            "Compose resolution requires a Unix host",
                        )
                        .into());
                    }
                    result["warnings"] = json!([]);
                }
            }
            Ok(result)
        }
        Command::Config {
            command: cli::ConfigCommand::Schema { .. },
        } => unreachable!("config schema is handled at the output boundary"),
        _ => unreachable!("workspace commands are handled above"),
    }
}

/// Compose agent registration independently of workspace and runtime startup.
#[cfg(any(unix, windows))]
fn setup_mcp(cli: &Cli, options: &agent_setup::Options) -> workspaces::Result<Value> {
    let arguments = vec!["mcp".into(), "serve".into()];
    let tools = mcp::setup_tools().map_err(|e| {
        workspaces::Error::new(
            "agent_setup_catalog_check",
            format!("Invalid MCP catalog: {e}; no agent configuration changed"),
        )
    })?;
    let context = agent_setup::context(&cli.root, cli.root_explicit, arguments)
        .map_err(|e| workspaces::Error::new(e.code(), e.to_string()))?
        .with_tools(tools);
    agent_setup::run(&context, options.clone(), cli.json)
        .map_err(|e| workspaces::Error::new(e.code(), e.to_string()))
}

#[cfg(not(any(unix, windows)))]
fn setup_mcp(_: &Cli, _: &agent_setup::Options) -> workspaces::Result<Value> {
    Err(workspaces::Error::new(
        "unsupported_platform",
        "Hub's own MCP server requires a Unix host",
    ))
}

/// `hub docs`, through the same bundled documentation as the `docs_*` tools.
#[cfg(any(unix, windows))]
fn docs(command: &cli::DocsCommand) -> workspaces::Result<Value> {
    let (name, arguments) = command.tool();
    mcp::documentation::read(name, &arguments)
}

#[cfg(not(any(unix, windows)))]
fn docs(_: &cli::DocsCommand) -> workspaces::Result<Value> {
    Err(workspaces::Error::new(
        "unsupported_platform",
        "Hub's bundled documentation requires a Unix host",
    ))
}

/// Reject a confirmation for a registration-only removal.
fn validate_removal(cli: &Cli) -> Result<(), CommandError> {
    let Command::Workspace {
        command: WorkspaceCommand::Remove {
            removal, confirm, ..
        },
    } = &cli.command
    else {
        return Ok(());
    };
    removal
        .validate()
        .map_err(|message| workspaces::Error::new("invocation", message))?;
    if confirm.is_some() && removal.selection().is_empty() {
        return Err(workspaces::Error::new(
            "invocation",
            "--confirm applies only to a removal that deletes something",
        )
        .into());
    }
    Ok(())
}

/// Terminal checkout selection leaves registration and progress with its caller.
fn choose_checkout_path(cli: &Cli, style: output::Style) -> Result<Option<Cli>, CommandError> {
    // A plain name already determines the destination. Ask only when
    // the name needs an explicit path and a person can supply it.
    if let Command::Workspace {
        command: WorkspaceCommand::Create {
            path: None, names, ..
        },
    } = &cli.command
        && names.len() == 1
        && !cli.json
        && output::interactive()
        && !workspaces::plain_folder(&names[0])
    {
        let chosen = output::ask_path(None, style)
            .map_err(|error| workspaces::Error::new("prompt", error.to_string()))?
            .ok_or_else(|| {
                workspaces::Error::new("creation_arguments", "no checkout path was given")
            })?;
        let mut asked = cli.clone();
        if let Command::Workspace {
            command: WorkspaceCommand::Create { path, .. },
        } = &mut asked.command
        {
            *path = Some(chosen);
        }
        return Ok(Some(asked));
    }
    Ok(None)
}

/// The JSON envelope of a workspace command that waits up to `wait` for its
/// operation's outcome, optionally reporting observations for MCP progress.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn envelope_waiting(
    cli: &Cli,
    wait: &workspaces::Wait<'_>,
    report: Option<&mut dyn FnMut(&Value)>,
) -> Value {
    let cli = Cli {
        json: true,
        ..cli.clone()
    };
    match workspace(&cli, Some(wait), report) {
        Ok((data, _)) => json!({"version":2,"ok":true,"data":data}),
        Err(error) => failure(&error),
    }
}

/// Workspace commands, with live progress and confirmation of destructive requests.
fn workspace(
    cli: &Cli,
    wait: Option<&workspaces::Wait<'_>>,
    report: Option<&mut dyn FnMut(&Value)>,
) -> Result<(Value, Option<Command>), CommandError> {
    let normalized = normalize_single_positional(cli);
    let cli = normalized.as_ref().unwrap_or(cli);
    if let Some(batch_result) = workspace_batch(cli, wait)? {
        return Ok((batch_result, None));
    }
    let resolved = checkout::reference::resolve(cli)?;
    let cli = resolved.as_ref().unwrap_or(cli);
    if let Command::Workspace {
        command: WorkspaceCommand::Create {
            names, request_id, ..
        },
    } = &cli.command
    {
        let name = names
            .first()
            .ok_or_else(|| workspaces::Error::new("invocation", "select at least one workspace"))?;
        workspaces::model::workspace_name(name)?;
        if let Some(request) = request_id {
            workspaces::model::creation_arguments(name, request)?;
        }
    } else if let Command::Workspace {
        command: WorkspaceCommand::Attach {
            name, request_id, ..
        },
    } = &cli.command
    {
        workspaces::model::workspace_name(name)?;
        if let Some(request) = request_id {
            workspaces::model::creation_arguments(name, request)?;
        }
    }
    validate_removal(cli)?;
    if !crate::interface::hook_approval::settle(cli)? {
        return Ok((json!({"cancelled_by_user":true}), None));
    }
    workspace_chosen(cli, wait, report)
}

/// Normalizes a single positional workspace selector (e.g. `hub workspace remove foo`)
/// into the canonical `-w` field so single-item handlers stay uniform.
fn normalize_single_positional(cli: &Cli) -> Option<Cli> {
    let mut normalized = cli.clone();
    match &mut normalized.command {
        Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    workspace,
                    workspaces,
                    ..
                }
                | WorkspaceCommand::Show {
                    workspace,
                    workspaces,
                }
                | WorkspaceCommand::Prepare {
                    workspace,
                    workspaces,
                    ..
                }
                | WorkspaceCommand::DataReset {
                    workspace,
                    workspaces,
                    ..
                },
        } if workspace.is_empty() && workspaces.len() == 1 => {
            *workspace = std::mem::take(workspaces);
            Some(normalized)
        }
        _ => None,
    }
}

/// Preflights and executes multi-item workspace, process, operation and agent commands.
#[expect(
    clippy::too_many_lines,
    reason = "One dispatch table keeps multi-item preflight, combined review and parallel execution consistent"
)]
fn workspace_batch(
    cli: &Cli,
    wait: Option<&workspaces::Wait<'_>>,
) -> Result<Option<Value>, CommandError> {
    use crate::interface::batch;
    match &cli.command {
        Command::Workspace {
            command:
                WorkspaceCommand::Create {
                    names,
                    path,
                    branch,
                    existing_branch,
                    request_id,
                    shell,
                    command,
                    ..
                },
        } if names.len() > 1 => {
            batch::validate_items(names, "workspace")?;
            if path.is_some()
                || branch.is_some()
                || existing_branch.is_some()
                || request_id.is_some()
                || *shell
                || !command.is_empty()
            {
                return Err(workspaces::Error::new(
                    "invocation",
                    "multi-workspace create cannot combine --path, --branch, --existing-branch, --request-id, --shell or a command",
                )
                .into());
            }
            let mut prepared = Vec::with_capacity(names.len());
            let mut resolved_names = Vec::with_capacity(names.len());
            for raw in names {
                let mut single = cli.clone();
                if let Command::Workspace {
                    command: WorkspaceCommand::Create { names, .. },
                } = &mut single.command
                {
                    *names = vec![raw.clone()];
                }
                let resolved = checkout::reference::resolve(&single)?.unwrap_or(single);
                let resolved_name = match &resolved.command {
                    Command::Workspace {
                        command: WorkspaceCommand::Create { names, .. },
                    } => names[0].clone(),
                    _ => unreachable!(),
                };
                workspaces::model::workspace_name(&resolved_name)?;
                resolved_names.push(resolved_name);
                prepared.push((raw.clone(), resolved));
            }
            batch::validate_unique_resolved(&resolved_names, "workspace")?;
            let project = workspaces::project::for_creation(&cli.root, cli.root_explicit)?;
            if project.state.join("format.json").exists() {
                let state = workspaces::storage::Store::snapshot(&project.state)?;
                for resolved_name in &resolved_names {
                    if let Some(existing) = state
                        .workspaces
                        .values()
                        .find(|ws| ws.removal.is_none() && ws.name == *resolved_name)
                    {
                        return Err(workspaces::Error::new(
                            "name_conflict",
                            format!(
                                "workspace {resolved_name} already exists at {}; no workspaces were created",
                                existing.checkout.path.display()
                            ),
                        )
                        .into());
                    }
                }
            }
            // One question covers the batch.
            if !crate::interface::hook_approval::settle(cli)? {
                return Ok(Some(json!({"cancelled_by_user":true})));
            }
            Ok(Some(batch::run_commands(None, prepared, wait)))
        }
        Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    workspace,
                    workspaces: positionals,
                    removal,
                    dry_run,
                    confirm,
                    request_id,
                    no_wait,
                    allow_self_stop,
                },
        } => {
            let selected = batch::combine_selectors(workspace, positionals);
            if selected.len() <= 1 {
                return Ok(None);
            }
            validate_removal(cli)?;
            batch::validate_items(&selected, "workspace")?;
            if request_id.is_some() || *allow_self_stop {
                return Err(workspaces::Error::new(
                    "invocation",
                    "multi-workspace remove cannot combine --request-id or --allow-self-stop",
                )
                .into());
            }
            if *dry_run {
                if removal.chosen() || confirm.is_some() || *no_wait {
                    return Err(workspaces::Error::new(
                        "invocation",
                        "remove --dry-run cannot combine --keep, --discard-changes, --forget, confirmation, request IDs, --no-wait or --allow-self-stop",
                    )
                    .into());
                }
            } else if removal.forget && *no_wait {
                return Err(workspaces::Error::new(
                    "invocation",
                    "--forget waits for the removal it follows; drop --no-wait",
                )
                .into());
            }
            let project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
            let resolved = batch::resolve_workspaces(&project.state, &selected)?;
            let make_single =
                |id: &str, item_confirm: Option<String>, stops: Option<Vec<String>>| {
                    let mut single = cli.clone();
                    if let Command::Workspace {
                        command:
                            WorkspaceCommand::Remove {
                                workspace,
                                workspaces,
                                confirm,
                                removal,
                                ..
                            },
                    } = &mut single.command
                    {
                        *workspace = vec![id.to_owned()];
                        workspaces.clear();
                        *confirm = item_confirm;
                        removal.reviewed_stops = stops;
                    }
                    single
                };
            if *dry_run || removal.selection().is_empty() {
                let items: Vec<_> = resolved
                    .into_iter()
                    .map(|(label, id)| (label, make_single(&id, None, None)))
                    .collect();
                let shared = (!*dry_run).then_some(project.state.as_path());
                return Ok(Some(batch::run_commands(shared, items, wait)));
            }
            Ok(Some(batch_digest_confirmed(
                cli,
                &project.state,
                "workspace_remove",
                "remove",
                &resolved,
                confirm.as_deref(),
                wait,
                &make_single,
            )?))
        }
        Command::Workspace {
            command:
                WorkspaceCommand::DataReset {
                    workspace,
                    workspaces: positionals,
                    confirm,
                    request_id,
                    ..
                },
        } => {
            let selected = batch::combine_selectors(workspace, positionals);
            if selected.len() <= 1 {
                return Ok(None);
            }
            batch::validate_items(&selected, "workspace")?;
            if request_id.is_some() {
                return Err(workspaces::Error::new(
                    "invocation",
                    "multi-workspace data-reset cannot combine --request-id",
                )
                .into());
            }
            let project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
            let resolved = batch::resolve_workspaces(&project.state, &selected)?;
            let make_single =
                |id: &str, item_confirm: Option<String>, _stops: Option<Vec<String>>| {
                    let mut single = cli.clone();
                    if let Command::Workspace {
                        command:
                            WorkspaceCommand::DataReset {
                                workspace,
                                workspaces,
                                confirm,
                                ..
                            },
                    } = &mut single.command
                    {
                        *workspace = vec![id.to_owned()];
                        workspaces.clear();
                        *confirm = item_confirm;
                    }
                    single
                };
            Ok(Some(batch_digest_confirmed(
                cli,
                &project.state,
                "workspace_data_reset",
                "data-reset",
                &resolved,
                confirm.as_deref(),
                wait,
                &make_single,
            )?))
        }
        Command::Workspace {
            command:
                WorkspaceCommand::Show {
                    workspace,
                    workspaces: positionals,
                },
        } => {
            let selected = batch::combine_selectors(workspace, positionals);
            if selected.len() <= 1 {
                return Ok(None);
            }
            batch::validate_items(&selected, "workspace")?;
            let project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
            let items = batch::resolve_workspaces(&project.state, &selected)?
                .into_iter()
                .map(|(selector, id)| {
                    let mut single = cli.clone();
                    single.command = Command::Workspace {
                        command: WorkspaceCommand::Show {
                            workspace: vec![id],
                            workspaces: Vec::new(),
                        },
                    };
                    (selector, single)
                })
                .collect();
            Ok(Some(batch::run_commands(None, items, wait)))
        }
        Command::Workspace {
            command:
                WorkspaceCommand::Prepare {
                    workspace,
                    workspaces: positionals,
                    operation,
                    generation,
                    request_id,
                    ..
                },
        } => {
            let selected = batch::combine_selectors(workspace, positionals);
            if selected.len() <= 1 {
                return Ok(None);
            }
            batch::validate_items(&selected, "workspace")?;
            if operation.is_some() || generation.is_some() || request_id.is_some() {
                return Err(workspaces::Error::new(
                    "invocation",
                    "multi-workspace prepare cannot combine --operation, --generation or --request-id",
                )
                .into());
            }
            let project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
            let items = batch::resolve_workspaces(&project.state, &selected)?
                .into_iter()
                .map(|(selector, id)| {
                    let mut single = cli.clone();
                    if let Command::Workspace {
                        command:
                            WorkspaceCommand::Prepare {
                                workspace,
                                workspaces,
                                ..
                            },
                    } = &mut single.command
                    {
                        *workspace = vec![id];
                        workspaces.clear();
                    }
                    (selector, single)
                })
                .collect();
            if !crate::interface::hook_approval::settle(cli)? {
                return Ok(Some(json!({"cancelled_by_user":true})));
            }
            Ok(Some(batch::run_commands(None, items, wait)))
        }
        Command::Process {
            command:
                cli::ProcessCommand::Stop {
                    workspace,
                    execution,
                    request_id,
                    allow_self_stop,
                    ..
                },
        } if workspace.len() > 1 || execution.len() > 1 => {
            if request_id.is_some() || *allow_self_stop {
                return Err(workspaces::Error::new(
                    "invocation",
                    "multi-target process stop cannot combine --request-id or --allow-self-stop",
                )
                .into());
            }
            let project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
            let items = if execution.len() > 1 {
                batch::validate_items(execution, "execution")?;
                execution
                    .iter()
                    .map(|exec_id| {
                        let mut single = cli.clone();
                        if let Command::Process {
                            command: cli::ProcessCommand::Stop { execution, .. },
                        } = &mut single.command
                        {
                            *execution = vec![exec_id.clone()];
                        }
                        (exec_id.clone(), single)
                    })
                    .collect()
            } else {
                batch::validate_items(workspace, "workspace")?;
                batch::resolve_workspaces(&project.state, workspace)?
                    .into_iter()
                    .map(|(selector, id)| {
                        let mut single = cli.clone();
                        if let Command::Process {
                            command: cli::ProcessCommand::Stop { workspace, .. },
                        } = &mut single.command
                        {
                            *workspace = vec![id];
                        }
                        (selector, single)
                    })
                    .collect()
            };
            let shared = execution.is_empty().then_some(project.state.as_path());
            Ok(Some(batch::run_commands(shared, items, wait)))
        }
        Command::Operation {
            command: cli::OperationCommand::Show { ids },
        } if ids.len() > 1 => {
            batch::validate_items(ids, "operation")?;
            let _project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
            let items: Vec<_> = ids
                .iter()
                .map(|op_id| {
                    let mut single = cli.clone();
                    single.command = Command::Operation {
                        command: cli::OperationCommand::Show {
                            ids: vec![op_id.clone()],
                        },
                    };
                    (op_id.clone(), single)
                })
                .collect();
            Ok(Some(batch::run_commands(None, items, wait)))
        }
        Command::Operation {
            command:
                cli::OperationCommand::Cancel {
                    ids, generation, ..
                },
        } if ids.len() > 1 => {
            batch::validate_items(ids, "operation")?;
            if generation.is_some() {
                return Err(workspaces::Error::new(
                    "invocation",
                    "multi-operation cancel cannot combine --generation",
                )
                .into());
            }
            let project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
            let items: Vec<_> = ids
                .iter()
                .map(|op_id| {
                    let mut single = cli.clone();
                    if let Command::Operation {
                        command: cli::OperationCommand::Cancel { ids, .. },
                    } = &mut single.command
                    {
                        *ids = vec![op_id.clone()];
                    }
                    (op_id.clone(), single)
                })
                .collect();
            Ok(Some(batch::run_commands(Some(&project.state), items, wait)))
        }
        Command::Agent {
            command: features::agents::api::Command::Show { agents, .. },
        } if agents.len() > 1 => {
            batch::validate_items(agents, "agent")?;
            let _project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
            let items: Vec<_> = agents
                .iter()
                .map(|agent_id| {
                    let mut single = cli.clone();
                    if let Command::Agent {
                        command: features::agents::api::Command::Show { agents, .. },
                    } = &mut single.command
                    {
                        *agents = vec![agent_id.clone()];
                    }
                    (agent_id.clone(), single)
                })
                .collect();
            Ok(Some(batch::run_commands(None, items, wait)))
        }
        Command::Agent {
            command:
                features::agents::api::Command::Stop {
                    agents,
                    if_operation_sequence,
                    request_id,
                    ..
                },
        } if agents.len() > 1 => {
            batch::validate_items(agents, "agent")?;
            if if_operation_sequence.is_some() || request_id.is_some() {
                return Err(workspaces::Error::new(
                    "invocation",
                    "multi-agent stop cannot combine --if-operation-sequence or --request-id",
                )
                .into());
            }
            let _project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
            let items: Vec<_> = agents
                .iter()
                .map(|agent_id| {
                    let mut single = cli.clone();
                    if let Command::Agent {
                        command: features::agents::api::Command::Stop { agents, .. },
                    } = &mut single.command
                    {
                        *agents = vec![agent_id.clone()];
                    }
                    (agent_id.clone(), single)
                })
                .collect();
            Ok(Some(batch::run_commands(None, items, wait)))
        }
        _ => Ok(None),
    }
}

type SingleWorkspaceCli<'a> = &'a dyn Fn(&str, Option<String>, Option<Vec<String>>) -> Cli;

struct ConfirmedBatchItem {
    label: String,
    id: String,
    digest: Option<String>,
    stops: Option<Vec<String>>,
}

/// Shared combined-review, single-confirmation-digest and parallel-execution
/// flow for destructive multi-workspace commands (`remove` and `data-reset`).
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Combines preview, digest binding, interactive prompt and parallel apply for one destructive batch"
)]
fn batch_digest_confirmed(
    cli: &Cli,
    state_root: &std::path::Path,
    kind: &str,
    action_label: &str,
    resolved: &[(String, String)],
    confirm: Option<&str>,
    wait: Option<&workspaces::Wait<'_>>,
    make_single: SingleWorkspaceCli<'_>,
) -> Result<Value, CommandError> {
    use crate::interface::batch;
    let preview_all = || -> Result<Vec<(String, String, Value)>, CommandError> {
        let preview_inputs: Vec<_> = resolved
            .iter()
            .map(|(label, id)| (label.clone(), id.clone(), make_single(id, None, None)))
            .collect();
        #[cfg(unix)]
        let snapshot = std::sync::Arc::new(workspaces::engine::Engine::inspection(state_root)?);
        let previews = batch::parallel_map(None, preview_inputs, |(label, id, single)| {
            // An expired or cancelled batch skips the reviews it has left.
            wait.map_or(Ok(()), workspaces::Wait::admit_deletion)?;
            #[cfg(unix)]
            let _shared = workspaces::manager::transport::Review::share(state_root, &snapshot)?;
            workspaces::command_waiting(&single, None, wait).map(|data| (label, id, data))
        });
        Ok(previews.into_iter().collect::<workspaces::Result<_>>()?)
    };
    let preview_envelope = |previews: Vec<(String, String, Value)>| {
        batch::envelope(
            previews
                .into_iter()
                .map(|(label, _, data)| batch::ItemOutcome::success(label, data))
                .collect(),
        )
    };
    let build_plan = |previews: &[(String, String, Value)]| -> Result<
        (String, Value, Vec<ConfirmedBatchItem>),
        CommandError,
    > {
        let mut digest_pairs = Vec::with_capacity(previews.len());
        let mut entries = Vec::with_capacity(previews.len());
        let mut all_stops = Vec::new();
        let mut per_item = Vec::with_capacity(previews.len());
        for (label, id, data) in previews {
            let item_digest = data["digest"].as_str().map(str::to_owned);
            let stops: Option<Vec<String>> = data["stops"].as_array().map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            });
            if let Some(list) = &stops {
                all_stops.extend(list.iter().cloned());
            }
            let bound_digest = match &item_digest {
                Some(d) => d.clone(),
                None if data["confirmation_required"] == true => {
                    return Err(workspaces::Error::new(
                        "internal",
                        format!(
                            "preview for workspace {label} ({id}) requires confirmation but returned no digest"
                        ),
                    )
                    .into());
                }
                None => "none".to_owned(),
            };
            digest_pairs.push((id.clone(), bound_digest));
            entries.push(data.clone());
            per_item.push(ConfirmedBatchItem {
                label: label.clone(),
                id: id.clone(),
                digest: item_digest,
                stops,
            });
        }
        let combined = batch::combined_digest(kind, &digest_pairs);
        let needs_confirm = previews
            .iter()
            .any(|(_, _, data)| data["confirmation_required"] == true);
        let plan = json!({
            "batch": true,
            "action": action_label,
            "confirmation_required": needs_confirm,
            "digest": combined,
            "count": previews.len(),
            "address": format!("{action_label} {} workspaces", previews.len()),
            "workspace_ids": previews.iter().map(|(_, id, _)| id.clone()).collect::<Vec<_>>(),
            "workspaces": entries,
            "stops": all_stops,
        });
        Ok((combined, plan, per_item))
    };
    let apply_items = |per_item: Vec<ConfirmedBatchItem>| -> Value {
        let work: Vec<_> = per_item
            .into_iter()
            .map(|item| (item.label, make_single(&item.id, item.digest, item.stops)))
            .collect();
        // An in-process owner would hold the writer lease the manager needs.
        // The items carry the confirmation also when a prompt just gave it.
        let shared = work
            .iter()
            .all(|(_, single): &(_, Cli)| !workspaces::outlives_command(&single.command, wait))
            .then_some(state_root);
        if cli.json || !io::stdout().is_terminal() {
            return batch::run_commands(shared, work, wait);
        }
        // Each workspace's steps as they start; the results follow at the end.
        let steps = std::sync::Mutex::new(BTreeMap::new());
        let report = |label: &str, value: &Value| {
            let Some(step) = workspaces::removal_step(value) else {
                return;
            };
            let mut steps = steps
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if steps.insert(label.to_owned(), step) != Some(step) {
                let _ = writeln!(
                    io::stdout().lock(),
                    "  {}: {step}",
                    crate::escape_controls(label)
                );
            }
        };
        batch::run_reporting(shared, work, wait, Some(&report))
    };

    if let Some(provided) = confirm {
        let previews = preview_all()?;
        let (combined, _, per_item) = build_plan(&previews)?;
        if combined != provided {
            return Err(workspaces::Error::new(
                "inventory_changed",
                "one or more workspaces changed since you reviewed the batch; review again",
            )
            .into());
        }
        return Ok(apply_items(per_item));
    }

    if !cli.json && output::interactive() {
        let say = |line: &str| {
            let _ = writeln!(io::stdout().lock(), "{line}");
        };
        loop {
            say(&format!("Checking {} workspaces...", resolved.len()));
            let previews = preview_all()?;
            let (combined, plan, _) = build_plan(&previews)?;
            if plan["confirmation_required"] != true {
                return Ok(preview_envelope(previews));
            }
            let (text, _) = batch::render(&plan);
            say(&text);
            if !output::confirm(&cli.command, &plan)
                .map_err(|error| workspaces::Error::new("prompt", error.to_string()))?
            {
                return Ok(json!({"cancelled_by_user": true}));
            }
            say("Checking that nothing changed...");
            let fresh = preview_all()?;
            let (fresh_combined, _, per_item) = build_plan(&fresh)?;
            if fresh_combined != combined {
                say("\nThis changed since you reviewed it. Review it again:\n");
                continue;
            }
            return Ok(apply_items(per_item));
        }
    }

    let previews = preview_all()?;
    let (_, plan, _) = build_plan(&previews)?;
    if plan["confirmation_required"] != true {
        return Ok(preview_envelope(previews));
    }
    Ok(plan)
}

fn workspace_chosen(
    cli: &Cli,
    wait: Option<&workspaces::Wait<'_>>,
    mut report: Option<&mut dyn FnMut(&Value)>,
) -> Result<(Value, Option<Command>), CommandError> {
    let style = output::Style::detect();
    let live = !cli.json && io::stdout().is_terminal();
    let has_progress = live || report.is_some();
    let mut progress = output::Progress::new(style);
    let mut print = |value: &Value| {
        if live {
            for line in progress.update(value) {
                let _ = writeln!(io::stdout().lock(), "{line}");
            }
        }
        if let Some(report) = report.as_mut() {
            report(value);
        }
    };
    if let Some(asked) = choose_checkout_path(cli, style)? {
        return workspace(&asked, None, None);
    }
    if !cli.json && output::needs_confirmation(&cli.command) && output::interactive() {
        // What changed between the review and the confirmation is shown and
        // asked again; the confirmation always covers what is deleted.
        loop {
            let _ = writeln!(io::stdout().lock(), "Checking the workspace...");
            let plan = workspaces::command(cli, &mut print)?;
            // A preview that needs no confirmation, such as a removal that is
            // already complete, is the result.
            if plan["confirmation_required"] != true {
                return Ok((plan, None));
            }
            let (text, _) = output::render_result(cli, &cli.command, &plan, style);
            let _ = writeln!(io::stdout().lock(), "{text}");
            if !output::confirm(&cli.command, &plan)
                .map_err(|error| workspaces::Error::new("prompt", error.to_string()))?
            {
                return Ok((json!({"cancelled_by_user":true}), None));
            }
            let _ = writeln!(io::stdout().lock(), "Checking that nothing changed...");
            let digest = plan["digest"].as_str().map(str::to_owned);
            let mut confirmed = cli.clone();
            match &mut confirmed.command {
                Command::Workspace {
                    command:
                        WorkspaceCommand::Remove {
                            confirm,
                            workspace,
                            workspaces,
                            ..
                        }
                        | WorkspaceCommand::DataReset {
                            confirm,
                            workspace,
                            workspaces,
                            ..
                        },
                } => {
                    *confirm = digest;
                    *workspace = plan["workspace_id"]
                        .as_str()
                        .map_or_default(|id| vec![id.to_owned()]);
                    workspaces.clear();
                }
                _ => unreachable!("only destructive requests are confirmed"),
            }
            match workspaces::command(&confirmed, &mut print) {
                Err(error) if error.code == "inventory_changed" => {
                    let _ = writeln!(
                        io::stdout().lock(),
                        "\nThis changed since you reviewed it. Review it again:\n"
                    );
                }
                result => return Ok((result?, None)),
            }
        }
    }
    let result = workspaces::command_waiting(cli, has_progress.then_some(&mut print), wait)?;
    if let Command::Workspace {
        command: WorkspaceCommand::Create { shell, command, .. },
    } = &cli.command
        && (*shell || !command.is_empty())
        && result["operation"]["phase"] == "succeeded"
        && result["detached"] != true
    {
        if !cli.json {
            let (text, _) = output::render(&cli.command, &result, style);
            let _ = writeln!(io::stdout().lock(), "{text}");
        }
        let workspace = result["workspace"]["id"]
            .as_str()
            .ok_or_else(|| {
                workspaces::Error::new("protocol_frame", "created workspace identity missing")
            })?
            .to_owned();
        return Ok((
            result,
            Some(Command::shell(Some(workspace), command.clone())),
        ));
    }
    Ok((result, None))
}

/// Repeated `--set-env NAME=VALUE` values for check, plan and run;
/// configuration validation then refuses reserved or unsupported names.
pub(crate) fn overrides(
    values: &[String],
) -> Result<BTreeMap<String, String>, configuration::Error> {
    let mut result = BTreeMap::new();
    for value in values {
        let (key, value) = value.split_once('=').ok_or_else(|| {
            configuration::Error::new("invocation", "/env", "--set-env expects NAME=VALUE")
        })?;
        if result.insert(key.into(), value.into()).is_some() {
            return Err(configuration::Error::new(
                "invocation",
                "/env",
                "duplicate --set-env name",
            ));
        }
    }
    Ok(result)
}

fn human(command: &Command, data: &Value) -> String {
    match command {
        Command::Secret { .. } => crate::interface::secret_approval::human(data),
        Command::Hook { .. } => crate::interface::hook_approval::human(data),
        Command::Config {
            command: cli::ConfigCommand::Check { secrets: true, .. },
        } => data["message"].as_str().unwrap_or_default().to_owned(),
        Command::Config {
            command: cli::ConfigCommand::SecretsSync { .. },
        } => {
            format!("Synced {}", data["path"].as_str().unwrap_or_default())
        }
        Command::Init { .. } => format!(
            "Created {}",
            data["created"]
                .as_array()
                .expect("created is an array")
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Command::Config {
            command: cli::ConfigCommand::Check { .. },
        } => {
            let mut message = format!(
                "Valid project configuration ({} services, {} commands)",
                data["services"], data["commands"]
            );
            let disabled = data["disabled_command_hooks"].as_u64().unwrap_or_default();
            if disabled > 0 {
                write!(
                    message,
                    "\n{disabled} command hook(s) not approved. Approve checkout hooks with hub hook approve, or every command hook with hooks.allow_commands in hub.local.yml."
                ).expect("writing to a string");
            }
            message
        }
        Command::Config {
            command: cli::ConfigCommand::Schema { .. },
        } => unreachable!("config schema is handled at the output boundary"),
        _ => serde_json::to_string_pretty(data)
            .expect("workspace output serialization is infallible"),
    }
}

fn write_output(text: &str, stderr: bool, code: u8) -> ExitCode {
    let result = if stderr {
        writeln!(io::stderr().lock(), "{text}")
    } else {
        writeln!(io::stdout().lock(), "{text}")
    };
    match result {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => ExitCode::FAILURE,
        _ => ExitCode::from(code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn agent_start_defaults_to_foreground_only_for_cli() {
        use features::agents::api::{self, Command as Agent};
        let arguments = ["hub", "agent", "start", "claude"];
        assert!(matches!(
            Cli::try_parse_from(arguments).unwrap().command,
            Command::Agent {
                command: Agent::Start {
                    background: false,
                    ..
                }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(arguments.into_iter().chain(["--background"]))
                .unwrap()
                .command,
            Command::Agent {
                command: Agent::Start {
                    background: true,
                    ..
                }
            }
        ));
        assert!(matches!(
            api::tool("agent_start", &json!({"kind":"claude"})).unwrap(),
            Command::Agent {
                command: Agent::Start {
                    background: true,
                    ..
                }
            }
        ));
    }

    #[test]
    fn container_logs_dispatch_to_streaming_only_with_follow() {
        let args = [
            "hub",
            "process",
            "logs",
            "--execution",
            "execution",
            "--target",
            "stack",
            "--service",
            "api",
        ];
        assert!(!streams(&Cli::try_parse_from(args).unwrap().command));
        assert!(streams(
            &Cli::try_parse_from(args.into_iter().chain(["--follow"]))
                .unwrap()
                .command
        ));
    }
}
