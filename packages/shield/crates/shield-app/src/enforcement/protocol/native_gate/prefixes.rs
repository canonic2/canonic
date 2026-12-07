//! A Shield prefix may combine with other native Codex rules or match the
//! shell wrapper Codex checks when it cannot lower the submitted script.
use super::{NativeContext, Path, Value};
use crate::review::{
    integrations::{RetainedCodexPrefixes, prefix_rules_drifted},
    runtime::consumer::{NativeSource, codex_prefix_matches},
};
use serde::Deserialize as _;

pub(super) fn check(
    native: NativeContext<'_>,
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
    if possibly_covered
        && (incomplete
            || defer
            || !native.context_complete && !known_repository_list(analysis, source))
    {
        return Err("codex-prefix-unverified");
    }
    Ok(covered)
}

/// The explicit remote repository and read-only list options resolve without
/// an execution cwd. The policy proof also checks rules that could match in
/// another directory. See the native hook's current cwd contract.
fn known_repository_list(analysis: &Value, source: &NativeSource) -> bool {
    if analysis["coverage"] != "single-literal-invocation"
        || !analysis["structure"]["redirections"]
            .as_array()
            .is_some_and(Vec::is_empty)
        || analysis["operations"]
            .as_array()
            .is_none_or(|ops| ops.len() != 1)
    {
        return false;
    }
    let Some(command) = analysis["source"].as_str() else {
        return false;
    };
    let Ok(request) = crate::policy::Request::deserialize(&analysis["operations"][0]["request"])
    else {
        return false;
    };
    let arguments: Vec<_> = request.arguments.iter().map(String::as_str).collect();
    request.executable == "gh"
        && github_list_has_repository(&arguments)
        && source.shell_policy_is_argv_only(&request, command)
}

fn github_list_has_repository(arguments: &[&str]) -> bool {
    let ["pr" | "issue", "list", options @ ..] = arguments else {
        return false;
    };
    let mut options = options;
    let mut named = false;
    while let [option, rest @ ..] = options {
        let (name, inline) = option
            .split_once('=')
            .map_or((*option, None), |(name, value)| (name, Some(value)));
        let (value, rest) = match inline {
            Some(value) => (value, rest),
            None => match rest.split_first() {
                Some((value, tail)) => (*value, tail),
                None => return false,
            },
        };
        match name {
            "-R" | "--repo" if !named && repository_name(value) => named = true,
            "-L" | "--limit" | "--json" | "--state" | "--author" | "--assignee" | "--label"
            | "--search" | "--base" | "--head" | "--app"
                if !value.is_empty() && !value.starts_with('-') => {}
            _ => return false,
        }
        options = rest;
    }
    named
}

fn repository_name(value: &str) -> bool {
    value.split_once('/').is_some_and(|(owner, repository)| {
        [owner, repository].into_iter().all(|name| {
            !matches!(name, "" | "." | "..")
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
    })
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
    let [executables, options, ..] = pattern else {
        return false;
    };
    executables.iter().any(|name| {
        let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
        options.iter().any(|option| match name {
            "sh" | "bash" | "zsh" => matches!(option.as_str(), "-c" | "-lc"),
            "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => {
                matches!(option.as_str(), "-Command" | "-NoProfile")
            }
            "cmd" | "cmd.exe" => option == "/c",
            _ => false,
        })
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
    }
}
