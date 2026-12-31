use super::evidence::{GOOGLE_HOOKS, documented};
use super::{Alternate, Home, MCP_SERVERS, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Integration, Launch, Observation, PromptSyntax, folder_trust::FolderTrust};
use crate::{
    Surface,
    entries::{Auth, Http, Schema},
    hosts::{Feature, Surface as Host},
};

const GEMINI: &str = "https://geminicli.com/docs/tools/mcp-server/";

pub(crate) const SURFACE: Surface = Surface {
    id: crate::HostIdentity::GEMINI.id,
    name: crate::HostIdentity::GEMINI.name,
    executables: &["gemini"],
    project: Ok(json_file(".gemini/settings.json", MCP_SERVERS)),
    user: Ok(json_file(".gemini/settings.json", MCP_SERVERS)),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(crate) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(GEMINI)),
        (Feature::StdioCwd, documented!(GEMINI)),
        (Feature::StdioEnv, documented!(GEMINI)),
        (Feature::EnvReference, documented!(GEMINI)),
        (Feature::Http, documented!(GEMINI)),
        (Feature::HttpHeaders, documented!(GEMINI)),
        (Feature::NativeOAuth, documented!(GEMINI)),
        (Feature::Hooks, GOOGLE_HOOKS),
    ],
    schema: Schema {
        http: Http::StreamableUrl,
        auth: Auth::EnabledRedirect,
        ..Schema::STANDARD
    },
    tool_rules: None,
    // GEMINI_CLI_HOME replaces the folder holding `.gemini`.
    home: Home::Relative,
    alternate: Alternate::None,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: Some(PROVIDER.launch),
};

#[cfg(feature = "terminal")]
pub(crate) const PROVIDER: Integration = Integration {
    clients: &["gemini-cli", "gemini"],
    launch: Launch {
        program: SURFACE.id,
        arguments: &["--screen-reader"],
        model_flag: Some("--model="),
        prompt: PromptSyntax::FlagEquals("--prompt-interactive="),
    },
    trust: Some(FolderTrust::GeminiEnvironment),
    automatic_mode: None,
    resume_prefix: None,
    supports_resume: true,
    observation: Observation::None,
    capabilities: crate::terminal::launch_capabilities,
    #[cfg(feature = "relay")]
    protocol: crate::terminal::Protocol::Acp(canonic_agent_kit_protocol::AcpConfig {
        id: SURFACE.id,
        name: SURFACE.name,
        launch_args: &["--acp"],
        elicitation_form: false,
    }),
};
