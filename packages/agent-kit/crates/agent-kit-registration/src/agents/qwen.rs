use super::evidence::documented;
use super::{Alternate, Home, MCP_SERVERS, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Launch, PromptSyntax};
use crate::{
    Surface,
    entries::{Auth, Http, Schema},
    hosts::{Feature, Surface as Host},
};

const QWEN: &str = "https://qwenlm.github.io/qwen-code-docs/en/users/features/mcp/";

pub(super) const SURFACE: Surface = Surface {
    id: "qwen",
    name: "Qwen Code",
    executables: &["qwen"],
    project: Ok(json_file(".qwen/settings.json", MCP_SERVERS)),
    user: Ok(json_file(".qwen/settings.json", MCP_SERVERS)),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(QWEN)),
        (Feature::StdioCwd, documented!(QWEN)),
        (Feature::StdioEnv, documented!(QWEN)),
        (Feature::EnvReference, documented!(QWEN)),
        (Feature::Http, documented!(QWEN)),
        (Feature::HttpHeaders, documented!(QWEN)),
        (Feature::NativeOAuth, documented!(QWEN)),
    ],
    schema: Schema {
        http: Http::StreamableUrl,
        auth: Auth::EnabledRedirect,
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
        prompt: PromptSyntax::FlagEquals("--prompt-interactive="),
    }),
};
