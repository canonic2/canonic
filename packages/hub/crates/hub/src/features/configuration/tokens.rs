//! Validates and expands Hub tokens once, preserving every argument boundary.

use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn expand(
    text: &str,
    ports: &BTreeSet<String>,
    values: Option<&BTreeMap<String, String>>,
) -> Result<String, String> {
    let mut output = String::new();
    let mut rest = text;
    while let Some((index, _)) = rest.match_indices("${hub").find(|(index, _)| {
        let token = &rest[*index..];
        token.starts_with("${hub.") || token.starts_with("${hub}") || token == "${hub"
    }) {
        let (prefix, token) = rest.split_at(index);
        let escaped = prefix.ends_with('$');
        output.push_str(if escaped {
            &prefix[..prefix.len() - 1]
        } else {
            prefix
        });
        let end = token.find('}').ok_or("unterminated Hub token")?;
        let name = &token[2..end];
        if escaped {
            output.push_str(&token[..=end]);
        } else {
            let valid = matches!(
                name,
                "hub.checkout"
                    | "hub.workspace_id"
                    | "hub.generation_id"
                    | "hub.paths.data"
                    | "hub.paths.config"
                    | "hub.paths.cache"
                    | "hub.paths.tmp"
            ) || name
                .strip_prefix("hub.ports.")
                .is_some_and(|port| ports.contains(port));
            if !valid {
                return Err(format!("unknown Hub token ${{{name}}} or undeclared port"));
            }
            if let Some(values) = values {
                output.push_str(
                    values
                        .get(name)
                        .ok_or("Hub token is unavailable in this operation")?,
                );
            } else {
                output.push_str(&token[..=end]);
            }
        }
        rest = &token[end + 1..];
    }
    output.push_str(rest);
    if output.len() > super::MAX_BYTES || output.contains('\0') {
        return Err("expanded value exceeds bounds or contains NUL".into());
    }
    Ok(output)
}
