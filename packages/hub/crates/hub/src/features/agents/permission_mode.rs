//! The permission mode Hub launches an agent in while Shield decides the
//! checkout's tool calls. Claude Code gets `auto` when it will run Shield's
//! hooks, so required enforcement must be ready before launch. Antigravity gets
//! `default`: Shield approves the calls policy allows, and Antigravity still
//! asks about the rest, or about every call if the hooks don't run.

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

/// The permission mode Hub selected for one launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Shield enforces the checkout: launch with the adapter's auto-mode arguments.
    Auto(&'static [&'static str]),
    /// Shield is the authority: launch Antigravity in its prompting mode.
    Default,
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
        let adapter = super::adapter(kind)?;
        if adapter.starts_prompting_with_shield() {
            // This mode only adds prompts, so unreadable configuration gets it too.
            let independent = matches!(
                shield_publication(checkout, kind),
                Ok(ShieldPublication::NotAuthority)
            );
            return Ok((!independent).then_some(Self::Default));
        }
        let Some(arguments) = adapter.shield_permission_mode_arguments() else {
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

    /// Adds this selection to a launch's arguments.
    pub(crate) fn apply(&self, launch: &mut Vec<String>) {
        match self {
            Self::Auto(arguments) => launch.extend(arguments.iter().map(|&arg| arg.to_owned())),
            Self::Default => prompt_in_antigravity(launch),
            Self::HostDefault(_) => {}
        }
    }

    /// Adds the fields reporting this selection to a start or turn `result`.
    pub(crate) fn extend(&self, result: &mut Value) {
        match self {
            Self::Auto(_) => result["permission_mode"] = json!("auto"),
            Self::Default => result["permission_mode"] = json!("default"),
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

/// Selects Antigravity's `default` mode, which its settings spell as an empty
/// `agentMode`. The launch may already pass settings, such as folder trust, so
/// this joins them in one `--settings` option.
fn prompt_in_antigravity(launch: &mut Vec<String>) {
    let passed = launch
        .iter()
        .position(|argument| argument == "--settings")
        .and_then(|option| launch.get_mut(option + 1));
    let mode = json!("");
    if let Some(settings) = passed
        && let Ok(Value::Object(mut merged)) = serde_json::from_str(settings)
    {
        merged.insert("agentMode".into(), mode);
        *settings = Value::Object(merged).to_string();
        return;
    }
    launch.extend(["--settings".into(), json!({"agentMode": mode}).to_string()]);
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_AUTO: &[&str] = &["--permission-mode", "auto"];

    fn applied(selection: &Selection, launch: &[&str]) -> Vec<String> {
        let mut launch = launch.iter().map(|&arg| arg.to_owned()).collect();
        selection.apply(&mut launch);
        launch
    }

    #[test]
    fn antigravity_mode_joins_the_settings_a_launch_already_passes() {
        assert_eq!(
            applied(&Selection::Default, &[]),
            ["--settings", r#"{"agentMode":""}"#]
        );
        let trusted = r#"{"trustedWorkspaces":["/srv/acme"]}"#;
        let launch = applied(&Selection::Default, &["--settings", trusted]);
        assert_eq!(launch.len(), 2, "{launch:?}");
        assert_eq!(
            serde_json::from_str::<Value>(&launch[1]).unwrap(),
            json!({"trustedWorkspaces":["/srv/acme"],"agentMode":""})
        );
    }

    #[test]
    fn every_selection_reports_itself() {
        let report = |selection: &Selection| {
            let mut result = json!({"outcome":"terminal_started"});
            selection.extend(&mut result);
            result
        };
        assert_eq!(
            applied(&Selection::Auto(CLAUDE_AUTO), &[]),
            ["--permission-mode", "auto"]
        );
        assert_eq!(
            report(&Selection::Auto(CLAUDE_AUTO)),
            json!({"outcome":"terminal_started","permission_mode":"auto"})
        );
        assert_eq!(
            report(&Selection::Default),
            json!({"outcome":"terminal_started","permission_mode":"default"})
        );
        let fallback = Selection::HostDefault(Reason::NotAuthority);
        assert_eq!(applied(&fallback, &[]), Vec::<String>::new());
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
        assert_eq!(applied(&suppressed, &[]), Vec::<String>::new());
        assert_eq!(
            report(&suppressed),
            json!({"outcome":"terminal_started","permission_mode":"host_default",
                "permission_mode_reason":"shield_hooks_suppressed",
                "permission_mode_detail":{"layer":"project",
                    "path":"/srv/acme/.claude/settings.json","setting":"disableAllHooks"}})
        );
        for kind in ["codex", "gemini", "copilot-cli", "opencode"] {
            assert!(
                Selection::for_launch(kind, Path::new("/nonexistent"))
                    .unwrap()
                    .is_none(),
                "{kind}"
            );
        }
    }
}
