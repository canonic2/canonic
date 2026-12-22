use super::evidence::documented;
use super::{Alternate, Home, MCP_SERVERS, json_file};
use crate::{
    Surface,
    entries::Schema,
    hosts::{Feature, Surface as Host},
};

const CASCADE: &str = "https://docs.devin.ai/windsurf/plugins/cascade/mcp.md";

pub(super) const SURFACE: Surface = Surface {
    id: "windsurf",
    name: "Windsurf",
    executables: &[],
    project: Err(
        "Windsurf/Devin project MCP registration is unverified; user scope must be selected explicitly",
    ),
    user: Ok(json_file(".config/devin/mcp_config.json", MCP_SERVERS)),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[(Feature::Stdio, documented!(CASCADE))],
    schema: Schema::STANDARD,
    tool_rules: None,
    home: Home::Xdg,
    alternate: Alternate::None,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: None,
};
