//! Claude Code instruction and skill size warnings.
use crate::{Asset, AssetKind, Category, Finding, Host, Severity, frontmatter::ParsedDoc};

const CLAUDE_INSTRUCTION_WARN_LINES: usize = 200;
const CLAUDE_INSTRUCTION_WARN_BYTES: usize = 24_000;
const CLAUDE_SKILL_WARN_LINES: usize = 500;

pub(super) fn check(assets: &[Asset], parsed: &[ParsedDoc], findings: &mut Vec<Finding>) {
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
