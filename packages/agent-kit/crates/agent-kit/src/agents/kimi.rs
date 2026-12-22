use super::evidence::documented;
use super::{Alternate, Home, MCP_SERVERS, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Launch, PromptSyntax};
use crate::{
    Surface,
    entries::{Http, Schema},
    hosts::{Feature, Surface as Host},
};

const KIMI: &str = "https://moonshotai.github.io/kimi-code/en/customization/mcp.html";

pub(super) const SURFACE: Surface = Surface {
    id: "kimi",
    name: "Kimi Code",
    executables: &["kimi"],
    project: Ok(json_file(".kimi-code/mcp.json", MCP_SERVERS)),
    user: Ok(json_file(".kimi-code/mcp.json", MCP_SERVERS)),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(KIMI)),
        (Feature::StdioCwd, documented!(KIMI)),
        (Feature::StdioEnv, documented!(KIMI)),
        (Feature::Http, documented!(KIMI)),
        (Feature::HttpHeaders, documented!(KIMI)),
    ],
    schema: Schema {
        http: Http::Url,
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
        model_flag: Some("--model="),
        prompt: PromptSyntax::Manual,
    }),
};
