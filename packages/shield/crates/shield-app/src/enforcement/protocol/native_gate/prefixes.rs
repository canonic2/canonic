//! A Shield prefix may combine with other native Codex rules or match the
//! shell wrapper Codex checks when it cannot lower the submitted script.
use super::{Path, Value};
use crate::review::{
    integrations::{RetainedCodexPrefixes, prefix_rules_drifted},
    runtime::consumer::{NativeSource, codex_prefix_matches},
};

pub(super) fn check(
    value: &Value,
    owner: &Path,
    source: &NativeSource,
    retained: &RetainedCodexPrefixes,
    defer: bool,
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
    let operations = &analysis["operations"];
    let incomplete = analysis["coverage"] == "partial"
        || operations
            .as_array()
            .into_iter()
            .flatten()
            .any(|op| op["source_unit"] == 0 && op["request"]["executable"] == "[REDACTED]");
    let covered = retained.unverified
        || patterns().any(shell_launcher_prefix)
        || codex_prefix_matches(operations, |executable, arguments| {
            patterns().any(|pattern| matches_argv(pattern, executable, arguments))
        })
        .any(|part| part);
    // A simple unrelated executable is still unrelated when its operands
    // cannot be reconstructed. Other partial shapes may hide a covered part.
    let lone_executable = (analysis["structure"]["kind"] == "command")
        .then(|| analysis["structure"]["words"][0]["literal"].as_str())
        .flatten()
        .filter(|name| *name != "[REDACTED]");
    let possibly_covered = covered
        || incomplete
            && lone_executable
                .is_none_or(|name| patterns().any(|pattern| matches_executable(pattern, name)));
    // Codex omits the command's workdir from hook input, so covered commands
    // are decided in the reported session cwd like every other Codex request.
    if possibly_covered && (incomplete || defer) {
        return Err("codex-prefix-unverified");
    }
    Ok(covered)
}

fn matches_argv(pattern: &[Vec<String>], executable: &str, arguments: &[&str]) -> bool {
    pattern.len() <= arguments.len() + 1
        && matches_executable(pattern, executable)
        && pattern
            .iter()
            .skip(1)
            .zip(arguments)
            .all(|(position, argument)| position.iter().any(|token| token == argument))
}

fn matches_executable(pattern: &[Vec<String>], executable: &str) -> bool {
    let basename = Path::new(executable)
        .is_absolute()
        .then(|| Path::new(executable).file_name())
        .flatten();
    pattern.first().is_some_and(|position| {
        position.iter().any(|token| {
            token == executable
                || basename.is_some_and(|basename| basename == token.as_str())
                || crate::policy::rules::agent_outputs::home_executable_matches(token, executable)
        })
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
        assert!(matches_argv(&pattern, "gh", &["pr", "list", "--extra"]));
        #[cfg(unix)]
        assert!(matches_argv(&pattern, "/usr/local/bin/gh", &["pr", "list"]));
        assert!(!matches_argv(&pattern, "env", &["gh", "pr", "list"]));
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
