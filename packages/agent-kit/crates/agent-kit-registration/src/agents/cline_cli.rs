use super::evidence::documented;
use super::{Alternate, Home, MCP_SERVERS, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Launch, PromptSyntax};
use crate::{
    Surface,
    entries::Schema,
    hosts::{Feature, Surface as Host},
};
use std::path::PathBuf;

const CLINE: &str = "https://docs.cline.bot/mcp/mcp-overview.md";

pub(super) const SURFACE: Surface = Surface {
    id: "cline-cli",
    name: "Cline CLI",
    executables: &["cline"],
    project: Err(
        "cline-cli: automatic registration for this scope is unverified; configure this host manually",
    ),
    user: Ok(json_file(
        ".cline/data/settings/cline_mcp_settings.json",
        MCP_SERVERS,
    )),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[(Feature::Stdio, documented!(CLINE))],
    schema: Schema::STANDARD,
    tool_rules: None,
    home: Home::Custom(user_path),
    alternate: Alternate::None,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: Some(Launch {
        program: "cline",
        arguments: &["-i"],
        model_flag: Some("--model="),
        prompt: PromptSyntax::PositionalAfterSeparator,
    }),
};

fn user_path(paths: &super::paths::UserPath<'_>) -> crate::Result<PathBuf> {
    // The explicit settings file wins, then the data folder, then the CLI home.
    if let Some(file) = paths.absolute(paths.id)? {
        return Ok(file.to_owned());
    }
    if let Some(data) = paths.absolute("cline-data")? {
        return Ok(data.join("settings/cline_mcp_settings.json"));
    }
    if let Some(dir) = paths.absolute("cline-dir")? {
        return Ok(dir.join("data/settings/cline_mcp_settings.json"));
    }
    Ok(paths.home.join(paths.relative))
}
