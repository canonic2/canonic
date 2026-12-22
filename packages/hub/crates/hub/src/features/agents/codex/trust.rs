//! Per-launch Codex project trust for workspace checkouts, derived read-only
//! from the user's Codex configuration and Hub's own workspace record.

pub(crate) use canonic_agent_kit::terminal::codex_trust::*;
use std::path::Path;

/// Codex arguments that trust `checkout` for one launch; see [`grant`].
pub(crate) fn launch_arguments(root: &Path, checkout: &Path) -> Vec<String> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let codex_home = crate::integrations::agent_setup::codex_home(
        &crate::integrations::agent_setup::agent_homes(),
        &home,
    );
    arguments(&codex_home, root, checkout, || reviewed(root, checkout))
}

/// Whether Hub's own record vouches for everything Codex loads from
/// `checkout`'s project configuration: Hub created the checkout from the
/// project at `root`, as its per-user record lists, and its reviewed
/// publication accounts for the checkout's Codex configuration file.
pub(crate) fn reviewed(root: &Path, checkout: &Path) -> bool {
    crate::workspaces::checkouts::listed(root, checkout)
        && crate::integrations::agent_config::publication::checkout::codex_launch_reviewed(
            root, checkout,
        )
}
