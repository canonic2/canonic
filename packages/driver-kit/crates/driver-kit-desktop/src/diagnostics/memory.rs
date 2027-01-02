//! What a process keeps in memory, and what it leaked.
//!
//! macOS inspects processes of the same user that allow it. It refuses its own
//! programs and apps distributed without the `get-task-allow` entitlement,
//! unless the caller runs as root and System Integrity Protection permits it.
//! Reports can show the contents of memory.
use super::{absolute, run, run_accepting, run_to_file};
use canonic_driver_kit_core::error::{Error, Result};
use serde_json::Value;
use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
    time::Duration,
};

const LEAKS: &str = "/usr/bin/leaks";

/// A running process, or its memory saved earlier by [`save_graph`] or Xcode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    Process(NonZeroU32),
    /// An absolute path to a `.memgraph` file.
    Graph(PathBuf),
}

impl Subject {
    fn argument(&self) -> Result<String> {
        match self {
            Self::Process(pid) => Ok(pid.to_string()),
            Self::Graph(path) => absolute(path).map(Into::into),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    /// Objects on the heap, counted by class, from `heap`.
    Heap,
    /// Regions of virtual memory and their purpose, from `vmmap`.
    Regions,
    /// Strings stored more than once, from `stringdups`.
    Strings,
    /// Where memory was allocated, from `malloc_history`. It needs an option,
    /// such as `-allBySize`, and a process started with `MallocStackLogging=1`.
    Allocations,
}

/// Describe memory as text. `options` are extra arguments for the tool, such as
/// `-sortBySize` for the heap or `-summary` for regions.
///
/// # Errors
/// `PLATFORM_FAILED` carries the tool's `diagnostic`, for example when macOS
/// refuses to inspect the process.
pub async fn inspect(
    report: Report,
    subject: &Subject,
    options: &[&str],
    timeout: Duration,
) -> Result<String> {
    let subject = subject.argument()?;
    let program = match report {
        Report::Heap => "/usr/bin/heap",
        Report::Regions => "/usr/bin/vmmap",
        Report::Strings => "/usr/bin/stringdups",
        Report::Allocations => "/usr/bin/malloc_history",
    };
    let args = if report == Report::Allocations {
        [&[&*subject][..], options].concat()
    } else {
        [options, &[&*subject]].concat()
    };
    run(program, &args, timeout).await
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leaks {
    pub found: bool,
    pub report: String,
}

/// Find memory that nothing points to any more, and the objects that keep each
/// other alive. The process pauses during the search. `options` are extra
/// arguments for `leaks`, such as `-noContent` to leave out memory contents.
///
/// # Errors
/// As for [`inspect`].
pub async fn leaks(subject: &Subject, options: &[&str], timeout: Duration) -> Result<Leaks> {
    let subject = subject.argument()?;
    let args = [options, &[&*subject]].concat();
    // `leaks` exits with status 1 when it finds any.
    let (status, report) = run_accepting(LEAKS, &args, &[1], timeout).await?;
    Ok(Leaks {
        found: status == 1,
        report,
    })
}

/// Save a process's memory for later inspection here or in Xcode. `file` is an
/// absolute path ending in `.memgraph`. `contents` adds the private contents of
/// objects, which [`Report::Strings`] needs. `options` are extra arguments for
/// `leaks`, such as `-fullStackHistory`.
///
/// # Errors
/// As for [`inspect`], and `INVALID_ARGUMENT` for another path. `TIMEOUT` can
/// leave an unusable file.
pub async fn save_graph(
    pid: NonZeroU32,
    file: &Path,
    contents: bool,
    options: &[&str],
    timeout: Duration,
) -> Result<()> {
    let path = absolute(file)?;
    if file.extension().is_none_or(|name| name != "memgraph") {
        return Err(Error::invalid("expected a path ending in .memgraph"));
    }
    let pid = pid.to_string();
    let mut args = vec!["-quiet", "-outputGraph", path];
    if contents {
        args.push("-fullContent");
    }
    args.extend(options);
    args.push(&pid);
    run_accepting(LEAKS, &args, &[1], timeout).await.map(drop)
}

/// Measure the memory a process is charged for, as Activity Monitor shows it.
/// `processes[0].footprint` is the total in bytes and `categories` divides it
/// by purpose.
///
/// # Errors
/// As for [`inspect`], and `INVALID_OUTPUT` when `footprint` returns no JSON.
pub async fn footprint(pid: NonZeroU32, timeout: Duration) -> Result<Value> {
    let pid = pid.to_string();
    let args = ["--pid", &pid, "--format", "bytes", "--json"];
    let text = run_to_file("/usr/bin/footprint", &args, timeout).await?;
    serde_json::from_str(&text)
        .map_err(|_| Error::new("INVALID_OUTPUT", "footprint did not return JSON"))
}
