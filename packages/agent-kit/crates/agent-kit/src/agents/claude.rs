pub(crate) mod permissions;

use super::evidence::{HOOKS, IMPLEMENTED, PUBLISHED, SHARED_MCP_NOTE, documented};
use super::{Alternate, Home, MCP_SERVERS, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Integration, Launch, Observation, PromptSyntax};
use crate::{
    Context, Scope, Surface, SurfaceFile,
    entries::{Auth, Schema, Stdio},
    hosts::{Feature, Surface as Host},
    permissions::RuleWriter,
};
use std::path::PathBuf;

const CLAUDE: &str = "https://code.claude.com/docs/en/mcp";
const CLAUDE_PERMISSIONS: &str = "https://code.claude.com/docs/en/permissions";
const CLAUDE_HOOKS: &str = "https://code.claude.com/docs/en/hooks";

pub(crate) const PROJECT_FILE: SurfaceFile = json_file(".mcp.json", MCP_SERVERS);
pub(crate) const USER_FILE: SurfaceFile = json_file(crate::claude::STATE_FILE, MCP_SERVERS);

pub(crate) const SURFACE: Surface = Surface {
    id: crate::HostIdentity::CLAUDE.id,
    name: crate::HostIdentity::CLAUDE.name,
    executables: &["claude"],
    project: Ok(PROJECT_FILE),
    user: Ok(USER_FILE),
    shares_project_file_with: &["copilot-cli"],
    version_requirement: None,
};

pub(crate) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(CLAUDE)),
        (Feature::StdioEnv, documented!(CLAUDE)),
        (Feature::EnvReference, documented!(CLAUDE)),
        (Feature::Http, documented!(CLAUDE, PUBLISHED)),
        (Feature::HttpHeaders, documented!(CLAUDE)),
        (Feature::NativeOAuth, documented!(CLAUDE, PUBLISHED)),
        (Feature::ToolApproval, IMPLEMENTED),
        (Feature::ToolDeny, documented!(CLAUDE_PERMISSIONS)),
        (Feature::Hooks, documented!(CLAUDE_HOOKS, HOOKS)),
    ],
    schema: Schema {
        stdio: Stdio::Tagged,
        auth: Auth::Callback,
        ..Schema::STANDARD
    },
    tool_rules: Some(RuleWriter::Separate(permissions::project)),
    home: Home::Custom(user_path),
    alternate: Alternate::None,
    project_note: Some(SHARED_MCP_NOTE),
    #[cfg(feature = "terminal")]
    launch: Some(PROVIDER.launch),
};

#[cfg(feature = "terminal")]
pub(crate) const PROVIDER: Integration = Integration {
    clients: &["claude-code"],
    launch: Launch {
        program: SURFACE.id,
        arguments: &[],
        model_flag: Some("--model="),
        prompt: PromptSyntax::PositionalAfterSeparator,
    },
    trust: None,
    automatic_mode: Some(&["--permission-mode", "auto"]),
    resume_prefix: None,
    supports_resume: false,
    observation: Observation::Screen(&crate::terminal::claude::ClaudeScreen),
    capabilities,
    #[cfg(feature = "relay")]
    protocol: crate::relay::AdapterConfig::Claude(crate::relay::ClaudeInputs::NONE),
};

/// Claude Code's settings file for permission rules. Project rules go in the
/// personal, uncommitted local settings, like the absolute launch path.
pub(crate) fn claude_settings(context: &Context, scope: Scope) -> PathBuf {
    match scope {
        Scope::Project => context.root.join(".claude/settings.local.json"),
        Scope::User => crate::claude::UserConfigDir::resolve(
            &context.home,
            context.agent_homes.get(SURFACE.id).map(PathBuf::as_path),
        )
        .unwrap_or_else(|_| crate::claude::UserConfigDir::Home(context.home.clone()))
        .settings_dir()
        .join("settings.json"),
    }
}

/// Claude Code's permission rule for one tool of this product's server.
#[must_use]
pub fn claude_rule(product: &str, tool: &str) -> String {
    format!("mcp__{product}__{tool}")
}

#[cfg(feature = "terminal")]
fn capabilities(connected: bool) -> crate::terminal::Capabilities {
    let mut capabilities = crate::terminal::launch_capabilities(connected);
    capabilities.insert("terminal_resume", crate::terminal::Capability {
        status: "available",
        reason: "A new terminal can continue a conversation Claude Code saved for the same folder.",
    });
    capabilities.insert("terminal_message", crate::terminal::Capability {
        status: "available",
        reason: "A terminal can receive a new turn only while its output shows Claude Code waiting for input.",
    });
    capabilities
}

fn user_path(paths: &super::paths::UserPath<'_>) -> crate::Result<PathBuf> {
    let dir = crate::claude::UserConfigDir::resolve(
        paths.home,
        paths.overrides.get(paths.id).map(PathBuf::as_path),
    )?;
    Ok(dir.state_dir().join(crate::claude::STATE_FILE))
}
