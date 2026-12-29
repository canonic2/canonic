//! Shared by the operator terminal and the offline Workbench renderer.

pub(crate) const REVIEW: &str = "~/.gemini/antigravity-cli/settings.json\nagentMode = accept-edits\nenableTerminalSandbox = true";
pub(crate) const TITLE: &str = "Antigravity CLI for all projects";
pub(crate) const CONTEXT: &str = "Workspace edits run automatically.\n\
    Skip auto mode's extra command review.\n\
    Shield can handle command prompts.\n\
    Other projects may ask more often.\n\
    No command permissions are added.";
pub(crate) const OPTIONS: &[(&str, &str, &str)] = &[
    ("keep", "Keep current settings", "No changes"),
    ("save", "Save for all projects", "Next launch"),
];
pub(crate) const DEFAULT: &str = "keep";
