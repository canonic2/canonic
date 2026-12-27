//! `hub agent` commands and their MCP tools; prompts never become shell arguments.

use super::model::Input;
use crate::workspaces::Result;
use clap::{Args, Subcommand};
use serde_json::Value;
use std::path::PathBuf;

pub(crate) const TERMINAL_PAGE_LIMITS: canonic_mcp_kit::page::Limits =
    canonic_mcp_kit::page::Limits {
        default: 8192,
        max: 8192,
        ..canonic_mcp_kit::page::Limits::STANDARD
    };
pub(crate) const TERMINAL_PAGE_MIN: u64 = 4;
/// The most lines a plain-text terminal read can ask for, which is also the
/// scrollback a terminal's owner keeps.
pub(crate) const TERMINAL_TAIL_MAX: usize = 500;

/// The workspace an agent command acts in.
#[derive(Debug, Clone, Default, Args)]
pub struct Selection {
    /// Workspace ID or name; defaults to the workspace whose checkout contains the current directory.
    #[arg(short = 'w', long, value_name = "WORKSPACE")]
    pub(crate) workspace: Option<String>,
}

/// An optional first prompt for `agent start`.
#[derive(Debug, Clone, Default, Args)]
#[group(multiple = false)]
pub struct FirstPrompt {
    /// Start a turn with this exact prompt; it is never passed through a shell.
    #[arg(long, value_name = "TEXT")]
    pub(crate) prompt: Option<String>,
    /// Start a turn with the UTF-8 prompt in this file.
    #[arg(long, value_name = "FILE")]
    pub(crate) prompt_file: Option<PathBuf>,
}

/// The required prompt of `agent message`.
#[derive(Debug, Clone, Default, Args)]
#[group(required = true, multiple = false)]
pub struct MessagePrompt {
    /// The exact prompt to send; it is never passed through a shell.
    #[arg(long, value_name = "TEXT")]
    pub(crate) prompt: Option<String>,
    /// Send the UTF-8 prompt in this file.
    #[arg(long, value_name = "FILE")]
    pub(crate) prompt_file: Option<PathBuf>,
}

/// The agents working in a workspace.
#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Start an agent in the workspace checkout, attached by default; use --background to return immediately. A kind Hub cannot start returns a terminal launch command.
    Start {
        /// Agent kind: codex, claude, gemini, agy, copilot-cli, opencode or another agent ID Hub supports.
        kind: String,
        #[command(flatten)]
        selection: Selection,
        #[command(flatten)]
        prompt: FirstPrompt,
        /// Model for the host to use; the host's default when omitted.
        #[arg(long)]
        model: Option<String>,
        /// Start without attaching; required for JSON output or redirected input/output.
        #[arg(long)]
        background: bool,
        /// Compatibility argument for callers that supplied the old default explicitly.
        #[arg(long, hide = true)]
        shield_mode: Option<String>,
        /// Explicit non-secret locator of a running host, such as `unix:///path/to/control.sock`.
        #[arg(long)]
        host: Option<String>,
        /// Continue the conversation of an ended Claude Code terminal, by its execution ID, or a Claude Code session ID saved for this workspace's folder.
        #[arg(long, value_name = "ID", conflicts_with = "host")]
        resume: Option<String>,
        /// End the terminal once the agent's own done report is saved and that turn settles, unless someone attaches or sends new input first.
        #[arg(long, requires = "background", conflicts_with = "host")]
        end_on_done: bool,
        /// 32 lowercase hexadecimal digits; a retry with the same input returns the same request.
        #[arg(long)]
        request_id: Option<String>,
        /// Set a local trace tag. Repeat for additional tags.
        #[arg(long = "tag", value_name = "KEY=VALUE")]
        tags: Vec<String>,
    },
    /// List the agents working in the workspace with their state and capabilities, including live agent terminals.
    List {
        #[command(flatten)]
        page: crate::features::pagination::Arguments,
        #[command(flatten)]
        selection: Selection,
        /// Ask the agents' hosts for current status.
        #[arg(long)]
        refresh: bool,
    },
    /// Show one or more host-thread agents or agent terminals, live or ended.
    Show {
        /// Agent IDs or terminal execution IDs.
        #[arg(required = true, num_args = 1.., value_name = "AGENT")]
        agents: Vec<String>,
        #[command(flatten)]
        selection: Selection,
        /// Ask the agents' hosts for current status.
        #[arg(long)]
        refresh: bool,
    },
    /// Send an agent the exact explicit prompt; a host thread starts a turn or, where supported, joins the active one, and a terminal receives it only while waiting for input.
    Message {
        /// Agent ID, or the execution ID of a terminal hub agent start started.
        agent: String,
        #[command(flatten)]
        selection: Selection,
        #[command(flatten)]
        prompt: MessagePrompt,
        /// Refuse unless the agent's operation sequence still has this value from agent show or list.
        #[arg(long, value_name = "N")]
        if_operation_sequence: Option<u64>,
        /// 32 lowercase hexadecimal digits; a retry with the same input returns the same request.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// End one or more host-thread agents and archive their threads when supported; use hub process stop for terminals.
    Stop {
        /// Agent IDs, or terminal execution IDs for stop instructions.
        #[arg(required = true, num_args = 1.., value_name = "AGENT")]
        agents: Vec<String>,
        #[command(flatten)]
        selection: Selection,
        /// Refuse unless the agent's operation sequence still has this value from agent show or list.
        #[arg(long, value_name = "N")]
        if_operation_sequence: Option<u64>,
        /// 32 lowercase hexadecimal digits; a retry with the same input returns the same request.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Post a report to the task's messages and notify the connection that started the agent.
    Report {
        /// Report kind: progress, question, blocked or done.
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(super::messages::REPORT_KINDS))]
        kind: String,
        /// Report text, up to 4096 bytes.
        text: String,
        #[command(flatten)]
        selection: Selection,
    },
    /// Print a live agent's milestones as they happen until it reports done or exits, without sending it anything.
    Watch {
        /// Execution ID from `agent start` or `agent_start`.
        execution: String,
        /// A milestone type to show; repeat for several, all except agent.message by default.
        #[arg(long = "events", value_name = "TYPE", value_delimiter = ',', value_parser = clap::builder::PossibleValuesParser::new(super::wait::TYPES))]
        events: Vec<String>,
        /// Resume after this cursor or milestone ID from an earlier line, without repeats; by default, from now, showing a still-pending needs-input first.
        #[arg(long, value_name = "CURSOR")]
        since: Option<String>,
        /// Longest watch in milliseconds, from 1 to 86400000; 3600000 by default.
        #[arg(long, value_name = "MS")]
        timeout_ms: Option<u64>,
    },
    /// Wait until a live agent needs input, settles a turn, reports done or exits, without sending it anything.
    Wait {
        /// Execution ID from `agent start` or `agent_start`.
        execution: String,
        /// A state that ends the wait: attention, idle, done or exited; repeat for several, all by default. The terminal exiting always ends it.
        #[arg(long = "state", value_name = "STATE", value_parser = clap::builder::PossibleValuesParser::new(super::wait::STATES))]
        states: Vec<String>,
        /// A milestone type that also ends the wait; repeat for several.
        #[arg(long = "events", value_name = "TYPE", value_delimiter = ',', value_parser = clap::builder::PossibleValuesParser::new(super::wait::TYPES))]
        events: Vec<String>,
        /// Count milestones after this cursor or milestone ID, such as a previous wait's cursor; by default, from now, with a still-pending needs-input first.
        #[arg(long, value_name = "CURSOR")]
        since: Option<String>,
        /// Longest wait in milliseconds, from 1 to 3600000; 300000 by default.
        #[arg(long, value_name = "MS")]
        timeout_ms: Option<u64>,
    },
    /// Read an agent terminal's output without attaching or sending it anything: raw pages by default, or plain text with --rendered or --tail.
    Read {
        /// Execution ID from `agent start` or `agent_start`.
        execution: String,
        /// Raw output only: continue after this cursor from an earlier page.
        #[arg(long)]
        cursor: Option<String>,
        /// Raw output only: most source bytes to read, from 4 to 8192; 8192 by default.
        #[arg(long, value_name = "N")]
        limit: Option<u64>,
        /// Show the current screen as plain text.
        #[arg(long, conflicts_with_all = ["cursor", "limit"])]
        rendered: bool,
        /// Show the last N lines as plain text, from 1 to 500, including lines that scrolled off the screen.
        #[arg(long, value_name = "N", conflicts_with_all = ["cursor", "limit"])]
        tail: Option<u64>,
    },
    /// End the running turn of an agent terminal and keep its session, ready for agent message.
    Interrupt {
        /// Execution ID from `agent start --background` or `agent list`.
        execution: String,
    },
    /// Choose an option of the question an agent terminal is asking.
    Answer {
        /// Execution ID from `agent start --background` or `agent list`.
        execution: String,
        /// The ID of the question, as agent wait returns it.
        #[arg(long, value_name = "ID")]
        question: String,
        /// The exact label of the option, as agent wait returns it.
        #[arg(long, value_name = "LABEL")]
        option: String,
    },
    /// Interact with a live agent terminal started by Hub.
    Attach {
        /// Execution ID from `agent_start`.
        execution: String,
        /// Resume MCP capture of new output after a private attachment.
        #[arg(long)]
        resume_capture: bool,
    },
}

fn prompt(text: Option<&String>, file: Option<&PathBuf>) -> Result<Option<String>> {
    match (text, file) {
        (Some(text), _) => Ok(Some(text.clone())),
        (None, Some(path)) => crate::features::task::api::file_text(path).map(Some),
        (None, None) => Ok(None),
    }
}

impl Command {
    /// The tool name and request this command stands for.
    pub(crate) fn input(&self) -> Result<(&'static str, Input)> {
        let workspace = |selection: &Selection| selection.workspace.clone().unwrap_or_default();
        let refuse = |code, message| Err(crate::workspaces::Error::new(code, message));
        match self {
            Self::Start {
                kind,
                selection,
                prompt: first,
                model,
                shield_mode,
                host,
                request_id,
                ..
            } => {
                super::shield::validate_mode(shield_mode.as_deref())?;
                Ok((
                    "agent_start",
                    Input {
                        workspace: workspace(selection),
                        kind: Some(kind.clone()),
                        host: host.clone(),
                        prompt: prompt(first.prompt.as_ref(), first.prompt_file.as_ref())?,
                        model: model.clone(),
                        request_id: request_id.clone(),
                        ..Input::default()
                    },
                ))
            }
            Self::List {
                selection,
                refresh,
                page,
            } => Ok((
                "agent_list",
                Input {
                    workspace: workspace(selection),
                    refresh: *refresh,
                    page: page.clone(),
                    ..Input::default()
                },
            )),
            Self::Show {
                agents,
                selection,
                refresh,
            } => Ok((
                "agent_show",
                Input {
                    workspace: workspace(selection),
                    id: agents.first().cloned(),
                    refresh: *refresh,
                    ..Input::default()
                },
            )),
            Self::Message {
                agent,
                selection,
                prompt: message,
                if_operation_sequence,
                request_id,
            } => Ok((
                "agent_message",
                Input {
                    workspace: workspace(selection),
                    id: Some(agent.clone()),
                    prompt: prompt(message.prompt.as_ref(), message.prompt_file.as_ref())?,
                    if_operation_sequence: *if_operation_sequence,
                    request_id: request_id.clone(),
                    ..Input::default()
                },
            )),
            Self::Stop {
                agents,
                selection,
                if_operation_sequence,
                request_id,
            } => Ok((
                "agent_stop",
                Input {
                    workspace: workspace(selection),
                    id: agents.first().cloned(),
                    if_operation_sequence: *if_operation_sequence,
                    request_id: request_id.clone(),
                    ..Input::default()
                },
            )),
            Self::Report { .. } => refuse("invocation", "agent report is a task message request"),
            Self::Attach { .. } => refuse(
                "terminal_required",
                "agent attach requires an interactive terminal",
            ),
            // On macOS the terminal's owner answers before this mapping.
            Self::Read { .. } | Self::Interrupt { .. } | Self::Answer { .. } => {
                refuse("unsupported_platform", "live agent terminals require macOS")
            }
            Self::Wait { .. } | Self::Watch { .. } => refuse(
                "invocation",
                "agent wait and agent watch run in their own process",
            ),
        }
    }
}

/// Whether `name` is a read-only agent tool.
pub(crate) fn read_only(name: &str) -> bool {
    matches!(name, "agent_list" | "agent_show")
}

/// Maps an `agent_*` MCP tool to the CLI command it mirrors.
pub(crate) fn tool(name: &str, value: &Value) -> Option<crate::interface::cli::Command> {
    let text = |field: &str| value[field].as_str().map(str::to_owned);
    let selection = Selection {
        workspace: text("workspace"),
    };
    let agent = text("agent").unwrap_or_default();
    let agents_list = |single: &str, plural: &str| -> Vec<String> {
        if let Some(items) = value[plural].as_array() {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        } else {
            text(single).into_iter().collect()
        }
    };
    let sequence = value["if_operation_sequence"].as_u64();
    let command = match name {
        "agent_start" => Command::Start {
            kind: text("kind").unwrap_or_default(),
            selection,
            prompt: FirstPrompt {
                prompt: text("prompt"),
                prompt_file: None,
            },
            model: text("model"),
            background: true,
            shield_mode: text("shield_mode"),
            host: text("host"),
            resume: text("resume"),
            end_on_done: value["end_on_done"] == true,
            request_id: text("request_id"),
            tags: value["tags"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(key, value)| value.as_str().map(|value| format!("{key}={value}")))
                .collect(),
        },
        "agent_list" => Command::List {
            page: crate::features::pagination::Arguments::from_json(value),
            selection,
            refresh: value["refresh"] == true,
        },
        "agent_show" => Command::Show {
            agents: agents_list("agent", "agents"),
            selection,
            refresh: value["refresh"] == true,
        },
        "agent_message" => Command::Message {
            agent,
            selection,
            prompt: MessagePrompt {
                prompt: text("prompt"),
                prompt_file: None,
            },
            if_operation_sequence: sequence,
            request_id: text("request_id"),
        },
        "agent_stop" => Command::Stop {
            agents: agents_list("agent", "agents"),
            selection,
            if_operation_sequence: sequence,
            request_id: text("request_id"),
        },
        "agent_interrupt" => Command::Interrupt {
            execution: text("execution").unwrap_or_default(),
        },
        "agent_answer" => Command::Answer {
            execution: text("execution").unwrap_or_default(),
            question: text("question").unwrap_or_default(),
            option: text("option").unwrap_or_default(),
        },
        "agent_report" => Command::Report {
            kind: text("kind").unwrap_or_default(),
            text: text("text").unwrap_or_default(),
            selection,
        },
        _ => return None,
    };
    Some(crate::interface::cli::Command::Agent { command })
}
