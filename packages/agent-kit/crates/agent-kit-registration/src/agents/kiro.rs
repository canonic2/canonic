use super::evidence::documented;
use super::{Alternate, Home, MCP_SERVERS, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Launch, PromptSyntax};
use crate::{
    Surface,
    entries::{Auth, Http, Schema},
    hosts::{Feature, Surface as Host},
};

const KIRO: &str = "https://kiro.dev/docs/mcp/configuration/";

pub(super) const SURFACE: Surface = Surface {
    id: "kiro",
    name: "Kiro",
    executables: &[],
    project: Ok(json_file(".kiro/settings/mcp.json", MCP_SERVERS)),
    user: Ok(json_file(".kiro/settings/mcp.json", MCP_SERVERS)),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(KIRO)),
        (Feature::StdioEnv, documented!(KIRO)),
        (Feature::EnvReference, documented!(KIRO)),
        (Feature::Http, documented!(KIRO)),
        (Feature::HttpHeaders, documented!(KIRO)),
        (Feature::NativeOAuth, documented!(KIRO)),
    ],
    schema: Schema {
        http: Http::Url,
        auth: Auth::Redirect,
        ..Schema::STANDARD
    },
    tool_rules: None,
    home: Home::Standard,
    alternate: Alternate::None,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: Some(Launch {
        program: "kiro-cli",
        arguments: &["chat"],
        model_flag: Some("--model="),
        prompt: PromptSyntax::PositionalAfterSeparator,
    }),
};
