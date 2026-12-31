use super::evidence::documented;
use super::{Alternate, Home, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Launch, PromptSyntax};
use crate::{
    Surface,
    entries::{Http, Schema},
    hosts::{Feature, Surface as Host},
};

const AMP: &str = "https://ampcode.com/docs/customize/mcp";

pub(super) const SURFACE: Surface = Surface {
    id: "amp",
    name: "Amp",
    executables: &["amp"],
    project: Ok(json_file(".amp/settings.json", "amp.mcpServers")),
    user: Ok(json_file(".config/amp/settings.json", "amp.mcpServers")),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(AMP)),
        (Feature::StdioEnv, documented!(AMP)),
        (Feature::EnvReference, documented!(AMP)),
        (Feature::Http, documented!(AMP)),
        (Feature::HttpHeaders, documented!(AMP)),
    ],
    schema: Schema {
        http: Http::Url,
        ..Schema::STANDARD
    },
    tool_rules: None,
    home: Home::Standard,
    alternate: Alternate::Jsonc,
    project_note: Some("Approve workspace MCP servers in Amp before running them"),
    #[cfg(feature = "terminal")]
    launch: Some(Launch {
        program: SURFACE.id,
        arguments: &[],
        model_flag: None,
        prompt: PromptSyntax::Manual,
    }),
};
