//! Classify native agent files and explicit targets without accessing the filesystem.
use super::normalize_path;
use crate::{AssetKind, Host};
use std::path::Path;

const SKIP_DIRS: &[&str] = &[
    ".git",
    ".gate",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".astro",
    ".venv",
    "venv",
    "__pycache__",
    "vendor",
    "coverage",
    "tmp",
];

#[derive(Clone, Copy)]
pub(super) enum Mode {
    /// Default project scan: discovers root/nested instruction files and native agent dirs.
    Native,
    /// Inside a recognized asset subtree (e.g. `.agents/skills`, `.claude/agents`).
    AssetSubtree,
    /// Inside an explicit `--path` target; `single_file` marks a file explicitly named by the caller.
    Explicit {
        direct_fallback: bool,
        single_file: bool,
    },
}

pub(super) fn next_dir_mode(name: &str, parent: &Path, mode: Mode, depth: usize) -> Option<Mode> {
    let parent_name = parent.file_name().and_then(|n| n.to_str()).unwrap_or("");
    match mode {
        Mode::Native => match name {
            other if is_agent_dir(other) => Some(Mode::AssetSubtree),
            ".github" | ".hub" if depth == 0 => Some(Mode::AssetSubtree),
            other if other.starts_with('.') || SKIP_DIRS.contains(&other) => None,
            _ => Some(Mode::Native),
        },
        Mode::AssetSubtree => {
            if is_agent_dir(parent_name)
                && !matches!(name, "rules" | "skills" | "agents" | "guides")
            {
                return None;
            }
            if (parent_name == ".hub" && name != "skills")
                || (parent_name == ".github" && !matches!(name, "skills" | "instructions"))
                || name.starts_with('.')
                || name == "hooks"
                || SKIP_DIRS.contains(&name)
            {
                return None;
            }
            Some(Mode::AssetSubtree)
        }
        Mode::Explicit {
            direct_fallback, ..
        } => {
            let under_pack = parent
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                == Some("packs");
            // Only skip `src`/`integrations` inside structured source layouts (`!direct_fallback`).
            let skip_source_code =
                !direct_fallback && depth == 0 && matches!(name, "src" | "integrations");
            if skip_source_code
                || (matches!(parent_name, "packs" | "agents") && name == "hooks")
                || (under_pack && !matches!(name, "skills" | "agents" | "rules" | "guides"))
                || (name.starts_with('.')
                    && !is_agent_dir(name)
                    && !matches!(name, ".hub" | ".github"))
                || (parent_name == ".hub" && name != "skills")
                || SKIP_DIRS.contains(&name)
            {
                return None;
            }
            Some(Mode::Explicit {
                direct_fallback,
                single_file: false,
            })
        }
    }
}

fn pack_aware_scope(parts: &[&str], idx: usize, bucket: &str) -> String {
    if idx >= 2 && parts[idx - 2] == "packs" {
        let prefix = parts[..idx - 2].join("/");
        if prefix.is_empty() {
            bucket.to_owned()
        } else {
            format!("{prefix}/{bucket}")
        }
    } else {
        parts[..=idx].join("/")
    }
}

/// Pure path classifier: derives asset kind, collision scope root, bundle-relative path, and host hint.
///
/// In `Mode::Native`, only recognized host asset roots (`.agents/`, `.claude/`, `.codex/`, etc.)
/// classify `skills/`, `agents/`, and `rules/` — ordinary project folders like `docs/agents/`
/// or `src/skills/` are ignored.
pub(super) fn classify(
    display: &str,
    abs_path: &Path,
    mode: Mode,
    canonical_root: &Path,
) -> Option<(AssetKind, String, Option<String>, Option<Host>)> {
    let parts: Vec<&str> = display.split('/').collect();
    let name = *parts.last()?;
    let ext = abs_path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let is_md = matches!(ext, "md" | "markdown");
    let is_rule_ext = is_md || ext == "mdc";
    let is_explicit = matches!(mode, Mode::Explicit { .. });
    let in_asset_tree = !matches!(mode, Mode::Native);
    let host_hint = host_from_path(&parts, name);

    if in_asset_tree
        && let Some(idx) = parts.iter().rposition(|&p| p == "skills")
        && idx + 2 < parts.len()
    {
        let bundle_rel = parts[idx + 2..].join("/");
        let kind = if parts.len() == idx + 3 && matches!(name, "SKILL.md" | "SKILL.md.tftpl") {
            AssetKind::Skill
        } else if bundle_rel.starts_with("rules/") && is_rule_ext {
            AssetKind::Rule
        } else {
            AssetKind::BundleFile
        };
        return Some((
            kind,
            pack_aware_scope(&parts, idx, "skills"),
            Some(bundle_rel),
            host_hint,
        ));
    }

    if is_explicit && matches!(name, "SKILL.md" | "SKILL.md.tftpl") {
        let scope = parts[..parts.len().saturating_sub(2)].join("/");
        return Some((AssetKind::Skill, scope, Some(name.to_owned()), host_hint));
    }

    if in_asset_tree
        && let Some(idx) = parts.iter().rposition(|&p| p == "agents")
        && idx + 1 < parts.len()
    {
        let scope = pack_aware_scope(&parts, idx, "agents");
        return match ext {
            "md" => Some((AssetKind::AgentMarkdown, scope, None, host_hint)),
            "toml" => Some((
                AssetKind::AgentToml,
                scope,
                None,
                host_hint.or(Some(Host::Codex)),
            )),
            _ => None,
        };
    }

    if in_asset_tree
        && let Some(idx) = parts
            .iter()
            .rposition(|&p| p == "rules" || p == "instructions")
        && idx + 1 < parts.len()
        && is_rule_ext
    {
        return Some((AssetKind::Rule, parts[..=idx].join("/"), None, host_hint));
    }

    if is_explicit
        && let Some(idx) = parts.iter().rposition(|&p| p == "guides")
        && idx + 1 < parts.len()
        && is_md
    {
        return Some((
            AssetKind::Instruction,
            parts[..=idx].join("/"),
            None,
            host_hint,
        ));
    }

    if is_instruction_file(name) || display == ".github/copilot-instructions.md" {
        return Some((
            AssetKind::Instruction,
            parts[..parts.len() - 1].join("/"),
            None,
            host_hint,
        ));
    }

    if let Mode::Explicit {
        direct_fallback: true,
        single_file,
    } = mode
    {
        classify_direct_explicit(
            abs_path,
            canonical_root,
            name,
            ext,
            is_rule_ext,
            single_file,
            host_hint,
        )
    } else {
        None
    }
}

fn classify_direct_explicit(
    abs_path: &Path,
    canonical_root: &Path,
    name: &str,
    ext: &str,
    is_rule_ext: bool,
    single_file: bool,
    host_hint: Option<Host>,
) -> Option<(AssetKind, String, Option<String>, Option<Host>)> {
    // Avoid misclassifying ordinary repo files (Cargo.toml, README.md) when `--path` targets a package directory.
    if !single_file
        && matches!(
            name,
            "Cargo.toml" | "rust-toolchain.toml" | "README.md" | "CHANGELOG.md" | "LICENSE.md"
        )
    {
        return None;
    }
    let (kind, host) = if ext == "toml" {
        (AssetKind::AgentToml, Some(Host::Codex))
    } else if is_rule_ext {
        (AssetKind::Rule, host_hint)
    } else {
        return None;
    };
    let scope = abs_path
        .parent()
        .and_then(|p| p.strip_prefix(canonical_root).ok())
        .map_or_else(String::new, normalize_path);
    Some((kind, scope, None, host))
}

fn host_from_path(parts: &[&str], name: &str) -> Option<Host> {
    match name {
        "CLAUDE.md" => return Some(Host::Claude),
        "GEMINI.md" => return Some(Host::Gemini),
        _ => {}
    }
    for &part in parts {
        match part {
            ".agents" | ".agent" => return Some(Host::Agy),
            ".claude" => return Some(Host::Claude),
            ".codex" => return Some(Host::Codex),
            ".gemini" => return Some(Host::Gemini),
            _ => {}
        }
    }
    None
}

fn is_agent_dir(name: &str) -> bool {
    matches!(
        name,
        ".agents" | ".agent" | ".claude" | ".codex" | ".cursor" | ".gemini"
    )
}

fn is_instruction_file(name: &str) -> bool {
    matches!(
        name,
        "AGENTS.md" | "AGENTS.override.md" | "CLAUDE.md" | "GEMINI.md"
    )
}

pub(super) fn is_native_entry(name: &str) -> bool {
    is_instruction_file(name) || is_agent_dir(name)
}
