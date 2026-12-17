//! Unquoted words that the shell expands as pathnames before a command runs.

use super::structure::Word;
use std::collections::BTreeMap;

/// The word's pattern when it is plain unquoted text with a wildcard and no
/// other expansion, so pathname expansion alone decides its arguments.
pub(super) fn pattern(word: &Word) -> Option<&str> {
    let raw = &word.raw;
    (word.literal.is_none()
        && matches!(word.fragments.as_slice(), [fragment] if fragment.kind == "unquoted")
        && raw.len() <= 4096
        && raw.contains(['*', '?', '['])
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !b"$`\"'\\(){}<>|&;~".contains(&byte)))
    .then_some(raw)
}

/// Whether the reported environment keeps Bash's default pathname expansion.
/// An unreported environment is taken to keep it.
pub(super) fn default_settings(
    environment: Option<&BTreeMap<String, String>>,
    pattern: &str,
) -> bool {
    let Some(environment) = environment else {
        return true;
    };
    let set = |name: &str| environment.get(name).is_some_and(|value| !value.is_empty());
    let option = |name: &str, options: &[&str]| {
        environment
            .get(name)
            .is_some_and(|value| value.split(':').any(|option| options.contains(&option)))
    };
    !(["BASH_ENV", "GLOBIGNORE", "GLOBSORT"]
        .iter()
        .any(|name| set(name))
        || option("SHELLOPTS", &["noglob"])
        || option(
            "BASHOPTS",
            &["failglob", "nullglob", "nocaseglob", "dotglob"],
        )
        || pattern.contains("**") && option("BASHOPTS", &["globstar"]))
}
