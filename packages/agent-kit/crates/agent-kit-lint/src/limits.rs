//! Pure per-host file size and token budget checks for agent asset analysis.

mod agy;
mod claude;
mod codex;
mod gemini;

use crate::{Asset, Category, Finding, Host, Severity, frontmatter::ParsedDoc};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

/// Evaluate size and token-budget limits for each selected host.
pub(crate) fn check(
    project_root: &Path,
    assets: &[Asset],
    parsed: &[ParsedDoc],
    expanded_bytes: &[usize],
    hosts: &[Host],
    findings: &mut Vec<Finding>,
) {
    if hosts.contains(&Host::Agy) {
        agy::check(project_root, assets, parsed, expanded_bytes, findings);
    }
    if hosts.contains(&Host::Codex) {
        codex::check(project_root, assets, parsed, findings);
    }
    if hosts.contains(&Host::Claude) {
        claude::check(assets, parsed, findings);
    }
    if hosts.contains(&Host::Gemini) {
        gemini::check(assets, findings);
    }
}

fn check_skill_catalog_budget(
    catalog: BTreeMap<&str, (usize, usize)>,
    budget: usize,
    code: &'static str,
    agent: Host,
    (owner, label): (&str, &str),
    findings: &mut Vec<Finding>,
) {
    for (scope, (bytes, count)) in catalog {
        let est = estimate_tokens(bytes);
        if est > budget {
            findings.push(Finding {
                severity: Severity::Warning,
                category: Category::Size,
                code,
                agent: Some(agent),
                path: scope.to_owned(),
                line: None,
                message: format!(
                    "{count} skills contribute ~{est} estimated metadata tokens, exceeding {owner} {budget}-token {label}"
                ),
            });
        }
    }
}

fn skill_catalog_bytes(asset: &Asset, doc: &ParsedDoc) -> usize {
    let name_len = doc.declared_name.as_deref().map_or(0, str::len);
    let desc_len = doc
        .frontmatter
        .as_ref()
        .and_then(|map| map.get("description"))
        .and_then(Value::as_str)
        .map_or(0, str::len);
    name_len + desc_len + asset.display_path.len() + 32
}

const fn estimate_tokens(bytes: usize) -> usize {
    bytes.div_ceil(4)
}
