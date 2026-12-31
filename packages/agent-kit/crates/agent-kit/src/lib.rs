//! Native MCP registration, configuration codecs, coding agents and model sessions.
#[cfg(feature = "native-mcp")]
pub use canonic_agent_kit_registration::native_mcp;
#[cfg(feature = "terminal")]
pub use canonic_agent_kit_registration::terminal;
pub use canonic_agent_kit_registration::{
    AgentStatus, Authorization, CONFIG_HOSTS, CatalogObserver, ConfigHost, Context, Error, Format,
    HUB, HostIdentity, Options, Plan, PreparationSession, Probe, ProbeError, ProbeOutput, Result,
    SURFACES, Scope, SetupPolicy, Surface, SurfaceFile, TerminalOptions, Tool, VersionRequirement,
    access, catalog, check_catalog, claude_rule, config_host, core, default_agent_homes,
    destination_file, detection, discovery_defaults, entries, events, hooks, hosts, human,
    native_state, offer_hub_publication, on_path, permissions, prepare, prepare_with_policy,
    project_root, registration, relocate_project, run, run_with_policy, sandbox, search_path,
    setup_defaults, summary, surface, surfaces,
};
pub use canonic_agent_kit_usage::usage;
pub use canonic_agent_kit_worktree::worktree;

/// File editing without publication.
///
/// ```
/// use canonic_agent_kit::{Format, document};
/// use serde_json::json;
///
/// let source = r#"{"mcpServers":{"other":{"command":"other"}},"theme":"dark"}"#;
/// let desired = json!({"command": "acme", "args": ["mcp", "serve"]});
/// let (previous, edited) = document::edit(
///     source, Format::Json, "mcpServers", "acme", Some(&desired),
/// )?;
/// assert!(previous.is_none());
/// let parsed: serde_json::Value = serde_json::from_str(&edited)?;
/// assert_eq!(parsed["mcpServers"]["acme"], desired);
/// assert_eq!(parsed["mcpServers"]["other"]["command"], "other");
/// assert_eq!(parsed["theme"], "dark");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub mod document {
    pub use canonic_agent_kit_files::document::{
        GIT_CONFLICT_MESSAGE, allow_list, edit, edit_path, git_conflict_line, hook_group,
        list_item, permission_list, read_permission_lists,
    };
}

/// Bounded reads, locks and durable writes.
pub mod storage {
    pub use canonic_agent_kit_files::storage::{
        LIMIT, Lock, Record, Staged, directory, identity, lock, read, read_file, safe, stage,
        stage_bytes, write,
    };
}

#[cfg(feature = "relay")]
pub use canonic_agent_kit_acp::acp;
/// Claude settings, launch and conversation operations.
pub mod claude {
    #[cfg(all(feature = "control", unix))]
    pub use canonic_agent_kit_claude::claude::transcript;
    #[cfg(feature = "relay")]
    pub use canonic_agent_kit_claude::claude::{
        context, fork, goals, mcp, models, rewind, steering, tasks,
    };
    pub use canonic_agent_kit_registration::claude::*;
}

/// Codex configuration and app-server operations.
pub mod codex {
    #[cfg(feature = "codex-mcp")]
    pub use canonic_agent_kit_codex::codex::mcp;
    #[cfg(feature = "relay")]
    pub use canonic_agent_kit_codex::codex::{
        accounts, approvals, history, models, startup, threads, workspace,
    };
    pub use canonic_agent_kit_registration::codex::*;
}
#[cfg(feature = "relay")]
pub use canonic_agent_kit_history::pi;
#[cfg(feature = "lint")]
pub use canonic_agent_kit_lint as lint;
#[cfg(feature = "relay")]
pub use canonic_agent_kit_mcp::mcp;
#[cfg(feature = "opencode")]
pub use canonic_agent_kit_opencode::opencode;
#[cfg(all(feature = "sessions", feature = "relay"))]
pub use canonic_agent_kit_plugins::plugin;
#[cfg(feature = "relay")]
pub use canonic_agent_kit_plugins::{copilot, cursor, muse};
#[cfg(feature = "control")]
pub use canonic_agent_kit_relay::control;
#[cfg(feature = "relay")]
pub use canonic_agent_kit_relay::relay;
#[cfg(feature = "runtime")]
pub use canonic_agent_kit_relay::runtime;
#[cfg(feature = "sessions")]
pub use canonic_agent_kit_sessions as sessions;
#[cfg(feature = "skills")]
pub use canonic_agent_kit_skills as skills;

/// Schedule conversations and integrate host-specific workflows.
#[cfg(feature = "relay")]
pub mod dispatch {
    pub use canonic_agent_kit_dispatch::dispatch::*;
    pub use canonic_agent_kit_history::history;
    pub use canonic_agent_kit_t3::t3;
}
