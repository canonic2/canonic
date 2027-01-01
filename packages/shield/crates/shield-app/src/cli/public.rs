//! Canonical operator command families; transports are hidden integration plumbing.
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;
mod sdk;
pub(crate) use sdk::{Sdk, SdkCommand};

/// Shield's project policy and approval interface.
#[derive(Parser)]
#[command(
    name = "shield",
    version,
    about = "Project policy and approval for AI agents",
    arg_required_else_help = true,
    after_help = "Set up or repair: shield setup\nInspect policy:   shield status  /  shield policy show  /  shield rule list\nFind packs:       shield pack search <query>  /  shield pack info <reference>\nReview requests:  shield request list  /  shield request approve <request>\nStructured data:  add --json to inspection commands\nTerminal color:   NO_COLOR disables color"
)]
pub struct Cli {
    /// Select a project; otherwise discover the nearest enrolled ancestor.
    #[arg(long, global = true)]
    pub project: Option<PathBuf>,
    /// Print one JSON result; commands that change policy refuse JSON mode.
    #[arg(long, global = true)]
    pub json: bool,
    /// Write private per-process diagnostics in this directory (also `SHIELD_DEBUG_LOG_DIR`).
    #[arg(long, global = true, conflicts_with = "no_debug_log")]
    pub debug_log_dir: Option<PathBuf>,
    /// Disable diagnostic logging, including automatic debug-build logs.
    #[arg(long, global = true)]
    pub no_debug_log: bool,
    /// Folder for this project's compiled policy plans, chosen at init or MCP setup.
    #[arg(long, global = true)]
    pub cache_dir: Option<PathBuf>,
    /// Shared configuration file; otherwise .shield/config.yml, then .config/shield/config.yml.
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// Operation to perform.
    #[command(subcommand)]
    pub command: PublicCommand,
}

/// Everyday operations, with one confirmation per mutation.
#[derive(Subcommand)]
pub enum PublicCommand {
    /// Install the latest stable release of the command.
    Update {
        /// Show whether an update is available without installing it.
        #[arg(long)]
        check: bool,
    },
    /// Set up, repair or with --remove uninstall Shield, reusing saved agent and policy choices.
    Setup {
        /// Select a native agent or hub explicitly. Repeat to select several.
        #[arg(long = "agent", value_parser = maintenance_integration_names())]
        agents: Vec<String>,
        /// Setup scope; Shield integrations are project scoped and reject user scope.
        #[arg(long, value_enum, default_value_t = Scope::Project)]
        scope: Scope,
        /// Add the Baseline pack to a new project.
        #[arg(long, conflicts_with = "remove")]
        baseline: bool,
        /// Remove the selected agents' hooks, MCP server and permission settings.
        #[arg(long)]
        remove: bool,
        /// Show the review without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Create this project's Shield policy and optionally set up agents, after confirmation.
    Init {
        /// Agent to set up with project hooks and MCP, or hub for a Hub definition; repeat for several. Omission asks.
        #[arg(long = "agent", value_parser = integration_names())]
        agents: Vec<String>,
        /// Set up no agents now.
        #[arg(long, conflicts_with = "agents")]
        no_setup: bool,
        /// Compatibility flag for initialization without Baseline.
        #[arg(long, hide = true, conflicts_with = "baseline")]
        no_baseline: bool,
        /// Add the Baseline pack to the new project.
        #[arg(long)]
        baseline: bool,
    },
    /// Show policy, integrations and pending requests.
    Status(InspectionArgs),
    /// Turn this project's native Shield checks back on after confirmation.
    Enable,
    /// Turn off this project's policy checks and session modes after confirmation, keeping protected-file guards, policy and setup.
    Disable,
    /// Check configuration and installation prerequisites without changing policy.
    Doctor(InspectionArgs),
    /// Read and search the documentation bundled with this version, without enrollment.
    Docs(Docs),
    /// Set up agent hooks and MCP, or serve Shield's MCP tools.
    Mcp(Mcp),
    /// Register an explicitly reviewed read-only SDK mapping.
    Sdk(Sdk),
    /// Show policy or review pending changes and history settings.
    Policy(Policy),
    /// Install, update, configure, remove, find or inspect permission packs.
    Pack(Pack),
    /// List, add, remove or choose registry sources.
    Registry(Registry),
    /// Show or configure the reviewer agent used by `agent_review` rules.
    Reviewer(Reviewer),
    /// List, add, edit or remove project custom rules.
    Rule(Rule),
    /// List, inspect, approve or deny stored agent requests.
    Request(Request),
    /// Show or change an agent session's Shield mode and grants, or create a launch token for a new session.
    Session(Session),
    /// List or inspect agent request decisions and outcomes.
    History(History),
    /// Inspect recorded review suggestions.
    #[command(subcommand)]
    Suggestion(SuggestionCommand),
    /// Inspect retained policy drafts.
    #[command(subcommand)]
    PolicyDraft(DraftCommand),
    /// Registered integration transports; not an operator workflow.
    #[command(name = "__internal", hide = true, subcommand)]
    Internal(Box<super::Command>),
}

impl PublicCommand {
    /// The MCP server arguments when this command serves MCP.
    #[must_use]
    pub fn mcp_serve(&self) -> Option<&super::McpServe> {
        match self {
            Self::Mcp(Mcp {
                command: McpCommand::Serve(input),
            }) => Some(input),
            Self::Internal(command) => match command.as_ref() {
                super::Command::Mcp(input) => Some(input),
                _ => None,
            },
            _ => None,
        }
    }
}

/// Reusable, private authorization for one native agent conversation.
/// Inspection is read-only; mutations require an operator terminal.
#[derive(Subcommand)]
pub enum SessionGrantCommand {
    /// Prepare an inactive conversation-grant candidate from a JSON object.
    Propose { input: PathBuf },
    /// List this project's retained grants and pending candidates.
    List {
        /// Select one hook-issued session reference.
        #[arg(long)]
        session_ref: Option<String>,
        /// Continue with the previous page's cursor.
        #[arg(long)]
        cursor: Option<String>,
        /// Maximum rows, from 1 to 100.
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u64).range(1..=100))]
        limit: u64,
    },
    /// Inspect one or more proposals or grants.
    Show {
        /// Retained proposal or grant IDs.
        #[arg(required = true, value_name = "ID")]
        ids: Vec<String>,
    },
    /// Review and confirm a retained session-grant candidate.
    Approve {
        /// Retained proposal ID.
        proposal_id: String,
    },
    /// Revoke one or more grants or withdraw pending candidates.
    Revoke {
        /// Retained proposal or grant IDs.
        #[arg(required = true, value_name = "ID")]
        ids: Vec<String>,
    },
}

/// One agent conversation's Shield mode and grants.
#[derive(Args)]
pub struct Session {
    #[command(subcommand)]
    pub command: SessionCommand,
}

#[derive(Subcommand)]
pub enum SessionCommand {
    /// Show or change a session's mode.
    #[command(subcommand)]
    Mode(SessionModeCommand),
    /// Inspect or revoke temporary conversation grants, or approve a retained candidate.
    #[command(subcommand)]
    Grant(SessionGrantCommand),
    /// Create single-use launch tokens that start a new session in a mode.
    #[command(subcommand)]
    Token(SessionTokenCommand),
}

/// The modes `--mode` and `mode set` accept.
const MODES: [&str; 4] = ["default", "deny-asks", "allow-asks", "allow-all"];

#[derive(Subcommand)]
pub enum SessionModeCommand {
    /// Show how a session handles policy Asks and Denies.
    Show {
        /// The session reference a Shield hook reported.
        #[arg(long)]
        session_ref: String,
    },
    /// Change a session's mode; allow-asks and allow-all need your confirmation in this terminal.
    Set {
        /// default, deny-asks, allow-asks or allow-all.
        #[arg(value_parser = MODES)]
        mode: String,
        /// The session reference a Shield hook reported.
        #[arg(long)]
        session_ref: String,
    },
}

#[derive(Subcommand)]
pub enum SessionTokenCommand {
    /// Create a single-use token that starts the next session of an agent in a mode; allow-asks and allow-all need your confirmation in this terminal.
    Create {
        /// The agent the token is for.
        #[arg(long, value_parser = crate::agents::names())]
        agent: String,
        /// default, deny-asks, allow-asks or allow-all.
        #[arg(long, value_parser = MODES)]
        mode: String,
    },
}

/// Where an integration or configuration applies.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Scope {
    /// This project.
    Project,
    /// Every project of the current user.
    User,
}

/// Agent integration and the project MCP server.
#[derive(Args)]
pub struct Mcp {
    /// MCP operation.
    #[command(subcommand)]
    pub command: McpCommand,
}

/// Shield's own MCP server and its agent registration.
#[derive(Subcommand)]
pub enum McpCommand {
    /// Install, repair or with --remove uninstall project hooks and Shield MCP, after confirmation.
    Setup(Setup),
    /// Serve this project's Shield MCP tools on standard input and output.
    Serve(super::McpServe),
}

/// Agent integration selection.
#[derive(Args)]
// These are independent CLI switches. Clap enforces the relationships between them.
#[allow(clippy::struct_excessive_bools)]
pub struct Setup {
    /// Review conflicting pending setup or cancel that interrupted publication.
    #[arg(long, value_enum, conflicts_with_all = ["agents", "remove", "reset_tool_permissions", "repair"])]
    pub pending: Option<PendingSetup>,
    /// Agent to set up or remove, or hub for a Hub MCP definition; repeat for several. Omission asks.
    #[arg(long = "agent", value_parser = maintenance_integration_names())]
    pub agents: Vec<String>,
    /// Shield integrations are project scoped; user scope is refused.
    #[arg(long, value_enum, default_value = "project")]
    pub scope: Scope,
    /// Remove the selected agents' hooks, MCP server and permission settings.
    #[arg(long)]
    pub remove: bool,
    /// Start from current tool permission defaults instead of the saved selection.
    #[arg(long, conflicts_with = "remove")]
    pub reset_tool_permissions: bool,
    /// Reconcile conflicting Shield entries for explicitly selected Claude, Codex or Hub agents.
    #[arg(long, requires = "agents", conflicts_with_all = ["remove", "reset_tool_permissions"])]
    pub repair: bool,
    /// Show the review without writing anything.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum PendingSetup {
    Review,
    Cancel,
}

/// The integrations `--agent` accepts: Hub first, then every `canonic-agent-kit` surface.
pub(crate) fn integration_names() -> clap::builder::PossibleValuesParser {
    clap::builder::PossibleValuesParser::new(crate::review::integrations::integration_ids())
}

fn maintenance_integration_names() -> clap::builder::PossibleValuesParser {
    use crate::review::integrations::host_definition::BOX;
    use clap::builder::PossibleValue;
    clap::builder::PossibleValuesParser::new(
        crate::review::integrations::integration_ids()
            .map(PossibleValue::new)
            .chain([PossibleValue::new(BOX.id).hide(true)]),
    )
}

pub(crate) use crate::review::integrations::IntegrationChoice;

impl Setup {
    /// The plan selection: explicit agents, removal, or `None` for the guided flow.
    pub(crate) fn choice(&self) -> Result<Option<IntegrationChoice>, crate::review::Error> {
        if self.scope != Scope::Project {
            return Err(crate::review::Error::Invalid(
                "Shield integrations are project scoped; user scope is not supported",
            ));
        }
        if self.remove {
            return Ok(Some(IntegrationChoice::RemoveAgents(
                IntegrationChoice::removal_bits(&self.agents)?,
            )));
        }
        let bits = IntegrationChoice::bits(&self.agents)?;
        Ok((bits != 0).then_some(IntegrationChoice::Agents(bits)))
    }
}

/// Project policy inspection and review.
#[derive(Args)]
pub struct Policy {
    /// Policy operation.
    #[command(subcommand)]
    pub command: PolicyCommand,
}

/// Pagination flags shared by Shield list commands.
#[derive(Args, Default)]
pub struct PageArgs {
    /// Continue with the previous result's opaque cursor.
    #[arg(long, value_name = "CURSOR")]
    pub cursor: Option<String>,
    /// Maximum rows, from 1 to 100.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=100))]
    pub limit: Option<u64>,
}

/// Summary inspection, or a page of one named collection section.
#[derive(Args, Default)]
pub struct InspectionArgs {
    /// Page a collection at its returned JSON Pointer section.
    #[arg(long)]
    pub section: Option<String>,
    #[command(flatten)]
    pub page: PageArgs,
}

/// Recorded suggestion inspection.
#[derive(Subcommand)]
pub enum SuggestionCommand {
    /// List recorded review suggestions, defaulting to 16 rows per page.
    List {
        #[arg(long)]
        session_id: Option<String>,
        #[command(flatten)]
        page: PageArgs,
    },
}

/// Retained draft inspection.
#[derive(Subcommand)]
pub enum DraftCommand {
    /// List retained policy drafts.
    List {
        #[command(flatten)]
        page: PageArgs,
    },
}
impl PageArgs {
    pub(crate) fn arguments(&self) -> serde_json::Value {
        canonic_mcp_kit::page::arguments(self.cursor.as_deref(), self.limit)
    }
}

/// Project policy operations.
#[derive(Subcommand)]
pub enum PolicyCommand {
    /// Show the policy, live reviews and history settings.
    Show {
        proposal_id: Option<String>,
        #[arg(long, value_parser=["authorization_events"])]
        section: Option<String>,
        #[command(flatten)]
        page: PageArgs,
    },
    /// Review a live change or history settings in a terminal.
    Review,
    /// Review a legacy project's move to explicit access policy.
    Migrate {
        /// Show the migration and leave the project's files untouched.
        #[arg(long)]
        dry_run: bool,
    },
    /// Reject one or more live proposals after confirmation.
    Reject {
        #[arg(required = true, value_name = "PROPOSAL_ID")]
        proposal_ids: Vec<String>,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Preview a normalized request from a JSON input/context object; never executes it.
    Evaluate {
        input: PathBuf,
        /// The current policy by default; select a proposal's instead.
        #[arg(long)]
        proposal_id: Option<String>,
        /// Return the full evaluation, with pack inventory and shell analysis.
        #[arg(long)]
        details: bool,
    },
    /// Compare the current policy with a proposal's, or a proposal's two sides, without changing anything.
    Compare {
        /// active, proposal:ID, or proposal:ID:before.
        #[arg(long, default_value = "active")]
        before: String,
        /// active, proposal:ID, or proposal:ID:before.
        #[arg(long)]
        after: String,
        #[arg(long, default_value = "literal_argv", value_parser = ["sample", "literal_argv", "supported_semantic"])]
        domain: String,
        /// JSON input/context object, required for the sample domain.
        #[arg(long)]
        input: Option<PathBuf>,
        /// Return full sample evaluations, with pack inventory and shell analysis.
        #[arg(long)]
        details: bool,
    },
}

/// Embedded documentation, independent of project enrollment.
#[derive(Args)]
pub struct Docs {
    #[command(subcommand)]
    pub command: DocsCommand,
}

/// The same selectors and bounds as the documentation MCP tools.
#[derive(Subcommand)]
pub enum DocsCommand {
    /// List bundled page paths, titles and line counts.
    List {
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        #[arg(long, value_name = "N", default_value_t = canonic_mcp_kit::docs::DEFAULT_ROWS, value_parser = clap::value_parser!(u64).range(1..=canonic_mcp_kit::docs::MAX_ROWS))]
        limit: u64,
    },
    /// Search for case-insensitive literal text.
    Search {
        query: String,
        #[arg(long)]
        path: Option<String>,
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        #[arg(long, value_name = "N", default_value_t = canonic_mcp_kit::docs::DEFAULT_ROWS, value_parser = clap::value_parser!(u64).range(1..=canonic_mcp_kit::docs::MAX_ROWS))]
        limit: u64,
    },
    /// Read a page's lines.
    Read {
        path: String,
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        #[arg(long, value_name = "N", default_value_t = canonic_mcp_kit::docs::DEFAULT_READ_LINES, value_parser = clap::value_parser!(u64).range(1..=canonic_mcp_kit::docs::MAX_READ_LINES))]
        limit: u64,
    },
}

/// Permission pack operations.
#[derive(Args)]
pub struct Pack {
    /// Pack operation.
    #[command(subcommand)]
    pub command: PackCommand,
}

/// Installed and available permission packs.
#[derive(Subcommand)]
pub enum PackCommand {
    /// List installed packs.
    List {
        #[command(flatten)]
        page: PageArgs,
    },
    /// Show one or more installed selections, their rules and source.
    Show {
        #[arg(required = true, value_name = "REFERENCE")]
        references: Vec<String>,
    },
    /// Install one or more permission packs, after confirmation.
    Add {
        /// Pack name, registry/name, publisher/name, or exact @version.
        #[arg(required = true, value_name = "REFERENCE")]
        references: Vec<String>,
        /// Set a pack setting directly; repeatable (single pack only).
        #[arg(long = "set", value_name = "NAME=VALUE")]
        set: Vec<String>,
        /// Use inherited pack defaults; still ask for missing required values.
        #[arg(long)]
        defaults: bool,
        /// Add the pack(s) to this checkout's local configuration.
        #[arg(long)]
        local: bool,
    },
    /// Update selected packs or all direct selections, including pinned packs, after confirmation.
    Update {
        #[arg(value_name = "REFERENCE")]
        references: Vec<String>,
    },
    /// Restore missing locked pack artifacts to this machine without changing policy.
    Restore,
    /// Remove one or more installed selections after reviewing their effects.
    Remove {
        #[arg(required = true, value_name = "REFERENCE")]
        references: Vec<String>,
        /// Disable shared selections or remove local selections in your local configuration.
        #[arg(long)]
        local: bool,
    },
    /// Change a selection's settings and rule overrides, after confirmation.
    Configure {
        /// Installed pack name or `pack:<uuid>` selector.
        reference: String,
        /// Set a pack setting; a value starting with [ is a JSON list. Repeatable.
        #[arg(long = "set", value_name = "NAME=VALUE")]
        set: Vec<String>,
        /// Remove a setting's value. Repeatable.
        #[arg(long = "unset", value_name = "NAME")]
        unset: Vec<String>,
        /// Override a rule: `off`, `allow`, `ask`, `deny`, `on_unmet:ask` or `on_unmet:deny`. Repeatable.
        #[arg(long = "override", value_name = "ID=VALUE")]
        overrides: Vec<String>,
        /// Remove a rule override. Repeatable.
        #[arg(long = "clear-override", value_name = "ID")]
        clear: Vec<String>,
        /// Change this checkout's local configuration.
        #[arg(long)]
        local: bool,
    },
    /// Search the default or named source without installing policy.
    Search {
        query: String,
        #[command(flatten)]
        page: PageArgs,
    },
    /// Show a pack's available releases, settings and rules from its registry.
    Info {
        reference: String,
        #[arg(long, value_parser=["summary","rules","settings"], default_value="summary")]
        view: String,
        #[arg(long, value_parser=["settings","preconditions","dependencies","mcp_integrations","invocations","command_sets","permission_groups"])]
        section: Option<String>,
        #[command(flatten)]
        page: PageArgs,
    },
}

/// Registry source arguments.
#[derive(Args)]
pub struct Registry {
    /// Affect this project's sources or the user's sources for every project.
    #[arg(long, value_enum, global = true, default_value = "project")]
    pub scope: Scope,
    /// Source operation.
    #[command(subcommand)]
    pub command: RegistryCommand,
}

/// Registry source operations.
#[derive(Subcommand)]
pub enum RegistryCommand {
    /// Review delegated root roles and signed revocations for a custom HTTPS source.
    Trust { name: String },
    /// List effective registry sources.
    List {
        #[command(flatten)]
        page: PageArgs,
    },
    /// Enroll a local directory or signed HTTPS registry, after confirmation.
    Add { name: String, location: String },
    /// Remove one or more registrations, preserving installed policy, after confirmation.
    Remove {
        #[arg(required = true, value_name = "NAME")]
        names: Vec<String>,
    },
    /// Choose the source for future unqualified search and add, after confirmation.
    Default { name: String },
}

/// Project custom rules.
#[derive(Args)]
pub struct Rule {
    /// Rule operation.
    #[command(subcommand)]
    pub command: RuleCommand,
}

/// Project custom rule operations.
#[derive(Subcommand)]
pub enum RuleCommand {
    /// List pack and custom rules.
    List {
        /// Page shared definitions, or one pack's invocation/command-set definitions.
        #[arg(long,value_parser=["shared","invocations","command_sets"])]
        section: Option<String>,
        /// Installed selector for invocation or command-set sections.
        #[arg(long)]
        pack_selector: Option<String>,
        /// List only project custom rules, or only pack rules.
        #[arg(long, value_parser = ["custom", "pack"])]
        scope: Option<String>,
        /// Show rules whose ID, executable or reason contains this text.
        #[arg(long)]
        query: Option<String>,
        #[command(flatten)]
        page: PageArgs,
    },
    /// Create a project rule through guided input, after confirmation.
    Add {
        #[arg(long)]
        local: bool,
    },
    /// Edit the selected project rule through guided input, after confirmation.
    Edit {
        id: String,
        #[arg(long)]
        local: bool,
    },
    /// Remove one or more selected project custom rules, after confirmation.
    Remove {
        #[arg(required = true, value_name = "ID")]
        ids: Vec<String>,
        #[arg(long)]
        local: bool,
    },
}

/// Stored agent requests that wait for, or hold, an operator decision.
#[derive(Args)]
pub struct Request {
    /// Request operation.
    #[command(subcommand)]
    pub command: RequestCommand,
}

/// Agent request operations.
#[derive(Subcommand)]
pub enum RequestCommand {
    /// List pending and approved requests.
    List {
        #[command(flatten)]
        page: PageArgs,
    },
    /// Explain one or more stored requests.
    Show {
        #[arg(required = true, value_name = "REQUEST")]
        requests: Vec<String>,
    },
    /// Authorize one or more stored Ask requests once, after confirmation.
    Approve {
        #[arg(required = true, value_name = "REQUEST")]
        requests: Vec<String>,
    },
    /// Deny one or more pending requests or revoke unused grants, after confirmation.
    Deny {
        #[arg(required = true, value_name = "REQUEST")]
        requests: Vec<String>,
    },
}

/// Request history.
#[derive(Args)]
pub struct History {
    /// History operation.
    #[command(subcommand)]
    pub command: HistoryCommand,
}

/// Request history operations.
#[derive(Subcommand)]
pub enum HistoryCommand {
    /// Review changes to history collection, retention or clearing.
    Configure {
        #[arg(long)]
        enabled: Option<bool>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        purge: bool,
    },
    /// List retained request decisions.
    List {
        #[command(flatten)]
        page: PageArgs,
        /// Show requests denied by policy or an operator.
        #[arg(long)]
        denied: bool,
        /// Show requests explicitly approved by an operator.
        #[arg(long)]
        approved: bool,
        /// Filter by the policy's decision, whatever happened afterwards.
        #[arg(long, value_parser=["allow", "ask", "deny"])]
        decision: Option<String>,
        /// Filter the requesting agent.
        #[arg(long)]
        agent: Option<String>,
        /// Filter one agent session by its host session ID.
        #[arg(long)]
        session_id: Option<String>,
        /// Show requests authorized by a reusable session grant.
        #[arg(long, value_parser=["session_grant"])]
        authorization_kind: Option<String>,
        /// Filter uses of one reusable grant.
        #[arg(long)]
        grant_id: Option<String>,
    },
    /// Explain one or more requests and their decision/approval/completion observations.
    Show {
        #[arg(required = true, value_name = "ENTRY")]
        entries: Vec<String>,
        #[arg(long,value_parser=["observations"])]
        section: Option<String>,
        #[command(flatten)]
        page: PageArgs,
    },
}

/// Configure the local coding agent CLI used to pre-evaluate `agent_review` rules.
#[derive(Args)]
pub struct Reviewer {
    #[command(subcommand)]
    pub command: ReviewerCommand,
}

#[derive(Subcommand)]
pub enum ReviewerCommand {
    /// Show the effective, user-global and project-local reviewer configuration.
    Show,
    /// Configure the local coding agent CLI for script pre-evaluation, after confirmation.
    Set {
        /// Local coding agent CLI to invoke (`claude`, `codex` or `gemini`).
        #[arg(long, value_parser = ["claude", "codex", "gemini"])]
        agent: String,
        /// Optional model identifier passed to the reviewer CLI.
        #[arg(long)]
        model: Option<String>,
        /// Optional absolute path to the reviewer executable; otherwise resolved on PATH.
        #[arg(long)]
        executable: Option<String>,
        /// Wall-clock timeout in seconds (1 to 120; default 30).
        #[arg(long = "timeout", value_parser = clap::value_parser!(u64).range(1..=120))]
        timeout_seconds: Option<u64>,
        /// Write to this project's `.shield/config.local.yml` instead of `~/.shield/reviewer.yml`.
        #[arg(long)]
        local: bool,
        /// Show the review without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove the configured reviewer agent, after confirmation.
    Remove {
        /// Remove the project-local override in `.shield/config.local.yml` instead of `~/.shield/reviewer.yml`.
        #[arg(long)]
        local: bool,
        /// Show the review without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
}

#[cfg(test)]
mod mcp_setup_tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn sdk_setup_requires_the_fixed_adapter_and_has_no_confirmation_bypass() {
        let cli = Cli::try_parse_from(["shield", "sdk", "setup", "--adapter", "claude-read-only"])
            .unwrap();
        assert!(matches!(cli.command, PublicCommand::Sdk(Sdk {
            command: SdkCommand::Setup { adapter }
        }) if adapter == "claude-read-only"));
        for args in [
            vec!["shield", "sdk", "setup"],
            vec!["shield", "sdk", "setup", "--adapter", "claude"],
            vec![
                "shield",
                "sdk",
                "setup",
                "--adapter",
                "claude-read-only",
                "--yes",
            ],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }

    #[test]
    fn pack_removal_accepts_the_local_layer_flag() {
        let cli =
            Cli::try_parse_from(["shield", "pack", "remove", "acme/tools", "--local"]).unwrap();
        assert!(matches!(
            cli.command,
            PublicCommand::Pack(Pack {
                command: PackCommand::Remove { local: true, .. }
            })
        ));
    }

    #[test]
    fn shield_mode_commands_select_a_project_without_auto_confirmation_flags() {
        for name in ["enable", "disable"] {
            assert!(Cli::try_parse_from(["shield", name]).is_ok());
            assert!(Cli::try_parse_from(["shield", name, "--project", "/path/to/acme"]).is_ok());
            assert!(Cli::try_parse_from(["shield", name, "--yes"]).is_err());
        }
    }

    #[test]
    fn session_grant_approval_has_one_cli_name() {
        assert!(Cli::try_parse_from(["shield", "session", "grant", "approve", "acme"]).is_ok());
        assert!(Cli::try_parse_from(["shield", "session", "grant", "apply", "acme"]).is_err());
        assert!(Cli::try_parse_from(["shield", "session-grant", "approve", "acme"]).is_err());
    }

    fn setup(args: &[&str]) -> Setup {
        let cli = Cli::try_parse_from(["shield", "mcp", "setup"].iter().chain(args)).unwrap();
        let PublicCommand::Mcp(Mcp {
            command: McpCommand::Setup(setup),
        }) = cli.command
        else {
            panic!("Expected setup")
        };
        setup
    }

    #[test]
    fn reset_tool_permissions_flags_allow_preview_and_refuse_removal() {
        assert!(!setup(&[]).reset_tool_permissions);
        assert!(setup(&["--reset-tool-permissions", "--dry-run"]).reset_tool_permissions);
        assert!(
            Cli::try_parse_from([
                "shield",
                "mcp",
                "setup",
                "--reset-tool-permissions",
                "--remove"
            ])
            .is_err()
        );
    }

    #[test]
    fn setup_pending_flags_preserve_project_and_confirmation_scope() {
        assert!(matches!(
            setup(&["--pending", "review"]).pending,
            Some(PendingSetup::Review)
        ));
        assert!(matches!(
            setup(&["--pending", "cancel", "--dry-run"]).pending,
            Some(PendingSetup::Cancel)
        ));
        assert!(
            setup(&["--pending", "cancel", "--scope", "user"])
                .choice()
                .is_err()
        );
        for conflict in ["--remove", "--reset-tool-permissions"] {
            assert!(
                Cli::try_parse_from(["shield", "mcp", "setup", "--pending", "cancel", conflict])
                    .is_err()
            );
        }
        assert!(
            Cli::try_parse_from([
                "shield",
                "mcp",
                "setup",
                "--pending",
                "review",
                "--agent",
                "claude"
            ])
            .is_err()
        );
    }

    #[test]
    fn setup_flags_select_agents_removal_or_the_guided_flow() {
        let choice = setup(&["--agent", "codex", "--agent", "claude"])
            .choice()
            .unwrap()
            .unwrap();
        assert!(matches!(choice, IntegrationChoice::Agents(_)));
        for adapter in crate::agents::ADAPTERS {
            assert_eq!(
                choice.contains(adapter.spec().id),
                ["claude", "codex"].contains(&adapter.spec().id)
            );
        }
        assert!(!choice.contains("unregistered-agent"));
        assert!(setup(&[]).choice().unwrap().is_none());
        let removal = setup(&["--remove", "--agent", "codex"])
            .choice()
            .unwrap()
            .unwrap();
        assert!(matches!(removal, IntegrationChoice::RemoveAgents(_)));
        assert!(removal.contains("codex") && !removal.contains("claude"));
        assert!(matches!(
            setup(&["--remove"]).choice().unwrap(),
            Some(IntegrationChoice::RemoveAgents(0))
        ));
        assert!(setup(&["--scope", "user"]).choice().is_err());
        assert!(setup(&["--dry-run"]).dry_run);
        let hosted = setup(&["--agent", "hub"]).choice().unwrap().unwrap();
        assert!(hosted.contains("hub") && !choice.contains("hub"));
        for adapter in crate::agents::ADAPTERS {
            assert!(!hosted.contains(adapter.spec().id));
        }
        let removal = setup(&["--remove", "--agent", "hub"])
            .choice()
            .unwrap()
            .unwrap();
        assert!(removal.contains("hub") && !removal.contains("claude"));
        // Hub is an integration target, never a native hook protocol.
        assert!(
            Cli::try_parse_from([
                "shield",
                "__internal",
                "native-hook",
                "--project",
                "/srv/acme",
                "--agent",
                "hub",
                "--event",
                "PreToolUse"
            ])
            .is_err()
        );
        let selected = setup(&["--agent", "hub", "--agent", "codex"])
            .choice()
            .unwrap()
            .unwrap();
        assert!(selected.check_routes().is_err());
        let both = setup(&["--remove", "--agent", "hub", "--agent", "codex"])
            .choice()
            .unwrap()
            .unwrap();
        assert!(both.check_routes().is_ok());
    }

    #[test]
    fn retired_publisher_cli_target_is_removal_only() {
        let id = crate::review::integrations::host_definition::BOX.id;
        assert!(setup(&["--agent", id]).choice().is_err());
        let choice = setup(&["--remove", "--agent", id])
            .choice()
            .unwrap()
            .unwrap();
        assert!(matches!(choice, IntegrationChoice::RemoveAgents(_)));
        assert!(choice.contains(id));
    }

    #[test]
    fn setup_and_init_accept_only_registered_agent_ids() {
        for args in [
            vec!["shield", "mcp", "setup", "--agent", "unknown-agent"],
            vec!["shield", "mcp", "setup", "all"],
            vec!["shield", "init", "--agent", "unknown-agent"],
            vec!["shield", "init", "--agent", "codex", "--no-setup"],
            vec!["shield", "setup", "--agent", "unknown-agent"],
            vec![
                "shield",
                "__internal",
                "native-hook",
                "--project",
                ".",
                "--agent",
                "kimi",
            ],
            vec![
                "shield", "session", "token", "create", "--agent", "kimi", "--mode", "default",
            ],
        ] {
            assert!(Cli::try_parse_from(&args).is_err(), "{args:?}");
        }
        for args in [
            vec!["shield", "mcp", "setup", "--agent", "kimi"],
            vec!["shield", "init", "--agent", "cursor"],
            vec!["shield", "setup", "--agent", "copilot-vscode"],
        ] {
            assert!(Cli::try_parse_from(&args).is_ok(), "{args:?}");
        }
        let cli = Cli::try_parse_from(["shield", "init", "--agent", "codex", "--agent", "claude"])
            .unwrap();
        let PublicCommand::Init { agents, .. } = cli.command else {
            panic!("Expected init")
        };
        assert_eq!(agents, ["codex", "claude"]);
        assert!(Cli::try_parse_from(["shield", "init", "--no-setup"]).is_ok());
        let default_setup = Cli::try_parse_from(["shield", "setup"]).unwrap();
        assert!(matches!(
            default_setup.command,
            PublicCommand::Setup {
                scope: Scope::Project,
                ..
            }
        ));
        let user_setup = Cli::try_parse_from(["shield", "setup", "--scope", "user"]).unwrap();
        assert!(matches!(
            user_setup.command,
            PublicCommand::Setup {
                scope: Scope::User,
                ..
            }
        ));
        assert!(Cli::try_parse_from(["shield", "setup", "--yes"]).is_err());
    }

    #[test]
    fn baseline_is_a_flag_and_pack_profiles_are_unknown_arguments() {
        for (args, expected) in [
            (vec!["shield", "setup", "--baseline"], true),
            (vec!["shield", "setup"], false),
        ] {
            let cli = Cli::try_parse_from(&args).unwrap();
            let PublicCommand::Setup { baseline, .. } = cli.command else {
                panic!("Expected setup")
            };
            assert_eq!(baseline, expected, "{args:?}");
        }
        let cli = Cli::try_parse_from(["shield", "init", "--baseline"]).unwrap();
        assert!(matches!(
            cli.command,
            PublicCommand::Init { baseline: true, .. }
        ));
        assert!(Cli::try_parse_from(["shield", "setup", "--baseline", "--remove"]).is_err());
        for args in [
            vec!["shield", "pack", "add", "acme/tools", "--profile", "strict"],
            vec!["shield", "setup", "--profile", "strict"],
            vec!["shield", "init", "--profile", "strict"],
        ] {
            let Err(error) = Cli::try_parse_from(&args) else {
                panic!("{args:?} must be refused")
            };
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{args:?}"
            );
        }
    }

    #[test]
    fn binary_update_accepts_a_check_without_a_project() {
        let install = Cli::try_parse_from(["shield", "update"]).unwrap();
        assert!(matches!(
            install.command,
            PublicCommand::Update { check: false }
        ));
        let check = Cli::try_parse_from(["shield", "update", "--check", "--json"]).unwrap();
        assert!(check.json);
        assert!(matches!(
            check.command,
            PublicCommand::Update { check: true }
        ));
    }

    #[test]
    fn listings_are_noun_verb_commands_and_plural_nouns_are_refused() {
        for args in [
            ["pack", "list"],
            ["registry", "list"],
            ["rule", "list"],
            ["request", "list"],
            ["history", "list"],
            ["policy", "show"],
        ] {
            assert!(
                Cli::try_parse_from(["shield"].iter().chain(&args)).is_ok(),
                "{args:?}"
            );
        }
        for old in [
            "packs",
            "registries",
            "rules",
            "approvals",
            "approve",
            "deny",
            "add",
            "update",
            "remove",
            "search",
            "info",
        ] {
            assert!(
                Cli::try_parse_from(["shield", old, "acme"]).is_err(),
                "{old}"
            );
        }
        let cli = Cli::try_parse_from(["shield", "registry", "list", "--scope", "user"]).unwrap();
        let PublicCommand::Registry(registry) = cli.command else {
            panic!("Expected registry")
        };
        assert!(registry.scope == Scope::User);

        let show = Cli::try_parse_from(["shield", "reviewer", "show", "--json"]).unwrap();
        assert!(show.json);
        assert!(matches!(
            show.command,
            PublicCommand::Reviewer(Reviewer {
                command: ReviewerCommand::Show
            })
        ));
        let set = Cli::try_parse_from([
            "shield",
            "reviewer",
            "set",
            "--agent",
            "claude",
            "--model",
            "claude-haiku-4-5",
            "--timeout",
            "20",
            "--local",
            "--dry-run",
        ])
        .unwrap();
        assert!(matches!(
            set.command,
            PublicCommand::Reviewer(Reviewer {
                command: ReviewerCommand::Set {
                    ref agent,
                    model: Some(_),
                    timeout_seconds: Some(20),
                    local: true,
                    dry_run: true,
                    ..
                }
            }) if agent == "claude"
        ));
        assert!(Cli::try_parse_from(["shield", "reviewer", "set", "--agent", "unknown"]).is_err());
        assert!(
            Cli::try_parse_from([
                "shield",
                "reviewer",
                "set",
                "--agent",
                "claude",
                "--timeout",
                "0"
            ])
            .is_err()
        );
    }
}
