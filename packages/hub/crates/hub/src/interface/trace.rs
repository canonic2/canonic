//! Hub command and native startup metadata for the shared process trace recorder.
pub(crate) use canonic_hub_foundation::trace::{
    Span, VARIABLE, count, enabled, span, spawn, start,
};
#[cfg(unix)]
pub(crate) use canonic_hub_foundation::trace::{child_file, spawned};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) fn finish() {
    canonic_hub_foundation::trace::finish(|started| (command(), before_main(started)));
}

/// Microseconds from the kernel's record of this process's birth (its exec
/// image, including `fork` in the parent) to the trace clock's start: program
/// loading and everything before `main`.
fn before_main(started_at: SystemTime) -> Option<u64> {
    let birth = crate::execution::process::native::identity(std::process::id()).ok()??;
    let birth = UNIX_EPOCH
        + Duration::from_secs(birth.birth_seconds)
        + Duration::from_micros(birth.birth_micros);
    started_at.duration_since(birth).ok().map(micros)
}

/// The subcommand this process ran, such as `process run` or `manager start`,
/// so a report never names a path, workspace or other argument. The
/// `hub -w WORKSPACE` shortcut reports `shell`.
fn command() -> Vec<String> {
    const PARENTS: [&str; 10] = [
        "mcp",
        "config",
        "profile",
        "context",
        "operation",
        "process",
        "data",
        "manager",
        "gateway",
        "workspace",
    ];
    let mut words = crate::interface::cli::shortcut(std::env::args_os())
        .into_iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .take_while(|arg| arg != "--");
    let mut command = Vec::new();
    while let Some(word) = words.next() {
        if word.starts_with('-') {
            // Options with a separate value.
            if matches!(
                word.as_str(),
                "--project" | "--config" | "--agent-config" | "--workspace" | "-w"
            ) {
                words.next();
            }
            continue;
        }
        let parent = PARENTS.contains(&word.as_str());
        command.push(word);
        // `process gateway enable` names a nested group.
        let nested = command.len() == 2 && command[0] == "process" && command[1] == "gateway";
        if !parent || (command.len() == 2 && !nested) || command.len() == 3 {
            break;
        }
    }
    command
}

fn micros(time: Duration) -> u64 {
    u64::try_from(time.as_micros()).unwrap_or(u64::MAX)
}
