//! Opt-in timings and counts for one Hub process, enabled by `HUB_TRACE`.
//!
//! `HUB_TRACE=1` prints a per-phase breakdown to standard error when the
//! process exits. `HUB_TRACE=<absolute path>` appends one JSON line per
//! process to that file instead, so a manager or guard started by the command
//! reports too, and tests can read exact counts. Without the variable, every
//! probe costs one atomic load and records nothing.
//!
//! A phase is a named span on the current thread; spans nest, and the report
//! aggregates calls and time per path of nested names. Counts are plain totals
//! such as replayed journal entries. Nothing here changes behavior, and
//! recorded names never contain paths, arguments or environment values.

use serde_json::{Map, Value, json};
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    ffi::OsStr,
    fmt::Write as _,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The variable that enables tracing.
pub(crate) const VARIABLE: &str = "HUB_TRACE";

enum Sink {
    Stderr,
    File(PathBuf),
}

#[derive(Default, Clone, Copy)]
struct Stat {
    calls: u64,
    time: Duration,
    first_start: Duration,
    last_end: Duration,
}

struct Recorder {
    sink: Sink,
    started: Instant,
    started_at: SystemTime,
    /// Phases by nested path, in first-seen order.
    phases: Vec<(Vec<Cow<'static, str>>, Stat)>,
    index: HashMap<Vec<Cow<'static, str>>, usize>,
    counts: BTreeMap<&'static str, u64>,
}

static RECORDER: OnceLock<Option<Mutex<Recorder>>> = OnceLock::new();

thread_local! {
    static STACK: RefCell<Vec<Cow<'static, str>>> = const { RefCell::new(Vec::new()) };
}

fn recorder() -> Option<&'static Mutex<Recorder>> {
    RECORDER
        .get_or_init(|| {
            let sink = match std::env::var_os(VARIABLE) {
                Some(value) if value == "1" => Sink::Stderr,
                Some(value) if Path::new(&value).is_absolute() => Sink::File(PathBuf::from(value)),
                _ => return None,
            };
            Some(Mutex::new(Recorder {
                sink,
                started: Instant::now(),
                started_at: SystemTime::now(),
                phases: Vec::new(),
                index: HashMap::new(),
                counts: BTreeMap::new(),
            }))
        })
        .as_ref()
}

/// Starts the process clock. Call first in an executable's entry point.
pub(crate) fn start() {
    let _ = recorder();
}

/// Whether tracing is on for this process.
pub(crate) fn enabled() -> bool {
    recorder().is_some()
}

/// A terminal helper can write a separate report without affecting PTY output.
#[cfg(unix)]
pub(crate) fn child_file() -> Option<PathBuf> {
    let recorder = recorder()?.lock().ok()?;
    match &recorder.sink {
        Sink::File(path) => Some(path.clone()),
        Sink::Stderr => None,
    }
}

/// Adds `amount` to the total named `name`.
pub(crate) fn count(name: &'static str, amount: u64) {
    if let Some(recorder) = recorder()
        && let Ok(mut recorder) = recorder.lock()
    {
        *recorder.counts.entry(name).or_default() += amount;
    }
}

/// A phase that lasts until the returned guard drops; phases opened meanwhile
/// on this thread nest under it.
#[must_use = "a phase ends when its guard drops"]
pub(crate) struct Span {
    depth: Option<usize>,
    started: Instant,
}

impl Drop for Span {
    fn drop(&mut self) {
        let Some(depth) = self.depth else { return };
        // A guard that outlives its parent's guard was already closed.
        let Some(path) = STACK.with_borrow_mut(|stack| {
            let path = (depth < stack.len()).then(|| stack[..=depth].to_vec());
            stack.truncate(depth);
            path
        }) else {
            return;
        };
        record(path, self.started, Instant::now());
    }
}

/// Opens the phase `name` on this thread.
pub(crate) fn span(name: impl Into<Cow<'static, str>>) -> Span {
    let depth = enabled().then(|| {
        STACK.with_borrow_mut(|stack| {
            stack.push(name.into());
            stack.len() - 1
        })
    });
    Span {
        depth,
        started: Instant::now(),
    }
}

/// The phase name for running `program`: `spawn ` and its file name. Hub's
/// own helper processes are `spawn hub`.
fn program_phase(program: &OsStr) -> String {
    let name = std::path::Path::new(program)
        .file_name()
        .unwrap_or(program)
        .to_string_lossy();
    format!("spawn {name}")
}

/// A phase for a subprocess that runs until the guard drops.
pub(crate) fn spawn(program: &OsStr) -> Span {
    if enabled() {
        span(program_phase(program))
    } else {
        span("")
    }
}

/// Counts a subprocess Hub starts but does not wait for, such as a manager.
pub(crate) fn spawned(program: &OsStr) {
    if enabled() {
        let now = Instant::now();
        record(
            STACK.with_borrow(|stack| {
                let mut path = stack.clone();
                path.push(program_phase(program).into());
                path
            }),
            now,
            now,
        );
    }
}

fn record(path: Vec<Cow<'static, str>>, started: Instant, ended: Instant) {
    let Some(recorder) = recorder() else { return };
    let Ok(mut recorder) = recorder.lock() else {
        return;
    };
    let recorder = &mut *recorder;
    let start_offset = started.saturating_duration_since(recorder.started);
    let end_offset = ended.saturating_duration_since(recorder.started);
    let position = if let Some(position) = recorder.index.get(&path) {
        *position
    } else {
        let first = Stat {
            first_start: start_offset,
            ..Stat::default()
        };
        recorder.phases.push((path.clone(), first));
        recorder.index.insert(path, recorder.phases.len() - 1);
        recorder.phases.len() - 1
    };
    let stat = &mut recorder.phases[position].1;
    stat.calls += 1;
    stat.time += ended.saturating_duration_since(started);
    stat.first_start = stat.first_start.min(start_offset);
    stat.last_end = stat.last_end.max(end_offset);
}

/// Writes this process's report, once. Call last in an executable's entry
/// point, and before replacing the process with another program.
pub(crate) fn finish() {
    static FINISHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some(recorder) = recorder() else { return };
    if FINISHED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let Ok(recorder) = recorder.lock() else {
        return;
    };
    let elapsed = recorder.started.elapsed();
    // Children follow their parents; siblings keep first-seen order.
    let mut phases: Vec<_> = recorder.phases.iter().enumerate().collect();
    phases.sort_by(|(a_index, (a, _)), (b_index, (b, _))| {
        let first = |path: &[Cow<'static, str>], fallback: usize| {
            (1..=path.len())
                .map(|depth| {
                    recorder
                        .index
                        .get(&path[..depth])
                        .copied()
                        .unwrap_or(fallback)
                })
                .collect::<Vec<_>>()
        };
        first(a, *a_index).cmp(&first(b, *b_index))
    });
    match &recorder.sink {
        Sink::Stderr => {
            let mut text = format!(
                "hub trace: {} total (pid {})\n{:>10}  {:>6}  phase\n",
                milliseconds(elapsed),
                std::process::id(),
                "time",
                "calls"
            );
            for (_, (path, stat)) in &phases {
                let _ = writeln!(
                    text,
                    "{:>10}  {:>6}  {}{}",
                    milliseconds(stat.time),
                    stat.calls,
                    "  ".repeat(path.len() - 1),
                    path[path.len() - 1]
                );
            }
            if !recorder.counts.is_empty() {
                text.push_str("counts:");
                for (name, amount) in &recorder.counts {
                    let _ = write!(text, " {name} {amount};");
                }
                text.pop();
                text.push('\n');
            }
            let _ = std::io::stderr().write_all(text.as_bytes());
        }
        Sink::File(path) => {
            let line = json!({
                "pid": std::process::id(),
                "command": command(),
                "us": micros(elapsed),
                "started_at_unix_us": recorder.started_at.duration_since(UNIX_EPOCH).ok().map(micros),
                "before_main_us": before_main(recorder.started_at),
                "phases": phases.iter().map(|(_, (path, stat))| json!({
                    "phase": path.join(" > "),
                    "calls": stat.calls,
                    "us": micros(stat.time),
                    "first_start_us": micros(stat.first_start),
                    "last_end_us": micros(stat.last_end),
                })).collect::<Vec<_>>(),
                "counts": recorder.counts.iter()
                    .map(|(name, amount)| ((*name).to_owned(), json!(amount)))
                    .collect::<Map<String, Value>>(),
            });
            let mut bytes = line.to_string().into_bytes();
            bytes.push(b'\n');
            // One append per process; a failed write never changes the command.
            // Opening never waits (a FIFO without a reader would block a shell
            // before exec), and only a regular file receives the report.
            let mut options = std::fs::OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, nix::libc::O_NONBLOCK);
            if let Ok(mut file) = options.open(path)
                && file.metadata().is_ok_and(|metadata| metadata.is_file())
            {
                let _ = file.write_all(&bytes);
            }
        }
    }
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

fn milliseconds(time: Duration) -> String {
    format!("{:.1} ms", time.as_secs_f64() * 1000.0)
}

fn micros(time: Duration) -> u64 {
    u64::try_from(time.as_micros()).unwrap_or(u64::MAX)
}
