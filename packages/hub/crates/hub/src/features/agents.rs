//! The agents working in a workspace: capability adapters, durable records and
//! requests. Agent records reference Hub workspaces; they never own their lifecycle.

mod acp;
pub(crate) mod api;
pub(crate) mod capabilities;
pub(crate) mod claude;
pub(crate) mod codex;
mod generic;
pub(crate) mod messages;
#[cfg(any(test, target_os = "macos"))]
pub(crate) mod milestones;
pub(crate) mod model;
pub(crate) mod observation;
pub(crate) mod operations;
pub(crate) mod outbox;
// Only macOS launches managed agent terminals and relays, which use it.
#[cfg(target_os = "macos")]
pub(crate) mod permission_mode;
pub(crate) mod presentation;
pub(crate) mod protocol;
pub(crate) mod read;
#[cfg(target_os = "macos")]
pub(crate) mod relay;
pub(crate) mod shield;
pub(crate) mod state;
pub(crate) mod wait;

pub(crate) mod coordination;
#[cfg(test)]
mod tests;

use crate::workspaces::{Error, Result};
use std::path::Path;

/// Why an observable interactive terminal cannot take a new turn now.
#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalBusy {
    /// A permission, confirmation or choice prompt is on screen.
    Prompt,
    /// The latest screen update shows a running turn.
    Working,
    /// The latest screen update shows no marker, while the terminal's
    /// progress report says a turn runs. This cannot show that a prompt
    /// drawn earlier in the turn was answered.
    Running,
    /// The latest screen update shows no recognizable input prompt.
    Unknown,
}

#[cfg(target_os = "macos")]
impl TerminalBusy {
    pub(crate) fn state(self) -> &'static str {
        match self {
            Self::Prompt => "waiting_prompt",
            Self::Working | Self::Running => "working",
            Self::Unknown => "unknown",
        }
    }

    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Prompt => "the agent is waiting on a prompt that only its user answers",
            Self::Working | Self::Running => "the agent is running a turn",
            Self::Unknown => "the terminal output does not show the agent waiting for input",
        }
    }
}

/// Interactive terminal screen classification for an adapter whose TUI Hub can
/// positively observe.
#[cfg(target_os = "macos")]
pub(crate) trait TerminalScreen: Sync {
    fn progress_report_max(&self) -> usize;
    fn progress(&self, bytes: &[u8]) -> Option<bool>;
    fn frame_start(&self, output: &[u8]) -> usize;
    fn input_ready(&self, output: &[u8], running: bool) -> std::result::Result<(), TerminalBusy>;
    fn prompt_kind(&self, output: &[u8]) -> &'static str;
    fn excerpt(&self, output: &[u8]) -> String;
    fn interrupted(&self, output: &[u8]) -> bool;
}

/// Vendor syntax, capabilities, terminal launch and relay contract for one kind of agent.
pub(crate) trait AgentAdapter: Sync {
    fn id(&self) -> &'static str;
    fn capabilities(&self, connected: bool) -> model::Capabilities;
    #[cfg(unix)]
    fn connect(&self, _host: &str) -> Result<Box<dyn protocol::Backend>> {
        Err(Error::new(
            "agent_capability",
            "this adapter connects to no host; use its terminal launch command",
        ))
    }
    /// Exact MCP client names this adapter recognizes; no executable discovery.
    fn client_names(&self) -> &'static [&'static str];
    fn workspace_handoff_instructions(&self, selection: ProjectSelection) -> String;
    /// Whether this adapter uses Hub's native publication and directory grants.
    fn uses_published_config(&self) -> bool {
        false
    }
    /// Whether `hub agent start` admits a detached macOS PTY terminal.
    #[cfg_attr(
        not(any(target_os = "macos", all(unix, test))),
        expect(dead_code, reason = "detached agent terminals run on macOS")
    )]
    fn supports_detached_terminal(&self) -> bool {
        false
    }
    /// Whether executions for this agent need a workspace-owned non-symlink TMPDIR.
    #[cfg_attr(
        not(unix),
        expect(dead_code, reason = "workspace command execution runs on Unix")
    )]
    fn use_storage_temp(&self) -> bool {
        false
    }
    /// Explicit CLI executable for local terminal launches; `None` defers to
    /// the host catalog's executable list.
    fn terminal_program(&self) -> Option<&'static str> {
        None
    }
    /// Model flag prefix (such as `--model=`) accepted by the interactive CLI.
    fn terminal_model_flag(&self) -> Option<&'static str> {
        None
    }
    /// How an initial prompt is passed to the interactive CLI.
    #[cfg(all(unix, any(test, target_os = "macos")))]
    fn terminal_prompt_syntax(&self) -> capabilities::PromptSyntax {
        capabilities::PromptSyntax::Manual
    }
    /// Extra arguments added after the program for a checkout launch.
    fn checkout_arguments(&self, _root: &Path, _checkout: &Path) -> Vec<String> {
        Vec::new()
    }
    /// Quoted terminal handoff command for this adapter, never containing a prompt.
    fn terminal_command(
        &self,
        prefix: &str,
        root: &Path,
        checkout: &Path,
        _agent: Option<&model::Agent>,
        model: Option<&str>,
    ) -> Result<String> {
        let Some(program) = self.terminal_program() else {
            if model.is_some() {
                return Err(Error::new(
                    "agent_capability",
                    "the generic adapter cannot select a model",
                ));
            }
            return Ok(prefix.to_owned());
        };
        let mut command = format!("{prefix} -- {program}");
        for argument in self.checkout_arguments(root, checkout) {
            command.push(' ');
            command.push_str(&capabilities::shell(&argument));
        }
        if let Some(model) = model {
            if self.terminal_model_flag().is_none() {
                return Err(Error::new(
                    "agent_capability",
                    "this adapter cannot select a model",
                ));
            }
            command.push_str(" --model ");
            command.push_str(&capabilities::shell(model));
        }
        Ok(command)
    }
    /// Adapter-specific launch preparation for a macOS managed terminal or relay.
    #[cfg(target_os = "macos")]
    fn prepare_terminal(
        &self,
        root: &Path,
        _state: &crate::workspaces::model::Registry,
        workspace: &crate::workspaces::model::Workspace,
        program: String,
    ) -> Result<crate::workspaces::client::agent_terminal::TerminalSetup> {
        Ok(crate::workspaces::client::agent_terminal::TerminalSetup {
            program,
            arguments: self.checkout_arguments(root, &workspace.checkout.path),
            codex_hook_review: false,
            launch_files: None,
            fallback: None,
        })
    }
    /// Launch arguments to add when Shield enforces the checkout's tool calls.
    #[cfg(target_os = "macos")]
    fn shield_permission_mode_arguments(&self) -> Option<&'static [&'static str]> {
        None
    }
    /// Whether Hub can observe turn state from this agent's interactive screen.
    fn terminal_turn_observable(&self) -> bool {
        false
    }
    /// Screen observer and message encoder for interactive terminals.
    #[cfg(target_os = "macos")]
    fn terminal_screen(&self) -> Option<&'static dyn TerminalScreen> {
        None
    }
    /// Whether `agent_run` supports foreground native relay turns for this kind.
    fn supports_relay(&self) -> bool {
        false
    }
    /// Whether `agent_run` supports single-use `resume` continuation tokens.
    #[cfg_attr(
        not(target_os = "macos"),
        expect(dead_code, reason = "foreground relay runs on macOS")
    )]
    fn supports_relay_resume(&self) -> bool {
        false
    }
    /// Run-report agent facet for foreground relay executions.
    #[cfg_attr(
        not(target_os = "macos"),
        expect(dead_code, reason = "foreground relay measurement runs on macOS")
    )]
    fn reporting_agent(&self) -> Option<crate::features::reporting::Agent> {
        None
    }
    /// Native foreground relay protocol configuration.
    #[cfg(target_os = "macos")]
    fn relay_config(&self) -> Option<relay::AdapterConfig> {
        None
    }
}

/// How a handoff command selects its project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProjectSelection {
    /// The server found the project from the agent's working directory, so a
    /// terminal there or in one of the project's checkouts selects it too.
    Discovered,
    /// The server was given its project, or found none.
    Explicit,
}

impl ProjectSelection {
    pub(crate) fn of(cli: &crate::interface::cli::Cli) -> Self {
        if !cli.root_explicit && crate::workspaces::project::locate(&cli.root, false).is_ok() {
            Self::Discovered
        } else {
            Self::Explicit
        }
    }

    /// The `hub` invocation that precedes a handoff's subcommand.
    fn command(self) -> &'static str {
        match self {
            Self::Discovered => "hub",
            Self::Explicit => "hub --project ROOT",
        }
    }

    /// How the terminal's directory and explicit project selection interact.
    fn condition(self) -> &'static str {
        match self {
            Self::Discovered => {
                "A terminal in this project or one of its checkouts selects the project; --project ROOT selects it from elsewhere. Values containing spaces or shell metacharacters require shell quoting"
            }
            Self::Explicit => {
                "--project ROOT selects the project; without it, the terminal's current directory selects the project. Values containing spaces or shell metacharacters require shell quoting"
            }
        }
    }
}

static ADAPTERS: &[&dyn AgentAdapter] = &[
    &codex::Codex,
    &claude::Claude,
    &acp::GEMINI,
    &acp::AGY,
    &acp::COPILOT_CLI,
    &acp::OPENCODE,
];

/// The adapter serving `kind`: a first-class adapter or the generic adapter for
/// another CLI agent of Hub's host catalog.
pub(crate) fn adapter(kind: &str) -> Result<&'static dyn AgentAdapter> {
    if let Some(adapter) = ADAPTERS
        .iter()
        .copied()
        .find(|adapter| adapter.id() == kind)
    {
        return Ok(adapter);
    }
    if crate::integrations::hosts::get(kind).is_some() {
        return Ok(&generic::Generic);
    }
    let mut error = Error::new(
        "agent_capability",
        format!(
            "unknown agent kind {kind}; name codex, claude, gemini, agy, copilot-cli, opencode or another agent ID Hub supports"
        ),
    );
    error.context.insert("kind".into(), kind.into());
    Err(error)
}

/// Every adapter ID that supports foreground `agent_run` relays, in adapter order.
pub(crate) fn relay_kinds() -> Vec<&'static str> {
    ADAPTERS
        .iter()
        .copied()
        .filter(|adapter| adapter.supports_relay())
        .map(AgentAdapter::id)
        .collect()
}

/// The command that attaches a terminal to the agent terminal `execution` of
/// the project holding state `root`.
pub(crate) fn attach_command(root: &Path, execution: &str) -> String {
    crate::workspaces::project::command(root, &format!("agent attach {execution}"))
}

/// Whether Hub can observe an interactive terminal's turn state (for example
/// Claude Code screens or Codex OSC 7501 status reports).
pub(crate) fn terminal_turn_observable(kind: &str) -> bool {
    adapter(kind).is_ok_and(AgentAdapter::terminal_turn_observable)
}

pub(crate) const TERMINAL_OBSERVATION_HINT: &str = "Hub cannot infer turn state from this interactive terminal. Attach to inspect it, or follow agent reports, task changes and process exit with agent_wait or hub agent watch.";
pub(crate) const RELAY_OBSERVATION_HINT: &str = "This execution is a foreground agent_run turn over protocol pipes and has no interactive terminal to attach to or watch. Read reports with task_show (section: messages) and wait for the agent_run call or Task result.";

/// A terminal whose capture ended while its execution is unfinished.
#[cfg(target_os = "macos")]
pub(crate) const CLOSED_TERMINAL_HINT: &str = "The terminal closed and takes no more input, but Hub has not recorded its process's exit. Check again in a moment. If the execution stays unfinished, stop it with stop_tool before you replace the agent.";

/// The commands that stop a terminal's execution from anywhere in its project.
pub(crate) fn stop_actions(root: &Path, execution: &str, report: &mut serde_json::Value) {
    report["stop_command"] = serde_json::json!(crate::workspaces::project::command(
        root,
        &format!("process stop --execution {execution}")
    ));
    report["stop_tool"] = serde_json::json!({"tool":"process_stop","arguments":{
        "project":crate::workspaces::project::root_of(root),
        "execution":execution,
    }});
}

/// Try the reviewed checkout publisher once. Missing integrations affect what
/// the agent can use, never whether Hub can start it. Attached folders and the
/// project itself are not managed checkouts.
pub(crate) fn prepare_publication(
    root: &Path,
    workspace: &crate::workspaces::model::Workspace,
    kind: &str,
) {
    use crate::integrations::agent_config::{directory_access, publication::checkout};
    if !adapter(kind).is_ok_and(AgentAdapter::uses_published_config)
        || workspace.removal.is_some()
        || crate::workspaces::storage::verify(&workspace.checkout).is_err()
    {
        return;
    }
    let checkout = &workspace.checkout.path;
    let project = crate::workspaces::project::root_of(root);
    if project != checkout
        && (workspace.git_receipt.is_some() || workspace.gate_receipt.is_some())
        && checkout::readiness(project, checkout, kind).is_some()
        && crate::workspaces::checkouts::listed(project, checkout)
    {
        checkout::configure(project, checkout);
    }
    let report = directory_access::reconcile_and_hand_over(project, checkout);
    for (agent, error) in &report.errors {
        eprintln!("hub: directory access for {agent} was not updated: {error}");
    }
}

/// The bytes that enter `prompt` as one pasted turn and submit it. Only
/// newlines and tabs are allowed as controls, so a message can never send a
/// key press that answers a prompt.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn submission(prompt: &str) -> Option<Vec<u8>> {
    if prompt.trim().is_empty()
        || prompt
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        return None;
    }
    let mut bytes = b"\x1b[200~".to_vec();
    bytes.extend_from_slice(prompt.as_bytes());
    bytes.extend_from_slice(b"\x1b[201~\r");
    Some(bytes)
}

/// Client identity is self-reported and selects presentation, never authority.
pub(crate) fn resolve(client_name: &str) -> &'static dyn AgentAdapter {
    ADAPTERS
        .iter()
        .copied()
        .find(|adapter| adapter.client_names().contains(&client_name))
        .unwrap_or(&generic::Generic)
}
