//! Physical skill directories and the agents sharing them.
use super::{Adapter, Error, Result, safe_path};
use crate::Scope;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const CLAUDE_PROJECT_READERS: &[&str] = &[
    "claude",
    "cursor",
    "opencode",
    "amp",
    "augment-cli",
    "kilo",
    "goose",
    "copilot-cli",
];

const CLAUDE_USER_READERS: &[&str] = &[
    "claude",
    "cursor",
    "opencode",
    "amp",
    "augment-cli",
    "kilo",
    "goose",
];

const AGENTS_PROJECT_READERS: &[&str] = &[
    "codex",
    "agy",
    "cursor",
    "gemini",
    "kimi",
    "opencode",
    "amp",
    "droid",
    "windsurf",
    "augment-cli",
    "kilo",
    "goose",
    "copilot-cli",
];

const AGENTS_USER_READERS: &[&str] = &[
    "codex",
    "cursor",
    "gemini",
    "kimi",
    "opencode",
    "amp",
    "droid",
    "windsurf",
    "augment-cli",
    "kilo",
    "goose",
    "copilot-cli",
];

const COPILOT_READERS: &[&str] = &["copilot-cli", "copilot-vscode"];

fn absolute_override<'a>(
    homes: &'a BTreeMap<String, PathBuf>,
    key: &str,
    label: &str,
) -> Result<Option<&'a PathBuf>> {
    let Some(dir) = homes.get(key) else {
        return Ok(None);
    };
    if !dir.is_absolute() {
        return Err(Error::invalid(
            "skill destination",
            label,
            "must be an absolute path",
        ));
    }
    Ok(Some(dir))
}

fn same_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        super::path_key(&left.to_string_lossy()) == super::path_key(&right.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn validated_override<'a>(
    homes: &'a BTreeMap<String, PathBuf>,
    key: &str,
    label: &str,
    default: &Path,
) -> Result<Option<&'a PathBuf>> {
    let Some(dir) = absolute_override(homes, key, label)? else {
        return Ok(None);
    };
    Ok((!same_path(dir, default)).then_some(dir))
}

/// Identify other hosts that can discover a skill in this directory.
///
/// # Errors
/// Returns an error if the selected host or directory cannot be resolved safely.
pub fn readers(
    adapter: Adapter,
    root: &Path,
    scope: Scope,
    homes: &BTreeMap<String, PathBuf>,
) -> Result<Vec<String>> {
    let mut readers: Vec<String> = match (adapter, scope) {
        (Adapter::Claude, Scope::Project) => CLAUDE_PROJECT_READERS
            .iter()
            .map(|v| (*v).to_owned())
            .collect(),
        (Adapter::Claude, Scope::User) => {
            let default = root.join(".claude");
            let overridden = homes
                .get("claude")
                .filter(|dir| dir.is_absolute())
                .is_some_and(|dir| !same_path(dir, &default));
            if overridden {
                vec!["claude".into()]
            } else {
                CLAUDE_USER_READERS
                    .iter()
                    .map(|v| (*v).to_owned())
                    .collect()
            }
        }
        (Adapter::Codex | Adapter::Gemini | Adapter::Agy, Scope::Project) => AGENTS_PROJECT_READERS
            .iter()
            .map(|v| (*v).to_owned())
            .collect(),
        (Adapter::Codex, Scope::User) => {
            let gemini_overridden =
                validated_override(homes, "gemini", "GEMINI_CLI_HOME", root)?.is_some();
            AGENTS_USER_READERS
                .iter()
                .filter(|host| !gemini_overridden || **host != "gemini")
                .map(|v| (*v).to_owned())
                .collect()
        }
        (Adapter::Gemini, Scope::User) => {
            if validated_override(homes, "gemini", "GEMINI_CLI_HOME", root)?.is_some() {
                vec!["gemini".into()]
            } else {
                AGENTS_USER_READERS
                    .iter()
                    .map(|v| (*v).to_owned())
                    .collect()
            }
        }
        (Adapter::Agy, Scope::User) => vec!["agy".into()],
        (Adapter::CopilotCli, Scope::Project) => {
            COPILOT_READERS.iter().map(|v| (*v).to_owned()).collect()
        }
        (Adapter::CopilotCli, Scope::User) => {
            let default = root.join(".copilot");
            if validated_override(homes, "copilot-cli", "COPILOT_HOME", &default)?.is_some() {
                vec!["copilot-cli".into()]
            } else {
                COPILOT_READERS.iter().map(|v| (*v).to_owned()).collect()
            }
        }
        (Adapter::Opencode, Scope::Project | Scope::User) => vec!["opencode".into()],
        (Adapter::Cursor, Scope::Project | Scope::User) => vec!["cursor".into()],
    };
    readers.sort();
    Ok(readers)
}

/// Resolve the native skill directory for the selected scope.
///
/// # Errors
/// Returns an error for an unsafe binding or unsupported package scope.
pub fn destination(
    adapter: Adapter,
    root: &Path,
    scope: Scope,
    host: &str,
    homes: &BTreeMap<String, PathBuf>,
    binding: Option<&str>,
) -> Result<PathBuf> {
    if let Some(path) = binding {
        safe_path(path)?;
        if !adapter.supports_package_scope() {
            return Err(Error::CapabilityUnavailable(format!(
                "{host}: {} has no verified package-scoped skill directory",
                adapter.label()
            )));
        }
    }
    let base = || root.join(binding.unwrap_or(""));
    Ok(match (scope, adapter) {
        (Scope::Project, Adapter::Claude) => base().join(".claude/skills"),
        (Scope::Project, Adapter::Codex | Adapter::Gemini | Adapter::Agy) => {
            base().join(".agents/skills")
        }
        (Scope::Project, Adapter::CopilotCli) => base().join(".github/skills"),
        (Scope::Project, Adapter::Opencode) => base().join(".opencode/skills"),
        (Scope::Project, Adapter::Cursor) => base().join(".cursor/skills"),
        (Scope::User, Adapter::Claude) => homes
            .get(host)
            .filter(|dir| dir.is_absolute())
            .cloned()
            .unwrap_or_else(|| root.join(".claude"))
            .join("skills"),
        (Scope::User, Adapter::Codex) => root.join(".agents/skills"),
        (Scope::User, Adapter::Gemini) => validated_override(homes, host, "GEMINI_CLI_HOME", root)?
            .cloned()
            .unwrap_or_else(|| root.to_owned())
            .join(".agents/skills"),
        (Scope::User, Adapter::Agy) => root.join(".gemini/antigravity-cli/skills"),
        (Scope::User, Adapter::CopilotCli) => {
            let default = root.join(".copilot");
            validated_override(homes, host, "COPILOT_HOME", &default)?
                .cloned()
                .unwrap_or(default)
                .join("skills")
        }
        (Scope::User, Adapter::Opencode) => homes
            .get("xdg")
            .filter(|dir| dir.is_absolute())
            .map_or_else(|| root.join(".config/opencode"), |dir| dir.join("opencode"))
            .join("skills"),
        (Scope::User, Adapter::Cursor) => root.join(".cursor/skills"),
    })
}
