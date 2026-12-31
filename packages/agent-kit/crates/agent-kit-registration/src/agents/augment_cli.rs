use super::evidence::documented;
use super::{Alternate, Home, MCP_SERVERS, json_file};
#[cfg(feature = "terminal")]
use crate::terminal::{Launch, PromptSyntax};
use crate::{
    Scope, Surface, VersionRequirement,
    entries::Schema,
    hosts::{Feature, Surface as Host},
};

const AUGGIE: &str = "https://docs.augmentcode.com/cli/integrations.md";

pub(super) const SURFACE: Surface = Surface {
    id: "augment-cli",
    name: "Augment CLI",
    executables: &["auggie"],
    // Auggie 1.x; earlier releases document only the user file.
    project: Ok(json_file(".augment/settings.json", MCP_SERVERS)),
    user: Ok(json_file(".augment/settings.json", MCP_SERVERS)),
    shares_project_file_with: &[],
    version_requirement: Some(VersionRequirement {
        scope: Some(Scope::Project),
        reason: "Select augment-cli explicitly for Auggie 1.x prerelease at project scope. For Auggie 0.x, use user scope.",
    }),
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(AUGGIE)),
        (Feature::StdioEnv, documented!(AUGGIE)),
        (Feature::EnvReference, documented!(AUGGIE)),
        (Feature::Http, documented!(AUGGIE)),
        (Feature::HttpHeaders, documented!(AUGGIE)),
    ],
    schema: Schema::STANDARD,
    tool_rules: None,
    home: Home::Standard,
    alternate: Alternate::None,
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: Some(Launch {
        program: "auggie",
        arguments: &[],
        model_flag: None,
        prompt: PromptSyntax::Manual,
    }),
};
