//! Antigravity rule, skill and customization budgets.
use super::{check_skill_catalog_budget, estimate_tokens, skill_catalog_bytes};
use crate::{
    Asset, AssetKind, Category, Finding, Host, Severity, discover::display_rel,
    frontmatter::ParsedDoc,
};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const AGY_RULE_MAX_BYTES: usize = 24_000;
const AGY_RULE_WARN_BYTES: usize = 20_400;
const AGY_SKILL_BODY_MAX_BYTES: usize = 24_000;
const AGY_SKILL_READ_MAX_BYTES: usize = 46_080;
const AGY_SKILL_READ_MAX_LINES: usize = 800;
const AGY_RULES_TOKEN_BUDGET: usize = 20_000;
/// Minimum additional tokens below a reported over-budget ancestor before a descendant
/// emits its own `agy_rules_token_budget` warning (suppresses tiny echoes, keeps material overruns).
const AGY_DESCENDANT_DELTA_TOKENS: usize = 1_000;
const AGY_CUSTOMIZATION_TOKEN_BUDGET: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuleBudgetKind {
    AlwaysOn,
    UniversalGlob,
    Conditional,
}

#[derive(Default)]
struct AgyDirBudget {
    bytes: usize,
    files: usize,
    universal_glob_files: usize,
}

pub(super) fn check(
    project_root: &Path,
    assets: &[Asset],
    parsed: &[ParsedDoc],
    expanded_bytes: &[usize],
    findings: &mut Vec<Finding>,
) {
    let mut by_dir: BTreeMap<PathBuf, AgyDirBudget> = BTreeMap::new();
    let mut skill_catalog: BTreeMap<&str, (usize, usize)> = BTreeMap::new();

    for ((asset, doc), &expanded) in assets.iter().zip(parsed).zip(expanded_bytes) {
        let Some(text) = asset.text() else {
            continue;
        };
        let is_agy_rule = match asset.kind {
            AssetKind::Instruction => {
                matches!(asset.file_name(), "AGENTS.md" | "GEMINI.md")
                    || (asset.from_explicit_path && asset.host_hint.is_none())
            }
            // Only enforce AGY rule caps on AGY-owned rules or explicit source folders;
            // never count `.cursor/rules/*` or `.github/instructions/*` toward AGY.
            AssetKind::Rule => {
                asset.host_hint == Some(Host::Agy)
                    || (asset.host_hint.is_none() && asset.from_explicit_path)
            }
            _ => false,
        };
        if is_agy_rule {
            check_agy_rule_size(asset, text.len(), expanded, findings);
            // Count only AGY-discovered instruction files (`AGENTS.md` / `GEMINI.md` outside
            // another host's dot-directory) and non-bundled AGY rules toward `defaultRulesBudget`.
            // Explicit arbitrary files under `guides/` still get per-file size checks above,
            // without falsely inflating the always-on budget.
            let inclusion = if asset.kind == AssetKind::Instruction {
                if matches!(asset.file_name(), "AGENTS.md" | "GEMINI.md")
                    && !in_foreign_agent_dir(project_root, &asset.abs_path)
                {
                    RuleBudgetKind::AlwaysOn
                } else {
                    RuleBudgetKind::Conditional
                }
            } else if asset.bundle_rel_path.is_none() {
                // Skill-bundled rules (`bundle_rel_path.is_some()`) load on demand, not always-on.
                classify_agy_rule_budget(doc.frontmatter.as_ref())
            } else {
                RuleBudgetKind::Conditional
            };
            if inclusion != RuleBudgetKind::Conditional {
                let scope_dir = agy_scope_dir(project_root, asset);
                let entry = by_dir.entry(scope_dir).or_default();
                entry.bytes += expanded.min(AGY_RULE_MAX_BYTES);
                entry.files += 1;
                if inclusion == RuleBudgetKind::UniversalGlob {
                    entry.universal_glob_files += 1;
                }
            }
        }
        if asset.kind == AssetKind::Skill
            && (asset.host_hint.is_none() || asset.host_hint == Some(Host::Agy))
        {
            check_agy_skill_size(asset, text, doc, findings);
            let entry = skill_catalog.entry(&asset.scope_root).or_insert((0, 0));
            entry.0 += skill_catalog_bytes(asset, doc);
            entry.1 += 1;
        }
    }

    report_agy_rules_budgets(project_root, &by_dir, findings);
    check_skill_catalog_budget(
        skill_catalog,
        AGY_CUSTOMIZATION_TOKEN_BUDGET,
        "agy_customization_token_budget",
        Host::Agy,
        ("AGY's", "customization budget"),
        findings,
    );
}

fn report_agy_rules_budgets(
    project_root: &Path,
    by_dir: &BTreeMap<PathBuf, AgyDirBudget>,
    findings: &mut Vec<Finding>,
) {
    // Evaluate shallowest directories first so ancestors are always checked before descendants.
    let mut dirs: Vec<&PathBuf> = by_dir.keys().collect();
    dirs.sort_by(|a, b| {
        a.components()
            .count()
            .cmp(&b.components().count())
            .then(a.cmp(b))
    });

    let mut reported_over: BTreeMap<&Path, usize> = BTreeMap::new();
    for dir in dirs {
        let own = &by_dir[dir];
        let mut chain_bytes = own.bytes;
        let mut chain_files = own.files;
        let mut chain_universal = own.universal_glob_files;
        let mut nearest_reported_bytes: Option<usize> = None;

        for ancestor in dir
            .ancestors()
            .skip(1)
            .take_while(|ancestor| ancestor.starts_with(project_root))
        {
            if nearest_reported_bytes.is_none()
                && let Some(&anc_bytes) = reported_over.get(ancestor)
            {
                nearest_reported_bytes = Some(anc_bytes);
            }
            if let Some(anc_budget) = by_dir.get(ancestor) {
                chain_bytes += anc_budget.bytes;
                chain_files += anc_budget.files;
                chain_universal += anc_budget.universal_glob_files;
            }
        }

        let est_rules = estimate_tokens(chain_bytes);
        if est_rules <= AGY_RULES_TOKEN_BUDGET {
            continue;
        }
        // Suppress a descendant only when a reported ancestor already covered the overrun and
        // rules added below that ancestor are trivially small (< AGY_DESCENDANT_DELTA_TOKENS).
        if let Some(anc_bytes) = nearest_reported_bytes {
            let added_tokens = estimate_tokens(chain_bytes.saturating_sub(anc_bytes));
            if added_tokens < AGY_DESCENDANT_DELTA_TOKENS {
                continue;
            }
        }
        reported_over.insert(dir.as_path(), chain_bytes);

        let message = if chain_universal > 0 {
            format!(
                "{chain_files} active rule/instruction files (including {chain_universal} universal-glob rules) total ~{est_rules} estimated tokens ({chain_bytes} bytes), exceeding AGY's {AGY_RULES_TOKEN_BUDGET}-token defaultRulesBudget"
            )
        } else {
            format!(
                "{chain_files} always-on rule/instruction files total ~{est_rules} estimated tokens ({chain_bytes} bytes), exceeding AGY's {AGY_RULES_TOKEN_BUDGET}-token defaultRulesBudget"
            )
        };
        findings.push(Finding {
            severity: Severity::Warning,
            category: Category::Size,
            code: "agy_rules_token_budget",
            agent: Some(Host::Agy),
            path: display_rel(project_root, dir),
            line: None,
            message,
        });
    }
}

fn agy_scope_dir(project_root: &Path, asset: &Asset) -> PathBuf {
    for ancestor in asset
        .abs_path
        .ancestors()
        .skip(1)
        .take_while(|ancestor| ancestor.starts_with(project_root))
    {
        if matches!(
            ancestor.file_name().and_then(|n| n.to_str()),
            Some(".agents" | ".agent")
        ) && let Some(owner) = ancestor.parent()
            && owner.starts_with(project_root)
        {
            return owner.to_path_buf();
        }
    }
    if asset.kind == AssetKind::Instruction {
        return asset
            .abs_path
            .parent()
            .filter(|parent| parent.starts_with(project_root))
            .unwrap_or(project_root)
            .to_path_buf();
    }
    project_root.to_path_buf()
}

fn in_foreign_agent_dir(project_root: &Path, path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .take_while(|ancestor| ancestor.starts_with(project_root) && *ancestor != project_root)
        .any(|ancestor| {
            matches!(
                ancestor.file_name().and_then(|n| n.to_str()),
                Some(".claude" | ".codex" | ".cursor" | ".gemini" | ".github" | ".hub")
            )
        })
}

fn check_agy_rule_size(
    asset: &Asset,
    disk_bytes: usize,
    expanded: usize,
    findings: &mut Vec<Finding>,
) {
    let note = if expanded > disk_bytes {
        format!(" ({disk_bytes} bytes on disk + includes)")
    } else {
        String::new()
    };
    if expanded > AGY_RULE_MAX_BYTES {
        findings.push(Finding {
            severity: Severity::Error,
            category: Category::Size,
            code: "agy_rule_byte_limit",
            agent: Some(Host::Agy),
            path: asset.display_path.clone(),
            line: None,
            message: format!(
                "rule/instruction is {expanded} bytes{note}, exceeding AGY's {AGY_RULE_MAX_BYTES}-byte per-file limit by {} bytes (content past the cap is truncated)",
                expanded - AGY_RULE_MAX_BYTES
            ),
        });
    } else if expanded >= AGY_RULE_WARN_BYTES {
        findings.push(Finding {
            severity: Severity::Warning,
            category: Category::Size,
            code: "agy_rule_byte_near_limit",
            agent: Some(Host::Agy),
            path: asset.display_path.clone(),
            line: None,
            message: format!(
                "rule/instruction is {expanded} bytes{note} ({}% of AGY's {AGY_RULE_MAX_BYTES}-byte per-file limit)",
                (expanded * 100) / AGY_RULE_MAX_BYTES
            ),
        });
    }
}

fn check_agy_skill_size(asset: &Asset, text: &str, doc: &ParsedDoc, findings: &mut Vec<Finding>) {
    let line_count = text.lines().count();
    if text.len() > AGY_SKILL_READ_MAX_BYTES || line_count > AGY_SKILL_READ_MAX_LINES {
        findings.push(Finding {
            severity: Severity::Warning,
            category: Category::Size,
            code: "agy_skill_read_limit",
            agent: Some(Host::Agy),
            path: asset.display_path.clone(),
            line: None,
            message: format!(
                "SKILL.md is {} bytes / {line_count} lines, exceeding AGY's single-read cap ({AGY_SKILL_READ_MAX_BYTES} bytes / {AGY_SKILL_READ_MAX_LINES} lines); split bulky reference material into references/",
                text.len()
            ),
        });
    } else if doc.body_bytes > AGY_SKILL_BODY_MAX_BYTES {
        findings.push(Finding {
            severity: Severity::Warning,
            category: Category::Size,
            code: "agy_skill_body_byte_limit",
            agent: Some(Host::Agy),
            path: asset.display_path.clone(),
            line: None,
            message: format!(
                "SKILL.md body is {} bytes, exceeding AGY's {AGY_SKILL_BODY_MAX_BYTES}-byte cap when preloaded/inlined; consider moving details into references/",
                doc.body_bytes
            ),
        });
    }
}

fn classify_agy_rule_budget(frontmatter: Option<&Map<String, Value>>) -> RuleBudgetKind {
    let Some(map) = frontmatter else {
        return RuleBudgetKind::AlwaysOn;
    };
    if let Some(trigger) = map.get("trigger").and_then(Value::as_str) {
        return match trigger {
            "always_on" => RuleBudgetKind::AlwaysOn,
            "glob" if has_universal_glob(map) => RuleBudgetKind::UniversalGlob,
            _ => RuleBudgetKind::Conditional,
        };
    }
    if map.get("alwaysApply").and_then(Value::as_bool) == Some(false) {
        if has_universal_glob(map) {
            RuleBudgetKind::UniversalGlob
        } else {
            RuleBudgetKind::Conditional
        }
    } else {
        RuleBudgetKind::AlwaysOn
    }
}

fn has_universal_glob(map: &Map<String, Value>) -> bool {
    match map.get("globs") {
        Some(Value::String(raw)) => raw.split(',').any(is_universal_glob),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .flat_map(|item| item.split(','))
            .any(is_universal_glob),
        _ => false,
    }
}

fn is_universal_glob(raw: &str) -> bool {
    let mut pat = raw.trim();
    loop {
        if let Some(rest) = pat.strip_prefix("./") {
            pat = rest;
        } else if let Some(rest) = pat.strip_prefix('/') {
            pat = rest;
        } else {
            break;
        }
    }
    let pat = pat.trim_end_matches('/');
    matches!(pat, "*" | "**" | "**/*" | "**/**")
}
