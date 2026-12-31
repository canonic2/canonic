//! Known environment bindings at explicit process boundaries; no ambient reads.

use super::{Dialect, Error, State, assignment, structure::Word, wrapper_offset};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Saved {
    value: Option<super::provenance::Binding>,
    exported: bool,
}

pub(super) fn retained_bytes(saved: &Saved) -> usize {
    saved
        .value
        .as_ref()
        .map_or(0, super::provenance::Binding::len)
        + 32
}

pub(super) fn unknown_builtin(name: &str) -> bool {
    matches!(
        name,
        "typeset"
            | "let"
            | "getopts"
            | "mapfile"
            | "readarray"
            | "enable"
            | "shopt"
            | "hash"
            | "bind"
            | "ulimit"
            | "umask"
            | "dirs"
            | "history"
            | "fc"
            | "logout"
            | "compgen"
            | "complete"
            | "compopt"
            | "fg"
            | "bg"
            | "disown"
            | "suspend"
    )
}

pub(super) fn dynamic_variable(name: &str) -> bool {
    matches!(
        name,
        "RANDOM"
            | "SRANDOM"
            | "SECONDS"
            | "EPOCHSECONDS"
            | "EPOCHREALTIME"
            | "LINENO"
            | "BASHPID"
            | "BASH_SUBSHELL"
            | "BASH_COMMAND"
            | "BASH_MONOSECONDS"
            | "UID"
            | "EUID"
            | "PPID"
            | "GROUPS"
            | "BASH_ALIASES"
            | "BASH_CMDS"
            | "BASH_REMATCH"
            | "BASH_ARGC"
            | "BASH_ARGV"
            | "FUNCNAME"
            | "BASH_LINENO"
            | "BASH_SOURCE"
            | "PIPESTATUS"
            | "_"
            | "SHLVL"
            | "BASH_VERSION"
            | "BASH_VERSINFO"
            | "BASHOPTS"
            | "SHELLOPTS"
    )
}

/// What binding a variable can change besides the shell's own later words,
/// from the least to the most.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Reach {
    /// Nothing else: launched programs do not inherit it.
    Shell,
    /// The host did not say whether the name is exported.
    Unknown,
    /// Launched programs inherit it, or it changes how the shell works.
    Programs,
}

/// Names that configure the shell itself, are tied to a setting in zsh, or are
/// commonly exported in lowercase for clients to read.
pub(super) fn shell_setting(name: &str) -> bool {
    name.starts_with("BASH_")
        || name.starts_with("LC_")
        || matches!(
            name,
            "IFS"
                | "PWD"
                | "OLDPWD"
                | "CDPATH"
                | "FPATH"
                | "MANPATH"
                | "MODULE_PATH"
                | "GLOBIGNORE"
                | "GLOBSORT"
                | "EXECIGNORE"
                | "POSIXLY_CORRECT"
                | "LANG"
                | "LANGUAGE"
                | "OPTIND"
                | "NULLCMD"
                | "READNULLCMD"
                | "PROMPT_COMMAND"
                | "TMPPREFIX"
                | "STTY"
                | "http_proxy"
                | "https_proxy"
                | "all_proxy"
                | "no_proxy"
                | "ftp_proxy"
                | "path"
                | "cdpath"
                | "fpath"
                | "manpath"
                | "module_path"
                | "argv"
                | "dirstack"
        )
}

pub(super) fn loop_value(name: &str, value: Option<String>, state: &mut State) {
    state.assigned.remove(name);
    if let Some(value) = value.filter(|_| !dynamic_variable(name)) {
        state.variables.insert(name.into(), value.into());
    } else {
        state.variables.remove(name);
    }
}

pub(super) fn script_interpreter(name: &str) -> bool {
    matches!(
        name,
        "python" | "node" | "nodejs" | "deno" | "bun" | "ruby" | "perl" | "lua" | "tclsh"
    ) || ["python", "pypy", "lua", "tclsh", "ruby", "perl"]
        .iter()
        .any(|prefix| {
            name.strip_prefix(prefix).is_some_and(|suffix| {
                let suffix = suffix.strip_suffix('t').unwrap_or(suffix);
                suffix.as_bytes().first().is_some_and(u8::is_ascii_digit)
                    && suffix.split('.').all(|part| {
                        !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                    })
            })
        })
}

/// Whether `executable` and `arguments` run code that may import or source
/// other files written earlier in the same request.
pub(super) fn loads_files(executable: &str, arguments: &[&str]) -> bool {
    let name = executable.rsplit('/').next().unwrap_or_default();
    script_interpreter(name)
        || (crate::location::is_shell_name(name)
            && crate::location::shell_check_file(executable, arguments).is_none())
}

/// Whether `executable` and `arguments` supply an inline program directly via
/// a recognized interpreter/shell inline-code flag (such as `python3 -c`,
/// `node -e`/`-p`, `bun -e`/`-p`, `deno eval`, `ruby -e`, `perl -e`/`-E`,
/// `lua -e`, or `sh`/`bash`/`zsh -c`), without preload/file-loading options,
/// script files or standard input.
pub(super) fn inline_code_invocation(executable: &str, arguments: &[&str]) -> bool {
    let name = executable.rsplit('/').next().unwrap_or_default();
    match name {
        "node" | "nodejs" => node_inline_code(arguments, false),
        "bun" => node_inline_code(arguments, true),
        "deno" => deno_inline_code(arguments),
        "sh" | "bash" | "zsh" => shell_inline_code(name, arguments),
        _ if script_interpreter(name)
            && (name.starts_with("python") || name.starts_with("pypy")) =>
        {
            python_inline_code(arguments)
        }
        _ if script_interpreter(name) && name.starts_with("ruby") => ruby_inline_code(arguments),
        _ if script_interpreter(name) && name.starts_with("perl") => perl_inline_code(arguments),
        _ if script_interpreter(name) && name.starts_with("lua") => lua_inline_code(arguments),
        _ => false,
    }
}

fn python_inline_code(arguments: &[&str]) -> bool {
    let mut at = 0;
    while let Some(&arg) = arguments.get(at) {
        if !arg.starts_with('-') || arg == "-" || arg == "--" || arg.starts_with("--") {
            return false;
        }
        let cluster = &arg[1..];
        for (index, flag) in cluster.char_indices() {
            match flag {
                'c' => {
                    let has_attached = index + 1 < cluster.len();
                    return has_attached || arguments.get(at + 1).is_some();
                }
                'u' | 'B' | 'I' | 'S' | 'E' | 's' | 'O' | 'q' | 'v' | 'b' | 'd' | 'P' => {}
                _ => return false,
            }
        }
        at += 1;
    }
    false
}

fn node_inline_code(arguments: &[&str], bun: bool) -> bool {
    let mut at = 0;
    let mut saw_inline = false;
    while let Some(&arg) = arguments.get(at) {
        if arg == "--" {
            return saw_inline;
        }
        if arg == "-" || !arg.starts_with('-') {
            return saw_inline;
        }
        if arg.starts_with("--") {
            if matches!(arg, "--eval" | "--print") {
                if arguments.get(at + 1).is_none() {
                    return false;
                }
                saw_inline = true;
                at += 2;
                continue;
            }
            if arg.starts_with("--eval=") || arg.starts_with("--print=") {
                saw_inline = true;
                at += 1;
                continue;
            }
            if !bun
                && matches!(
                    arg,
                    "--no-warnings"
                        | "--no-deprecation"
                        | "--input-type=module"
                        | "--input-type=commonjs"
                        | "--experimental-strip-types"
                        | "--no-experimental-strip-types"
                )
            {
                at += 1;
                continue;
            }
            return false;
        }
        let cluster = &arg[1..];
        if cluster.is_empty() {
            return false;
        }
        let mut needs_value = false;
        for flag in cluster.chars() {
            match flag {
                'e' | 'p' => {
                    saw_inline = true;
                    needs_value = true;
                }
                _ => return false,
            }
        }
        if needs_value {
            if arguments.get(at + 1).is_none() {
                return false;
            }
            at += 2;
        } else {
            at += 1;
        }
    }
    saw_inline
}

fn deno_inline_code(arguments: &[&str]) -> bool {
    if arguments.first() != Some(&"eval") {
        return false;
    }
    let mut at = 1;
    let mut separated = false;
    while let Some(&arg) = arguments.get(at) {
        if arg == "--" {
            at += 1;
            separated = true;
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        if matches!(
            arg,
            "-q" | "--quiet" | "--no-check" | "--ext=ts" | "--ext=js" | "--ext=tsx" | "--ext=jsx"
        ) {
            at += 1;
            continue;
        }
        return false;
    }
    arguments.get(at).is_some_and(|code| {
        !code.is_empty()
            && !crate::location::stdin_path(code)
            && (separated || !code.starts_with('-'))
    })
}

fn ruby_inline_code(arguments: &[&str]) -> bool {
    let mut at = 0;
    let mut saw_inline = false;
    while let Some(&arg) = arguments.get(at) {
        if arg == "--" || arg == "-" || !arg.starts_with('-') {
            return saw_inline;
        }
        if arg.starts_with("--") {
            return false;
        }
        let cluster = &arg[1..];
        let mut consumed_next = false;
        for (index, flag) in cluster.char_indices() {
            match flag {
                'e' => {
                    saw_inline = true;
                    let has_attached = index + 1 < cluster.len();
                    if !has_attached {
                        if arguments.get(at + 1).is_none() {
                            return false;
                        }
                        consumed_next = true;
                    }
                    break;
                }
                'w' | 'v' | 'n' | 'p' | 'a' | 'l' | 's' => {}
                _ => return false,
            }
        }
        at += 1 + usize::from(consumed_next);
    }
    saw_inline
}

fn perl_inline_code(arguments: &[&str]) -> bool {
    let mut at = 0;
    let mut saw_inline = false;
    while let Some(&arg) = arguments.get(at) {
        if arg == "--" || arg == "-" || !arg.starts_with('-') {
            return saw_inline;
        }
        if arg.starts_with("--") {
            return false;
        }
        let cluster = &arg[1..];
        let mut consumed_next = false;
        for (index, flag) in cluster.char_indices() {
            match flag {
                'e' | 'E' => {
                    saw_inline = true;
                    let has_attached = index + 1 < cluster.len();
                    if !has_attached {
                        if arguments.get(at + 1).is_none() {
                            return false;
                        }
                        consumed_next = true;
                    }
                    break;
                }
                'w' | 'W' | 'n' | 'p' | 'a' | 'l' | 's' | 'T' => {}
                _ => return false,
            }
        }
        at += 1 + usize::from(consumed_next);
    }
    saw_inline
}

fn lua_inline_code(arguments: &[&str]) -> bool {
    let mut at = 0;
    let mut saw_inline = false;
    while let Some(&arg) = arguments.get(at) {
        if !arg.starts_with('-') || arg == "-" || arg == "--" || arg.starts_with("--") {
            // Lua executes any trailing script operand alongside `-e`.
            return false;
        }
        if arg == "-e" {
            if arguments.get(at + 1).is_none() {
                return false;
            }
            saw_inline = true;
            at += 2;
        } else if arg.starts_with("-e") && arg.len() > 2 {
            saw_inline = true;
            at += 1;
        } else {
            return false;
        }
    }
    saw_inline
}

fn shell_inline_code(name: &str, arguments: &[&str]) -> bool {
    let bash = name == "bash";
    let zsh = name == "zsh";
    let mut at = 0;
    let mut command = false;
    if bash {
        while let Some(&option) = arguments.get(at) {
            match option {
                "--norc" | "--noprofile" | "--posix" | "--verbose" => at += 1,
                _ => break,
            }
        }
    }
    while let Some(&option) = arguments.get(at) {
        if option == "--" {
            at += 1;
            break;
        }
        if option == "-" || !option.starts_with(['-', '+']) {
            break;
        }
        if option.starts_with('+') {
            return false;
        }
        if option.starts_with("--") {
            if zsh && matches!(option, "--no-rcs" | "--no-globalrcs" | "--verbose") {
                at += 1;
                continue;
            }
            return false;
        }
        let cluster = &option[1..];
        let mut take_option_name = false;
        for (index, flag) in cluster.char_indices() {
            let last = index + flag.len_utf8() == cluster.len();
            match flag {
                'c' => command = true,
                'e' | 'u' | 'v' | 'x' | 'f' | 'C' => {}
                'o' if last => take_option_name = true,
                _ => return false,
            }
        }
        if take_option_name {
            match arguments.get(at + 1).copied() {
                Some("errexit" | "nounset" | "verbose" | "xtrace" | "noglob" | "noclobber") => {}
                Some("pipefail" | "posix") if bash => {}
                _ => return false,
            }
            at += 2;
        } else {
            at += 1;
        }
    }
    command && arguments.get(at).is_some()
}

pub(super) fn printf_mutates(words: &[String]) -> bool {
    words.first().is_some_and(|name| name == "printf")
        && (words.get(1).is_some_and(|arg| arg.starts_with("-v"))
            || words[1..].iter().any(|arg| format_assignment(arg)))
}

fn format_assignment(format: &str) -> bool {
    let mut chars = format.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            continue;
        }
        let Some(mut conversion) = chars.next() else {
            break;
        };
        if conversion == '%' {
            continue;
        }
        while conversion.is_ascii_digit() || "#0- +'.*hlLjzt".contains(conversion) {
            let Some(next) = chars.next() else {
                return false;
            };
            conversion = next;
        }
        if conversion == 'n' {
            return true;
        }
    }
    false
}

pub(super) fn local_declaration(words: &[String], state: &mut State) -> bool {
    if words.first().is_none_or(|word| word != "local")
        || !words[1..].iter().all(|word| assignment(word))
    {
        return false;
    }
    let Some(frame) = state.locals.last_mut() else {
        return false;
    };
    for word in &words[1..] {
        if let Some((name, value)) = word.split_once('=') {
            frame.entry(name.into()).or_insert_with(|| Saved {
                value: state.variables.get(name).cloned(),
                exported: state.exported.contains(name),
            });
            if dynamic_variable(name) {
                state.variables.remove(name);
            } else {
                state.variables.insert(name.into(), value.into());
            }
        }
    }
    state.environment_unknown = true;
    true
}

pub(super) fn restore_locals(state: &mut State) {
    for (name, saved) in state.locals.pop().unwrap_or_default() {
        if let Some(value) = saved.value {
            state.variables.insert(name.clone(), value);
        } else {
            state.variables.remove(&name);
        }
        if saved.exported {
            state.exported.insert(name);
        } else {
            state.exported.remove(&name);
        }
    }
}

pub(super) fn restore_prefix(words: &[Word], original: &State, launch: &mut State) {
    for word in words {
        if let Some((name, _)) = word.raw.split_once('=') {
            if let Some(value) = original.variables.get(name) {
                launch.variables.insert(name.into(), value.clone());
            } else {
                launch.variables.remove(name);
            }
            if original.exported.contains(name) {
                launch.exported.insert(name.into());
            } else {
                launch.exported.remove(name);
            }
        }
    }
}

pub(super) fn assignments(
    words: &[Word],
    state: &mut State,
    dialect: Dialect,
    export: bool,
) -> Result<usize, Error> {
    let mut count = 0;
    for word in words.iter().take_while(|word| assignment(&word.raw)) {
        count += 1;
        if let Some((name, raw)) = word.raw.split_once('=')
            && !dynamic_variable(name)
            && let Some(job) = super::provenance::reference(raw, state)
        {
            state
                .variables
                .insert(name.into(), super::provenance::Binding::BackgroundJob(job));
            if export {
                state.exported.insert(name.into());
            }
            continue;
        }
        if let Some((name, value)) = super::expansion::assignment_word(word, state, dialect)?
            .as_deref()
            .and_then(|value| value.split_once('='))
        {
            if dynamic_variable(name) {
                state.variables.remove(name);
            } else {
                state.variables.insert(name.into(), value.into());
            }
            if export {
                state.exported.insert(name.into());
            }
        } else if let Some((name, _)) = word.raw.split_once('=') {
            state.variables.remove(name);
        }
    }
    Ok(count)
}

pub(super) fn stdin_environment(
    mut words: &[Word],
    state: &mut State,
    dialect: Dialect,
) -> Result<(), Error> {
    for _ in 0..32 {
        let prefix = assignments(words, state, dialect, true)?;
        words = &words[prefix..];
        let Some(wrapper) = wrapper_offset(words) else {
            break;
        };
        wrapper_environment(&words[..wrapper.offset], state);
        words = &words[wrapper.offset..];
    }
    state
        .variables
        .retain(|name, _| state.exported.contains(name) && !dynamic_variable(name));
    // Shells set IFS to its default on startup rather than inheriting it.
    state
        .variables
        .insert("IFS".into(), super::expansion::DEFAULT_IFS.into());
    state.brace_expansion = super::state::BraceExpansion::On;
    Ok(())
}

pub(super) fn wrapper_environment(words: &[Word], state: &mut State) {
    let Some(name) = words.first().and_then(|word| word.literal.as_deref()) else {
        return;
    };
    let name = match name {
        "/usr/bin/env" => "env",
        "/usr/bin/sudo" => "sudo",
        value => value,
    };
    if name == "sudo" {
        // Sudo's policy determines which environment values are retained with -E.
        state.variables.clear();
        state.exported.clear();
        return;
    }
    let mut at = 1;
    while at < words.len() {
        let Some(value) = words[at].literal.as_deref() else {
            state.variables.clear();
            state.exported.clear();
            return;
        };
        if (name == "env" && matches!(value, "-i" | "--ignore-environment"))
            || (name == "exec" && value == "-c")
        {
            state.variables.clear();
            state.exported.clear();
        } else if name == "env" && matches!(value, "-u" | "--unset") {
            at += 1;
            if let Some(name) = words.get(at).and_then(|word| word.literal.as_deref()) {
                state.variables.remove(name);
                state.exported.remove(name);
            }
        } else if (name == "env" && matches!(value, "-C" | "--chdir"))
            || (name == "exec" && value == "-a")
        {
            at += 1;
        } else if name == "env" {
            if let Some(name) = value.strip_prefix("--unset=") {
                state.variables.remove(name);
                state.exported.remove(name);
            } else if assignment(value)
                && let Some((name, value)) = value.split_once('=')
            {
                state.variables.insert(name.into(), value.into());
                state.exported.insert(name.into());
            }
        }
        at += 1;
    }
}
