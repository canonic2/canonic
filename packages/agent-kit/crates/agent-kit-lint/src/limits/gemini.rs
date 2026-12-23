//! Gemini instruction size warnings.
use crate::{Asset, AssetKind, Category, Finding, Host, Severity};

const GEMINI_INSTRUCTION_WARN_BYTES: usize = 24_000;

pub(super) fn check(assets: &[Asset], findings: &mut Vec<Finding>) {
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
