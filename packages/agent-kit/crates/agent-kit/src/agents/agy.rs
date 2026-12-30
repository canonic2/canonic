use super::evidence::{GOOGLE_HOOKS, documented};
use super::{Alternate, Home, MCP_SERVERS, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Integration, Launch, Observation, PromptSyntax, folder_trust::FolderTrust};
use crate::{
    Surface,
    entries::{Http, Schema},
    hosts::{Feature, Surface as Host},
};

const AGY: &str = "https://antigravity.google/docs/mcp/";

pub(crate) const SURFACE: Surface = Surface {
    id: crate::HostIdentity::AGY.id,
    name: crate::HostIdentity::AGY.name,
    executables: &["agy"],
    project: Ok(json_file(".agents/mcp_config.json", MCP_SERVERS)),
    user: Ok(json_file(".gemini/config/mcp_config.json", MCP_SERVERS)),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(crate) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(AGY)),
        (Feature::StdioEnv, documented!(AGY)),
        (Feature::Http, documented!(AGY)),
        (Feature::Hooks, GOOGLE_HOOKS),
    ],
    schema: Schema {
        http: Http::ServerUrl,
        ..Schema::STANDARD
    },
    tool_rules: None,
    home: Home::Standard,
    alternate: Alternate::None,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: Some(PROVIDER.launch),
};

#[cfg(feature = "relay")]
pub(crate) const ACP: crate::relay::AcpConfig = crate::relay::AcpConfig {
    id: SURFACE.id,
    name: SURFACE.name,
    launch_args: &["acp"],
    elicitation_form: false,
};

#[cfg(feature = "terminal")]
pub(crate) const PROVIDER: Integration = Integration {
    clients: &["antigravity", "antigravity-cli", "agy"],
    launch: Launch {
        program: SURFACE.id,
        arguments: &[],
        model_flag: Some("--model="),
        prompt: PromptSyntax::FlagEquals("--prompt-interactive="),
    },
    trust: Some(FolderTrust::AntigravitySettings),
    automatic_mode: None,
    resume_prefix: None,
    supports_resume: true,
    observation: Observation::None,
    capabilities: crate::terminal::launch_capabilities,
    #[cfg(feature = "relay")]
    protocol: crate::relay::AdapterConfig::Antigravity {
        config: ACP,
        questions: false,
    },
};
