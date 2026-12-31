use super::{Alternate, Home};
use crate::{Surface, entries::Schema, hosts::Surface as Host};

pub(super) const SURFACE: Surface = Surface {
    id: "augment",
    name: "Augment",
    executables: &[],
    project: Err(
        "augment: automatic registration for this scope is unverified; configure this host manually",
    ),
    user: Err(
        "augment: automatic registration for this scope is unverified; configure this host manually",
    ),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[],
    schema: Schema::STANDARD,
    tool_rules: None,
    home: Home::Standard,
    alternate: Alternate::None,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: None,
};
