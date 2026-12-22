use super::evidence::documented;
use super::{Alternate, Home};
use crate::{
    Format, Surface, SurfaceFile,
    entries::{Env, Schema, Stdio},
    hosts::{Feature, Support, Surface as Host},
};

const VSCODE: &str = "https://code.visualstudio.com/docs/agents/reference/mcp-configuration";

pub(super) const SURFACE: Surface = Surface {
    id: "copilot-vscode",
    name: "GitHub Copilot in VS Code",
    executables: &[],
    project: Ok(SurfaceFile {
        path: ".vscode/mcp.json",
        key: "servers",
        format: Format::Jsonc,
    }),
    user: Err(
        "Select the VS Code profile's MCP configuration manually; automatic user scope is unavailable",
    ),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(VSCODE)),
        (Feature::StdioCwd, documented!(VSCODE)),
        (Feature::StdioEnv, documented!(VSCODE)),
        (Feature::EnvReference, documented!(VSCODE)),
        (Feature::Http, documented!(VSCODE)),
        (Feature::HttpHeaders, documented!(VSCODE)),
        (
            Feature::NativeOAuth,
            Support::Unavailable {
                reason: "VS Code documents oauth.clientId only; callback URL and port are not configurable",
            },
        ),
    ],
    schema: Schema {
        stdio: Stdio::Tagged,
        env: Env::Editor,
        ..Schema::STANDARD
    },
    tool_rules: None,
    home: Home::Standard,
    alternate: Alternate::None,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: None,
};
