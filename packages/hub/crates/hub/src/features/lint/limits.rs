//! Pure per-host file size and token budget checks for `hub lint`.

use super::{Asset, AssetKind, Category, Finding, Host, Severity, frontmatter::ParsedDoc};
use serde_json::{Map, Value};
use std::{collections::BTreeMap, path::Path};

const AGY_RULE_MAX_BYTES: usize = 24_000;
const AGY_RULE_WARN_BYTES: usize = 20_400;
const AGY_SKILL_BODY_MAX_BYTES: usize = 24_000;
const AGY_SKILL_READ_MAX_BYTES: usize = 46_080;
const AGY_SKILL_READ_MAX_LINES: usize = 800;
const AGY_RULES_TOKEN_BUDGET: usize = 20_000;
const AGY_CUSTOMIZATION_TOKEN_BUDGET: usize = 20_000;

const CODEX_PROJECT_DOC_MAX_BYTES: usize = 32_768;
const CODEX_PROJECT_DOC_WARN_BYTES: usize = 27_852;
const CODEX_SKILLS_TOKEN_BUDGET: usize = 10_000;

const CLAUDE_INSTRUCTION_WARN_LINES: usize = 200;
const CLAUDE_INSTRUCTION_WARN_BYTES: usize = 24_000;
const CLAUDE_SKILL_WARN_LINES: usize = 500;

const GEMINI_INSTRUCTION_WARN_BYTES: usize = 24_000;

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
        check_agy(project_root, assets, parsed, expanded_bytes, findings);
    }
    if hosts.contains(&Host::Codex) {
        check_codex(project_root, assets, parsed, findings);
    }
    if hosts.contains(&Host::Claude) {
        check_claude(assets, parsed, findings);
    }
    if hosts.contains(&Host::Gemini) {
        check_gemini(assets, findings);
    }
}

fn check_agy(
    project_root: &Path,
    assets: &[Asset],
    parsed: &[ParsedDoc],
    expanded_bytes: &[usize],
    findings: &mut Vec<Finding>,
) {
    let mut always_on_bytes = 0usize;
    let mut always_on_files = 0usize;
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
            let is_root_guide = asset.kind == AssetKind::Instruction
                && asset.abs_path.parent() == Some(project_root)
                && matches!(asset.file_name(), "AGENTS.md" | "GEMINI.md");
            // Skill-bundled rules (`bundle_rel_path.is_some()`) load on demand, not always-on.
            let is_always_on = asset.kind == AssetKind::Rule
                && asset.bundle_rel_path.is_none()
                && is_rule_always_on(doc.frontmatter.as_ref());
            if is_root_guide || is_always_on {
                always_on_bytes += expanded.min(AGY_RULE_MAX_BYTES);
                always_on_files += 1;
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

    let est_rules = estimate_tokens(always_on_bytes);
    if est_rules > AGY_RULES_TOKEN_BUDGET {
        findings.push(Finding {
            severity: Severity::Warning,
            category: Category::Size,
            code: "agy_rules_token_budget",
            agent: Some(Host::Agy),
            path: ".".to_owned(),
            line: None,
            message: format!(
                "{always_on_files} always-on rule/instruction files total ~{est_rules} estimated tokens ({always_on_bytes} bytes), exceeding AGY's {AGY_RULES_TOKEN_BUDGET}-token defaultRulesBudget"
            ),
        });
    }
    check_skill_catalog_budget(
        skill_catalog,
        AGY_CUSTOMIZATION_TOKEN_BUDGET,
        "agy_customization_token_budget",
        Host::Agy,
        ("AGY's", "customization budget"),
        findings,
    );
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

fn check_codex(
    project_root: &Path,
    assets: &[Asset],
    parsed: &[ParsedDoc],
    findings: &mut Vec<Finding>,
) {
    let mut by_dir: BTreeMap<&Path, (&Asset, usize)> = BTreeMap::new();
    let mut skill_catalog: BTreeMap<&str, (usize, usize)> = BTreeMap::new();

    for (asset, doc) in assets.iter().zip(parsed) {
        let Some(text) = asset.text() else {
            continue;
        };
        if asset.kind == AssetKind::Instruction
            && matches!(asset.file_name(), "AGENTS.md" | "AGENTS.override.md")
            && let Some(dir) = asset.abs_path.parent()
        {
            let replace = by_dir.get(dir).is_none_or(|(prev, _)| {
                asset.file_name() == "AGENTS.override.md"
                    && prev.file_name() != "AGENTS.override.md"
            });
            if replace {
                by_dir.insert(dir, (asset, text.len()));
            }
        }
        if asset.kind == AssetKind::Skill
            && matches!(asset.host_hint, None | Some(Host::Codex | Host::Agy))
        {
            let entry = skill_catalog.entry(&asset.scope_root).or_insert((0, 0));
            entry.0 += skill_catalog_bytes(asset, doc);
            entry.1 += 1;
        }
    }

    let root_over = by_dir
        .get(project_root)
        .is_some_and(|(_, bytes)| *bytes > CODEX_PROJECT_DOC_MAX_BYTES);

    for (&dir, &(asset, own_bytes)) in &by_dir {
        if root_over && dir != project_root && own_bytes <= CODEX_PROJECT_DOC_MAX_BYTES {
            continue;
        }
        let (chain_bytes, chain_count) =
            ancestor_chain(project_root, dir, asset, own_bytes, &by_dir);
        let note = if chain_count > 1 {
            format!(" across {chain_count} ancestor AGENTS.md files")
        } else {
            String::new()
        };
        if chain_bytes > CODEX_PROJECT_DOC_MAX_BYTES {
            findings.push(Finding {
                severity: Severity::Error,
                category: Category::Size,
                code: "codex_project_doc_byte_limit",
                agent: Some(Host::Codex),
                path: asset.display_path.clone(),
                line: None,
                message: format!(
                    "combined instructions are {chain_bytes} bytes{note}, exceeding Codex's default project_doc_max_bytes ({CODEX_PROJECT_DOC_MAX_BYTES} bytes) by {} bytes",
                    chain_bytes - CODEX_PROJECT_DOC_MAX_BYTES
                ),
            });
        } else if chain_bytes >= CODEX_PROJECT_DOC_WARN_BYTES {
            findings.push(Finding {
                severity: Severity::Warning,
                category: Category::Size,
                code: "codex_project_doc_near_limit",
                agent: Some(Host::Codex),
                path: asset.display_path.clone(),
                line: None,
                message: format!(
                    "combined instructions are {chain_bytes} bytes{note} ({}% of Codex's default {CODEX_PROJECT_DOC_MAX_BYTES}-byte project_doc_max_bytes cap)",
                    (chain_bytes * 100) / CODEX_PROJECT_DOC_MAX_BYTES
                ),
            });
        }
    }

    check_skill_catalog_budget(
        skill_catalog,
        CODEX_SKILLS_TOKEN_BUDGET,
        "codex_skills_token_budget",
        Host::Codex,
        ("Codex's", "skills catalog cap"),
        findings,
    );
}

fn ancestor_chain(
    project_root: &Path,
    dir: &Path,
    asset: &Asset,
    own_bytes: usize,
    by_dir: &BTreeMap<&Path, (&Asset, usize)>,
) -> (usize, usize) {
    if asset.from_explicit_path {
        return (own_bytes, 1);
    }
    let mut total = own_bytes;
    let mut count = 1usize;
    for (_, bytes) in dir
        .ancestors()
        .skip(1)
        .take_while(|ancestor| ancestor.starts_with(project_root))
        .filter_map(|ancestor| by_dir.get(ancestor))
    {
        total += *bytes;
        count += 1;
    }
    (total, count)
}

fn check_claude(assets: &[Asset], parsed: &[ParsedDoc], findings: &mut Vec<Finding>) {
    for (asset, doc) in assets.iter().zip(parsed) {
        let Some(text) = asset.text() else {
            continue;
        };
        if asset.kind == AssetKind::Instruction && asset.file_name() == "CLAUDE.md" {
            let line_count = text.lines().count();
            if line_count > CLAUDE_INSTRUCTION_WARN_LINES
                || text.len() > CLAUDE_INSTRUCTION_WARN_BYTES
            {
                findings.push(Finding {
                    severity: Severity::Warning,
                    category: Category::Size,
                    code: "claude_instruction_size",
                    agent: Some(Host::Claude),
                    path: asset.display_path.clone(),
                    line: None,
                    message: format!(
                        "CLAUDE.md is {line_count} lines ({} bytes); Claude Code recommends keeping it concise (<= {CLAUDE_INSTRUCTION_WARN_LINES} lines / {CLAUDE_INSTRUCTION_WARN_BYTES} bytes) and offloading details to .claude/rules/ or skills",
                        text.len()
                    ),
                });
            }
        }
        if asset.kind == AssetKind::Skill
            && matches!(asset.host_hint, None | Some(Host::Claude))
            && doc.body_lines > CLAUDE_SKILL_WARN_LINES
        {
            findings.push(Finding {
                severity: Severity::Warning,
                category: Category::Size,
                code: "claude_skill_lines",
                agent: Some(Host::Claude),
                path: asset.display_path.clone(),
                line: None,
                message: format!(
                    "SKILL.md body is {} lines (Claude Code recommends <= {CLAUDE_SKILL_WARN_LINES} lines with supporting files in references/)",
                    doc.body_lines
                ),
            });
        }
    }
}

fn check_gemini(assets: &[Asset], findings: &mut Vec<Finding>) {
    for asset in assets {
        if asset.kind == AssetKind::Instruction
            && asset.file_name() == "GEMINI.md"
            && let Some(text) = asset.text()
            && text.len() > GEMINI_INSTRUCTION_WARN_BYTES
        {
            findings.push(Finding {
                severity: Severity::Warning,
                category: Category::Size,
                code: "gemini_instruction_byte_limit",
                agent: Some(Host::Gemini),
                path: asset.display_path.clone(),
                line: None,
                message: format!(
                    "GEMINI.md is {} bytes (recommended <= {GEMINI_INSTRUCTION_WARN_BYTES} bytes)",
                    text.len()
                ),
            });
        }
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

fn is_rule_always_on(frontmatter: Option<&Map<String, Value>>) -> bool {
    let Some(map) = frontmatter else {
        return true;
    };
    if let Some(trigger) = map.get("trigger").and_then(Value::as_str) {
        return trigger == "always_on";
    }
    map.get("alwaysApply")
        .and_then(Value::as_bool)
        .unwrap_or(true)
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
