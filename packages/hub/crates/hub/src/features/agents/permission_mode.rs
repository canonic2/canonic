//! Claude Code's permission mode at launch: `auto` while Shield enforces the
//! checkout's tool calls, otherwise the host's own default.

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
    /// Hub's publication in the checkout lacks Shield's hooks for the agent.
    #[serde(rename = "shield_hooks_missing")]
    HooksMissing,
    /// `shield --json status` couldn't run, timed out or gave no usable result.
    #[serde(rename = "shield_unavailable")]
    Unavailable,
    /// Shield reports enforcement disabled or a repair it needs.
    #[serde(rename = "shield_not_working")]
    NotWorking,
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
    /// Selects the mode for `kind` launching in `checkout`. Runs Shield at
    /// most once, and only when the adapter opts in and the checkout's
    /// configuration and publication already name Shield.
    pub(crate) fn for_launch(kind: &str, checkout: &Path) -> Option<Self> {
        let arguments = super::adapter(kind)
            .ok()?
            .shield_permission_mode_arguments()?;
        Some(Self::decide(
            arguments,
            shield_publication(checkout, kind).unwrap_or(ShieldPublication::NotAuthority),
            || shield::enforcing(checkout),
        ))
    }

    fn decide(
        arguments: &'static [&'static str],
        publication: ShieldPublication,
        enforcing: impl FnOnce() -> Option<bool>,
    ) -> Self {
        match publication {
            ShieldPublication::NotAuthority => Self::HostDefault(Reason::NotAuthority),
            ShieldPublication::HooksMissing => Self::HostDefault(Reason::HooksMissing),
            ShieldPublication::Published => match enforcing() {
                Some(true) => Self::Auto(arguments),
                Some(false) => Self::HostDefault(Reason::NotWorking),
                None => Self::HostDefault(Reason::Unavailable),
            },
        }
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
    fn auto_needs_shield_authority_published_hooks_and_working_enforcement() {
        let unreachable = || panic!("Shield must not run");
        assert_eq!(
            Selection::decide(CLAUDE_AUTO, ShieldPublication::NotAuthority, unreachable),
            Selection::HostDefault(Reason::NotAuthority)
        );
        assert_eq!(
            Selection::decide(CLAUDE_AUTO, ShieldPublication::HooksMissing, unreachable),
            Selection::HostDefault(Reason::HooksMissing)
        );
        let published =
            |result| Selection::decide(CLAUDE_AUTO, ShieldPublication::Published, || result);
        assert_eq!(published(Some(true)), Selection::Auto(CLAUDE_AUTO));
        assert_eq!(
            published(Some(false)),
            Selection::HostDefault(Reason::NotWorking)
        );
        assert_eq!(published(None), Selection::HostDefault(Reason::Unavailable));
    }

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
        let fallback = Selection::HostDefault(Reason::Unavailable);
        assert_eq!(fallback.arguments(), Vec::<String>::new());
        assert_eq!(
            report(fallback),
            json!({"outcome":"terminal_started","permission_mode":"host_default",
                "permission_mode_reason":"shield_unavailable"})
        );
        for kind in ["codex", "gemini", "agy", "copilot-cli", "opencode"] {
            assert!(
                Selection::for_launch(kind, Path::new("/nonexistent")).is_none(),
                "{kind}"
            );
        }
    }
}
