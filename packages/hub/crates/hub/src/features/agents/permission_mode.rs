//! Claude Code's permission mode at launch: `auto` while Shield enforces the
//! checkout's tool calls and Claude Code will run its hooks. Required
//! enforcement must be ready before launch.

use canonic_agent_kit::terminal::claude_hooks;
use std::path::PathBuf;
/// The folder standing in for `/` when locating managed settings: a fixture
/// folder from `HUB_TEST_CLAUDE_MANAGED_ROOT` in debug builds only.
fn managed_root() -> PathBuf {
    if cfg!(debug_assertions)
        && let Some(root) = std::env::var_os("HUB_TEST_CLAUDE_MANAGED_ROOT")
    {
        return root.into();
    }
    PathBuf::from("/")
}

use crate::integrations::{
    agent_config::publication::checkout::{
        ShieldPublication, claude_user_config_dir, shield_publication,
    },
    shield,
};
use serde_json::{Value, json};
use std::path::Path;

/// Why Hub left Claude Code's permission mode to the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    /// The checkout's agent configuration doesn't select Shield as its
    /// permission authority.
    NotAuthority,
    PublicationUnavailable,
    /// Claude Code's own settings would skip Shield's project hook.
    HooksSuppressed(claude_hooks::Suppression),
}

impl Reason {
    fn code(&self) -> &'static str {
        match self {
            Self::NotAuthority => "shield_not_authority",
            Self::PublicationUnavailable => "publication_unavailable",
            Self::HooksSuppressed(_) => "shield_hooks_suppressed",
        }
    }
}

/// The permission mode Hub selected for one launch whose adapter opts into
/// Shield-backed auto mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Shield enforces the checkout: launch with the adapter's auto-mode arguments.
    Auto(&'static [&'static str]),
    /// Launch without a mode, so the agent uses its configured default.
    HostDefault(Reason),
}

impl Selection {
    /// Give Shield one chance to finish routine setup. It can publish hooks,
    /// so verify the resulting native files before selecting auto mode, then
    /// check that Claude Code's settings let those hooks run.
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
        let user_settings = claude_user_config_dir()
            .ok()
            .map(|profile| profile.settings_dir().join("settings.json"));
        if let Some(found) =
            claude_hooks::suppression(&managed_root(), checkout, user_settings.as_deref())
        {
            return Ok(Some(Self::HostDefault(Reason::HooksSuppressed(found))));
        }
        Ok(Some(Self::Auto(arguments)))
    }

    /// The launch arguments this selection adds.
    pub(crate) fn arguments(&self) -> Vec<String> {
        match self {
            Self::Auto(arguments) => arguments.iter().map(|arg| (*arg).to_owned()).collect(),
            Self::HostDefault(_) => Vec::new(),
        }
    }

    /// Adds the fields reporting this selection to a start or turn `result`.
    pub(crate) fn extend(&self, result: &mut Value) {
        match self {
            Self::Auto(_) => result["permission_mode"] = json!("auto"),
            Self::HostDefault(reason) => {
                result["permission_mode"] = json!("host_default");
                result["permission_mode_reason"] = json!(reason.code());
                if let Reason::HooksSuppressed(found) = reason {
                    result["permission_mode_detail"] = json!(found);
                }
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
        let report = |selection: &Selection| {
            let mut result = json!({"outcome":"terminal_started"});
            selection.extend(&mut result);
            result
        };
        assert_eq!(
            Selection::Auto(CLAUDE_AUTO).arguments(),
            ["--permission-mode", "auto"]
        );
        assert_eq!(
            report(&Selection::Auto(CLAUDE_AUTO)),
            json!({"outcome":"terminal_started","permission_mode":"auto"})
        );
        let fallback = Selection::HostDefault(Reason::NotAuthority);
        assert_eq!(fallback.arguments(), Vec::<String>::new());
        assert_eq!(
            report(&fallback),
            json!({"outcome":"terminal_started","permission_mode":"host_default",
                "permission_mode_reason":"shield_not_authority"})
        );
        let suppressed =
            Selection::HostDefault(Reason::HooksSuppressed(claude_hooks::Suppression {
                layer: claude_hooks::Layer::Project,
                path: "/srv/acme/.claude/settings.json".into(),
                setting: Some("disableAllHooks"),
                problem: None,
            }));
        assert_eq!(suppressed.arguments(), Vec::<String>::new());
        assert_eq!(
            report(&suppressed),
            json!({"outcome":"terminal_started","permission_mode":"host_default",
                "permission_mode_reason":"shield_hooks_suppressed",
                "permission_mode_detail":{"layer":"project",
                    "path":"/srv/acme/.claude/settings.json","setting":"disableAllHooks"}})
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
