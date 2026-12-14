//! A Shield prefix may combine with other native Codex rules or match the
//! shell wrapper Codex checks when it cannot lower the submitted script.
use super::{Path, Value};
use crate::review::{
    integrations::{RetainedCodexPrefixes, prefix_rules_drifted},
    runtime::consumer::{NativeSource, codex_prefix_matches},
};

/// Whether a prefix may let Codex run the command outside its sandbox without
/// asking. Anything uncertain counts as covered.
pub(super) fn covered(
    value: &Value,
    owner: &Path,
    source: &NativeSource,
    retained: &RetainedCodexPrefixes,
) -> Result<bool, &'static str> {
    if prefix_rules_drifted(owner, source.codex_prefixes()) {
        return Err("codex-prefix-drift");
    }
    let declared = source.declared_codex_prefixes();
    let patterns = || {
        declared
            .iter()
            .map(|prefix| prefix.pattern.as_slice())
            .chain(retained.patterns.iter().map(Vec::as_slice))
    };
    if declared.is_empty() && retained.patterns.is_empty() && !retained.unverified {
        return Ok(false);
    }
    let analysis = &value["_shell_analysis"];
    let may_cover = |words: &[Option<&str>]| patterns().any(|pattern| may_match(pattern, words));
    // Codex omits the command's workdir from hook input, so covered commands
    // are decided in the reported session cwd like every other Codex request.
    Ok(retained.unverified
        || patterns().any(shell_launcher_prefix)
        || codex_prefix_matches(&analysis["operations"], |executable, arguments| {
            let words: Vec<_> = std::iter::once(executable)
                .chain(arguments.iter().copied())
                .map(known)
                .collect();
            may_cover(&words)
        })
        .any(|part| part)
        || incomplete(value) && submitted_may_match(&analysis["structure"], &may_cover))
}

/// Whether the analysis left out part of what the command does, so its
/// operations may not name every command Codex would run.
pub(super) fn incomplete(value: &Value) -> bool {
    value["_shell_analysis"]["coverage"] == "partial"
}

/// Checks the submitted commands themselves, through the lists and pipelines
/// Codex splits. Other syntax may hide a covered command.
fn submitted_may_match(node: &Value, matches: &dyn Fn(&[Option<&str>]) -> bool) -> bool {
    match node["kind"].as_str() {
        Some("command") => node["words"].as_array().is_none_or(|words| {
            let words: Vec<_> = words
                .iter()
                .skip_while(|word| word["raw"].as_str().is_some_and(crate::shell::assignment))
                .map(|word| word["literal"].as_str().and_then(known))
                .collect();
            matches(&words)
        }),
        Some("sequence") => node["children"].as_array().is_none_or(|children| {
            children
                .iter()
                .any(|child| submitted_may_match(child, matches))
        }),
        Some("binary") => ["left", "right"]
            .iter()
            .any(|side| submitted_may_match(&node[side], matches)),
        _ => true,
    }
}

/// Evidence hides all or part of a private word, whose value stays unknown here.
fn known(word: &str) -> Option<&str> {
    (!word.contains("[REDACTED]")).then_some(word)
}

/// Whether `words` start with the pattern. An unknown word may expand to any
/// number of words, so the rest of the pattern counts as matched.
fn may_match(pattern: &[Vec<String>], words: &[Option<&str>]) -> bool {
    let leading = words.iter().map_while(|word| *word);
    (pattern.len() <= words.len() || words.contains(&None))
        && pattern
            .iter()
            .zip(leading)
            .enumerate()
            .all(|(index, (position, word))| {
                if index == 0 {
                    matches_executable(position, word)
                } else {
                    position.iter().any(|token| token == word)
                }
            })
}

fn matches_executable(position: &[String], executable: &str) -> bool {
    let basename = Path::new(executable)
        .is_absolute()
        .then(|| Path::new(executable).file_name())
        .flatten();
    position.iter().any(|token| {
        token == executable
            || basename.is_some_and(|basename| basename == token.as_str())
            || crate::policy::rules::agent_outputs::home_executable_matches(token, executable)
    })
}

fn shell_launcher_prefix(pattern: &[Vec<String>]) -> bool {
    let Some((executables, tail)) = pattern.split_first() else {
        return false;
    };
    executables.iter().any(|name| {
        let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let covers = |flags: &[&str]| {
            tail.first().is_none_or(|options| {
                options
                    .iter()
                    .any(|option| flags.contains(&option.as_str()))
            })
        };
        match name {
            "sh" | "bash" | "zsh" => covers(&["-c", "-lc"]),
            "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => {
                covers(&["-Command", "-NoProfile"])
            }
            "cmd" | "cmd.exe" => covers(&["/c"]),
            _ => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_prefix_guard_accounts_for_native_basename_and_launcher_matches() {
        let pattern = vec![vec!["gh".into()], vec!["pr".into()], vec!["list".into()]];
        let matches = |words: &[&str]| {
            may_match(
                &pattern,
                &words.iter().copied().map(known).collect::<Vec<_>>(),
            )
        };
        assert!(matches(&["gh", "pr", "list", "--extra"]));
        #[cfg(unix)]
        assert!(matches(&["/usr/local/bin/gh", "pr", "list"]));
        assert!(!matches(&["env", "gh", "pr", "list"]));
        assert!(!matches(&["gh", "pr"]));
        // A hidden or expanding word leaves the rest of the pattern open.
        assert!(matches(&["gh", "[REDACTED]"]));
        assert!(matches(&["gh", "token=[REDACTED]"]));
        assert!(matches(&["[REDACTED]", "status"]));
        assert!(!matches(&["gh", "issue", "[REDACTED]"]));
        assert!(shell_launcher_prefix(&[
            vec!["/bin/bash".into()],
            vec!["-lc".into()]
        ]));
        assert!(!shell_launcher_prefix(&[
            vec!["bash".into()],
            vec!["--version".into()]
        ]));
        assert!(shell_launcher_prefix(&[vec!["bash".into()]]));
        assert!(!shell_launcher_prefix(&[vec!["git".into()]]));
    }
}
