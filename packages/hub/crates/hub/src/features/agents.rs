//! The agents working in a workspace: capability adapters, durable records and
//! requests. Agent records reference Hub workspaces; they never own their lifecycle.

#[cfg(target_os = "macos")]
pub(crate) mod agy;
pub(crate) mod api;
pub(crate) mod capabilities;
pub(crate) mod claude;
pub(crate) mod codex;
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

use canonic_agent_kit::terminal::Provider;
#[cfg(target_os = "macos")]
pub(crate) use canonic_agent_kit::terminal::{TerminalBusy, TerminalScreen};

/// Hub policy for a known provider or a shell-only handoff.
#[derive(Clone, Copy)]
pub(crate) struct AgentAdapter(Option<Provider>);

impl AgentAdapter {
    #[cfg(test)]
    pub(crate) fn id(self) -> &'static str {
        self.0.map_or("generic", Provider::id)
    }
    pub(crate) fn capabilities(self, connected: bool) -> model::Capabilities {
        use model::Capability;
        if let Some(provider) = self.0 {
            return provider.capabilities(connected);
        }
        let mut capabilities = capabilities::unsupported();
        capabilities.insert(
            "terminal_launch",
            Capability {
                status: "available",
                reason: "A Hub shell in the checkout, without invented agent syntax.",
            },
        );
        capabilities
    }
    #[cfg(unix)]
    fn connect(self, host: &str) -> Result<Box<dyn protocol::Backend>> {
        if self.0 == Some(Provider::Codex) {
            return Ok(Box::new(codex::bridge::CodexHost::connect(host)?));
        }
        Err(Error::new(
            "agent_capability",
            "this adapter connects to no host; use its terminal launch command",
        ))
    }
    pub(crate) fn workspace_handoff_instructions(self, selection: ProjectSelection) -> String {
        match self.0 {
            None => {
                format!(
                    "`{} -w PROJECT#WORKSPACE` opens a shell in the selected checkout. This adapter supplies no agent-specific launch or resume syntax. {}.",
                    selection.command(),
                    selection.condition()
                )
            }
            Some(Provider::Codex) => {
                let command = selection.command();
                format!(
                    "`{command} -w PROJECT#WORKSPACE -- codex` opens a new Codex session in the selected checkout. `{command} -w PROJECT#WORKSPACE -- codex resume -C CHECKOUT SESSION_ID` resumes the identified Codex session with CHECKOUT as its working root. MCP supplies no caller session ID. codex_tui.create_thread, codex_tui.fork_thread and codex_tui.create_worktree do not register Hub workspaces. {}.",
                    selection.condition()
                )
            }
            Some(Provider::Claude) => {
                format!(
                    "`{} -w PROJECT#WORKSPACE -- claude` opens a new Claude Code session in the selected checkout. Hub receives no Claude Code session ID. {}.",
                    selection.command(),
                    selection.condition()
                )
            }
            Some(provider) => {
                format!(
                    "`{} -w PROJECT#WORKSPACE -- {}` opens a new {} session in the selected checkout. Hub receives no {} thread ID. {}.",
                    selection.command(),
                    provider.program(),
                    provider.display_name(),
                    provider.display_name(),
                    selection.condition(),
                )
            }
        }
    }
    fn uses_published_config(self) -> bool {
        self.0.is_some()
    }
    #[cfg(all(unix, any(test, target_os = "macos")))]
    pub(crate) fn supports_detached_terminal(self) -> bool {
        self.0.is_some()
    }
    #[cfg(unix)]
    pub(crate) fn use_storage_temp(self) -> bool {
        self.0 == Some(Provider::Codex)
    }
    fn checkout_arguments(self, root: &Path, checkout: &Path) -> Vec<String> {
        let project = crate::workspaces::project::root_of(root);
        match self.0 {
            Some(Provider::Codex) => codex::trust::launch_arguments(project, checkout),
            Some(provider) => provider.folder_trust().map_or_else(Vec::new, |trust| {
                trust.arguments(checkout, || {
                    crate::workspaces::checkouts::listed(project, checkout)
                })
            }),
            None => Vec::new(),
        }
    }
    fn terminal_command(
        self,
        prefix: &str,
        root: &Path,
        checkout: &Path,
        agent: Option<&model::Agent>,
        model: Option<&str>,
    ) -> Result<String> {
        use capabilities::shell;
        let Some(provider) = self.0 else {
            if model.is_some() {
                return Err(Error::new(
                    "agent_capability",
                    "the generic adapter cannot select a model",
                ));
            }
            return Ok(prefix.to_owned());
        };
        let mut command = format!("{prefix} -- {}", provider.program());
        for argument in self.checkout_arguments(root, checkout) {
            command.push(' ');
            command.push_str(&shell(&argument));
        }
        if let Some(record) = agent.filter(|a| a.verification == model::Verification::Verified)
            && let Some([verb, flag]) = provider.resume_prefix()
        {
            command = format!(
                "{command} {verb} {flag} {} {}",
                shell(&record.checkout.path.to_string_lossy()),
                shell(&record.thread_id)
            );
        }
        if let Some(model) = model {
            // Refuse a model the agent's interactive command can't take.
            let id = provider.id();
            canonic_agent_kit::terminal::terminal_invocation(id, Some(model), None, usize::MAX)
                .map_err(|error| Error::new(error.code, error.message))?;
            command.push_str(" --model ");
            command.push_str(&shell(model));
        }
        Ok(command)
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn prepare_terminal(
        self,
        root: &Path,
        state: &crate::workspaces::model::Registry,
        workspace: &crate::workspaces::model::Workspace,
        program: String,
    ) -> Result<crate::workspaces::client::agent_terminal::TerminalSetup> {
        use crate::integrations::agent_config::publication::checkout::codex_hook_slots;
        use crate::workspaces::client::agent_terminal::TerminalSetup;
        let checkout = &workspace.checkout.path;
        if self.0 == Some(Provider::Claude)
            && let Some(setup) = claude::profile::prepare(root, state, workspace, &program)?
        {
            return Ok(setup);
        }
        // Older managers refuse hook checks for attached folders without published hooks.
        let project = crate::workspaces::project::root_of(root);
        let codex_hook_review = self.0 == Some(Provider::Codex)
            && (matches!(workspace.provider.as_str(), "gate" | "git")
                || codex_hook_slots(project, checkout)
                    .map_or(true, |slots| !slots.published.is_empty()));
        let mut arguments = if codex_hook_review {
            Vec::new()
        } else {
            self.checkout_arguments(root, checkout)
        };
        let program = if let Some(assignment) =
            self.0.and_then(Provider::folder_trust).and_then(|trust| {
                trust.environment(root, checkout, || {
                    crate::workspaces::checkouts::listed(project, checkout)
                })
            }) {
            arguments.splice(0..0, [assignment.to_owned(), program]);
            "/usr/bin/env".into()
        } else {
            program
        };
        Ok(TerminalSetup {
            program,
            arguments,
            codex_hook_review,
            launch_files: None,
            fallback: None,
        })
    }
    /// Antigravity otherwise starts in its own `auto` mode, which can run calls
    /// Shield leaves to it without asking.
    #[cfg(target_os = "macos")]
    fn starts_prompting_with_shield(self) -> bool {
        self.0 == Some(Provider::Agy)
    }
    #[cfg(target_os = "macos")]
    fn shield_permission_mode_arguments(self) -> Option<&'static [&'static str]> {
        self.0.and_then(Provider::automatic_mode)
    }
    fn terminal_turn_observable(self) -> bool {
        self.0.is_some_and(Provider::observable)
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn terminal_screen(self) -> Option<&'static dyn TerminalScreen> {
        self.0.and_then(Provider::screen)
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn supports_relay_resume(self) -> bool {
        self.0.is_some_and(Provider::supports_resume)
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn reporting_agent(self) -> Option<crate::features::reporting::Agent> {
        self.0
            .and_then(|p| crate::features::reporting::Agent::from_id(p.id()))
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

pub(crate) fn adapter(kind: &str) -> Result<AgentAdapter> {
    if crate::integrations::hosts::get(kind).is_some() {
        return Ok(AgentAdapter(Provider::from_id(kind)));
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

pub(crate) fn relay_kinds() -> Vec<&'static str> {
    Provider::ALL.into_iter().map(Provider::id).collect()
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
pub(crate) const RELAY_OBSERVATION_HINT: &str = "This execution is a foreground agent_run turn over protocol pipes and has no interactive terminal to attach to or read. Follow its milestones with agent_wait or hub agent watch, read reports with task_show (section: messages) and wait for the agent_run call or Task result.";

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
        checkout::configure_for_agent(project, checkout, kind);
    }
    let report = directory_access::reconcile_and_hand_over(project, checkout);
    for (agent, error) in &report.errors {
        eprintln!("hub: directory access for {agent} was not updated: {error}");
    }
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) use canonic_agent_kit::terminal::submission;

/// Client identity is self-reported and selects presentation, never authority.
pub(crate) fn resolve(client_name: &str) -> AgentAdapter {
    AgentAdapter(Provider::from_client(client_name))
}
