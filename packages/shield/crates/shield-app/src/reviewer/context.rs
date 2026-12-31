//! Bounded, read-root-checked context gathering for script pre-evaluation.
//!
//! Shield inspects referenced script files on disk only when they resolve to
//! regular files strictly inside approved read roots and outside protected
//! Shield state, agent configuration homes, and `deny_read` exclusions.
use super::Request;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_COMMAND_BYTES: usize = 16 * 1024;
const MAX_FILE_BYTES: usize = 32 * 1024;
const MAX_TOTAL_FILE_BYTES: usize = 64 * 1024;
const MAX_FILES: usize = 4;

/// Context passed to the reviewer prompt.
#[derive(Clone, Debug)]
pub(crate) struct ReviewContext {
    pub(crate) project_root: String,
    pub(crate) cwd: String,
    pub(crate) command: String,
    pub(crate) command_truncated: bool,
    pub(crate) invocations: Vec<InvocationContext>,
    pub(crate) files: Vec<ScriptFile>,
}

/// One `agent_review`-matched invocation inside the shell command.
#[derive(Clone, Debug)]
pub(crate) struct InvocationContext {
    pub(crate) executable: String,
    pub(crate) arguments: Vec<String>,
    pub(crate) cwd: String,
    pub(crate) rule_ids: Vec<String>,
}

/// Referenced script file inspection result.
#[derive(Clone, Debug)]
pub(crate) struct ScriptFile {
    pub(crate) submitted_path: String,
    pub(crate) display_path: String,
    pub(crate) status: FileStatus,
}

#[derive(Clone, Debug)]
pub(crate) enum FileStatus {
    Read { content: String, truncated: bool },
    Skipped(String),
}

/// Gather the command, matched invocations, and bounded contents of referenced
/// script files within approved read roots.
pub(crate) fn gather(request: &Request<'_>) -> ReviewContext {
    let (command, command_truncated) = truncate_utf8(request.shell_source, MAX_COMMAND_BYTES);
    let invocations = extract_invocations(request.shell_analysis, request.cwd);
    let read_roots = approved_read_roots(request);
    let excluded_roots = excluded_read_roots(request);
    let mut files = Vec::new();
    let mut seen = BTreeSet::new();
    let mut remaining = MAX_TOTAL_FILE_BYTES;
    for invocation in &invocations {
        if files.len() >= MAX_FILES {
            break;
        }
        let Some(candidate) = script_file_operand(&invocation.executable, &invocation.arguments)
        else {
            continue;
        };
        let base = Path::new(&invocation.cwd);
        let joined = if Path::new(candidate).is_absolute() {
            PathBuf::from(candidate)
        } else {
            base.join(candidate)
        };
        let key = joined.to_string_lossy().into_owned();
        if !seen.insert(key) {
            continue;
        }
        let file = inspect_file(
            candidate,
            &joined,
            request.project_root,
            &read_roots,
            &excluded_roots,
            &mut remaining,
        );
        files.push(file);
    }
    ReviewContext {
        project_root: request.project_root.display().to_string(),
        cwd: request.cwd.display().to_string(),
        command,
        command_truncated,
        invocations,
        files,
    }
}

fn extract_invocations(analysis: &Value, default_cwd: &Path) -> Vec<InvocationContext> {
    analysis["operations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|op| op["agent_review"] == true)
        .filter_map(|op| {
            let executable = op["request"]["executable"].as_str()?.to_owned();
            let arguments = op["request"]["arguments"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            let cwd = op["cwd"]
                .as_str()
                .map_or_else(|| default_cwd.display().to_string(), str::to_owned);
            let rule_ids = op["evaluation"]["evaluation"]["matches"]
                .as_array()
                .or_else(|| op["evaluation"]["matches"].as_array())
                .into_iter()
                .flatten()
                .filter(|m| m["applied"] == true && m["agent_review"] == true)
                .filter_map(|m| m["rule_id"].as_str().map(str::to_owned))
                .collect();
            Some(InvocationContext {
                executable,
                arguments,
                cwd,
                rule_ids,
            })
        })
        .collect()
}

fn approved_read_roots(request: &Request<'_>) -> Vec<PathBuf> {
    let mut roots = crate::location::Observer::approved_roots(
        request.project_root,
        request.cwd,
        request.access_paths,
        true,
    )
    .unwrap_or_default();
    if let Ok(project) = fs::canonicalize(request.project_root)
        && !roots.contains(&project)
    {
        roots.push(project);
    }
    if let Some(working) = request.working_files {
        for root in working.roots(true) {
            if let Ok(canon) = fs::canonicalize(root)
                && !roots.contains(&canon)
            {
                roots.push(canon);
            }
        }
    }
    roots
}

fn excluded_read_roots(request: &Request<'_>) -> Vec<PathBuf> {
    let mut excluded = Vec::new();
    let project_canon = fs::canonicalize(request.project_root)
        .unwrap_or_else(|_| request.project_root.to_path_buf());
    excluded.push(project_canon.join(".shield"));
    excluded.push(project_canon.join(".config").join("shield"));
    if let Ok(home) = super::config::home_dir() {
        let home_canon = fs::canonicalize(&home).unwrap_or(home);
        excluded.push(home_canon.join(".shield"));
    }
    if let Some(working) = request.working_files {
        for protected in &working.protected {
            excluded.push(fs::canonicalize(protected).unwrap_or_else(|_| protected.clone()));
        }
    }
    for entry in &request.access_paths.deny_read {
        let path = Path::new(entry);
        let full = if path.is_absolute() {
            path.to_path_buf()
        } else {
            project_canon.join(path)
        };
        excluded.push(fs::canonicalize(&full).unwrap_or(full));
    }
    excluded
}

fn inspect_file(
    submitted: &str,
    joined: &Path,
    project_root: &Path,
    read_roots: &[PathBuf],
    excluded_roots: &[PathBuf],
    remaining: &mut usize,
) -> ScriptFile {
    let display = display_path(joined, project_root, submitted);
    let Ok(canonical) = fs::canonicalize(joined) else {
        return ScriptFile {
            submitted_path: submitted.to_owned(),
            display_path: display,
            status: FileStatus::Skipped("file does not exist or could not be resolved".into()),
        };
    };
    let display = display_path(&canonical, project_root, submitted);
    if excluded_roots
        .iter()
        .any(|root| canonical.starts_with(root))
    {
        return ScriptFile {
            submitted_path: submitted.to_owned(),
            display_path: display,
            status: FileStatus::Skipped("file is in a protected or excluded path".into()),
        };
    }
    if !read_roots.iter().any(|root| canonical.starts_with(root)) {
        return ScriptFile {
            submitted_path: submitted.to_owned(),
            display_path: display,
            status: FileStatus::Skipped("file is outside approved read roots".into()),
        };
    }
    let Ok(meta) = fs::metadata(&canonical) else {
        return ScriptFile {
            submitted_path: submitted.to_owned(),
            display_path: display,
            status: FileStatus::Skipped("file metadata could not be read".into()),
        };
    };
    if !meta.is_file() {
        return ScriptFile {
            submitted_path: submitted.to_owned(),
            display_path: display,
            status: FileStatus::Skipped("path is not a regular file".into()),
        };
    }
    if *remaining == 0 {
        return ScriptFile {
            submitted_path: submitted.to_owned(),
            display_path: display,
            status: FileStatus::Skipped("total script inspection byte budget reached".into()),
        };
    }
    let budget = MAX_FILE_BYTES.min(*remaining);
    let status = read_utf8_bounded(&canonical, budget);
    if let FileStatus::Read { content, .. } = &status {
        *remaining = remaining.saturating_sub(content.len());
    }
    ScriptFile {
        submitted_path: submitted.to_owned(),
        display_path: display,
        status,
    }
}

fn read_utf8_bounded(path: &Path, budget: usize) -> FileStatus {
    let Ok(mut file) = fs::File::open(path) else {
        return FileStatus::Skipped("file could not be opened".into());
    };
    let mut bytes = Vec::new();
    if file
        .by_ref()
        .take((budget + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return FileStatus::Skipped("file could not be read".into());
    }
    let truncated = bytes.len() > budget;
    if truncated {
        bytes.truncate(budget);
    }
    if bytes.contains(&0) {
        return FileStatus::Skipped("file appears to be binary".into());
    }
    match String::from_utf8(bytes) {
        Ok(content) => FileStatus::Read { content, truncated },
        Err(error) if truncated => {
            // Truncation may split a trailing multi-byte UTF-8 character.
            let valid = error.utf8_error().valid_up_to();
            let mut raw = error.into_bytes();
            raw.truncate(valid);
            String::from_utf8(raw).map_or_else(
                |_| FileStatus::Skipped("file is not valid UTF-8".into()),
                |content| FileStatus::Read { content, truncated },
            )
        }
        Err(_) => FileStatus::Skipped("file is not valid UTF-8".into()),
    }
}

fn display_path(path: &Path, project_root: &Path, fallback: &str) -> String {
    let project_canon =
        fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    path.strip_prefix(&project_canon)
        .or_else(|_| path.strip_prefix(project_root))
        .ok()
        .and_then(|rel| rel.to_str())
        .filter(|s| !s.is_empty())
        .map_or_else(|| fallback.to_owned(), str::to_owned)
}

fn truncate_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), false);
    }
    let end = text.floor_char_boundary(max_bytes);
    (text[..end].to_owned(), true)
}

/// Extract the likely script file operand from an invocation, skipping known
/// interpreter options and returning `None` for inline-code forms (`-e`, `-c`, `-m`).
pub(crate) fn script_file_operand<'a>(
    executable: &str,
    arguments: &'a [String],
) -> Option<&'a str> {
    let base = executable.rsplit(['/', '\\']).next().unwrap_or(executable);
    let name = base.strip_suffix(".exe").unwrap_or(base);
    if matches!(name, "node" | "nodejs") {
        return node_script_operand(arguments);
    }
    if matches!(name, "bun" | "deno") {
        return js_runtime_script_operand(arguments);
    }
    if name == "python"
        || name.starts_with("python3")
        || name.starts_with("python2")
        || name.starts_with("pypy")
    {
        return python_script_operand(arguments);
    }
    if matches!(
        name,
        "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" | "fish" | "csh" | "tcsh"
    ) {
        return shell_script_operand(arguments);
    }
    if matches!(name, "ruby" | "perl" | "lua" | "tclsh") {
        return simple_interpreter_operand(arguments);
    }
    if matches!(name, "pwsh" | "powershell") {
        return powershell_script_operand(arguments);
    }
    // Generic fallback: first non-option positional operand.
    first_positional(arguments)
}

fn node_script_operand(arguments: &[String]) -> Option<&str> {
    let mut index = 0;
    while let Some(arg) = arguments.get(index) {
        if arg == "--" {
            return arguments
                .get(index + 1)
                .map(String::as_str)
                .filter(|s| *s != "-");
        }
        if matches!(arg.as_str(), "-e" | "--eval" | "-p" | "--print")
            || arg.starts_with("--eval=")
            || arg.starts_with("--print=")
            || (!arg.starts_with("--") && arg.starts_with('-') && arg[1..].contains(['e', 'p']))
        {
            return None;
        }
        if matches!(
            arg.as_str(),
            "-r" | "--require"
                | "--import"
                | "--loader"
                | "--experimental-loader"
                | "-C"
                | "--conditions"
                | "--env-file"
                | "--env-file-if-exists"
                | "--input-type"
                | "--title"
                | "--redirect-warnings"
                | "--diagnostic-dir"
                | "--test-name-pattern"
                | "--test-reporter"
                | "--test-reporter-destination"
                | "--test-concurrency"
                | "--test-shard"
                | "--test-timeout"
        ) {
            index += 2;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return Some(arg.as_str());
    }
    None
}

fn js_runtime_script_operand(arguments: &[String]) -> Option<&str> {
    let mut index = 0;
    if arguments.first().is_some_and(|arg| arg == "run") {
        index = 1;
    }
    while let Some(arg) = arguments.get(index) {
        if arg == "--" {
            return arguments
                .get(index + 1)
                .map(String::as_str)
                .filter(|s| *s != "-");
        }
        if matches!(arg.as_str(), "-e" | "--eval" | "-p" | "--print")
            || arg.starts_with("--eval=")
            || arg.starts_with("--print=")
            || (!arg.starts_with("--") && arg.starts_with('-') && arg[1..].contains(['e', 'p']))
        {
            return None;
        }
        if matches!(
            arg.as_str(),
            "-c" | "--config" | "--env-file" | "--preload" | "-r" | "--cwd"
        ) {
            index += 2;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return Some(arg.as_str());
    }
    None
}

fn python_script_operand(arguments: &[String]) -> Option<&str> {
    let mut index = 0;
    while let Some(arg) = arguments.get(index) {
        if arg == "--" {
            return arguments
                .get(index + 1)
                .map(String::as_str)
                .filter(|s| *s != "-");
        }
        if arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains(['c', 'm']) {
            return None;
        }
        if matches!(arg.as_str(), "-W" | "-X" | "--check-hash-based-pycs") {
            index += 2;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return Some(arg.as_str());
    }
    None
}

fn shell_script_operand(arguments: &[String]) -> Option<&str> {
    let mut index = 0;
    while let Some(arg) = arguments.get(index) {
        if arg == "--" {
            return arguments
                .get(index + 1)
                .map(String::as_str)
                .filter(|s| *s != "-");
        }
        if arg == "-" || arg == "+" {
            return arguments
                .get(index + 1)
                .map(String::as_str)
                .filter(|s| *s != "-");
        }
        if matches!(arg.as_str(), "-o" | "+o" | "--rcfile" | "--init-file") {
            index += 2;
            continue;
        }
        if let Some(stripped) = arg.strip_prefix('-') {
            if !arg.starts_with("--") && stripped.contains(['c', 's']) {
                return None;
            }
            if !arg.starts_with("--") && stripped.ends_with('o') {
                index += 2;
                continue;
            }
            index += 1;
            continue;
        }
        if arg.starts_with('+') {
            if arg.ends_with('o') {
                index += 2;
                continue;
            }
            index += 1;
            continue;
        }
        return Some(arg.as_str());
    }
    None
}

fn simple_interpreter_operand(arguments: &[String]) -> Option<&str> {
    let mut index = 0;
    while let Some(arg) = arguments.get(index) {
        if arg == "--" {
            return arguments
                .get(index + 1)
                .map(String::as_str)
                .filter(|s| *s != "-");
        }
        if matches!(arg.as_str(), "-e" | "-E") {
            return None;
        }
        if matches!(arg.as_str(), "-I" | "-r" | "-l" | "-C") {
            index += 2;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return Some(arg.as_str());
    }
    None
}

fn powershell_script_operand(arguments: &[String]) -> Option<&str> {
    let mut index = 0;
    while let Some(arg) = arguments.get(index) {
        let lower = arg.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "-c" | "-command" | "-ec" | "-encodedcommand"
        ) {
            return None;
        }
        if matches!(lower.as_str(), "-f" | "-file") {
            return arguments
                .get(index + 1)
                .map(String::as_str)
                .filter(|s| *s != "-");
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return Some(arg.as_str());
    }
    None
}

fn first_positional(arguments: &[String]) -> Option<&str> {
    let mut iter = arguments.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            return iter.next().map(String::as_str).filter(|s| *s != "-");
        }
        if !arg.starts_with('-') {
            return Some(arg.as_str());
        }
    }
    None
}
