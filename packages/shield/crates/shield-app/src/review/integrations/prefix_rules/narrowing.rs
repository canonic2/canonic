//! Recognize a policy edit that only takes Codex host access away. Nobody
//! needs to review losing a prefix, so it doesn't wait for a confirmed setup.
use super::{
    codex_path, files,
    retained::{generated_patterns, wrote},
};
use serde_json::Value;

/// Whether `changes` bring the rules file to a policy whose every prefix it
/// already publishes. An edit that also adds or widens a prefix waits for
/// review as a whole, and so does a file a person changed since Shield wrote it.
pub(super) fn narrows(operator: &Value, changes: &[files::Change]) -> bool {
    let [change] = changes else {
        return false;
    };
    let Some(before) = change.before.as_deref() else {
        return false;
    };
    if Some(change.path.as_str()) != codex_path() || !wrote(operator, before) {
        return false;
    }
    // A removed file publishes no patterns.
    let after = change.after.as_deref().unwrap_or_default();
    let (Some(wanted), Some(published)) = (generated_patterns(after), generated_patterns(before))
    else {
        return false;
    };
    wanted
        .difference(&published)
        .all(|pattern| published.iter().any(|wider| within(pattern, wider)))
}

/// Whether every command `pattern` covers is one `wider` covers too.
fn within(pattern: &[Vec<String>], wider: &[Vec<String>]) -> bool {
    wider.len() <= pattern.len()
        && wider
            .iter()
            .zip(pattern)
            .all(|(allowed, tokens)| tokens.iter().all(|token| allowed.contains(token)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_is_within_one_that_covers_all_its_commands() {
        let pattern = |positions: &[&[&str]]| -> Vec<Vec<String>> {
            positions
                .iter()
                .map(|tokens| tokens.iter().map(|&token| token.into()).collect())
                .collect()
        };
        let logs = pattern(&[&["acme"], &["logs", "status"]]);
        for narrower in [
            pattern(&[&["acme"], &["logs", "status"]]),
            pattern(&[&["acme"], &["status"]]),
            pattern(&[&["acme"], &["logs"], &["tail"]]),
        ] {
            assert!(within(&narrower, &logs), "{narrower:?}");
        }
        for wider in [
            pattern(&[&["acme"]]),
            pattern(&[&["acme"], &["logs", "deploy"]]),
            pattern(&[&["acme", "other"], &["logs"]]),
        ] {
            assert!(!within(&wider, &logs), "{wider:?}");
        }
    }
}
