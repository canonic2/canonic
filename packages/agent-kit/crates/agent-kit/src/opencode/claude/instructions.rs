//! Opt-in extraction of application instructions. These functions never
//! start a process, select a role or supply their own system text.
use super::Invalid;
use serde_json::{Value, json};

/// Split out the initial provider identity and duplicate Claude runtime
/// sections from a sequence of `OpenCode` system fragments. Malformed
/// instruction metadata falls back to that fragment's text.
///
/// # Errors
/// Rejects missing text when a fallback would be needed.
pub fn from_system(system: &[Value]) -> Result<Vec<&str>, Invalid> {
    let mut output = Vec::new();
    for item in system.iter().skip(1) {
        let sources = item["metadata"]["experimental"]["instructions"].as_array();
        if let Some(items) = sources.filter(|entries| {
            entries
                .iter()
                .all(|row| row["key"].is_string() && row["text"].is_string())
        }) {
            for row in items {
                if !matches!(row["key"].as_str(), Some("core/date" | "core/environment")) {
                    output.push(row["text"].as_str().ok_or(Invalid)?);
                }
            }
        } else {
            output.push(item["text"].as_str().ok_or(Invalid)?);
        }
    }
    Ok(output)
}

/// Preserve only the explicit system messages for a utility request.
///
/// # Errors
/// Refuses non-text system messages.
pub fn utility(messages: &[Value]) -> Result<String, Invalid> {
    let texts = messages
        .iter()
        .filter(|m| m["role"] == "system")
        .map(|m| m["content"].as_str().ok_or(Invalid))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(texts.join("\n\n"))
}

/// Select the Claude Code preset and append only the specified blocks.
/// The caller chooses any identity text, role label and separator.
#[must_use]
pub fn append(blocks: &[&str], separator: &str) -> Value {
    json!({"type":"preset","preset":"claude_code","snapshot":false,"append":blocks.join(separator)})
}
