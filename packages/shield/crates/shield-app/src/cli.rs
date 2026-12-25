//! Owns argument parsing for the Shield executable.

pub(crate) mod public;
pub use public::{Cli, PublicCommand};

use clap::{Args, Subcommand};
use std::path::PathBuf;

/// Registered transports and registry validation utilities.
#[derive(Subcommand)]
pub enum Command {
    /// Validate declarative pack or custom-rule documents.
    Validate(Selection),
    /// Check a pack's declarative decision fixtures without execution.
    TestPack(PackTest),
    /// Evaluate one normalized host operation from stdin.
    EnforceRequest(EnforceRequest),
    /// Evaluate the registered read-only general runtime envelope.
    RuntimeRequest(RuntimeRequest),
    /// Mint a reviewed read-only SDK context over its owned launch pipe.
    SdkReadOpen(SdkReadOpen),
    /// Close the SDK context supplied by the owned launch environment.
    SdkReadClose(EnforceRequest),
    /// Translate a registered native host event into the core protocol.
    NativeHook(NativeHook),
    /// Retained MCP launch protocol used by earlier installations.
    #[command(hide = true)]
    Mcp(McpServe),
    /// Launch an exact reviewed local stdio connection without exposing its settings.
    McpConnect(McpConnect),
    /// Run a supported native command against active policy.
    Run(Run),
    /// Print the history reader's verified, correlated event view for fixtures.
    HistoryEvents(HistoryEvents),
    /// Development-build-only non-interactive enrollment for a temporary test project.
    #[cfg(debug_assertions)]
    TestInit(TestInit),
}

/// Development-build-only non-interactive enrollment for a temporary project and HOME.
#[cfg(debug_assertions)]
#[derive(Args)]
pub struct TestInit {
    /// Temporary project directory inside the system temporary folder.
    #[arg(long)]
    pub project: PathBuf,
    /// Optional native agent(s) to register in the temporary project.
    #[arg(long = "agent", value_parser = crate::agents::names())]
    pub agents: Vec<String>,
    /// Include the Baseline pack from the main registry.
    #[arg(long)]
    pub baseline: bool,
}

/// Read-only history event view of one enrolled project.
#[derive(Args)]
pub struct HistoryEvents {
    /// Owning enrolled project directory.
    #[arg(long)]
    pub project: PathBuf,
}

/// Bounded foreground native execution with fixed environment and no shell.
#[derive(Args)]
pub struct Run {
    /// Owning enrolled project and supplied attribution.
    #[command(flatten)]
    pub context: ReviewContext,
    /// Canonical cwd inside the enrolled project; defaults to its root.
    #[arg(long)]
    pub cwd: Option<PathBuf>,
    /// Deadline including preparation; cleanup has a separate short grace period.
    #[arg(long, default_value_t = 5000, value_parser = clap::value_parser!(u64).range(1..=3_600_000))]
    pub timeout_ms: u64,
    /// Stored native request selector; only an existing exact operator grant can allow Ask.
    #[arg(long)]
    pub approval_request: Option<String>,
    /// Exact absolute executable and literal arguments; no PATH or interpreter lookup.
    #[arg(last = true, required = true, num_args = 1..)]
    pub argv: Vec<String>,
}

/// Explicit registration for the normalized enforcement handoff transport.
#[derive(Args)]
pub struct EnforceRequest {
    /// Owning enrolled project fixed by the trusted host launcher.
    #[arg(long)]
    pub project: PathBuf,
}

/// Registered general-runtime callback with a bounded monotonic work deadline.
#[derive(Args)]
pub struct RuntimeRequest {
    /// Project fixed by the trusted SDK factory.
    #[arg(long)]
    pub project: PathBuf,
    /// Callback deadline including validation, evaluation and encoding.
    #[arg(long, default_value_t = 5000, value_parser = clap::value_parser!(u64).range(1..=60_000))]
    pub timeout_ms: u64,
}

/// Reviewed SDK profile selection; the digest is compatibility evidence only.
#[derive(Args)]
pub struct SdkReadOpen {
    /// Project fixed by the trusted SDK factory.
    #[arg(long)]
    pub project: PathBuf,
    /// Exact content identity of the owned adapter modules.
    #[arg(long)]
    pub mapping_digest: String,
}

/// Project-bound native command hook; vendor data cannot choose project authority.
#[derive(Args)]
pub struct NativeHook {
    /// Project fixed by confirmed installation.
    #[arg(long)]
    pub project: PathBuf,
    /// Agent protocol fixed by confirmed installation.
    #[arg(long, value_parser = crate::agents::native_hook_names())]
    pub agent: String,
    /// Event fixed by installation; omitted only by legacy Claude/Codex hooks.
    #[arg(long, default_value = "", hide_default_value = true)]
    pub event: String,
}

#[derive(Args)]
pub struct McpConnect {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long)]
    pub token: String,
}

/// Registered project and optional caller attribution for local review.
#[derive(Args)]
pub struct ReviewContext {
    /// Owning enrolled project directory.
    #[arg(long, global = true, default_value = ".")]
    pub project: PathBuf,
    /// Optional agent label, recorded as caller attribution.
    #[arg(long, global = true)]
    pub agent: Option<String>,
    /// Optional host session ID supplied by the launcher.
    #[arg(long, global = true)]
    pub session_id: Option<String>,
    /// Optional host tool-call ID.
    #[arg(long, global = true)]
    pub tool_use_id: Option<String>,
}

/// Project MCP server; the enrolled project comes from `--project` or the working directory.
#[derive(Args)]
pub struct McpServe {
    #[arg(long, hide = true, conflicts_with_all = ["skills_only", "implementation_worker"])]
    pub(crate) publish_installation: Option<PathBuf>,
    #[arg(long, hide = true, conflicts_with = "skills_only")]
    pub(crate) implementation_worker: Option<PathBuf>,
    #[arg(long, hide = true, requires = "implementation_worker")]
    pub(crate) implementation_parent: Option<u32>,
    /// Serve bundled skills and resources without opening a project or exposing tools.
    #[arg(long)]
    pub skills_only: bool,
    /// Agent label, recorded as caller attribution.
    #[arg(long)]
    pub agent: Option<String>,
    /// Host session ID supplied by the launcher.
    #[arg(long)]
    pub session_id: Option<String>,
    /// Host tool-call ID.
    #[arg(long)]
    pub tool_use_id: Option<String>,
    // Accept existing launch definitions that still pass this option.
    #[arg(long = "request-timeout-ms", hide = true, value_parser = clap::value_parser!(u64).range(1..=60_000))]
    _request_timeout_ms: Option<u64>,
}

/// Registry fixture inputs for one candidate pack.
#[derive(Args)]
pub struct PackTest {
    /// Include matched rules, requirement facts and guidance in fixture results.
    #[arg(long)]
    pub details: bool,
    /// Local permission pack to validate and test.
    #[arg(long)]
    pub pack: PathBuf,
    /// Companion packs composed with the tested pack; repeat as needed.
    #[arg(long)]
    pub with_pack: Vec<PathBuf>,
    /// Versioned YAML or JSON decision fixtures; repeat for multiple files.
    #[arg(long, required = true)]
    pub cases: Vec<PathBuf>,
    /// Report this PATH in normalized fixtures, independently of the runner's environment.
    #[arg(long)]
    pub request_path: Option<String>,
}

/// Explicit candidate documents, without writing policy files or implicit discovery.
#[derive(Args)]
pub struct Selection {
    /// Local permission pack; repeat for multiple packs.
    #[arg(long)]
    pub pack: Vec<PathBuf>,
    /// Local project custom-rule document.
    #[arg(long)]
    pub rules: Option<PathBuf>,
}

#[cfg(test)]
mod properties {
    use super::*;
    use clap::Parser;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn unknown_commands_with_arbitrary_arguments_are_refused(
            name in "unsupported-[a-z]{1,32}",
            arguments in prop::collection::vec(any::<String>(), 0..16),
        ) {
            let mut argv = vec!["shield".to_owned(), name];
            argv.extend(arguments);
            let result = Cli::try_parse_from(argv);
            prop_assert!(matches!(result, Err(error) if error.kind() == clap::error::ErrorKind::InvalidSubcommand));
        }
    }
}
