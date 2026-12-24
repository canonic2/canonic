pub(crate) mod permissions;

use super::evidence::{HOOKS, IMPLEMENTED, PUBLISHED, documented};
use super::{Alternate, Home};
#[cfg(feature = "terminal")]
use crate::terminal::{Integration, Launch, Observation, PromptSyntax};
use crate::{
    Format, Surface, SurfaceFile, Tool,
    entries::{Env, Http, Schema},
    hosts::{Feature, Surface as Host},
    permissions::RuleWriter,
};
use serde_json::{Value, json};

const CODEX: &str = "https://learn.chatgpt.com/docs/extend/mcp.md?surface=cli";
const CODEX_HOOKS: &str = "https://learn.chatgpt.com/docs/hooks";

pub(crate) const MCP_FILE: SurfaceFile = SurfaceFile {
    path: ".codex/config.toml",
    key: "mcp_servers",
    format: Format::Toml,
};

pub(crate) const SURFACE: Surface = Surface {
    id: crate::HostIdentity::CODEX.id,
    name: crate::HostIdentity::CODEX.name,
    executables: &["codex"],
    project: Ok(MCP_FILE),
    user: Ok(MCP_FILE),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(crate) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(CODEX)),
        (Feature::StdioCwd, documented!(CODEX)),
        (Feature::StdioEnv, documented!(CODEX)),
        // `env_vars` forwards a variable under its own name only.
        (Feature::EnvReference, documented!(CODEX)),
        (Feature::Http, documented!(CODEX, PUBLISHED)),
        (Feature::HttpHeaders, documented!(CODEX)),
        (Feature::NativeOAuth, documented!(CODEX)),
        (Feature::ToolApproval, IMPLEMENTED),
        (Feature::ToolDeny, documented!(CODEX)),
        (Feature::ToolExposure, documented!(CODEX)),
        (Feature::Hooks, documented!(CODEX_HOOKS, HOOKS)),
    ],
    schema: Schema {
        env: Env::Codex,
        http: Http::Codex,
        ..Schema::STANDARD
    },
    tool_rules: Some(RuleWriter::Entry(permissions::project)),
    home: Home::Standard,
    alternate: Alternate::None,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: Some(PROVIDER.launch),
};

#[cfg(feature = "terminal")]
pub(crate) const PROVIDER: Integration = Integration {
    clients: &["codex", "codex-mcp-client"],
    launch: Launch {
        program: SURFACE.id,
        arguments: &[],
        model_flag: Some("--model="),
        prompt: PromptSyntax::PositionalAfterSeparator,
    },
    trust: None,
    automatic_mode: None,
    resume_prefix: Some(["resume", "-C"]),
    supports_resume: true,
    observation: Observation::Codex,
    capabilities,
    #[cfg(feature = "relay")]
    protocol: crate::relay::AdapterConfig::Codex(crate::relay::CodexInputs::NONE),
};

/// Codex asks before every tool except those approved here. The entry names
/// every offered tool; remembered tools left the catalog unapproved and stay
/// listed as `prompt`, which grants nothing and lets a later setup keep them
/// unapproved if they return.
pub(crate) fn codex_approvals(
    entry: &mut Value,
    tools: &[Tool],
    approved: &[String],
    remembered: &[String],
) {
    entry["default_tools_approval_mode"] = json!("prompt");
    entry["tools"] = tools
        .iter()
        .map(|tool| {
            let mode = if approved.contains(&tool.name) {
                "approve"
            } else {
                "prompt"
            };
            (tool.name.clone(), json!({"approval_mode":mode}))
        })
        .chain(
            remembered
                .iter()
                .map(|name| (name.clone(), json!({"approval_mode":"prompt"}))),
        )
        .collect::<serde_json::Map<_, _>>()
        .into();
}

#[cfg(feature = "terminal")]
fn capabilities(connected: bool) -> crate::terminal::Capabilities {
    use crate::terminal::{Capability, unsupported};
    let mut capabilities = unsupported();
    for name in ["terminal_launch", "terminal_resume"] {
        capabilities.insert(
            name,
            Capability {
                status: "available",
                reason: "Verified explicit-checkout terminal launch/resume syntax.",
            },
        );
    }
    capabilities.insert(
        "terminal_message",
        Capability {
            status: "available",
            reason: "A terminal can receive a new turn only while Codex reports that it is idle.",
        },
    );
    for name in ["inspect", "reconcile"] {
        let reason =
            "Requires an explicit local Codex control socket and a validated protocol response.";
        capabilities.insert(
            name,
            Capability {
                status: if connected {
                    "available"
                } else {
                    "unavailable"
                },
                reason,
            },
        );
    }
    for name in ["start", "turn_start", "turn_message", "archive"] {
        let reason = "The protocol adapter exists; live host environment, approvals and UI acceptance are not established.";
        capabilities.insert(
            name,
            Capability {
                status: "unverified",
                reason,
            },
        );
    }
    capabilities
}
