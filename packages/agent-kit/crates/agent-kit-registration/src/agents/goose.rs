use super::evidence::documented;
use super::{Alternate, Home};
use crate::{
    Format, Surface, SurfaceFile,
    entries::{Schema, Stdio},
    hosts::{Feature, Support, Surface as Host},
};
use std::path::PathBuf;

const GOOSE: &str = "https://github.com/aaif-goose/goose/blob/main/documentation/docs/getting-started/using-extensions.md";

pub(super) const SURFACE: Surface = Surface {
    id: "goose",
    name: "Goose",
    // Also names an unrelated database migration CLI.
    executables: &[],
    project: Err(
        "goose: automatic registration for this scope is unverified; configure this host manually",
    ),
    user: Ok(SurfaceFile {
        path: ".config/goose/config.yaml",
        key: "extensions",
        format: Format::Yaml,
    }),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(GOOSE)),
        (
            Feature::Http,
            Support::Unavailable {
                reason: "There is no Goose streamable_http adapter yet",
            },
        ),
        (
            Feature::NativeOAuth,
            Support::Unavailable {
                reason: "Goose config.yaml documents client_id only; OAuth callback URL is not configurable and callback port uses GOOSE_OAUTH_CALLBACK_PORT",
            },
        ),
    ],
    schema: Schema {
        stdio: Stdio::Goose,
        ..Schema::STANDARD
    },
    tool_rules: None,
    home: Home::Custom(user_path),
    alternate: Alternate::None,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: None,
};

fn user_path(paths: &super::paths::UserPath<'_>) -> crate::Result<PathBuf> {
    let path = paths.xdg()?;
    if cfg!(windows) {
        return Ok(paths
            .overrides
            .get("roaming")
            .cloned()
            .unwrap_or_else(|| paths.home.join("AppData/Roaming"))
            .join("Block/goose/config/config.yaml"));
    }
    Ok(path)
}
