//! Claude Code's permission mode at launch: `auto` while Shield enforces the
//! checkout's tool calls. Required enforcement must be ready before launch.

use crate::integrations::{
    agent_config::publication::checkout::{ShieldPublication, shield_publication},
    shield,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;

/// Why Hub left Claude Code's permission mode to the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) enum Reason {
    /// The checkout's agent configuration doesn't select Shield as its
    /// permission authority.
    #[serde(rename = "shield_not_authority")]
    NotAuthority,
    #[serde(rename = "publication_unavailable")]
    PublicationUnavailable,
}

/// The permission mode Hub selected for one launch whose adapter opts into
/// Shield-backed auto mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Shield enforces the checkout: launch with the adapter's auto-mode arguments.
    Auto(&'static [&'static str]),
    /// Launch without a mode, so the agent uses its configured default.
    HostDefault(Reason),
}

impl Selection {
    /// Give Shield one chance to finish routine setup. It can publish hooks,
    /// so verify the resulting native files before selecting auto mode.
    pub(crate) fn for_launch(
        kind: &str,
        checkout: &Path,
    ) -> crate::workspaces::Result<Option<Self>> {
        let Some(arguments) = super::adapter(kind)?.shield_permission_mode_arguments() else {
            return Ok(None);
        };
        let publication = || {
            shield_publication(checkout, kind).map_err(|error| {
                crate::workspaces::Error::new("local_configuration", error.to_string())
            })
        };
        if publication()? == ShieldPublication::NotAuthority {
            return Ok(Some(Self::HostDefault(Reason::NotAuthority)));
        }
        // Routine Shield setup may update hooks. Verify the resulting files.
        shield::prepare_agent(checkout)?;
        if publication()? != ShieldPublication::Published {
            let mut error = crate::workspaces::Error::new(
                "agent_shield_not_ready",
                "Shield's required agent hooks are missing or changed; finish setup before starting the agent",
            );
            error.context.insert(
                "next".into(),
                crate::integrations::agent_config::publication::checkout::setup_action(checkout),
            );
            return Err(error);
        }
        Ok(Some(Self::Auto(arguments)))
    }

    /// The launch arguments this selection adds.
    pub(crate) fn arguments(self) -> Vec<String> {
        match self {
            Self::Auto(arguments) => arguments.iter().map(|arg| (*arg).to_owned()).collect(),
            Self::HostDefault(_) => Vec::new(),
        }
    }

    /// Adds the fields reporting this selection to a start or turn `result`.
    pub(crate) fn extend(self, result: &mut Value) {
        match self {
            Self::Auto(_) => result["permission_mode"] = json!("auto"),
            Self::HostDefault(reason) => {
                result["permission_mode"] = json!("host_default");
                result["permission_mode_reason"] = json!(reason);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_AUTO: &[&str] = &["--permission-mode", "auto"];

    #[test]
    fn only_auto_adds_arguments_and_every_selection_reports_itself() {
        let report = |selection: Selection| {
            let mut result = json!({"outcome":"terminal_started"});
            selection.extend(&mut result);
            result
        };
        assert_eq!(
            Selection::Auto(CLAUDE_AUTO).arguments(),
            ["--permission-mode", "auto"]
        );
        assert_eq!(
            report(Selection::Auto(CLAUDE_AUTO)),
            json!({"outcome":"terminal_started","permission_mode":"auto"})
        );
        let fallback = Selection::HostDefault(Reason::NotAuthority);
        assert_eq!(fallback.arguments(), Vec::<String>::new());
        assert_eq!(
            report(fallback),
            json!({"outcome":"terminal_started","permission_mode":"host_default",
                "permission_mode_reason":"shield_not_authority"})
        );
        for kind in ["codex", "gemini", "agy", "copilot-cli", "opencode"] {
            assert!(
                Selection::for_launch(kind, Path::new("/nonexistent"))
                    .unwrap()
                    .is_none(),
                "{kind}"
            );
        }
    }
}
