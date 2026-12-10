//! Pure hygiene and collision checks: symlinks, sibling case collisions,
//! path portability, file readability/emptiness, and duplicate asset names.

use super::{
    Asset, AssetKind, Category, Content, Finding, Severity,
    discover::{Scan, fold_key},
    frontmatter::ParsedDoc,
};
use std::{
    collections::BTreeMap,
    path::{Component, Path},
};

/// Check discovery-time hygiene findings: symlinks, sibling collisions,
/// path portability, and unreadable / non-UTF-8 / empty files.
pub(crate) fn check_discovery(scan: &Scan, findings: &mut Vec<Finding>) {
    for link in &scan.symlinks {
        let note = link
            .target
            .as_ref()
            .map_or_else(String::new, |t| format!(" (-> {})", t.display()));
        let (severity, code, message) = if link.broken {
            (
                Severity::Error,
                "broken_symlink",
                format!("broken symlink{note}"),
            )
        } else if link.escapes_root {
            (
                Severity::Error,
                "symlink_escapes_root",
                format!("symlink points outside the project root{note}"),
            )
        } else {
            (
                Severity::Warning,
                "symlink_asset",
                format!(
                    "symlink inside agent assets{note}; symlink handling differs across agent hosts"
                ),
            )
        };
        findings.push(Finding {
            severity,
            category: Category::Hygiene,
            code,
            agent: None,
            path: link.display_path.clone(),
            line: None,
            message,
        });
    }

    for collision in &scan.collisions {
        findings.push(Finding {
            severity: Severity::Error,
            category: Category::Hygiene,
            code: "case_collision",
            agent: None,
            path: collision.display_path.clone(),
            line: None,
            message: format!(
                "path collides with '{}' under case-insensitive or Unicode NFC comparison",
                collision.other_path
            ),
        });
    }

    for issue in &scan.issues {
        findings.push(Finding {
            severity: Severity::Error,
            category: Category::Hygiene,
            code: issue.code,
            agent: None,
            path: issue.display_path.clone(),
            line: None,
            message: issue.message.clone(),
        });
    }

    for asset in &scan.assets {
        check_asset_hygiene(asset, findings);
    }
}

fn check_asset_hygiene(asset: &Asset, findings: &mut Vec<Finding>) {
    // Check the full relative display path so reserved/illegal skill or agent folder names
    // (e.g. `.agents/skills/CON/SKILL.md`) are caught, not only inner bundle filenames.
    if !Path::new(&asset.display_path).is_absolute() && !is_portable_path(&asset.display_path) {
        findings.push(Finding {
            severity: Severity::Error,
            category: Category::Hygiene,
            code: "unsafe_path",
            agent: asset.host_hint,
            path: asset.display_path.clone(),
            line: None,
            message:
                "path contains characters or reserved names that are not portable across platforms"
                    .to_owned(),
        });
    }
    let content_issue = match &asset.content {
        Content::Unreadable => Some((
            Severity::Error,
            "unreadable_file",
            "file could not be read".to_owned(),
        )),
        Content::InvalidUtf8 => Some((
            Severity::Error,
            "invalid_utf8",
            "file is not valid UTF-8".to_owned(),
        )),
        Content::TooLarge { bytes } => Some((
            Severity::Error,
            "file_too_large",
            format!("file is {bytes} bytes, exceeding the 1 MiB lint read cap"),
        )),
        Content::Empty => Some((
            Severity::Warning,
            "empty_file",
            "file is empty or contains only whitespace".to_owned(),
        )),
        Content::Text(_) | Content::BinarySkipped => None,
    };
    if let Some((severity, code, message)) = content_issue {
        findings.push(Finding {
            severity,
            category: Category::Hygiene,
            code,
            agent: asset.host_hint,
            path: asset.display_path.clone(),
            line: None,
            message,
        });
    }
}

/// Detect duplicate declared skill or agent names within the same scope root.
pub(crate) fn check_duplicates(
    assets: &[Asset],
    parsed: &[ParsedDoc],
    findings: &mut Vec<Finding>,
) {
    let mut skills: BTreeMap<(&str, String), Vec<(&str, &str)>> = BTreeMap::new();
    let mut agents: BTreeMap<(&str, String), Vec<(&str, &str)>> = BTreeMap::new();

    for (asset, doc) in assets.iter().zip(parsed) {
        let Some(name) = doc.declared_name.as_deref() else {
            continue;
        };
        let key = (asset.scope_root.as_str(), fold_key(name));
        let entry = (name, asset.display_path.as_str());
        match asset.kind {
            AssetKind::Skill => skills.entry(key).or_default().push(entry),
            AssetKind::AgentMarkdown | AssetKind::AgentToml => {
                agents.entry(key).or_default().push(entry);
            }
            _ => {}
        }
    }

    report_duplicates(skills, "duplicate_skill_name", "skill", findings);
    report_duplicates(agents, "duplicate_agent_name", "agent", findings);
}

fn report_duplicates(
    groups: BTreeMap<(&str, String), Vec<(&str, &str)>>,
    code: &'static str,
    noun: &str,
    findings: &mut Vec<Finding>,
) {
    for mut entries in groups.into_values() {
        if entries.len() < 2 {
            continue;
        }
        entries.sort_by_key(|&(name, path)| {
            let matches_parent = Path::new(path)
                .parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                == Some(name);
            (!matches_parent, path)
        });
        let primary = entries[0].1;
        for &(name, path) in &entries[1..] {
            findings.push(Finding {
                severity: Severity::Error,
                category: Category::Hygiene,
                code,
                agent: None,
                path: path.to_owned(),
                line: Some(1),
                message: format!("duplicate {noun} name '{name}' (already defined in '{primary}')"),
            });
        }
    }
}

/// Self-contained portable relative path check (kept independent from `integrations::agent_config::skills`).
fn is_portable_path(path: &str) -> bool {
    if path.is_empty()
        || path.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|seg| seg.is_empty() || seg.ends_with(['.', ' ']))
        || !Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return false;
    }
    path.split('/').all(|seg| {
        let stem = seg
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            && !(stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit()
                && stem.as_bytes()[3] != b'0')
    })
}
