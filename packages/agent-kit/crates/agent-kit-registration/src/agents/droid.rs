use super::evidence::documented;
use super::{Alternate, Home, MCP_SERVERS, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Launch, PromptSyntax};
use crate::{
    Surface,
    entries::{Schema, Stdio},
    hosts::{Feature, Support, Surface as Host},
};

const DROID: &str = "https://docs.factory.com/harness/mcp";

pub(super) const SURFACE: Surface = Surface {
    id: "droid",
    name: "Factory Droid",
    executables: &["droid"],
    project: Ok(json_file(".factory/mcp.json", MCP_SERVERS)),
    user: Ok(json_file(".factory/mcp.json", MCP_SERVERS)),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(DROID)),
        (Feature::StdioEnv, documented!(DROID)),
        (Feature::EnvReference, documented!(DROID)),
        (Feature::Http, documented!(DROID)),
        (Feature::HttpHeaders, documented!(DROID)),
        (
            Feature::NativeOAuth,
            Support::Unavailable {
                reason: "Factory Droid requires authorizationServerIssuer alongside oauth.clientId",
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
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: Some(Launch {
        program: SURFACE.id,
        arguments: &[],
        model_flag: None,
        prompt: PromptSyntax::PositionalAfterSeparator,
    }),
};
