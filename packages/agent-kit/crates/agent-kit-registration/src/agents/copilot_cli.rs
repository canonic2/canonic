use super::evidence::{IMPLEMENTED, SHARED_MCP_NOTE, documented};
use super::{Alternate, Home, MCP_SERVERS, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Integration, Launch, Observation, PromptSyntax, folder_trust::FolderTrust};
use crate::{
    Surface,
    entries::{Schema, Stdio},
    hosts::{Evidence, Feature, Support, Surface as Host},
};

const COPILOT_CLI: &str =
    "https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers";

pub(crate) const SURFACE: Surface = Surface {
    id: crate::HostIdentity::COPILOT_CLI.id,
    name: crate::HostIdentity::COPILOT_CLI.name,
    // Also names an unrelated infrastructure CLI.
    executables: &[],
    project: Ok(json_file(".mcp.json", MCP_SERVERS)),
    user: Ok(json_file(".copilot/mcp-config.json", MCP_SERVERS)),
    shares_project_file_with: &["claude"],
    version_requirement: None,
};

pub(crate) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        // The vendor example uses `type: local`; the shared file carries
        // Claude Code's `stdio`, which this surface is not documented to read.
        (Feature::Stdio, IMPLEMENTED),
        (Feature::Http, documented!(COPILOT_CLI)),
        (Feature::HttpHeaders, documented!(COPILOT_CLI)),
        (
            Feature::Hooks,
            Support::Supported {
                evidence: &[
                    Evidence::AdapterImplemented,
                    Evidence::FixtureCovered {
                        test: "agent_config::publication::tests::copilot_hooks_publish_and_withdraw_in_project_and_user_scope",
                    },
                ],
            },
        ),
    ],
    schema: Schema {
        stdio: Stdio::Tagged,
        ..Schema::STANDARD
    },
    tool_rules: None,
    home: Home::Standard,
    alternate: Alternate::None,
    project_note: Some(SHARED_MCP_NOTE),
    #[cfg(feature = "terminal")]
    launch: Some(PROVIDER.launch),
};

#[cfg(feature = "terminal")]
pub(crate) const PROVIDER: Integration = Integration {
    clients: &["copilot-cli", "github-copilot-cli"],
    launch: Launch {
        program: "copilot",
        arguments: &[],
        model_flag: Some("--model="),
        prompt: PromptSyntax::FlagEquals("--interactive="),
    },
    trust: Some(FolderTrust::AgentOnly),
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
        elicitation_form: true,
    }),
};
