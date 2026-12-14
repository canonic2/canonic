//! Host destinations and shared readers. Publication retains all native write authority.
use super::{invalid, safe_path};
use crate::integrations::agent_config::layout::{Root, Scope};
use crate::integrations::agent_config::{Error, Result};
use canonic_hub_skills::Adapter;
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

pub(super) fn readers(
    adapter: Adapter,
    root: &Root,
    homes: &BTreeMap<String, PathBuf>,
) -> Result<Vec<String>> {
    let mut readers: Vec<String> = match (adapter, root.scope) {
        (Adapter::Claude, Scope::Project) => CLAUDE_PROJECT_READERS
            .iter()
            .map(|v| (*v).to_owned())
            .collect(),
        (Adapter::Claude, Scope::User) => {
            let default = root.path.join(".claude");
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
                validated_override(homes, "gemini", "GEMINI_CLI_HOME", &root.path)?.is_some();
            AGENTS_USER_READERS
                .iter()
                .filter(|host| !gemini_overridden || **host != "gemini")
                .map(|v| (*v).to_owned())
                .collect()
        }
        (Adapter::Gemini, Scope::User) => {
            if validated_override(homes, "gemini", "GEMINI_CLI_HOME", &root.path)?.is_some() {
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
            let default = root.path.join(".copilot");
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

pub(super) fn destination(
    adapter: Adapter,
    root: &Root,
    host: &str,
    homes: &BTreeMap<String, PathBuf>,
    binding: Option<&crate::integrations::agent_config::model::Package>,
) -> Result<PathBuf> {
    let binding = binding
        .map(|p| {
            crate::integrations::agent_config::model::relative_path(&p.path)
                .ok_or_else(|| invalid("package", "path", "invalid package path"))
        })
        .transpose()?;
    if let Some(path) = &binding {
        safe_path(path)?;
        if !adapter.supports_package_scope() {
            return Err(Error::CapabilityUnavailable(format!(
                "{host}: {} has no verified package-scoped skill directory",
                adapter.label()
            )));
        }
    }
    let base = || root.path.join(binding.as_deref().unwrap_or(""));
    Ok(match (root.scope, adapter) {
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
            .unwrap_or_else(|| root.path.join(".claude"))
            .join("skills"),
        (Scope::User, Adapter::Codex) => root.path.join(".agents/skills"),
        (Scope::User, Adapter::Gemini) => {
            validated_override(homes, host, "GEMINI_CLI_HOME", &root.path)?
                .cloned()
                .unwrap_or_else(|| root.path.clone())
                .join(".agents/skills")
        }
        (Scope::User, Adapter::Agy) => root.path.join(".gemini/antigravity-cli/skills"),
        (Scope::User, Adapter::CopilotCli) => {
            let default = root.path.join(".copilot");
            validated_override(homes, host, "COPILOT_HOME", &default)?
                .cloned()
                .unwrap_or(default)
                .join("skills")
        }
        (Scope::User, Adapter::Opencode) => homes
            .get("xdg")
            .filter(|dir| dir.is_absolute())
            .map_or_else(
                || root.path.join(".config/opencode"),
                |dir| dir.join("opencode"),
            )
            .join("skills"),
        (Scope::User, Adapter::Cursor) => root.path.join(".cursor/skills"),
    })
}
