use super::evidence::documented;
use super::{Alternate, Home, MCP_SERVERS, json_file};
use crate::{
    Surface,
    entries::{Env, Http, Schema},
    hosts::{Feature, Support, Surface as Host},
};

const CURSOR: &str = "https://cursor.com/docs/mcp";

pub(super) const SURFACE: Surface = Surface {
    id: crate::HostIdentity::CURSOR.id,
    name: crate::HostIdentity::CURSOR.name,
    executables: &[],
    project: Ok(json_file(".cursor/mcp.json", MCP_SERVERS)),
    user: Ok(json_file(".cursor/mcp.json", MCP_SERVERS)),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(CURSOR)),
        (Feature::StdioEnv, documented!(CURSOR)),
        (Feature::EnvReference, documented!(CURSOR)),
        (Feature::Http, documented!(CURSOR)),
        (Feature::HttpHeaders, documented!(CURSOR)),
        (
            Feature::NativeOAuth,
            Support::Unavailable {
                reason: "Cursor auth config has no configurable callback URL or port",
            },
        ),
    ],
    schema: Schema {
        env: Env::Editor,
        http: Http::Url,
        ..Schema::STANDARD
    },
    tool_rules: None,
    home: Home::Standard,
    alternate: Alternate::None,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: None,
};
