use super::evidence::documented;
use super::{Alternate, Home, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Integration, Launch, Observation, PromptSyntax, folder_trust::FolderTrust};
use crate::{
    Surface, VersionRequirement,
    entries::{Env, Http, Schema, Stdio},
    hosts::{Evidence, Feature, Support, Surface as Host},
};

const OPENCODE: &str = "https://github.com/anomalyco/opencode/blob/dev/services/site/src/docs/v1/content/mcp-servers.mdx";
const OPENCODE_HOOKS: Support = Support::Supported {
    evidence: &[
        Evidence::AdapterImplemented,
        Evidence::FixtureCovered {
            test: "agent_config::publication::tests::opencode_v1_plugin_hooks_publish_adopt_and_withdraw",
        },
    ],
};

pub(crate) const SURFACE: Surface = Surface {
    id: crate::HostIdentity::OPENCODE.id,
    name: crate::HostIdentity::OPENCODE.name,
    executables: &["opencode"],
    project: Ok(json_file("opencode.json", "mcp")),
    user: Ok(json_file(".config/opencode/opencode.json", "mcp")),
    shares_project_file_with: &[],
    version_requirement: Some(VersionRequirement {
        scope: None,
        reason: "Select opencode explicitly for OpenCode 1.x. OpenCode 2.x uses mcp.servers and must be configured manually.",
    }),
};

pub(crate) const HOST: Host = Host {
    registration: &SURFACE,
    // The version 1 schema; version 2 moves servers under `mcp.servers`.
    capabilities: &[
        (Feature::Stdio, documented!(OPENCODE)),
        (Feature::StdioCwd, documented!(OPENCODE)),
        (Feature::StdioEnv, documented!(OPENCODE)),
        (Feature::EnvReference, documented!(OPENCODE)),
        (Feature::Http, documented!(OPENCODE)),
        (Feature::HttpHeaders, documented!(OPENCODE)),
        (
            Feature::NativeOAuth,
            Support::Unavailable {
                reason: "OpenCode 1.x oauth config has no callback URL or port; those require OpenCode 2.x",
            },
        ),
        (Feature::Hooks, OPENCODE_HOOKS),
    ],
    schema: Schema {
        stdio: Stdio::Local,
        env: Env::OpenCode,
        http: Http::Remote,
        ..Schema::STANDARD
    },
    tool_rules: None,
    home: Home::Xdg,
    alternate: Alternate::Jsonc,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: Some(PROVIDER.launch),
};

#[cfg(feature = "terminal")]
pub(crate) const PROVIDER: Integration = Integration {
    clients: &["opencode"],
    launch: Launch {
        program: SURFACE.id,
        arguments: &[],
        model_flag: Some("--model="),
        prompt: PromptSyntax::FlagEquals("--prompt="),
    },
    trust: Some(FolderTrust::NotAsked),
    automatic_mode: None,
    resume_prefix: None,
    supports_resume: true,
    observation: Observation::None,
    capabilities: crate::terminal::launch_capabilities,
    #[cfg(feature = "relay")]
    protocol: crate::relay::AdapterConfig::Acp(crate::relay::AcpConfig {
        surface: &SURFACE,
        launch_args: &["acp"],
        elicitation_form: false,
    }),
};
