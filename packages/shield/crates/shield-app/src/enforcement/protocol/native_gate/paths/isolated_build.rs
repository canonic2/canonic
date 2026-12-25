//! Narrow isolation checks for running a project's local Shield build against
//! a throwaway temporary project and temporary HOME. Never authorizes execution:
//! ordinary policy and pinned session grants still decide the command.
use super::{
    Guard, OperatorContext, Path, Value, absolute, resolve_existing, same_contents, submitted_path,
    temporary_outside_project, within,
};
use std::ffi::OsString;

const ISOLATED_ENV_VARS: &[&str] = &[
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "SHIELD_DEBUG_LOG_DIR",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "COPILOT_HOME",
    "GEMINI_CLI_HOME",
];

/// Explicit environment mutations applied to a single command launch.
#[derive(Clone, Default)]
pub(super) struct EnvState {
    pub(super) pairs: Vec<(String, String)>,
    pub(super) cleared: bool,
    pub(super) unset: Vec<String>,
}

/// Launch-specific context carried from an analyzed shell operation.
pub(super) struct Launch<'a> {
    pub(super) cwd_known: bool,
    pub(super) operation: Option<&'a Value>,
    pub(super) env_override: Option<EnvState>,
}

impl Launch<'_> {
    pub(super) fn resolve_env(&self, root: &Value) -> Option<EnvState> {
        if let Some(env) = &self.env_override {
            return Some(env.clone());
        }
        let Some(operation) = self.operation else {
            return Some(EnvState::default());
        };
        let Some(operations) = root["operations"].as_array() else {
            return Some(EnvState::default());
        };
        let mut state = crate::shell::literal_command_assignments(operations, operation, true)
            .map(|pairs| EnvState {
                pairs: pairs
                    .into_iter()
                    .map(|(name, value)| (name.to_owned(), value.to_owned()))
                    .collect(),
                cleared: false,
                unset: Vec::new(),
            })?;
        // When shell analysis unwraps an `env` launcher into a child operation,
        // apply the enclosing `env` wrapper's `-i`/`-u`/assignments too.
        if let Some(unit) = operation["source_unit"].as_u64()
            && let (Some(op_start), Some(op_end)) = (
                operation["span"]["start"].as_u64(),
                operation["span"]["end"].as_u64(),
            )
            && !is_env_executable(operation["request"]["executable"].as_str())
        {
            for outer in operations {
                if outer["source_unit"].as_u64() != Some(unit)
                    || !is_env_executable(outer["request"]["executable"].as_str())
                {
                    continue;
                }
                let (Some(start), Some(end)) = (
                    outer["span"]["start"].as_u64(),
                    outer["span"]["end"].as_u64(),
                ) else {
                    continue;
                };
                if start <= op_start && end >= op_end {
                    let args = outer["request"]["arguments"].as_array()?;
                    let mut words = Vec::with_capacity(args.len() + 1);
                    words.push("env");
                    for arg in args {
                        words.push(arg.as_str()?);
                    }
                    let offset = crate::shell::literal_launcher_offset(&words)?;
                    state = apply_env_words(&state, &words[1..offset])?;
                }
            }
        }
        Some(state)
    }
}

fn is_env_executable(executable: Option<&str>) -> bool {
    executable.is_some_and(|exe| {
        std::path::Path::new(exe)
            .file_name()
            .is_some_and(|name| super::native_name(name, std::ffi::OsStr::new("env")))
    })
}

/// Whether a Shield invocation targets only verified temporary folders with a
/// local build inside the enrolled project, separate from the enforcing binary.
pub(super) fn allowed(
    program: &str,
    arguments: &[&str],
    cwd: &Path,
    context: &OperatorContext<'_>,
    launch: &Launch<'_>,
) -> bool {
    if !context.plain || Path::new(program).components().count() <= 1 {
        return false;
    }
    if !launch.cwd_known && !Path::new(program).is_absolute() {
        return false;
    }
    let Some(reads) = context.guard.project_reads else {
        return false;
    };
    let Ok(exe) = submitted_path(program, cwd).canonicalize() else {
        return false;
    };
    if !exe.is_file() || !within(&exe, &resolve_existing(reads.root)) {
        return false;
    }
    if !std::env::current_exe()
        .and_then(|current| same_contents(&exe, &current))
        .is_ok_and(|same| !same)
    {
        return false;
    }
    let Some(env) = launch.resolve_env(context.root) else {
        return false;
    };
    if !env.cleared && has_shell_env_mutation(context.root, launch.operation) {
        return false;
    }
    isolated_environment(&env, cwd, launch.cwd_known, context)
        && isolated_arguments(arguments, cwd, launch.cwd_known, context.guard)
}

/// Reject earlier shell-level environment mutations (such as `export XDG_*`)
/// when the command did not clear the inherited environment with `env -i`.
fn has_shell_env_mutation(root: &Value, target: Option<&Value>) -> bool {
    let Some(operations) = root["operations"].as_array() else {
        return false;
    };
    let target_unit = target.and_then(|op| op["source_unit"].as_u64());
    let target_span =
        target.and_then(|op| Some((op["span"]["start"].as_u64()?, op["span"]["end"].as_u64()?)));
    operations.iter().any(|operation| {
        if let (Some(unit), Some((t_start, t_end))) = (target_unit, target_span)
            && operation["source_unit"].as_u64() == Some(unit)
            && let (Some(start), Some(end)) = (
                operation["span"]["start"].as_u64(),
                operation["span"]["end"].as_u64(),
            )
            && ((start >= t_start && end <= t_end) || (t_start >= start && t_end <= end))
            && matches!(
                operation["coverage"].as_str(),
                Some(
                    "code-environment"
                        | "literal-command-environment"
                        | "checked-command-environment"
                )
            )
        {
            return false;
        }
        matches!(
            operation["request"]["executable"].as_str(),
            None | Some("export" | "declare" | "typeset" | "local" | "setenv")
        )
    })
}

/// Applies `env`'s leading options and assignments on top of `base`.
/// `words` is the prefix already accepted by `literal_launcher_offset`.
/// Returns `None` if an option changes directory or cannot be modeled.
pub(super) fn apply_env_words(base: &EnvState, words: &[&str]) -> Option<EnvState> {
    let mut state = base.clone();
    let mut iter = words.iter().copied();
    while let Some(word) = iter.next() {
        if word == "--" {
            for assignment in iter {
                let (name, value) = assignment.split_once('=')?;
                assign_var(&mut state, name, value);
            }
            break;
        }
        if matches!(word, "-i" | "--ignore-environment") {
            state.pairs.clear();
            state.unset.clear();
            state.cleared = true;
            continue;
        }
        if matches!(word, "-u" | "--unset") {
            let name = iter.next()?;
            unset_var(&mut state, name);
            continue;
        }
        if let Some(name) = word.strip_prefix("--unset=") {
            unset_var(&mut state, name);
            continue;
        }
        if word.starts_with('-') {
            return None;
        }
        let (name, value) = word.split_once('=')?;
        assign_var(&mut state, name, value);
    }
    Some(state)
}

fn same_var(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

fn assign_var(state: &mut EnvState, name: &str, value: &str) {
    state.unset.retain(|entry| !same_var(entry, name));
    state.pairs.push((name.to_owned(), value.to_owned()));
}

fn unset_var(state: &mut EnvState, name: &str) {
    state.pairs.retain(|(key, _)| !same_var(key, name));
    if !state.unset.iter().any(|entry| same_var(entry, name)) {
        state.unset.push(name.to_owned());
    }
}

fn effective_var<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .rev()
        .find(|(key, _)| same_var(key, name))
        .map(|(_, value)| value.as_str())
}

fn isolated_path(raw: &str, base: &Path, base_known: bool, guard: Guard<'_>) -> bool {
    !raw.is_empty()
        && (base_known || Path::new(raw).is_absolute())
        && temporary_outside_project(&submitted_path(raw, base), guard)
        && temporary_outside_project(&absolute(raw, base), guard)
}

fn inherited_value(context: &OperatorContext<'_>, name: &str) -> Option<OsString> {
    match context.inherited_env {
        Some(lookup) => lookup(name),
        None => std::env::var_os(name),
    }
}

fn isolated_environment(
    env: &EnvState,
    cwd: &Path,
    cwd_known: bool,
    context: &OperatorContext<'_>,
) -> bool {
    #[cfg(windows)]
    let required = ["LOCALAPPDATA", "USERPROFILE"];
    #[cfg(not(windows))]
    let required = ["HOME"];
    for name in required {
        let Some(value) = effective_var(&env.pairs, name) else {
            return false;
        };
        if !isolated_path(value, cwd, cwd_known, context.guard) {
            return false;
        }
    }
    for name in ISOLATED_ENV_VARS {
        if let Some(value) = effective_var(&env.pairs, name) {
            if !value.is_empty() && !isolated_path(value, cwd, cwd_known, context.guard) {
                return false;
            }
        } else if !env.cleared
            && !env.unset.iter().any(|entry| same_var(entry, name))
            && let Some(inherited) = inherited_value(context, name).filter(|v| !v.is_empty())
        {
            let Some(value) = inherited.to_str() else {
                return false;
            };
            if !isolated_path(value, cwd, cwd_known, context.guard) {
                return false;
            }
        }
    }
    true
}

fn isolated_arguments(arguments: &[&str], cwd: &Path, cwd_known: bool, guard: Guard<'_>) -> bool {
    let mut projects = Vec::new();
    let mut configs = Vec::new();
    let mut positionals = Vec::new();
    let mut iter = arguments.iter().copied();
    while let Some(word) = iter.next() {
        if word == "--" {
            break;
        }
        let (name, inline) = word
            .split_once('=')
            .map_or((word, None), |(name, value)| (name, Some(value)));
        match name {
            "--publish-installation" | "--implementation-worker" | "--implementation-parent" => {
                return false;
            }
            "--project" | "--config" | "--cache-dir" | "--debug-log-dir" => {
                let Some(value) = inline.or_else(|| iter.next()) else {
                    return false;
                };
                match name {
                    "--project" => projects.push(value),
                    "--config" => configs.push(value),
                    _ if !isolated_path(value, cwd, cwd_known, guard) => return false,
                    _ => {}
                }
            }
            _ if !word.starts_with('-') && positionals.len() < 2 => {
                positionals.push(word);
            }
            _ => {}
        }
    }
    // Never exempt checked command execution, whose forwarded argv after `--`
    // is not inspected here.
    if positionals.as_slice() == ["__internal", "run"] {
        return false;
    }
    let project_base = if let Some(&last_project) = projects.last() {
        if !projects
            .iter()
            .all(|value| isolated_path(value, cwd, cwd_known, guard))
        {
            return false;
        }
        absolute(last_project, cwd)
    } else if cwd_known && temporary_outside_project(cwd, guard) {
        cwd.to_path_buf()
    } else {
        return false;
    };
    let config_uses_project = positionals.first().copied() == Some("__internal")
        || positionals.as_slice() == ["mcp", "serve"];
    let (config_base, config_base_known) = if config_uses_project {
        (project_base.as_path(), true)
    } else {
        (cwd, cwd_known)
    };
    configs
        .iter()
        .all(|value| isolated_path(value, config_base, config_base_known, guard))
}
