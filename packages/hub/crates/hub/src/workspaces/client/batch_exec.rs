//! Project-scoped CLI scheduling for exact, independently guarded commands.

use super::{Action, Error, Result, owned, request, targets, terminal_phase};
use crate::workspaces::{closure, manager::transport, model, removal, storage};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(in crate::workspaces) struct Options<'a> {
    pub argv: &'a [String],
    pub config: Option<&'a Path>,
    pub timeout_ms: Option<u64>,
    pub dry_run: bool,
    pub jobs: Option<NonZeroUsize>,
    pub json: bool,
}

#[derive(Serialize)]
struct Selection {
    workspace_id: String,
    workspace: String,
    checkout: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Ready,
    Succeeded,
    Unavailable,
    Removed,
    Failed,
    TimedOut,
    Cancelled,
    CleanupUnverified,
}

#[derive(Serialize)]
struct Completion {
    outcome: Outcome,
    execution_id: Option<String>,
    exit_code: Option<i64>,
    signal: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Error>,
}

impl Completion {
    fn new(outcome: Outcome) -> Self {
        Self {
            outcome,
            execution_id: None,
            exit_code: None,
            signal: None,
            error: None,
        }
    }

    fn refused(error: Error) -> Self {
        let outcome = match error.code.as_str() {
            "workspace_removed" => Outcome::Removed,
            "workspace_unavailable" | "cleanup_pending" | "workspace_draining" => {
                Outcome::Unavailable
            }
            _ => Outcome::Failed,
        };
        Self {
            error: Some(error),
            ..Self::new(outcome)
        }
    }

    fn settled(execution: String, result: &Value, error: Option<Error>) -> Self {
        let command = &result["command"];
        let outcome = match result["execution"]["phase"].as_str() {
            Some("recovery_required") => Outcome::CleanupUnverified,
            Some("cancelled") => Outcome::Cancelled,
            Some("succeeded") if error.is_none() => Outcome::Succeeded,
            _ if command["failure_code"] == "job_timeout" => Outcome::TimedOut,
            _ => Outcome::Failed,
        };
        let error = error.or_else(|| {
            let message = result["execution"]["failure"].as_str()?;
            Some(Error::new(
                command["failure_code"].as_str().unwrap_or("command_failed"),
                message,
            ))
        });
        Self {
            outcome,
            execution_id: Some(execution),
            exit_code: command["exit_code"].as_i64(),
            signal: command["signal"].as_i64(),
            error,
        }
    }

    fn unverified(execution: String, error: Error) -> Self {
        Self {
            execution_id: Some(execution),
            error: Some(error),
            ..Self::new(Outcome::CleanupUnverified)
        }
    }
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    selection: Selection,
    #[serde(flatten)]
    result: Completion,
}

pub(in crate::workspaces) fn run(root: &Path, options: &Options<'_>) -> Result<(Value, u8)> {
    crate::execution::coordination::recorded_command_timeout(options.timeout_ms)?;
    let interrupted = Arc::new(AtomicBool::new(false));
    let signal =
        signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupted))?;
    let result = run_selected(root, options, &interrupted);
    signal_hook::low_level::unregister(signal);
    result
}

fn run_selected(
    root: &Path,
    options: &Options<'_>,
    interrupted: &Arc<AtomicBool>,
) -> Result<(Value, u8)> {
    let state = storage::Store::snapshot(root)?;
    let (send, finished) = output_channel((!options.json).then(|| Arc::clone(interrupted)))?;
    let mut rows: Vec<_> = state
        .workspaces
        .values()
        .filter(|ws| ws.removal.is_none())
        .map(|ws| Row {
            selection: Selection {
                workspace_id: ws.id.clone(),
                workspace: ws.name.clone(),
                checkout: ws.checkout.path.clone(),
            },
            result: Completion::new(Outcome::Cancelled),
        })
        .collect();
    rows.sort_unstable_by(|a, b| {
        (&a.selection.workspace, &a.selection.workspace_id)
            .cmp(&(&b.selection.workspace, &b.selection.workspace_id))
    });
    if options.dry_run {
        for row in rows
            .iter_mut()
            .take_while(|_| !interrupted.load(Ordering::SeqCst))
        {
            let ws = &state.workspaces[&row.selection.workspace_id];
            row.result = preview(&state, ws)
                .map_or_else(Completion::refused, |()| Completion::new(Outcome::Ready));
        }
    } else {
        drop(state);
        execute(
            root,
            options,
            interrupted,
            (!options.json).then_some(&send),
            &mut rows,
        );
    }
    let completed = rows
        .iter()
        .filter(|row| matches!(row.result.outcome, Outcome::Ready | Outcome::Succeeded))
        .count();
    let stopped = interrupted.load(Ordering::SeqCst);
    let mut status = if stopped {
        130
    } else {
        u8::from(rows.is_empty() || completed != rows.len())
    };
    let bytes = if options.json {
        let data = json!({"dry_run":options.dry_run,"interrupted":stopped,"results":rows,"exit_status":status});
        let mut bytes = serde_json::to_vec(&json!({"version":2,"ok":true,"data":data}))?;
        bytes.push(b'\n');
        bytes
    } else {
        summary(&rows, options.dry_run, completed)?
    };
    if finish_output(send, &finished, bytes, interrupted).is_err() {
        status = 1;
    }
    if interrupted.load(Ordering::SeqCst) {
        status = 130;
    }
    Ok((json!({"streamed":true}), status))
}

fn preview(state: &model::Registry, ws: &model::Workspace) -> Result<()> {
    closure::admit(state, &ws.id)?;
    if ws.state != model::RuntimeState::Stopped
        || ws.data_receipt.is_none()
        || removal::pending_cleanup(state, &ws.id, None)
    {
        return Err(Error::new(
            "workspace_unavailable",
            "finish registration or cleanup before executing commands",
        ));
    }
    crate::execution::coordination::verify_checkout(ws, &state.operations[&ws.operation_id])
        .map_err(crate::execution::coordination::unavailable_checkout)
}

type Output = SyncSender<(bool, Vec<u8>)>;

fn execute(
    root: &Path,
    options: &Options<'_>,
    interrupted: &AtomicBool,
    output: Option<&Output>,
    rows: &mut [Row],
) {
    let jobs = options
        .jobs
        .map_or(1, NonZeroUsize::get)
        .min(crate::execution::graph::MAX_EXECUTIONS)
        .min(rows.len());
    let queue = Mutex::new(rows.iter_mut());
    let worker = || {
        while !interrupted.load(Ordering::SeqCst) {
            let Some(row) = queue.lock().expect("workspace queue").next() else {
                break;
            };
            row.result = execute_one(root, options, interrupted, output, &row.selection);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..jobs {
            if std::thread::Builder::new()
                .spawn_scoped(scope, worker)
                .is_err()
            {
                break;
            }
        }
        worker();
    });
}

fn execute_one(
    root: &Path,
    options: &Options<'_>,
    interrupted: &AtomicBool,
    output: Option<&Output>,
    selection: &Selection,
) -> Completion {
    if interrupted.load(Ordering::SeqCst) {
        return Completion::new(Outcome::Cancelled);
    }
    let selector = model::exact_selector(&selection.workspace_id);
    let (execution, action) = match targets::ad_hoc_action(
        root,
        &selector,
        options.argv,
        None,
        options.timeout_ms,
        None,
        None,
        options.config,
        None,
    ) {
        Ok(prepared) => prepared,
        Err(error) => return Completion::refused(error),
    };
    if interrupted.load(Ordering::SeqCst) {
        return Completion::new(Outcome::Cancelled);
    }
    match transport::begin_batch_execution(root, action, interrupted) {
        Ok((state, owner)) => follow(
            root,
            &selector,
            output,
            interrupted,
            selection,
            execution,
            state,
            owner,
        ),
        Err(error) if error.context.get("request_sent") == Some(&json!(true)) => {
            reconcile_admission(root, execution, error, interrupted.load(Ordering::SeqCst))
        }
        Err(_) if interrupted.load(Ordering::SeqCst) => Completion::new(Outcome::Cancelled),
        Err(error) => Completion::refused(error),
    }
}

fn stop_execution(root: &Path, execution: &str, interrupted: bool) -> Result<Value> {
    request(
        root,
        Action::StopExecution {
            execution: execution.into(),
            reason: Some(
                if interrupted {
                    "interrupt"
                } else {
                    "user_stop"
                }
                .into(),
            ),
        },
        false,
    )
}

fn reconcile_admission(
    root: &Path,
    execution: String,
    error: Error,
    interrupted: bool,
) -> Completion {
    // The handoff socket has closed. The same store lock orders this stop and
    // the manager's final socket check, so a missing record cannot appear later.
    if let Err(stop) = stop_execution(root, &execution, interrupted)
        && stop.code == "execution_missing"
        && owned::execution(root, &execution)
            .is_err_and(|observed| observed.code == "execution_missing")
    {
        return if interrupted {
            Completion::new(Outcome::Cancelled)
        } else {
            Completion::refused(error)
        };
    }
    verify_release(root, execution, error)
}

#[expect(
    clippy::too_many_arguments,
    reason = "The client holds the exact selection, admission and output policy while it waits"
)]
fn follow(
    root: &Path,
    selector: &str,
    output: Option<&Output>,
    interrupted: &AtomicBool,
    selection: &Selection,
    execution: String,
    mut state: Value,
    owner: UnixStream,
) -> Completion {
    let mut offsets = BTreeMap::new();
    let mut readable = false;
    let mut deadline = None;
    loop {
        let finished = terminal_phase(&state["execution"]) && !owned::pending_projection(&state);
        let mut drained = true;
        if interrupted.load(Ordering::SeqCst) {
            if finished {
                return Completion::settled(execution, &state, None);
            }
            if deadline.is_none() {
                deadline = Some(Instant::now() + owned::OUTCOME_LIMIT);
                if let Err(error) = stop_execution(root, &execution, true) {
                    drop(owner);
                    return verify_release(root, execution, error);
                }
            }
        } else if let Some(output) = output {
            match targets::copy_logs(
                root,
                selector,
                &state,
                &mut offsets,
                false,
                |stream, bytes| {
                    print_chunk(output, &selection.workspace, stream, bytes, interrupted)
                },
            ) {
                Ok(done) => drained = done,
                Err(_) if interrupted.load(Ordering::SeqCst) => continue,
                Err(error)
                    if matches!(
                        error.code.as_str(),
                        "manager_unavailable"
                            | "manager_draining"
                            | "manager_timeout"
                            | "manager_handover"
                    ) && owned::connected(&owner) =>
                {
                    drained = false;
                }
                Err(error) => {
                    drop(owner);
                    return verify_release(root, execution, error);
                }
            }
        }
        if finished && drained {
            return Completion::settled(execution, &state, None);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Completion::unverified(
                execution,
                Error::new("cleanup_timeout", "Hub could not verify command cleanup"),
            );
        }
        if finished {
            std::thread::sleep(Duration::from_millis(30));
            continue;
        }
        owned::wait_for_outcome(&owner, Duration::from_millis(30), &mut readable);
        match owned::observe(root, &execution, &owner) {
            Ok(next) => state = next,
            Err(error) if error.code == "manager_handover" => (),
            Err(error) => {
                drop(owner);
                return verify_release(root, execution, error);
            }
        }
    }
}

/// If a foreground exchange fails, closing its channel still releases its
/// ownership. Wait for the saved outcome before claiming cleanup succeeded.
fn verify_release(root: &Path, execution: String, error: Error) -> Completion {
    let deadline = Instant::now() + owned::OUTCOME_LIMIT;
    loop {
        if let Ok(result) = owned::execution(root, &execution)
            && terminal_phase(&result["execution"])
            && !owned::pending_projection(&result)
        {
            return Completion::settled(execution, &result, Some(error));
        }
        if Instant::now() >= deadline {
            return Completion::unverified(execution, error);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn print_chunk(
    output: &Output,
    workspace: &str,
    stream: &str,
    bytes: &[u8],
    interrupted: &AtomicBool,
) -> io::Result<()> {
    label_chunks(workspace, bytes, |chunk| {
        enqueue(output, (stream == "stderr", chunk), interrupted)
    })
}

const MAX_LABELED_CHUNK: usize = 16 * 1024;

fn label_chunks(
    workspace: &str,
    bytes: &[u8],
    mut emit: impl FnMut(Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    let prefix = format!("[{workspace}] ");
    let available = MAX_LABELED_CHUNK - prefix.len() - 1;
    let mut chunk = Vec::new();
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        for fragment in line.chunks(available) {
            if chunk.len() + prefix.len() + fragment.len() + 1 > MAX_LABELED_CHUNK {
                emit(std::mem::take(&mut chunk))?;
            }
            chunk.extend_from_slice(prefix.as_bytes());
            chunk.extend_from_slice(fragment);
            if !fragment.ends_with(b"\n") {
                chunk.push(b'\n');
            }
        }
    }
    if chunk.is_empty() {
        Ok(())
    } else {
        emit(chunk)
    }
}

fn summary(rows: &[Row], dry_run: bool, completed: usize) -> io::Result<Vec<u8>> {
    let mut sink = Vec::new();
    for row in rows {
        let result = &row.result;
        let outcome = match result.outcome {
            Outcome::Ready => "ready",
            Outcome::Succeeded => "succeeded",
            Outcome::Unavailable => "unavailable",
            Outcome::Removed => "removed",
            Outcome::Failed => "failed",
            Outcome::TimedOut => "timed out",
            Outcome::Cancelled => "cancelled",
            Outcome::CleanupUnverified => "cleanup unverified",
        };
        write!(sink, "[{}] {outcome}", row.selection.workspace)?;
        if dry_run {
            write!(
                sink,
                " ({})",
                crate::escape_controls(&row.selection.checkout.to_string_lossy())
            )?;
        }
        if let Some(code) = result.exit_code {
            write!(sink, " (exit {code})")?;
        }
        if let Some(signal) = result.signal {
            write!(sink, " (signal {signal})")?;
        }
        if let Some(error) = &result.error {
            write!(sink, " — {}", crate::escape_controls(&error.message))?;
        }
        if let Some(execution) = &result.execution_id {
            write!(sink, " (execution {execution})")?;
        }
        writeln!(sink)?;
    }
    let label = if dry_run { "ready" } else { "succeeded" };
    writeln!(sink, "{completed} of {} workspaces {label}.", rows.len())?;
    Ok(sink)
}

/// Stdio can stall indefinitely. Keep it off the threads that stop and verify
/// owned commands, with a fixed bound on output waiting to be written.
fn output_channel(
    stop_on_close: Option<Arc<AtomicBool>>,
) -> io::Result<(Output, Receiver<io::Result<()>>)> {
    let (send, pending) = sync_channel::<(bool, Vec<u8>)>(4);
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        use std::os::fd::AsFd as _;
        let stdout = io::stdout();
        let stderr = io::stderr();
        let result = (|| {
            while let Ok((error_stream, bytes)) = pending.recv() {
                let fd = if error_stream {
                    stderr.as_fd()
                } else {
                    stdout.as_fd()
                };
                super::relay::write_raw(fd, &bytes)?;
            }
            Ok(())
        })();
        if result.is_err()
            && let Some(stopped) = stop_on_close
        {
            // Publish the stop before disconnecting the output queue so a
            // worker cannot treat this as a single-row failure and move on.
            stopped.store(true, Ordering::SeqCst);
        }
        let _ = done.send(result);
    })?;
    Ok((send, finished))
}

fn enqueue(output: &Output, mut item: (bool, Vec<u8>), interrupted: &AtomicBool) -> io::Result<()> {
    loop {
        match output.try_send(item) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Disconnected(_)) => return Err(io::ErrorKind::BrokenPipe.into()),
            Err(TrySendError::Full(_)) if interrupted.load(Ordering::SeqCst) => {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Err(TrySendError::Full(pending)) => item = pending,
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn finish_output(
    send: Output,
    finished: &Receiver<io::Result<()>>,
    summary: Vec<u8>,
    interrupted: &AtomicBool,
) -> io::Result<()> {
    enqueue(&send, (false, summary), interrupted)?;
    drop(send);
    loop {
        match finished.recv_timeout(Duration::from_millis(100)) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Timeout) if !interrupted.load(Ordering::SeqCst) => (),
            Err(RecvTimeoutError::Timeout) => return Err(io::ErrorKind::Interrupted.into()),
            Err(RecvTimeoutError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labeled_chunks_stay_bounded_with_long_names_and_blank_lines() {
        let workspace = "🪵".repeat(255);
        let prefix = format!("[{workspace}] ");
        let mut lines = 0;
        label_chunks(&workspace, &[b'\n'; 1024], |chunk| {
            assert!(chunk.len() <= MAX_LABELED_CHUNK);
            for line in chunk.split_inclusive(|byte| *byte == b'\n') {
                assert_eq!(line.strip_prefix(prefix.as_bytes()), Some(b"\n".as_slice()));
                lines += 1;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(lines, 1024);
    }
}
