//! Codex instruction ancestry and skill catalog budgets.
use super::{check_skill_catalog_budget, skill_catalog_bytes};
use crate::{Asset, AssetKind, Category, Finding, Host, Severity, frontmatter::ParsedDoc};
use std::{collections::BTreeMap, path::Path};

const CODEX_PROJECT_DOC_MAX_BYTES: usize = 32_768;
const CODEX_PROJECT_DOC_WARN_BYTES: usize = 27_852;
const CODEX_SKILLS_TOKEN_BUDGET: usize = 10_000;

pub(super) fn check(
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
