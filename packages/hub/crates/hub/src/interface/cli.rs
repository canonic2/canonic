//! Hub's command-line arguments.

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::{ffi::OsString, path::PathBuf};

/// A resource `workspace remove` keeps instead of deleting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Keep {
    /// The managed checkout folder.
    Checkout,
    /// Branches the workspace created.
    Branches,
    /// Data, temporary files, named volumes and finished command history.
    Data,
    /// The removed-workspace record, with its task, plan and notes.
    Record,
}

impl Keep {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Checkout => "checkout",
            Self::Branches => "branches",
            Self::Data => "data",
            Self::Record => "record",
        }
    }
}

/// What `workspace remove` deletes besides the registration. The default deletes
/// every resource Hub owns and, once nothing is left, the removed-workspace
/// record. Keeping the checkout or the data keeps the record too.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct RemovalOptions {
    /// Keep this resource instead of deleting it; repeat for several.
    #[arg(long, value_enum, value_name = "RESOURCE")]
    pub keep: Vec<Keep>,
    /// Permanently discard uncommitted files when deleting the managed checkout.
    #[arg(long)]
    pub discard_changes: bool,
    /// Require the record to be forgotten: refuse instead of keeping it when
    /// the checkout or the data is kept. Forgetting is the default.
    #[arg(long)]
    pub forget: bool,
    /// The execution IDs included in the removal review, even when empty.
    #[arg(skip)]
    pub(crate) reviewed_stops: Option<Vec<String>>,
    /// Per-workspace approvals held while an MCP form is open.
    #[arg(skip)]
    pub(crate) reviewed_batch: Option<std::sync::Arc<super::batch::cleanup::Approval>>,
}

impl RemovalOptions {
    pub(crate) fn keeps(&self, resource: Keep) -> bool {
        self.keep.contains(&resource)
    }

    /// Whether the caller chose anything besides the defaults.
    pub(crate) fn chosen(&self) -> bool {
        !self.keep.is_empty() || self.discard_changes || self.forget
    }

    pub(crate) fn selection(&self) -> crate::workspaces::model::CleanupSelection {
        crate::workspaces::model::CleanupSelection {
            discard_changes: self.discard_changes,
            worktree: !self.keeps(Keep::Checkout),
            branches: !self.keeps(Keep::Branches),
            data: !self.keeps(Keep::Data),
            history: self.forget
                || ![Keep::Record, Keep::Checkout, Keep::Data]
                    .into_iter()
                    .any(|kept| self.keeps(kept)),
        }
    }

    /// Refuses combinations that contradict themselves before any effect.
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.discard_changes && self.keeps(Keep::Checkout) {
            return Err("--discard-changes conflicts with --keep checkout");
        }
        if self.forget && self.keeps(Keep::Record) {
            return Err("--forget conflicts with --keep record");
        }
        if self.forget && self.keeps(Keep::Checkout) {
            return Err("--forget needs the checkout deleted; drop --keep checkout");
        }
        if self.forget && self.keeps(Keep::Data) {
            return Err("--forget needs the data deleted; drop --keep data");
        }
        Ok(())
    }
}

/// Arguments accepted by the Hub executable.
#[derive(Debug, Clone)]
pub struct Cli {
    /// Project directory from `--project`.
    pub root: PathBuf,
    /// Whether the caller selected a project instead of requesting discovery.
    pub root_explicit: bool,
    /// The project configuration file from `--config`, absolute.
    pub config: Option<PathBuf>,
    /// The agent configuration marker from `--agent-config`, absolute.
    pub agent_config: Option<PathBuf>,
    /// Emit a versioned JSON result (config schema always emits raw JSON Schema).
    pub json: bool,
    /// Command to execute.
    pub command: Command,
}

/// Clap input retains the distinction between omitted and explicit roots.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "hub",
    version,
    about = "Coding workspaces with goals, plans, agents and execution",
    after_help = "`hub workspace create <name>` creates a coding workspace. Agent-native thread \
                  or worktree creation does not register a Hub workspace. A workspace keeps goals, plans, progress, agents, \
                  execution resources and data together. Creation prepares its checkout; it does not start \
                  an agent or application services.\n\n\
                  Shortcut: `hub -- <command>` is `hub shell -- <command>`: it runs the \
                  command on a terminal in the workspace whose checkout contains the current directory. \
                  Use `hub -w WORKSPACE -- <command>` (or `--workspace WORKSPACE`) to select another \
                  workspace, and `hub -w WORKSPACE` alone to open its default shell."
)]
struct Arguments {
    /// Project directory; defaults to the project containing the current directory.
    #[arg(
        long = "project",
        value_name = "PATH",
        global = true,
        default_value = "."
    )]
    root: Option<PathBuf>,
    /// Project configuration file, instead of hub.yml or .config/hub.yml in the checkout.
    #[arg(long = "config", value_name = "PATH", global = true)]
    config: Option<PathBuf>,
    /// Agent configuration marker, instead of .hub/config.yml or .config/hub/config.yml in the project.
    #[arg(long = "agent-config", value_name = "PATH", global = true)]
    agent_config: Option<PathBuf>,
    /// Print one versioned JSON result (config schema prints raw JSON Schema).
    #[arg(long, global = true)]
    json: bool,
    /// Command to execute.
    #[command(subcommand)]
    command: Command,
}

impl Cli {
    fn from_arguments(arguments: Arguments, root_explicit: bool) -> Self {
        // Relative paths name files from the invoking directory, never from
        // a manager's or the selected project's.
        let absolute = |path: PathBuf| {
            std::env::current_dir().map_or(path.clone(), |cwd| {
                crate::features::configuration::location::absolute(&path, &cwd)
            })
        };
        Self {
            root_explicit,
            root: arguments.root.unwrap_or_else(|| PathBuf::from(".")),
            config: arguments.config.map(absolute),
            agent_config: arguments.agent_config.map(absolute),
            json: arguments.json,
            command: arguments.command,
        }
    }
}

impl CommandFactory for Cli {
    fn command() -> clap::Command {
        Arguments::command()
    }

    fn command_for_update() -> clap::Command {
        Arguments::command_for_update()
    }
}

impl FromArgMatches for Cli {
    fn from_arg_matches(matches: &clap::ArgMatches) -> Result<Self, clap::Error> {
        let explicit = matches.value_source("root") == Some(clap::parser::ValueSource::CommandLine);
        Arguments::from_arg_matches(matches)
            .map(|arguments| Self::from_arguments(arguments, explicit))
    }

    fn update_from_arg_matches(&mut self, matches: &clap::ArgMatches) -> Result<(), clap::Error> {
        let mut arguments = Arguments {
            root: self.root_explicit.then(|| self.root.clone()),
            config: self.config.clone(),
            agent_config: self.agent_config.clone(),
            json: self.json,
            command: self.command.clone(),
        };
        let explicit = self.root_explicit
            || matches.value_source("root") == Some(clap::parser::ValueSource::CommandLine);
        arguments.update_from_arg_matches(matches)?;
        *self = Self::from_arguments(arguments, explicit);
        Ok(())
    }
}

impl Parser for Cli {}

impl Cli {
    /// Parses process arguments, expanding the `hub -- <command>` and
    /// `hub -w WORKSPACE` shortcuts.
    #[must_use]
    pub fn from_args() -> Self {
        let arguments: Vec<OsString> = std::env::args_os().collect();
        guard(&arguments).unwrap_or_else(|| Self::parse_from(shortcut(arguments)))
    }
}

/// The guard the manager starts for every launch, `hub --json process-guard
/// PLAN SERVICE`, parsed without building clap's whole command tree. Any other
/// shape, including an operand clap would read as an option, returns `None`.
fn guard(arguments: &[OsString]) -> Option<Cli> {
    let (json, command, plan, service) = match arguments {
        [_, command, plan, service] => (false, command, plan, service),
        [_, json, command, plan, service] if json == "--json" => (true, command, plan, service),
        _ => return None,
    };
    let service = service.to_str()?;
    let operands = !plan.as_encoded_bytes().starts_with(b"-") && !service.starts_with('-');
    (command == "process-guard" && operands).then(|| Cli {
        root_explicit: false,
        root: PathBuf::from("."),
        config: None,
        agent_config: None,
        json,
        command: Command::ProcessGuard {
            plan: PathBuf::from(plan),
            service: service.to_owned(),
        },
    })
}

/// Rewrites `hub [global options] [--workspace WORKSPACE] -- <command>`, and
/// `hub [global options] --workspace WORKSPACE` with nothing after it, to a
/// `shell` call. Workspace options follow the inserted subcommand; unknown
/// arguments leave the call unchanged for clap to judge.
pub fn shortcut(arguments: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut arguments: Vec<OsString> = arguments.into_iter().collect();
    let mut index = 1;
    let mut workspace_index = None;
    loop {
        let Some(argument) = arguments.get(index).map(|a| a.to_str()) else {
            // Only a workspace selection: open its default shell.
            if let Some(at) = workspace_index {
                arguments.insert(at, "shell".into());
            }
            break;
        };
        let Some(argument) = argument else { break };
        match argument {
            "--" => {
                let at = workspace_index.unwrap_or(index);
                arguments.insert(at, "shell".into());
                break;
            }
            "--json" => index += 1,
            "--project" | "--config" | "--agent-config" => index += 2,
            _ if argument.starts_with("--project=")
                || argument.starts_with("--config=")
                || argument.starts_with("--agent-config=") =>
            {
                index += 1;
            }
            "--workspace" | "-w" => {
                workspace_index.get_or_insert(index);
                index += 2;
            }
            _ if argument.starts_with("--workspace=") || argument.starts_with("-w") => {
                workspace_index.get_or_insert(index);
                index += 1;
            }
            _ => break,
        }
    }
    arguments
}

/// Workspace lifecycle: checkout, registration, inspection, removal and data.
#[derive(Debug, Clone, Subcommand)]
pub enum WorkspaceCommand {
    /// Retry blocked checkouts, with their recorded revision selection or a revised one, preserving tasks.
    ///
    /// Asks before running checkout hook commands you haven't decided on; without a terminal it refuses.
    Prepare {
        /// Workspace ID, name or project#workspace; repeat for several. Defaults to the current directory.
        #[arg(short = 'w', long, value_name = "WORKSPACE")]
        workspace: Vec<String>,
        /// Workspace IDs, names or project#workspace addresses.
        #[arg(value_name = "WORKSPACE")]
        workspaces: Vec<String>,
        /// Pin the exact attempt with --generation; otherwise select the current attempt.
        #[arg(long, requires = "generation")]
        operation: Option<String>,
        /// Pin the generation of --operation.
        #[arg(long, requires = "operation")]
        generation: Option<String>,
        /// Exact retry ID for replay, 32 lowercase hex digits. Omit to admit a new same-selection retry.
        #[arg(long)]
        request_id: Option<String>,
        /// Revised committed revision for an ordinary Git new branch; omit to retry the recorded one.
        #[arg(long, conflicts_with = "repo_from")]
        from: Option<String>,
        /// Complete replacement Gate selection, repeated as REPOSITORY=REVISION; omit to retry the recorded one.
        #[arg(long)]
        repo_from: Vec<String>,
        /// Return the durable operation without waiting.
        #[arg(long)]
        no_wait: bool,
    },
    /// Register a user-owned directory and, when needed, the project root; run no configured target. Sets up Shield in a Git worktree of a project that uses it.
    Attach {
        #[command(flatten)]
        initial: crate::features::task::initial::Initial,
        /// Display name, unique within the selected project (--project).
        name: String,
        /// Existing checkout or non-Git directory.
        path: PathBuf,
        /// Retry identity: 32 lowercase hex digits; generated when omitted.
        #[arg(long)]
        request_id: Option<String>,
        /// Return the durable operation handle without waiting for completion.
        #[arg(long)]
        no_wait: bool,
        /// directory (default) or gate: a ready combined worktree checked through Gate.
        #[arg(long, default_value = "directory", value_parser = ["directory", "gate"])]
        provider: String,
    },
    /// Create one or more checkouts in parallel and register the project. Git and Gate projects need no hub.yml.
    ///
    /// Asks before running checkout hook commands you haven't decided on; without a terminal it refuses.
    Create {
        #[command(flatten)]
        initial: crate::features::task::initial::Initial,
        /// Workspace names, local/remote branches, GitHub PR/issue URLs, owner/repo#issue,
        /// or full Trello card URLs. References derive workspace names and branches.
        #[arg(required = true, num_args = 1.., value_name = "NAME")]
        names: Vec<String>,
        /// New destination with an existing parent; defaults to `../<repository>-<name>`,
        /// or to `.gate/worktrees/<name>` with checkout.location gate.
        #[arg(long)]
        path: Option<PathBuf>,
        /// Workspace branch; defaults to the workspace name. With git it must not exist yet;
        /// with gate an unoccupied one is reused and a missing one is created.
        /// Overrides the branch inferred from a reference.
        #[arg(long, conflicts_with = "existing_branch")]
        branch: Option<String>,
        /// Use an unoccupied local branch at its tip; with gate it is created in
        /// repositories where absent, with git it must exist. To combine it with
        /// --repo-from, use --branch, which also reuses an unoccupied branch with gate.
        #[arg(long, conflicts_with = "from")]
        existing_branch: Option<String>,
        /// Starting revision; defaults to the fetched integration or remote default branch.
        /// With gate, use --repo-from.
        #[arg(long)]
        from: Option<String>,
        /// Resolve explicit revisions in this registered workspace; default: caller checkout.
        #[arg(long)]
        source: Option<String>,
        /// Workspace supplying checkout.copy paths; default: the project root.
        #[arg(long)]
        copy_source: Option<String>,
        /// Use cached remote refs explicitly instead of fetching the selected base.
        #[arg(long)]
        no_fetch: bool,
        /// Gate repository ID and local starting revision; repeat for each repository.
        #[arg(long, value_name = "REPOSITORY=REVISION", conflicts_with_all = ["from", "existing_branch"])]
        repo_from: Vec<String>,
        #[arg(long)]
        request_id: Option<String>,
        #[arg(long)]
        no_wait: bool,
        /// git or gate (a combined worktree through the installed Gate CLI); defaults to
        /// checkout.provider in --project's hub.yml, else gate in a Gate worktree or git.
        #[arg(long, value_parser = ["git", "gate"])]
        provider: Option<String>,
        /// Skip copying the checkout.copy paths of hub.yml into the new workspace.
        #[arg(long)]
        no_copy: bool,
        /// Open the default owned shell after creation.
        #[arg(long, conflicts_with = "no_wait")]
        shell: bool,
        /// Run a command in an owned terminal after creation, preserving its arguments.
        #[arg(last = true, conflicts_with = "no_wait")]
        command: Vec<String>,
    },
    /// Remove a workspace and delete its checkout, merged branches and data unless kept.
    ///
    /// The review summarizes what is deleted and kept; confirming it also stops the
    /// workspace's running services and commands. Once nothing is left, the
    /// removed-workspace record, with its goal, plan and notes, is forgotten too;
    /// --keep record, --keep checkout or --keep data keeps it, and so does a
    /// partial removal. Run from the workspace's own hub shell or process exec, it
    /// stops the workspace's other work, removes the workspace when that session
    /// exits and keeps the record.
    Remove {
        /// Workspace ID, unambiguous name or project#workspace address; repeat for several.
        /// Defaults to the workspace containing the current directory.
        #[arg(short = 'w', long, value_name = "WORKSPACE")]
        workspace: Vec<String>,
        /// Workspace IDs, unambiguous names or project#workspace addresses.
        #[arg(value_name = "WORKSPACE")]
        workspaces: Vec<String>,
        #[command(flatten)]
        removal: RemovalOptions,
        /// Assess every resource and blocker without selection, prompts or deletion.
        #[arg(long, conflicts_with_all = ["keep", "discard_changes", "forget", "confirm", "request_id", "no_wait", "allow_self_stop"])]
        dry_run: bool,
        /// Delete exactly the inventory printed with this digest.
        #[arg(long, value_name = "DIGEST")]
        confirm: Option<String>,
        #[arg(long)]
        request_id: Option<String>,
        /// Return the operation handle without waiting for deletion.
        #[arg(long)]
        no_wait: bool,
        /// From inside the workspace, end this session now instead of closing the
        /// workspace when the session exits.
        #[arg(long, conflicts_with_all = ["forget", "no_wait"])]
        allow_self_stop: bool,
    },
    /// Review and clear one or more workspaces' data and volumes; --json shows the inventory.
    DataReset {
        /// Workspace ID or name, a removed workspace by its ID; repeat for several. Defaults to the current directory.
        #[arg(short = 'w', long, value_name = "WORKSPACE")]
        workspace: Vec<String>,
        /// Workspace IDs or names to reset.
        #[arg(value_name = "WORKSPACE")]
        workspaces: Vec<String>,
        /// Delete exactly the inventory printed with this digest.
        #[arg(long, value_name = "DIGEST")]
        confirm: Option<String>,
        #[arg(long)]
        request_id: Option<String>,
        /// Return the operation handle without waiting for deletion.
        #[arg(long)]
        no_wait: bool,
    },
    /// List the project's workspaces with task progress and runtime state.
    List {
        #[command(flatten)]
        page: crate::features::pagination::Arguments,
        #[command(flatten)]
        filters: crate::features::task::filter::Filters,
        /// Include removed workspaces and their retained cleanup details.
        #[arg(long)]
        removed: bool,
        /// Return full workspace records instead of compact summaries.
        #[arg(long)]
        details: bool,
    },
    /// Show one or more workspaces: checkout, provider, operations, processes, agents and task summary.
    Show {
        /// Workspace ID, name or project#workspace; repeat for several. Defaults to the current directory.
        #[arg(short = 'w', long, value_name = "WORKSPACE")]
        workspace: Vec<String>,
        /// Workspace IDs, names or project#workspace addresses.
        #[arg(value_name = "WORKSPACE")]
        workspaces: Vec<String>,
    },
}

/// Hub's available commands.
#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Install the latest stable release of the command.
    Update {
        /// Show whether an update is available without installing it.
        #[arg(long)]
        check: bool,
    },
    /// Private implementation worker; requires a verified frontend bootstrap.
    #[command(hide = true, name = "__mcp-worker")]
    McpWorker { bootstrap: PathBuf },
    /// Publish a verified update receipt for an installer-owned executable.
    #[command(hide = true, name = "__mcp-installation")]
    McpInstallation { executable: PathBuf },
    #[command(flatten)]
    Planning(crate::features::task::api::Commands),
    /// Inspect or remove measured foreground agent runs for this project.
    Report {
        #[command(subcommand)]
        command: crate::features::reporting::Command,
    },
    /// Inspect private agent traces retained across workspaces.
    Trace {
        #[command(subcommand)]
        command: crate::features::tracing::Command,
    },
    #[cfg(target_os = "macos")]
    #[command(hide = true, name = "__trace-hook")]
    TraceHook {
        host: crate::features::tracing::Host,
    },
    /// Start, inspect, message or stop the agents working in a workspace.
    Agent {
        #[command(subcommand)]
        command: crate::features::agents::api::Command,
    },
    /// Discover and enable optional workflow tools, bind their work and prepare native launches.
    Plugin {
        #[command(subcommand)]
        command: crate::features::plugins::api::Command,
    },
    /// Sign in to Canonic and manage a project's hosted development proxy.
    #[cfg(any(unix, windows))]
    Proxy {
        #[command(subcommand)]
        command: crate::integrations::proxy::ProxyCommand,
    },
    /// Serve Hub's tools to AI agents over MCP, or register that server with agents.
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Connect agents and register this project. Repeat to check or repair, use --select to change agents.
    Setup(SetupArgs),
    /// Inspect configuration or sync a declared development secret file.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Review project-suggested process secret grants on this host.
    #[command(alias = "secrets")]
    Secret {
        #[command(subcommand)]
        command: SecretsCommand,
    },
    /// Review the commands this project's checkout hooks run.
    Hook {
        #[command(subcommand)]
        command: HookCommand,
    },
    /// Create a starter hub.yml for services and commands without configuring agents.
    Init {
        /// Create hub.local.yml instead; requires a valid hub.yml.
        #[arg(long)]
        local: bool,
        /// Checkout provider recorded in hub.yml for `hub workspace create`.
        #[arg(long, conflicts_with = "local", value_parser = ["git", "gate", "directory"])]
        provider: Option<String>,
    },
    /// Create, attach, inspect or remove retained coding workspaces.
    Workspace {
        #[command(subcommand)]
        command: WorkspaceCommand,
    },
    /// Open an owned interactive terminal in the workspace's environment; starts no services.
    Shell {
        /// Workspace ID, name or project#workspace; defaults to the current checkout.
        #[arg(short = 'w', long, value_name = "WORKSPACE")]
        workspace: Option<String>,
        /// Borrow the exact ready services of a live execution in this workspace.
        #[arg(long)]
        execution: Option<String>,
        /// Shell executable; defaults to $SHELL, then /bin/sh.
        #[arg(long)]
        shell: Option<String>,
        /// Terminal deadline in milliseconds; none by default.
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Resolve the named development secret profile for this shell.
        #[arg(long = "secrets", value_name = "PROFILE")]
        secret_profile: Option<String>,
        /// A command to run on the terminal instead of the shell.
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Run, inspect and stop a workspace's services and commands, and control the project's gateway.
    Process {
        #[command(subcommand)]
        command: ProcessCommand,
    },
    #[command(hide = true)]
    ProcessGuard { plan: PathBuf, service: String },
    #[command(hide = true)]
    HookChild,
    #[cfg(target_os = "macos")]
    #[command(hide = true)]
    AgentTerminalOwner { state: PathBuf },
    #[command(hide = true)]
    ProcessGateway { root: PathBuf },
    #[command(hide = true)]
    TerminalChild {
        /// Guard report that must publish this helper's native birth before exec.
        #[arg(long)]
        receipt: Option<PathBuf>,
        /// The `argv[0]` for the command; defaults to its path.
        #[arg(long)]
        program: Option<String>,
        /// A Seatbelt profile applied before the command runs.
        #[arg(long)]
        profile: Option<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    #[command(hide = true)]
    SandboxChild {
        /// The Seatbelt profile applied before the command runs.
        #[arg(long)]
        profile: String,
        /// The `argv[0]` for the command; defaults to its path.
        #[arg(long)]
        program: Option<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Show the project and your place in it: manager, current or hosting workspace and agent configuration; starts nothing.
    Status,
    /// List, search or read Hub's bundled documentation.
    Docs {
        #[command(subcommand)]
        command: DocsCommand,
    },
    /// Show or cancel a durable operation.
    Operation {
        #[command(subcommand)]
        command: OperationCommand,
    },
    /// Inspect or stop the private local manager that owns workspace lifecycles.
    Manager {
        #[command(subcommand)]
        command: ManagerCommand,
    },
    /// Check platform support, tools, detected agent hosts, the manager and gateway; changes nothing.
    Doctor {
        /// Check incoming Compose volume ownership for this exact execution.
        #[arg(long)]
        execution: Option<String>,
    },
    /// Statically analyze project agent instructions, skills, rules and definitions; changes nothing.
    Lint(crate::features::lint::api::Args),
}

impl Command {
    /// `hub shell` in `workspace`, running `command` or the default shell.
    pub(crate) fn shell(workspace: Option<String>, command: Vec<String>) -> Self {
        Self::Shell {
            workspace,
            execution: None,
            shell: None,
            timeout_ms: None,
            secret_profile: None,
            command,
        }
    }

    /// Whether this is `hub shell`.
    pub(crate) fn is_shell(&self) -> bool {
        matches!(self, Self::Shell { .. })
    }
}

/// Services and commands running for a workspace, and the project's gateway.
/// Commands select their workspace with `-w`, defaulting to the workspace whose
/// checkout contains the current directory. `gateway` acts on the project,
/// `forget` names an execution, and `stop` takes `-w` or `--execution`.
#[derive(Debug, Clone, Subcommand)]
pub enum ProcessCommand {
    /// Freeze an owned Compose group or member, retaining its containers and memory.
    Pause {
        #[command(flatten)]
        selection: ContainerSelection,
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Retry identity: 32 lowercase hex digits. Repeating it returns the same operation.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Resume a paused Compose group or member.
    Resume {
        #[command(flatten)]
        selection: ContainerSelection,
        #[arg(long)]
        wait_ready: bool,
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Retry identity: 32 lowercase hex digits. Repeating it returns the same operation.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Sample CPU, memory and PIDs for exact owned Compose containers.
    Stats {
        #[command(flatten)]
        selection: ContainerSelection,
    },
    /// Page a workspace's executions, instances and generations (default 10).
    List {
        #[arg(short = 'w', long)]
        workspace: Option<String>,
        /// Show only starting or running work supervised by the current manager.
        #[arg(long)]
        running: bool,
        #[command(flatten)]
        page: crate::features::pagination::Arguments,
    },
    /// Run explicit service or command targets and their declared dependencies.
    Run {
        /// Explicit target names; no default or run-all target is inferred.
        #[arg(required = true, num_args = 1..)]
        targets: Vec<String>,
        /// Workspace ID, name or project#workspace; defaults to the current checkout.
        #[arg(short = 'w', long, value_name = "WORKSPACE")]
        workspace: Option<String>,
        /// Retain a durable execution owner; only service roots support detach.
        #[arg(long)]
        detach: bool,
        /// Include private captured output with a failed run.
        #[arg(long)]
        show_private: bool,
        /// Retry identity: 32 lowercase hex digits, generated when omitted. Repeating it with
        /// the same targets returns the original execution instead of starting another.
        #[arg(long)]
        request_id: Option<String>,
        /// Override a top-level environment value; repeat for multiple keys.
        #[arg(long, value_name = "NAME=VALUE")]
        set_env: Vec<String>,
    },
    /// Run an exact command (after --) with the workspace's environment.
    Exec {
        /// Workspace ID, name or project#workspace; defaults to the current checkout.
        #[arg(short = 'w', long, value_name = "WORKSPACE")]
        workspace: Option<String>,
        /// Borrow the exact ready services of a live execution in this workspace.
        #[arg(long)]
        execution: Option<String>,
        /// Owned Compose target containing the selected container.
        #[arg(long, requires_all = ["execution", "service"])]
        target: Option<String>,
        /// Internal Compose service name; requires --target and --execution.
        #[arg(long, requires = "target")]
        service: Option<String>,
        /// Folder to run in, relative to the checkout and inside it; defaults to the checkout root.
        #[arg(long, value_name = "PATH", conflicts_with = "target")]
        cwd: Option<String>,
        /// Deadline in milliseconds; none by default.
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Retry identity: 32 lowercase hex digits, generated when omitted. Repeating it with
        /// the same command returns the original execution instead of running it again.
        #[arg(long)]
        request_id: Option<String>,
        /// Run in every registered workspace of the selected project.
        #[arg(long, conflicts_with_all = ["workspace", "execution", "target", "service", "cwd", "request_id"])]
        all_workspaces: bool,
        /// List the selected workspaces and checkout availability without running the command.
        #[arg(long, requires = "all_workspaces")]
        dry_run: bool,
        /// Maximum concurrent workspace commands (default: 1).
        #[arg(long, requires = "all_workspaces", value_name = "N")]
        jobs: Option<std::num::NonZeroUsize>,
        /// Executable and arguments, passed exactly.
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Restart a process service or one owned Compose container.
    Restart {
        #[arg(short = 'w', long)]
        workspace: Option<String>,
        #[arg(long)]
        execution: String,
        #[arg(long)]
        target: String,
        /// Internal Compose service name. Omit for a process service.
        #[arg(long)]
        service: Option<String>,
        /// For Compose, wait for the new container health check. Process services always wait for readiness.
        #[arg(long)]
        wait_ready: bool,
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Retry identity: 32 lowercase hex digits. Repeating it returns the same restart.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Replace one owned Compose container with one that has the current configuration.
    Recreate {
        #[arg(short = 'w', long)]
        workspace: Option<String>,
        #[arg(long)]
        execution: String,
        #[arg(long)]
        target: String,
        /// Internal Compose service name.
        #[arg(long)]
        service: String,
        /// Wait for the new container's health check to pass.
        #[arg(long)]
        wait_ready: bool,
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Retry identity: 32 lowercase hex digits. Repeating it returns the same recreation.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Stop one or more workspaces' executions, or exact executions, retaining checkout and data.
    Stop {
        /// Workspace ID, name or project#workspace; repeat for several. Defaults to the current checkout.
        #[arg(short = 'w', long, value_name = "WORKSPACE")]
        workspace: Vec<String>,
        /// Cancel only these exact executions, preserving other service owners; repeat for several.
        #[arg(long, conflicts_with = "workspace", value_name = "EXECUTION")]
        execution: Vec<String>,
        /// Retry this exact workspace-wide stop, by its 32 lowercase hex digits, without
        /// selecting later executions.
        #[arg(long, conflicts_with = "execution")]
        request_id: Option<String>,
        /// Deliberately terminate the execution hosting this caller, if selected.
        #[arg(long)]
        allow_self_stop: bool,
        /// Check the incoming Compose model and volume ownership before stopping this execution.
        #[arg(long, requires = "execution")]
        check_replacement: bool,
    },
    /// Review or release one execution whose cleanup is blocked.
    Forget {
        /// Exact blocked execution ID.
        execution: String,
        /// Digest from the preview, confirming that the listed leftovers were handled.
        #[arg(long)]
        confirm: Option<String>,
    },
    /// Page saved logs, or live application logs with execution/target/member selectors.
    Logs {
        /// Execution owning the Compose containers; requires --target and --service.
        #[arg(long, requires_all = ["target", "service"], conflicts_with = "operation")]
        execution: Option<String>,
        #[arg(long, requires = "execution")]
        target: Option<String>,
        /// Initial Docker log lookback, such as 5m; retained by the cursor.
        #[arg(long, requires = "execution")]
        since: Option<String>,
        /// Start with the last N lines, within the byte limit for saved logs. Live container logs default to 200 lines.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=10000))]
        tail: Option<u64>,
        /// Continue this stream, bound to its generation and file or container identity.
        #[arg(long)]
        cursor: Option<String>,
        /// Maximum bytes (default 65536, maximum 131072).
        #[arg(long,value_parser=clap::value_parser!(u64).range(1..=131072))]
        limit: Option<u64>,
        /// Workspace ID, name or project#workspace; defaults to the current checkout.
        #[arg(short = 'w', long, value_name = "WORKSPACE")]
        workspace: Option<String>,
        /// A runtime service of the current generation.
        #[arg(
            long,
            conflicts_with = "operation",
            required_unless_present = "operation"
        )]
        service: Option<String>,
        /// A command, exec or shell operation ID.
        #[arg(long)]
        operation: Option<String>,
        /// Keep printing new output until the generation or command ends.
        #[arg(long)]
        follow: bool,
        #[arg(long, default_value = "stdout", value_parser = ["stdout", "stderr"])]
        stream: String,
    },
    /// Show the workspace's verified direct endpoints and live gateway URLs; starts nothing.
    Url {
        #[command(flatten)]
        page: crate::features::pagination::Arguments,
        /// Workspace ID, name or project#workspace; defaults to the current checkout.
        #[arg(short = 'w', long, value_name = "WORKSPACE")]
        workspace: Option<String>,
    },
    /// Enable, disable or inspect this project's optional loopback HTTP gateway.
    Gateway {
        #[command(subcommand)]
        command: GatewayCommand,
    },
}

/// Exact execution selection for Compose operations. An omitted target must be unambiguous.
#[derive(Debug, Clone, clap::Args)]
pub struct ContainerSelection {
    #[arg(short = 'w', long)]
    pub(crate) workspace: Option<String>,
    #[arg(long)]
    pub(crate) execution: String,
    #[arg(long)]
    pub(crate) target: Option<String>,
    #[arg(long)]
    pub(crate) service: Option<String>,
}

/// Hub's MCP server, agent registration and remote integrations.
#[derive(Debug, Clone, Subcommand)]
pub enum McpCommand {
    /// Capture and publish a workspace-routed MCP server.
    Add(WorkspaceMcpAdd),
    /// Manage provider apps that supply MCP OAuth identity.
    App {
        /// App operation.
        #[command(subcommand)]
        command: crate::integrations::mcp_options::AppCommand,
    },
    /// Manage credentials and bridges for remote MCP servers.
    Auth {
        /// Login operation.
        #[command(subcommand)]
        command: crate::integrations::mcp_options::AuthCommand,
    },
    /// Inspect a recorded MCP tool catalog, import a capture, or probe the configured endpoint.
    Catalog {
        #[command(subcommand)]
        command: CatalogCommand,
        /// Use the personal MCP definitions in the home folder.
        #[arg(long, global = true, value_enum, default_value = "project")]
        scope: crate::integrations::agent_setup::Scope,
    },
    /// Serve Hub's tools to an AI agent over MCP on standard input and output.
    Serve {
        /// Print the server identity and tool names as JSON and exit without serving.
        #[arg(long)]
        check: bool,
    },
    /// Install, repair or remove Hub's MCP registration; hub setup handles normal project onboarding.
    Setup(crate::integrations::agent_setup::Options),
    /// Publish the checkout binding header for a workspace HTTP server.
    #[command(hide = true)]
    WorkspaceHeaders {
        /// Port the generated HTTP entry connects to.
        #[arg(long, default_value_t = crate::integrations::mcp_config::bridge::PORT)]
        port: u16,
        /// Require the listener to support workspace catalog sessions.
        #[arg(long)]
        catalog: bool,
    },
    /// Run a stdio MCP server with workspace port bindings.
    #[command(hide = true)]
    WorkspaceLaunch {
        /// Reviewed launch data from the native MCP entry.
        definition: String,
    },
}

#[derive(Debug, Clone, clap::Args)]
pub struct WorkspaceMcpAdd {
    pub server: String,
    /// Hub gateway route for the server.
    #[arg(long)]
    pub route: String,
    /// Absolute path of the server on the selected route.
    #[arg(long, default_value = "/mcp")]
    pub path: String,
    /// Allow starting a stopped target to capture its catalog now.
    #[arg(long)]
    pub start: bool,
    /// Opt in to starting the target on a future tool call.
    #[arg(long)]
    pub start_on_call: bool,
    /// Agent to publish to. Repeat for several.
    #[arg(long = "agent")]
    pub agents: Vec<String>,
    /// Capture and publish unattended when no new permissions need review.
    #[arg(long)]
    pub yes: bool,
}

/// Discovery evidence for a configured MCP server.
#[derive(Debug, Clone, Subcommand)]
pub enum CatalogCommand {
    /// Inspect recorded tool names without connecting to the server.
    Show {
        server: String,
        /// Agent ID for a stdio launch that passes {agent}.
        #[arg(long, value_name = "NAME")]
        agent: Option<String>,
        #[command(flatten)]
        page: crate::features::pagination::Arguments,
    },
    /// Start a configured stdio server, or contact an anonymous HTTP one, and record its tool catalog after confirmation.
    Probe {
        server: String,
        /// Agent ID to substitute for {agent} in the stdio launch.
        #[arg(long, value_name = "NAME")]
        agent: Option<String>,
    },
    /// Record a complete tool catalog captured by another client.
    Import {
        server: String,
        /// Agent ID used to obtain this stdio capture.
        #[arg(long, value_name = "NAME")]
        agent: Option<String>,
        /// JSON file containing every tools/list page in order.
        #[arg(long, value_name = "FILE")]
        from: PathBuf,
    },
}

/// Project configuration inspection and explicit development secret file sync.
#[derive(Debug, Clone, Subcommand)]
pub enum ConfigCommand {
    /// Render or refresh a declared development secret file in an ignored checkout path.
    SecretsSync {
        target: String,
        file: String,
        #[arg(short = 'w', long, value_name = "WORKSPACE")]
        workspace: Option<String>,
    },
    /// Validate hub.yml and hub.local.yml: YAML, overlays and relationships.
    Check {
        /// Override a top-level environment value; repeat for multiple keys.
        #[arg(long, value_name = "NAME=VALUE")]
        set_env: Vec<String>,
        /// Resolve Compose targets and report overridable effects together as warnings.
        #[arg(long)]
        lenient: bool,
        /// Validate the private host process-secrets.yml instead of the project recipe.
        #[arg(long, conflicts_with_all = ["set_env", "lenient"])]
        secrets: bool,
    },
    /// Show the redacted resolved configuration, or the dependency closure of named targets, with provenance.
    Plan {
        /// Explicit root targets whose dependency closure to inspect.
        targets: Vec<String>,
        /// Override a top-level environment value; repeat for multiple keys.
        #[arg(long, value_name = "NAME=VALUE")]
        set_env: Vec<String>,
    },
    /// Print the JSON Schema for hub.yml, or for the partial hub.local.yml override.
    Schema {
        /// Print the partial hub.local.yml schema.
        #[arg(long)]
        local: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum SecretsCommand {
    /// Review a project-suggested development grant with --dry-run.
    Approve(SecretApproval),
}

#[derive(Debug, Clone, Subcommand)]
pub enum HookCommand {
    /// Approve or decline the `after_checkout` commands in a terminal; without one, report the saved answer.
    Approve,
}

#[derive(Debug, Clone, clap::Args)]
pub struct SecretApproval {
    /// Name under `secret_grants` in `hub.yml`.
    pub name: String,
    /// Show the source, destinations and changes without saving an approval.
    #[arg(long)]
    pub dry_run: bool,
    /// Request authentication with an installed Doppler CLI. Saving requires a trusted host.
    #[arg(long, conflicts_with = "keychain_entry", value_name = "PATH")]
    pub doppler_cli: Option<PathBuf>,
    /// Select an absolute Doppler login scope. The default scope is /.
    #[arg(long, requires = "doppler_cli", value_name = "PATH")]
    pub doppler_scope: Option<PathBuf>,
    /// Request authentication with a host Keychain entry. Saving requires a trusted host.
    #[arg(long, value_name = "ENTRY")]
    pub keychain_entry: Option<String>,
}

/// Agent choice and publication options for `hub setup`.
#[derive(Debug, Clone, Default, clap::Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Each field is one independent `hub setup` flag"
)]
pub struct SetupArgs {
    /// Reopen the agent picker with this checkout's selection marked.
    #[arg(long, conflicts_with_all = ["agents", "servers", "remove", "yes", "dry_run", "adopt", "repair_hooks"])]
    pub select: bool,
    /// Set up this checkout, or your personal configuration in the home folder.
    #[arg(long, value_enum, default_value = "project")]
    pub scope: crate::integrations::agent_setup::Scope,
    /// Choose this agent instead of the picker or the saved choice; repeat for several.
    #[arg(long = "agent", conflicts_with = "remove")]
    pub agents: Vec<String>,
    /// Publish only these MCP definitions; repeat to include multiple servers.
    #[arg(long = "server", conflicts_with = "remove")]
    pub servers: Vec<String>,
    /// Remove every entry Hub wrote to your agents at this scope and forget the agent choice.
    #[arg(long)]
    pub remove: bool,
    /// Take ownership of entries that already hold the published value, and recreate owned entries removed outside Hub.
    #[arg(long, conflicts_with = "remove")]
    pub adopt: bool,
    /// Include reconciliation of inherited hook callbacks in the review.
    #[arg(long, conflicts_with = "remove")]
    pub repair_hooks: bool,
    /// Preview setup without writing; add --details for the full review.
    #[arg(long)]
    pub dry_run: bool,
    /// Accept setup choices without terminal prompts; ownership checks still apply.
    #[arg(long, conflicts_with = "dry_run")]
    pub yes: bool,
    /// Show the full configuration and file inventory instead of the setup summary.
    #[arg(long)]
    pub details: bool,
}

/// Hub's bundled documentation, the same pages and bounds as the `docs_*` MCP tools.
#[derive(Debug, Clone, Subcommand)]
pub enum DocsCommand {
    /// List the bundled pages with their titles and line counts.
    List {
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        #[arg(long, value_name = "N", default_value_t = canonic_mcp_kit::docs::DEFAULT_ROWS, value_parser = clap::value_parser!(u64).range(1..=canonic_mcp_kit::docs::MAX_ROWS))]
        limit: u64,
    },
    /// Search for lines containing all query terms, ignoring case.
    Search {
        query: String,
        /// Search only this page.
        #[arg(long)]
        path: Option<String>,
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        #[arg(long, value_name = "N", default_value_t = canonic_mcp_kit::docs::DEFAULT_ROWS, value_parser = clap::value_parser!(u64).range(1..=canonic_mcp_kit::docs::MAX_ROWS))]
        limit: u64,
    },
    /// Read lines of one bundled page.
    Read {
        /// Page path from docs list.
        path: String,
        /// Number of lines to skip before reading.
        #[arg(long, value_name = "N", conflicts_with = "cursor")]
        offset: Option<u64>,
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        #[arg(long, value_name = "N", default_value_t = canonic_mcp_kit::docs::DEFAULT_READ_LINES, value_parser = clap::value_parser!(u64).range(1..=canonic_mcp_kit::docs::MAX_READ_LINES))]
        limit: u64,
    },
}

impl DocsCommand {
    /// The `docs_*` tool name and arguments this command reads.
    pub(crate) fn tool(&self) -> (&'static str, serde_json::Value) {
        use serde_json::json;
        match self {
            Self::List { cursor, limit } => (
                "docs_list",
                canonic_mcp_kit::page::arguments(cursor.as_deref(), Some(*limit)),
            ),
            Self::Search {
                query,
                path,
                cursor,
                limit,
            } => {
                let mut arguments =
                    canonic_mcp_kit::page::arguments(cursor.as_deref(), Some(*limit));
                arguments["query"] = json!(query);
                if let Some(path) = path {
                    arguments["path"] = json!(path);
                }
                ("docs_search", arguments)
            }
            Self::Read {
                path,
                offset,
                cursor,
                limit,
            } => {
                let mut arguments =
                    canonic_mcp_kit::page::arguments(cursor.as_deref(), Some(*limit));
                arguments["path"] = json!(path);
                if let Some(offset) = offset {
                    arguments["offset"] = json!(offset);
                }
                ("docs_read", arguments)
            }
        }
    }
}

/// Durable operations: registration, cleanup and command work tracked by ID.
#[derive(Debug, Clone, Subcommand)]
pub enum OperationCommand {
    /// List a workspace's retained operations in identity order.
    List {
        #[arg(short = 'w', long)]
        workspace: Option<String>,
        #[command(flatten)]
        page: crate::features::pagination::Arguments,
    },
    /// Show one or more durable operations' phase and outcome.
    Show {
        #[arg(required = true, num_args = 1.., value_name = "ID")]
        ids: Vec<String>,
    },
    /// Request cancellation of one or more operations, or acknowledge an agent request whose outcome is unknown.
    Cancel {
        #[arg(required = true, num_args = 1.., value_name = "ID")]
        ids: Vec<String>,
        /// Cancel only this exact generation; the operation's current one by default.
        #[arg(long)]
        generation: Option<String>,
        /// Why an agent request with an unknown outcome is acknowledged; required for one.
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
    },
}

/// Optional gateway controls; direct endpoints never depend on the gateway.
#[derive(Debug, Clone, Subcommand)]
pub enum GatewayCommand {
    /// Listen on 127.0.0.1 and keep the port across manager restarts; without --port, the project's saved port or the first free one from 4780.
    Enable {
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
    },
    /// Close the listener and forget the setting; workspaces keep running.
    Disable,
    /// Inspect the listener, its configured port and route counts.
    Status,
}

/// Local lifecycle-owner controls.
#[derive(Debug, Clone, Subcommand)]
pub enum ManagerCommand {
    /// Inspect work that prevents this project's manager from exiting.
    Blocker {
        #[command(subcommand)]
        command: BlockerCommand,
    },
    /// Run the manager in the foreground; Hub starts it on demand.
    #[command(hide = true)]
    Start,
    /// Inspect a running manager without starting one.
    Status,
    /// Stop an idle manager, keeping checkouts and data; refuses while it owns work.
    Stop,
    /// Stop the manager's executions, refuse new work and exit once cleanup settles, keeping checkouts and data.
    Drain,
}

#[derive(Debug, Clone, Subcommand)]
pub enum BlockerCommand {
    /// Page the manager's retained blockers in kind and identity order.
    List {
        #[command(flatten)]
        page: crate::features::pagination::Arguments,
    },
}

#[cfg(test)]
mod tests {
    #[test]
    fn update_check_needs_no_workspace() {
        use clap::Parser as _;
        let cli =
            super::Cli::try_parse_from(["hub", "update", "--check", "--json"]).expect("update");
        assert!(cli.json);
        assert!(matches!(
            cli.command,
            super::Command::Update { check: true }
        ));
    }

    #[test]
    fn the_guard_shortcut_matches_clap_and_leaves_other_shapes_to_it() {
        use clap::Parser;
        let arguments =
            |items: &[&str]| -> Vec<std::ffi::OsString> { items.iter().map(Into::into).collect() };
        for guard in [
            &["hub", "process-guard", "/acme/plan.json", "web"][..],
            &["hub", "--json", "process-guard", "/acme/plan.json", "web"],
        ] {
            let guard = arguments(guard);
            assert_eq!(
                format!("{:?}", super::guard(&guard)),
                format!("{:?}", Some(super::Cli::parse_from(&guard))),
            );
        }
        for other in [
            &["hub", "process-guard", "/acme/plan.json"][..],
            &["hub", "process-guard", "--help", "web"],
            &["hub", "process-guard", "/acme/plan.json", "-h"],
            &["hub", "--json", "process-guard", "/acme/plan.json"],
            &["hub", "process-gateway", "/acme", "web"],
        ] {
            assert!(super::guard(&arguments(other)).is_none(), "{other:?}");
        }
    }

    #[test]
    fn workspace_lifecycle_requires_the_workspace_group() {
        use clap::Parser;
        for arguments in [
            vec!["create", "feature"],
            vec!["attach", "review", "/acme-review"],
            vec!["list"],
            vec!["show"],
            vec!["show", "-w", "review"],
            vec!["remove"],
            vec!["remove", "-w", "review"],
            vec!["remove", "--workspace", "review", "--allow-self-stop"],
            vec!["remove", "-w", "review", "--keep", "data"],
            vec!["data-reset"],
            vec!["data-reset", "-w", "review"],
        ] {
            assert!(
                super::Cli::try_parse_from(std::iter::once("hub").chain(arguments.iter().copied()))
                    .is_err()
            );
            let grouped =
                super::Cli::try_parse_from(["hub", "workspace"].into_iter().chain(arguments))
                    .unwrap();
            assert!(matches!(grouped.command, super::Command::Workspace { .. }));
        }
        assert!(super::Cli::try_parse_from(["hub", "workspace"]).is_err());
        assert!(super::Cli::try_parse_from(["hub", "workspace", "run", "web"]).is_err());
        assert!(super::Cli::try_parse_from(["hub", "process", "run", "web"]).is_ok());
        // Workspace lifecycle commands accept positional workspace names (for single or batch selection).
        for positional in [
            vec!["show", "review"],
            vec!["show", "alpha", "beta"],
            vec!["remove", "review"],
            vec!["remove", "alpha", "beta"],
            vec!["data-reset", "review"],
            vec!["data-reset", "alpha", "beta"],
            vec!["prepare", "alpha", "beta"],
        ] {
            assert!(
                super::Cli::try_parse_from(
                    ["hub", "workspace"]
                        .into_iter()
                        .chain(positional.iter().copied())
                )
                .is_ok(),
                "{positional:?}"
            );
        }
        assert!(
            super::Cli::try_parse_from(["hub", "workspace", "data", "reset", "review"]).is_err()
        );
        let super::Command::Workspace {
            command: super::WorkspaceCommand::Prepare { workspace, .. },
        } = super::Cli::try_parse_from([
            "hub",
            "workspace",
            "prepare",
            "--operation",
            "o",
            "--generation",
            "g",
            "--request-id",
            "r",
        ])
        .unwrap()
        .command
        else {
            panic!("expected prepare");
        };
        assert_eq!(workspace, Vec::<String>::new());
    }

    fn removal(arguments: &[&str]) -> Result<super::RemovalOptions, clap::Error> {
        use clap::Parser;
        let cli = super::Cli::try_parse_from(
            ["hub", "workspace", "remove", "-w", "feature"]
                .into_iter()
                .chain(arguments.iter().copied()),
        )?;
        let super::Command::Workspace {
            command: super::WorkspaceCommand::Remove { removal, .. },
        } = cli.command
        else {
            panic!("expected remove");
        };
        Ok(removal)
    }

    #[test]
    fn removal_deletes_every_resource_and_the_record_by_default() {
        let selected = removal(&[]).unwrap().selection();
        assert!(selected.worktree && selected.branches && selected.data);
        assert!(selected.history && !selected.discard_changes);
        let options = removal(&["--keep", "data", "--keep", "branches"]).unwrap();
        let selected = options.selection();
        assert!(selected.worktree && !selected.branches && !selected.data);
        assert!(!selected.history, "kept data keeps the record");
        assert!(options.chosen());
        assert!(
            !removal(&["--keep", "checkout"])
                .unwrap()
                .selection()
                .history
        );
        assert!(!removal(&["--keep", "record"]).unwrap().selection().history);
        assert!(
            removal(&["--keep", "branches"])
                .unwrap()
                .selection()
                .history
        );
        let selected = removal(&["--forget", "--discard-changes"])
            .unwrap()
            .selection();
        assert!(selected.history && selected.discard_changes && selected.worktree);
        assert!(removal(&["--keep", "volumes"]).is_err());
    }

    #[test]
    fn removal_refuses_contradictory_options() {
        use clap::Parser;
        for arguments in [
            &["--keep", "checkout", "--discard-changes"][..],
            &["--keep", "checkout", "--forget"],
            &["--keep", "data", "--forget"],
            &["--keep", "record", "--forget"],
        ] {
            assert!(
                removal(arguments).unwrap().validate().is_err(),
                "{arguments:?}"
            );
        }
        assert!(
            removal(&["--keep", "branches", "--forget"])
                .unwrap()
                .validate()
                .is_ok()
        );
        for arguments in [
            &["--dry-run", "--keep", "data"][..],
            &["--dry-run", "--forget"],
            &["--dry-run", "--confirm", "digest"],
            &["--delete-checkout"],
            &["--cleanup"],
            &["--all"],
        ] {
            assert!(removal(arguments).is_err(), "{arguments:?}");
        }
        // The manager forgets after the removal, so the caller need not wait.
        assert!(removal(&["--forget", "--no-wait"]).is_ok());
        assert!(super::Cli::try_parse_from(["hub", "workspace", "cleanup", "feature"]).is_err());
    }
    #[test]
    fn project_option_preserves_the_terminal_shortcut() {
        for arguments in [
            vec!["hub", "--project", "/acme", "--", "/bin/pwd"],
            vec!["hub", "--project=/acme", "--", "/bin/pwd"],
        ] {
            let mut expected = arguments.clone();
            let separator = expected
                .iter()
                .position(|argument| *argument == "--")
                .unwrap();
            expected.insert(separator, "shell");
            let actual = super::shortcut(arguments.into_iter().map(std::ffi::OsString::from));
            assert_eq!(
                actual,
                expected
                    .into_iter()
                    .map(std::ffi::OsString::from)
                    .collect::<Vec<_>>()
            );
        }
    }
    use super::{Cli, Command, McpCommand, ProcessCommand, shortcut};

    #[test]
    fn compose_controls_stats_and_live_logs_keep_execution_scope() {
        use clap::Parser;
        for verb in ["pause", "resume", "stats"] {
            assert!(Cli::try_parse_from(["hub", "process", verb, "--execution", "e"]).is_ok());
            assert!(Cli::try_parse_from(["hub", "process", verb]).is_err());
        }
        let cli = Cli::try_parse_from([
            "hub",
            "process",
            "logs",
            "--execution",
            "e",
            "--target",
            "stack",
            "--service",
            "api",
            "--since",
            "5m",
            "--tail",
            "100",
            "--follow",
        ])
        .unwrap();
        assert!(matches!(
            process(cli),
            ProcessCommand::Logs {
                execution: Some(_),
                target: Some(_),
                tail: Some(100),
                follow: true,
                ..
            }
        ));
        assert!(
            Cli::try_parse_from([
                "hub",
                "process",
                "logs",
                "--execution",
                "e",
                "--service",
                "api"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "hub",
                "process",
                "logs",
                "--service",
                "stack",
                "--since",
                "5m"
            ])
            .is_err()
        );
    }

    #[test]
    fn exec_all_workspaces_parses_literal_argv_and_rejects_conflicting_flags() {
        let parse = |options: &[&str]| {
            Cli::try_parse_from(
                ["hub", "process", "exec"]
                    .into_iter()
                    .chain(options.iter().copied())
                    .chain(["--", "tool", "--workspace", "two words", ""]),
            )
        };
        let cli = parse(&[
            "--all-workspaces",
            "--project=example",
            "--dry-run",
            "--jobs=4",
        ])
        .unwrap();
        assert!(cli.root_explicit);
        let ProcessCommand::Exec {
            all_workspaces,
            dry_run,
            jobs,
            command,
            ..
        } = process(cli)
        else {
            panic!("exec");
        };
        assert!(all_workspaces && dry_run);
        assert_eq!(jobs.unwrap().get(), 4);
        assert_eq!(command, ["tool", "--workspace", "two words", ""]);
        for options in [
            &["--dry-run"][..],
            &["--jobs", "2"],
            &["--all-workspaces", "--jobs", "0"],
            &["--all-workspaces", "--jobs"],
            &["--all-workspaces", "--jobs", "many"],
            &["-w", "acme", "--all-workspaces"],
            &["--all-workspaces", "--workspace=acme"],
            &["--all-workspaces", "--request-id", "id"],
            &["--all-workspaces", "--cwd", "sub"],
            &["--all-workspaces", "--execution", "id"],
            &[
                "--execution",
                "id",
                "--target",
                "stack",
                "--service",
                "api",
                "--cwd",
                "sub",
            ],
            &[
                "--all-workspaces",
                "--execution",
                "id",
                "--target",
                "stack",
                "--service",
                "api",
            ],
        ] {
            assert!(parse(options).is_err(), "{options:?}");
        }
    }

    #[test]
    fn compose_exec_and_restart_require_unambiguous_container_selectors() {
        let cli = Cli::try_parse_from([
            "hub",
            "process",
            "exec",
            "--execution",
            "e",
            "--target",
            "stack",
            "--service",
            "api",
            "--",
            "yarn",
            "a b",
        ])
        .unwrap();
        let ProcessCommand::Exec {
            target,
            service,
            command,
            ..
        } = process(cli)
        else {
            panic!("exec");
        };
        assert_eq!(target.as_deref(), Some("stack"));
        assert_eq!(service.as_deref(), Some("api"));
        assert_eq!(command, ["yarn", "a b"]);
        assert!(
            Cli::try_parse_from([
                "hub",
                "process",
                "exec",
                "--target",
                "stack",
                "--service",
                "api",
                "--",
                "true"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "hub",
                "process",
                "exec",
                "--execution",
                "e",
                "--service",
                "api",
                "--",
                "true"
            ])
            .is_err()
        );
        assert!(matches!(
            process(
                Cli::try_parse_from([
                    "hub",
                    "process",
                    "restart",
                    "--execution",
                    "e",
                    "--target",
                    "stack",
                    "--service",
                    "api",
                    "--wait-ready"
                ])
                .unwrap()
            ),
            ProcessCommand::Restart {
                wait_ready: true,
                ..
            }
        ));
        let recreate = [
            "hub",
            "process",
            "recreate",
            "--execution",
            "e",
            "--target",
            "stack",
        ];
        assert!(Cli::try_parse_from(recreate).is_err());
        assert!(matches!(
            process(Cli::try_parse_from([&recreate[..], &["--service", "api"]].concat()).unwrap()),
            ProcessCommand::Recreate { wait_ready: false, service, .. } if service == "api"
        ));
    }
    use clap::Parser;

    fn parse(arguments: &[&str]) -> Cli {
        Cli::parse_from(shortcut(arguments.iter().map(Into::into)))
    }

    /// The process command a parse produced.
    fn process(cli: Cli) -> ProcessCommand {
        let Command::Process { command } = cli.command else {
            panic!("expected a process command");
        };
        command
    }

    /// The workspace selector and argv of a parsed `shell`.
    fn shell(cli: Cli) -> (Option<String>, Vec<String>) {
        let Command::Shell {
            workspace, command, ..
        } = cli.command
        else {
            panic!("expected a shell");
        };
        (workspace, command)
    }

    #[test]
    fn setup_project_presence_survives_every_parser_entry_point() {
        for (arguments, explicit) in [
            (vec!["hub", "mcp", "setup"], false),
            (vec!["hub", "--project", ".", "mcp", "setup"], true),
            (vec!["hub", "mcp", "setup", "--project", "."], true),
            (vec!["hub", "--project=.", "mcp", "setup"], true),
        ] {
            // from_args uses parse_from too, after expanding the shell shortcut.
            for cli in [parse(&arguments), Cli::try_parse_from(&arguments).unwrap()] {
                assert_eq!(cli.root, std::path::Path::new("."));
                assert_eq!(cli.root_explicit, explicit, "{arguments:?}");
            }
        }
    }

    #[test]
    fn location_overrides_resolve_from_the_invoking_folder_everywhere() {
        let cwd = std::env::current_dir().unwrap();
        for arguments in [
            vec!["hub", "--config", "ci/hub.yml", "config", "check"],
            vec!["hub", "config", "check", "--config=ci/hub.yml"],
        ] {
            let cli = parse(&arguments);
            assert_eq!(cli.config, Some(cwd.join("ci/hub.yml")), "{arguments:?}");
            assert_eq!(cli.agent_config, None);
        }
        let cli = parse(&[
            "hub",
            "--agent-config",
            "/acme/.config/hub/config.yml",
            "setup",
        ]);
        // Windows resolves a path without a drive against the folder's drive.
        assert_eq!(
            cli.agent_config,
            Some(std::path::absolute("/acme/.config/hub/config.yml").unwrap())
        );
        // The shell shortcut keeps them as global options.
        let cli = parse(&["hub", "--config", "ci/hub.yml", "-w", "acme", "--", "make"]);
        assert_eq!(cli.config, Some(cwd.join("ci/hub.yml")));
        assert_eq!(shell(cli), (Some("acme".into()), vec!["make".into()]));
    }

    #[test]
    fn workspace_selectors_refuse_old_names() {
        for selector in ["--workspace", "-w"] {
            let cli = parse(&[
                "hub",
                "process",
                "exec",
                selector,
                "acme#feature",
                "--",
                "echo",
                "ready",
            ]);
            let ProcessCommand::Exec {
                workspace, command, ..
            } = process(cli)
            else {
                panic!("expected an exec command");
            };
            assert_eq!(workspace.as_deref(), Some("acme#feature"));
            assert_eq!(command, ["echo", "ready"]);
        }
        for arguments in [
            vec!["hub", "process", "exec", "--task", "acme", "--", "echo"],
            vec!["hub", "process", "run", "web", "--task", "acme"],
            vec!["hub", "shell", "--task", "acme"],
            vec!["hub", "task", "show", "--task", "acme"],
            vec!["hub", "conversation", "list"],
            vec!["hub", "agent", "list", "--task", "acme"],
            vec!["hub", "agent", "message", "a", "-w", "acme"],
            vec![
                "hub",
                "agent",
                "start",
                "codex",
                "--prompt",
                "x",
                "--prompt-file",
                "y",
            ],
            vec!["hub", "task", "show", "--section", "task"],
        ] {
            assert!(Cli::try_parse_from(&arguments).is_err(), "{arguments:?}");
        }
        for selector in [["--workspace", "acme#feature"], ["-w", "acme#feature"]] {
            let mut arguments = vec!["hub", "task", "show"];
            arguments.extend(selector);
            arguments.extend(["--section", "summary"]);
            assert!(matches!(parse(&arguments).command, Command::Planning(_)));
        }
    }

    #[test]
    fn a_leading_double_dash_runs_the_command_in_a_shell_on_the_current_workspace() {
        let cli = parse(&[
            "hub",
            "--project",
            "/acme",
            "--json",
            "--",
            "claude",
            "-p",
            "hi",
        ]);
        assert!(cli.json);
        assert_eq!(cli.root, std::path::Path::new("/acme"));
        assert!(Cli::try_parse_from(["hub", "--data-dir", "/acme/state", "list"]).is_err());
        let (workspace, command) = shell(cli);
        assert_eq!(workspace, None);
        assert_eq!(command, ["claude", "-p", "hi"]);
        // `hub --` alone opens the default shell.
        let (_, command) = shell(parse(&["hub", "--project=/acme", "--"]));
        assert_eq!(command, Vec::<String>::new());
    }

    #[test]
    fn terminal_shortcut_selects_a_workspace_and_preserves_child_arguments() {
        for selector in [
            vec!["--workspace", "acme#feature"],
            vec!["--workspace=acme#feature"],
            vec!["-w", "acme#feature"],
            vec!["-wacme#feature"],
            vec!["-w=acme#feature"],
        ] {
            for before in [true, false] {
                let mut arguments = vec!["hub"];
                if before {
                    arguments.extend(["--project", "/acme", "--json"]);
                }
                arguments.extend(selector.iter().copied());
                if !before {
                    arguments.extend(["--project=/acme", "--json"]);
                }
                arguments.extend(["--", "codex", "-w", "child", "--workspace=child"]);
                let cli = parse(&arguments);
                assert!(cli.json);
                assert!(cli.root_explicit);
                assert_eq!(cli.root, std::path::Path::new("/acme"));
                let (workspace, command) = shell(cli);
                assert_eq!(workspace.as_deref(), Some("acme#feature"));
                assert_eq!(command, ["codex", "-w", "child", "--workspace=child"]);
            }
            // `hub -w WORKSPACE`, with or without a trailing `--`, opens the default shell.
            for trailing in [true, false] {
                let mut arguments = vec!["hub", "--project", "/acme"];
                arguments.extend(selector.iter().copied());
                if trailing {
                    arguments.push("--");
                }
                let cli = parse(&arguments);
                assert!(cli.root_explicit);
                let (workspace, command) = shell(cli);
                assert_eq!(workspace.as_deref(), Some("acme#feature"));
                assert_eq!(command, [] as [String; 0]);
            }
        }
        for arguments in [
            vec!["hub", "--workspace", "--", "codex"],
            vec!["hub", "-w", "--", "codex"],
            vec!["hub", "-w"],
            vec!["hub", "--workspace", "feature", "status"],
            vec!["hub", "--workspace", "feature", "--unknown", "--", "codex"],
        ] {
            assert!(
                Cli::try_parse_from(shortcut(arguments.iter().map(Into::into))).is_err(),
                "{arguments:?}"
            );
        }
        // Global options alone select no shell.
        assert!(Cli::try_parse_from(shortcut(["hub", "--json"].map(Into::into))).is_err());
        let (workspace, _) = shell(parse(&["hub", "shell", "-w", "feature", "--", "codex"]));
        assert_eq!(workspace.as_deref(), Some("feature"));
    }

    #[test]
    fn create_preserves_terminal_command_arguments_and_requires_waiting() {
        let cli = parse(&[
            "hub",
            "workspace",
            "create",
            "feature",
            "--",
            "claude",
            "-p",
            "literal ; $HOME",
        ]);
        let Command::Workspace {
            command:
                crate::interface::cli::WorkspaceCommand::Create {
                    names,
                    shell,
                    command,
                    ..
                },
        } = cli.command
        else {
            panic!("expected create");
        };
        assert_eq!(names, ["feature"]);
        assert!(!shell);
        assert_eq!(command, ["claude", "-p", "literal ; $HOME"]);
        assert!(matches!(
            parse(&["hub", "workspace", "create", "feature", "--shell"]).command,
            Command::Workspace {
                command: crate::interface::cli::WorkspaceCommand::Create { shell: true, .. }
            }
        ));
        for arguments in [
            vec![
                "hub",
                "workspace",
                "create",
                "feature",
                "--no-wait",
                "--shell",
            ],
            vec![
                "hub",
                "workspace",
                "create",
                "feature",
                "--no-wait",
                "--",
                "claude",
            ],
        ] {
            assert!(Cli::try_parse_from(arguments).is_err());
        }
    }

    #[test]
    fn other_calls_keep_their_arguments() {
        for arguments in [
            ["hub", "process", "exec", "-w", "feature", "--", "claude"].as_slice(),
            ["hub", "shell", "--", "claude"].as_slice(),
            ["hub", "--project", "--", "status"].as_slice(),
            ["hub", "-C", "/acme", "--", "claude"].as_slice(),
            ["hub", "--verbose", "--", "claude"].as_slice(),
        ] {
            let expected: Vec<std::ffi::OsString> = arguments.iter().map(Into::into).collect();
            assert_eq!(shortcut(expected.clone()), expected, "{arguments:?}");
        }
    }

    #[test]
    fn run_requires_explicit_targets_and_keeps_workspace_selection_separate() {
        let ProcessCommand::Run {
            targets,
            workspace,
            detach,
            set_env,
            ..
        } = process(parse(&[
            "hub",
            "process",
            "run",
            "api",
            "web",
            "-w",
            "acme#feature",
            "--detach",
            "--set-env",
            "NODE_ENV=test",
            "--set-env",
            "LOG=1",
        ]))
        else {
            panic!("expected target execution");
        };
        assert_eq!(targets, ["api", "web"]);
        assert_eq!(workspace.as_deref(), Some("acme#feature"));
        assert!(detach);
        assert_eq!(set_env, ["NODE_ENV=test", "LOG=1"]);
        for arguments in [
            vec!["hub", "process", "run"],
            vec!["hub", "process", "run", "web", "--start-missing"],
            vec!["hub", "process", "run", "web", "--no-wait"],
        ] {
            assert!(Cli::try_parse_from(arguments).is_err());
        }
    }

    #[test]
    fn process_commands_select_the_workspace_by_option_only() {
        for (arguments, expected) in [
            (vec!["hub", "process", "stop"], None),
            (
                vec!["hub", "process", "stop", "-w", "acme#feature"],
                Some("acme#feature"),
            ),
            (
                vec!["hub", "process", "url", "--workspace", "feature"],
                Some("feature"),
            ),
            (
                vec![
                    "hub",
                    "process",
                    "logs",
                    "--service",
                    "web",
                    "-w",
                    "feature",
                ],
                Some("feature"),
            ),
        ] {
            let workspace = match process(parse(&arguments)) {
                ProcessCommand::Stop { workspace, .. } => workspace.into_iter().next(),
                ProcessCommand::Url { workspace, .. }
                | ProcessCommand::List { workspace, .. }
                | ProcessCommand::Logs { workspace, .. } => workspace,
                other => panic!("unexpected {other:?}"),
            };
            assert_eq!(workspace.as_deref(), expected, "{arguments:?}");
        }
        for arguments in [
            vec!["hub", "process", "stop", "feature"],
            vec!["hub", "process", "url", "feature"],
            vec!["hub", "process", "logs", "feature", "--service", "web"],
            vec![
                "hub",
                "process",
                "stop",
                "-w",
                "feature",
                "--execution",
                "e",
            ],
            vec![
                "hub",
                "process",
                "logs",
                "--service",
                "web",
                "--operation",
                "o",
            ],
            vec!["hub", "process", "gateway", "status", "-w", "feature"],
        ] {
            assert!(Cli::try_parse_from(&arguments).is_err(), "{arguments:?}");
        }
        assert!(matches!(
            process(parse(&[
                "hub", "process", "gateway", "enable", "--port", "4780"
            ])),
            ProcessCommand::Gateway {
                command: super::GatewayCommand::Enable { port: Some(4780) }
            }
        ));
    }

    #[test]
    fn mcp_setup_defaults_to_project_and_keeps_explicit_selection() {
        let input = parse(&[
            "hub",
            "mcp",
            "setup",
            "--agent",
            "codex",
            "--agent",
            "claude",
            "--dry-run",
            "--json",
        ]);
        assert!(input.json);
        let Command::Mcp {
            command: McpCommand::Setup(options),
        } = input.command
        else {
            panic!("Expected MCP setup")
        };
        assert_eq!(
            options.scope,
            crate::integrations::agent_setup::Scope::Project
        );
        assert_eq!(options.agents, ["codex", "claude"]);
        assert!(options.dry_run);
        let Command::Mcp {
            command: McpCommand::Setup(options),
        } = parse(&[
            "hub",
            "mcp",
            "setup",
            "--scope",
            "user",
            "--remove",
            "--agent",
            "kimi",
            "--dry-run",
        ])
        .command
        else {
            panic!("Expected MCP setup")
        };
        assert_eq!(options.scope, crate::integrations::agent_setup::Scope::User);
        assert!(options.remove && options.dry_run);
        for action in [
            vec!["--agent", "codex"],
            vec!["--agent", "codex", "--remove"],
        ] {
            let mut arguments = vec!["hub", "mcp", "setup"];
            arguments.extend(action);
            arguments.push("--yes");
            assert!(super::Cli::try_parse_from(arguments).is_ok());
        }
    }

    #[test]
    fn status_takes_no_workspace_and_docs_map_to_their_tools() {
        use super::DocsCommand;
        assert!(matches!(parse(&["hub", "status"]).command, Command::Status));
        for (arguments, tool, expected) in [
            (
                vec!["hub", "docs", "list"],
                "docs_list",
                serde_json::json!({"limit":50}),
            ),
            (
                vec!["hub", "docs", "search", "remove", "--path", "workspaces.md"],
                "docs_search",
                serde_json::json!({"query":"remove","path":"workspaces.md","limit":50}),
            ),
            (
                vec!["hub", "docs", "read", "workspaces.md", "--cursor", "opaque"],
                "docs_read",
                serde_json::json!({"path":"workspaces.md","cursor":"opaque","limit":100}),
            ),
            (
                vec!["hub", "docs", "read", "processes.md", "--offset", "170"],
                "docs_read",
                serde_json::json!({"path":"processes.md","offset":170,"limit":100}),
            ),
        ] {
            let Command::Docs { command } = parse(&arguments).command else {
                panic!("expected docs");
            };
            assert_eq!(command.tool(), (tool, expected));
        }
        assert!(matches!(
            parse(&["hub", "docs", "search", "x"]).command,
            Command::Docs {
                command: DocsCommand::Search { path: None, .. }
            }
        ));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "The command spelling table checks the public CLI grammar together"
    )]
    fn commands_follow_the_shared_noun_verb_names() {
        use super::{CatalogCommand, ConfigCommand, ManagerCommand, OperationCommand};
        assert!(matches!(
            parse(&["hub", "mcp", "serve", "--check"]).command,
            Command::Mcp {
                command: McpCommand::Serve { check: true }
            }
        ));
        assert!(matches!(
            parse(&["hub", "mcp", "catalog", "show", "acme", "--scope", "user"]).command,
            Command::Mcp {
                command: McpCommand::Catalog {
                    command: CatalogCommand::Show { .. },
                    scope: crate::integrations::agent_setup::Scope::User,
                }
            }
        ));
        assert!(matches!(
            parse(&[
                "hub",
                "mcp",
                "catalog",
                "--scope=project",
                "import",
                "acme",
                "--from",
                "tools.json",
                "--scope=user",
            ])
            .command,
            Command::Mcp {
                command: McpCommand::Catalog {
                    command: CatalogCommand::Import { .. },
                    scope: crate::integrations::agent_setup::Scope::User,
                }
            }
        ));
        assert!(matches!(
            parse(&["hub", "operation", "show", "op"]).command,
            Command::Operation {
                command: OperationCommand::Show { .. }
            }
        ));
        assert!(matches!(
            parse(&["hub", "operation", "cancel", "op", "--generation", "g"]).command,
            Command::Operation {
                command: OperationCommand::Cancel { .. }
            }
        ));
        assert!(matches!(
            parse(&["hub", "config", "plan", "web", "--set-env", "A=1"]).command,
            Command::Config {
                command: ConfigCommand::Plan { .. }
            }
        ));
        assert!(matches!(
            parse(&["hub", "config", "schema", "--local"]).command,
            Command::Config {
                command: ConfigCommand::Schema { local: true }
            }
        ));
        assert!(matches!(
            parse(&[
                "hub", "setup", "--agent", "codex", "--server", "acme", "--server", "other",
                "--adopt", "--dry-run",
            ])
            .command,
            Command::Setup(super::SetupArgs {
                adopt: true,
                dry_run: true,
                servers,
                ..
            }) if servers == ["acme", "other"]
        ));
        assert!(matches!(
            process(parse(&["hub", "process", "url", "-w", "acme#feature"])),
            ProcessCommand::Url { .. }
        ));
        for (words, expected) in [
            ("start", ManagerCommand::Start),
            ("status", ManagerCommand::Status),
            ("stop", ManagerCommand::Stop),
            ("drain", ManagerCommand::Drain),
        ] {
            let Command::Manager { command } = parse(&["hub", "manager", words]).command else {
                panic!("expected manager");
            };
            assert_eq!(
                std::mem::discriminant(&command),
                std::mem::discriminant(&expected)
            );
        }
        for removed in [
            vec!["hub", "version"],
            vec!["hub", "mcp"],
            vec!["hub", "setup", "mcp"],
            vec!["hub", "cancel", "op", "--generation", "g"],
            vec!["hub", "manager", "shutdown"],
            vec!["hub", "check"],
            vec!["hub", "-C", ".", "status"],
            vec!["hub", "--root", ".", "status"],
            vec!["hub", "repo", "version"],
            vec!["hub", "recipe", "check"],
            vec!["hub", "recipe", "migrate"],
            vec!["hub", "schema", "show"],
            vec!["hub", "config", "init"],
            vec!["hub", "config", "convert", "--from", "hub"],
            vec!["hub", "config", "show"],
            vec!["hub", "config", "sync"],
            vec!["hub", "config", "repair", "abcd"],
            vec!["hub", "config", "abandon", "abcd"],
            vec!["hub", "host", "list"],
            vec!["hub", "mcp", "sync", "acme"],
            vec!["hub", "mcp", "tool", "list", "acme"],
            vec!["hub", "setup", "--remove", "--server", "acme"],
            vec!["hub", "setup", "--remove", "--adopt"],
            vec!["hub", "context", "show"],
            vec!["hub", "project", "rename", "acme"],
            vec!["hub", "status", "feature"],
            vec!["hub", "status", "-w", "feature"],
            vec!["hub", "workspace", "data", "reset", "-w", "feature"],
        ] {
            assert!(Cli::try_parse_from(&removed).is_err(), "{removed:?}");
        }
        assert!(
            Cli::try_parse_from(["hub", "-V"])
                .is_err_and(|error| { error.kind() == clap::error::ErrorKind::DisplayVersion })
        );
    }

    #[test]
    fn agent_commands_and_operation_cancel_parse_to_their_tools() {
        use super::OperationCommand;
        assert!(matches!(
            parse(&["hub", "operation", "cancel", "op", "--reason", "checked"]).command,
            Command::Operation {
                command: OperationCommand::Cancel {
                    generation: None,
                    reason: Some(_),
                    ..
                }
            }
        ));
        for (arguments, tool) in [
            (
                vec![
                    "hub", "agent", "start", "codex", "-w", "acme", "--prompt", "Go",
                ],
                "agent_start",
            ),
            (vec!["hub", "agent", "list", "--refresh"], "agent_list"),
            (
                vec!["hub", "agent", "show", "a", "--workspace", "acme"],
                "agent_show",
            ),
            (
                vec![
                    "hub",
                    "agent",
                    "message",
                    "a",
                    "--prompt",
                    "Go",
                    "--if-operation-sequence",
                    "2",
                ],
                "agent_message",
            ),
            (
                vec!["hub", "agent", "stop", "a", "--request-id", "r"],
                "agent_stop",
            ),
        ] {
            let Command::Agent { command } = parse(&arguments).command else {
                panic!("{arguments:?}");
            };
            assert_eq!(command.input().unwrap().0, tool);
        }
        assert!(matches!(
            parse(&["hub", "agent", "interrupt", "e"]).command,
            Command::Agent { command: crate::features::agents::api::Command::Interrupt { execution } }
                if execution == "e"
        ));
        assert!(matches!(
            parse(&["hub", "agent", "answer", "e", "--question", "q", "--option", "Yes"]).command,
            Command::Agent {
                command: crate::features::agents::api::Command::Answer { execution, question, option }
            } if execution == "e" && question == "q" && option == "Yes"
        ));
    }

    #[test]
    fn agent_reports_take_a_known_kind_and_match_their_tool() {
        let report = parse(&[
            "hub",
            "agent",
            "report",
            "question",
            "Which API?",
            "-w",
            "a",
        ]);
        let mapped = crate::features::agents::api::tool(
            "agent_report",
            &serde_json::json!({"kind":"question","text":"Which API?","workspace":"a"}),
        )
        .unwrap();
        assert_eq!(format!("{:?}", report.command), format!("{mapped:?}"));
        assert!(
            Cli::try_parse_from(["hub", "agent", "report", "approved", "Yes"]).is_err(),
            "a report kind is never an approval"
        );
    }

    #[test]
    fn shell_is_a_top_level_command() {
        assert!(matches!(
            parse(&["hub", "shell", "-w", "feature"]).command,
            Command::Shell { .. }
        ));
    }

    #[test]
    fn process_work_exists_only_under_the_process_group() {
        for removed in [
            vec!["hub", "run", "web"],
            vec!["hub", "exec", "--", "true"],
            vec!["hub", "process", "shell"],
            vec!["hub", "stop"],
            vec!["hub", "logs", "--service", "web"],
            vec!["hub", "url", "list"],
            vec!["hub", "process", "url", "list"],
            vec!["hub", "gateway", "status"],
            vec!["hub", "watch"],
            vec!["hub", "process", "watch"],
        ] {
            assert!(Cli::try_parse_from(&removed).is_err(), "{removed:?}");
        }
    }
}

#[cfg(test)]
mod documentation_tests {
    use super::*;
    use clap::{CommandFactory, Parser};

    #[test]
    fn docs_cli_maps_cursor_and_limit_to_shared_tools() {
        let command = Cli::command();
        let docs_group = command.find_subcommand("docs").unwrap();
        for (verb, positional) in [
            ("list", None),
            ("search", Some("needle")),
            ("read", Some("mcp.md")),
        ] {
            let subcommand = docs_group.find_subcommand(verb).unwrap();
            for flag in ["cursor", "limit"] {
                assert!(
                    subcommand
                        .get_arguments()
                        .any(|argument| argument.get_long() == Some(flag))
                );
            }
            let mut words = vec!["hub", "docs", verb];
            if let Some(value) = positional {
                words.push(value);
            }
            words.extend(["--cursor", "opaque", "--limit", "2"]);
            let input = Cli::try_parse_from(words.clone()).unwrap();
            let Command::Docs { command } = input.command else {
                panic!("docs command");
            };
            let (name, arguments) = command.tool();
            assert_eq!(name, format!("docs_{verb}"));
            assert_eq!(arguments["cursor"], "opaque");
            assert_eq!(arguments["limit"], 2);
            for invalid in ["0", if verb == "read" { "401" } else { "101" }] {
                *words.last_mut().unwrap() = invalid;
                assert!(Cli::try_parse_from(words.clone()).is_err());
            }
            let mut old = vec!["hub", "docs", verb];
            if let Some(value) = positional {
                old.push(value);
            }
            old.extend([
                if verb == "read" {
                    "--start-line"
                } else {
                    "--offset"
                },
                "1",
            ]);
            assert!(Cli::try_parse_from(old).is_err());
        }
    }
}
