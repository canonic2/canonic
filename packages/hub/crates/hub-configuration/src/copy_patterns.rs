//! Pure validation and matching of `checkout.copy` path patterns.
//!
//! A pattern is a relative path of `/`-separated segments; `*` in a segment
//! matches any characters except `/`. Matching is case-sensitive.

/// Name prefix of the temporary path a copy is written to before it is renamed
/// into place.
pub const TEMPORARY_PREFIX: &str = ".hub-copy-";

/// Why a pattern is refused, or `None` when it is valid.
pub fn invalid(pattern: &str) -> Option<&'static str> {
    if pattern.is_empty() {
        return Some("is empty");
    }
    if pattern.starts_with('/') {
        return Some("must be relative to the checkout");
    }
    if pattern.ends_with('/') {
        return Some("must not end with /");
    }
    if pattern.chars().any(char::is_control) {
        return Some("must not contain control characters");
    }
    if pattern.contains(['?', '[', ']', '{', '}', '!', '\\']) {
        return Some("supports only * as a wildcard");
    }
    for segment in pattern.split('/') {
        match segment {
            "" => return Some("must not contain empty segments"),
            "." | ".." => return Some("must not contain . or .. segments"),
            // Case-insensitive volumes resolve metadata names regardless of case.
            _ if metadata(segment) => return Some("must not name .git, .gate or .hub"),
            _ if segment.contains("**") => return Some("must not use **"),
            _ => {}
        }
    }
    None
}

/// Whether a path segment names Git, Gate or Hub metadata, in any letter case.
#[must_use]
pub fn metadata(segment: &str) -> bool {
    [".git", ".gate", ".hub"]
        .iter()
        .any(|name| segment.eq_ignore_ascii_case(name))
}

/// Whether `path` is ignored according to `git ls-files --others --ignored
/// --directory`, which reports a wholly ignored folder once by its own name:
/// the path itself or one of its folders appears in `reported`.
#[must_use]
pub fn reported_ignored(reported: &std::collections::BTreeSet<String>, path: &str) -> bool {
    let mut current = path;
    loop {
        if reported.contains(current) {
            return true;
        }
        match current.rsplit_once('/') {
            Some((parent, _)) => current = parent,
            None => return false,
        }
    }
}

/// Whether one pattern segment matches one path segment.
#[must_use]
pub fn segment(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<_> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(index) => rest = &rest[index + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_accepts_plain_paths_and_segment_wildcards_only() {
        for valid in [
            "node_modules",
            "apps/*/node_modules",
            ".env",
            "hub.local.yml",
            ".gateway",
            "a*b/c",
        ] {
            assert_eq!(invalid(valid), None, "{valid}");
        }
        for (pattern, reason) in [
            ("", "is empty"),
            ("/node_modules", "must be relative to the checkout"),
            ("vendor/", "must not end with /"),
            ("apps//web", "must not contain empty segments"),
            ("../secrets", "must not contain . or .. segments"),
            ("./vendor", "must not contain . or .. segments"),
            ("apps/.git/hooks", "must not name .git, .gate or .hub"),
            (".hub", "must not name .git, .gate or .hub"),
            (".gate", "must not name .git, .gate or .hub"),
            ("apps/.gate/repos", "must not name .git, .gate or .hub"),
            // A case-insensitive volume resolves these to the real metadata.
            (".HUB/state", "must not name .git, .gate or .hub"),
            ("apps/.Git/hooks", "must not name .git, .gate or .hub"),
            ("apps/.GaTe/state", "must not name .git, .gate or .hub"),
            ("**/node_modules", "must not use **"),
            ("app?", "supports only * as a wildcard"),
            ("[ab]", "supports only * as a wildcard"),
            ("!keep", "supports only * as a wildcard"),
            ("a\nb", "must not contain control characters"),
        ] {
            assert_eq!(invalid(pattern), Some(reason), "{pattern:?}");
        }
    }

    #[test]
    fn segments_match_wildcards_within_one_path_part() {
        assert!(segment("*", "web"));
        assert!(segment("*", ""));
        assert!(segment("web*", "web-admin"));
        assert!(segment("*.env", "local.env"));
        assert!(segment("a*b*c", "aXbYc"));
        assert!(!segment("a*b*c", "aXbY"));
        assert!(!segment("ab*ba", "aba"));
        assert!(!segment("Node_modules", "node_modules"));
    }

    #[test]
    fn a_reported_ignored_folder_covers_the_paths_inside_it() {
        let reported = ["deps".to_owned(), ".env".to_owned()].into();
        assert!(reported_ignored(&reported, "deps/left"));
        assert!(reported_ignored(&reported, "deps/left/lib"));
        assert!(reported_ignored(&reported, ".env"));
        assert!(!reported_ignored(&reported, "depsy/left"));
        assert!(!reported_ignored(&reported, "src/deps"));
    }
}
