//! Receipt-gated process-group anchors, manager-loss cleanup and draining private logs.

use super::{
    model::{Command, Probe, Report},
    native,
};
use crate::workspaces::{
    model::{Error, Result},
    storage,
};
use canonic_hub_execution::process::{process, verify_executable};
use std::{
    fs::{self, File},
    io::{BufRead, Read, Write},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

const LOG_LIMIT: usize = 10 * 1024 * 1024;
const OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
mod terminal;
#[cfg(all(test, target_os = "macos"))]
mod tests;

/// The file a guard locks in its own service folder for as long as it runs.
/// The lock belongs to the file, which a moved folder keeps and a copied
/// folder replaces, so it tells a guard serving this folder from one serving a
/// copy without recording anything about the folder.
const FOLDER_LOCK: &str = "guard.lock";

fn hold_folder(directory: &Path) -> Result<std::fs::File> {
    let path = directory.join(FOLDER_LOCK);
    let file = storage::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    storage::regular(&path)?;
    file.try_lock().map_err(|_| {
        Error::new(
            "process_guard_busy",
            "another guard already serves this service folder",
        )
    })?;
    Ok(file)
}

/// Whether the live `guard` recorded in `directory` serves another copy of
/// the project: this folder has the guard's lock file, but nothing holds it.
/// A folder without the file belongs to a guard from an earlier build, which
/// stays this folder's own.
pub(crate) fn guard_elsewhere(directory: &Path, guard: &super::model::Native) -> Result<bool> {
    let path = directory.join(FOLDER_LOCK);
    let file = match storage::options().read(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let free = match file.try_lock() {
        Ok(()) => true,
        Err(std::fs::TryLockError::WouldBlock) => false,
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    };
    drop(file);
    if !free || !native::running(guard)? {
        return Ok(false);
    }
    // A guard that is exiting has released its lock but may not have ended
    // yet. A guard serving a copy keeps running, so wait briefly for an exit.
    native::wait_exit(&[guard.pid], Duration::from_secs(1));
    native::running(guard)
}

pub(super) fn run(path: &Path, name: &str) -> Result<()> {
    let outcome = run_inner(path, name);
    if let Err(error) = &outcome {
        save_failure(path, name, error);
    }
    outcome
}

fn save_failure(path: &Path, name: &str, error: &Error) {
    if let Some(parent) = path.parent()
        && super::plan::verify_storage(path).is_ok()
    {
        let directory = parent.join(name);
        if let Ok(bytes) = storage::read(&directory.join("report.json"))
            && let Ok(mut report) = storage::decode::<Report>(&bytes)
        {
            // A clean launch failure already retains the exact diagnostic.
            if report.cleaned
                && report.launch_failure() == Some((error.code.as_str(), error.message.as_str()))
            {
                return;
            }
            report.phase = "recovery_required".into();
            if !report.issues.contains(&error.code) {
                report.issues.push(error.code.clone());
            }
            report.issues.push(error.to_string());
            let _ = save(&directory, &report);
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "One anchor loop orders child observation, probes, signals, drain completion and final receipt"
)]
pub(super) fn run_inner(path: &Path, name: &str) -> Result<()> {
    let startup = crate::interface::trace::span("guard.startup");
    native::supported()?;
    let (plan, _) = super::plan::load_verified(path, None)?;
    if plan.version != 3 {
        return Err(Error::new(
            "runtime_plan",
            "private launch plan differs from its generation receipt",
        ));
    }
    storage::verify(&plan.checkout)?;
    let service = plan
        .services
        .get(name)
        .ok_or_else(|| Error::new("runtime_plan", "service is absent from plan"))?;
    let generation = path
        .parent()
        .ok_or_else(|| Error::new("runtime_plan", "plan parent missing"))?;
    #[cfg(target_os = "macos")]
    super::temporary::verify(generation, &service.command)?;
    let directory = generation.join(name);
    storage::identity(&directory)?;
    // Held until this guard exits; Rust opens it close-on-exec, so children
    // never keep it. The kernel releases it with the process: dropping it on
    // return would leave a live guard without its lock, which recovery reads
    // as a guard serving a copy of the project.
    std::mem::forget(hold_folder(&directory)?);
    let own = native::identity(std::process::id())?
        .ok_or_else(|| Error::new("process_identity", "guard identity is unavailable"))?;
    let signals = Arc::new(AtomicBool::new(false));
    let mut controller = super::controller::server::Server::open(path, name, &own)?;
    #[cfg(debug_assertions)]
    startup_fixture(name)?;
    for signal in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register(signal, Arc::clone(&signals))?;
    }
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            match line {
                Ok(line) => {
                    if sender.send(line).is_err() {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = sender.send("STOP".into());
    });
    let mut report = Report {
        #[cfg(target_os = "macos")]
        transferred: Vec::new(),
        compose: None,
        generation_id: plan.generation_id.clone(),
        service: name.into(),
        guard: own,
        phase: "waiting".into(),
        application: None,
        members: Vec::new(),
        exit_code: None,
        signal: None,
        healthy: None,
        cleaned: false,
        issues: Vec::new(),
        escaped: None,
        escaped_members: Vec::new(),
        sandbox: service.command.sandbox.as_ref().map(|sandbox| sandbox.mode),
    };
    save(&directory, &report)?;
    drop(startup);
    // The owner must commit this native receipt before authorizing application execution.
    let wait_for_run = crate::interface::trace::span("guard.wait_for_run");
    let authorization = receiver.recv_timeout(Duration::from_secs(5));
    drop(wait_for_run);
    match authorization.as_deref() {
        Ok("RUN") => {}
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let error = Error::new(
                "process_handshake",
                "Guard timed out after 5 seconds waiting for the manager's launch authorization",
            );
            failed_launch(&directory, &mut report, &error.code, &error.message)?;
            return Err(error);
        }
        _ => {
            report.phase = "cleaned".into();
            report.cleaned = true;
            return save(&directory, &report);
        }
    }
    let receipt = super::plan::verify_storage(path)?;
    let secrets = plan
        .secrets
        .as_ref()
        .map(|snapshot| -> Result<_> { Ok((snapshot, super::plan::project_of(path)?)) })
        .transpose()?;
    #[cfg(not(target_os = "macos"))]
    drop(receipt);
    if let Some(operation) = &service.maintenance {
        return crate::execution::compose::run_maintenance(
            operation,
            &directory,
            &mut report,
            &receiver,
            &signals,
            service.deadline_ms,
        );
    }
    if service.compose.is_some() {
        return crate::execution::compose::run(
            service,
            secrets
                .as_ref()
                .map(|(snapshot, project)| (*snapshot, project.as_path(), &plan.checkout)),
            &directory,
            &mut report,
            &receiver,
            &signals,
            controller.as_mut(),
        );
    }
    // A terminal command is its own session leader on a PTY; it is tracked by its
    // own process group and descendant receipts rather than the guard's group.
    let mut detached = None;
    let mut device = None;
    let mut outputs = None;
    let mut delivering = None;
    let mut command = service.command.clone();
    if let Some((snapshot, project)) = &secrets {
        let resolved = snapshot
            .prepare_native(project, &plan.checkout)
            .and_then(|values| {
                crate::execution::secrets::check_environment_size(service, &values)?;
                Ok(values)
            });
        match resolved {
            Ok(mut values) => command.environment.append(&mut values.native),
            Err(error) => {
                snapshot.cleanup(project)?;
                failed_launch(&directory, &mut report, &error.code, &error.message)?;
                return Err(error);
            }
        }
    }
    #[cfg(target_os = "macos")]
    let (command, mut transfers) =
        match super::ownership::guard(&receipt.root.path, &plan.generation_id, name, command) {
            Ok(owned) => owned,
            Err(error) => {
                if let Some((snapshot, project)) = &secrets {
                    snapshot.cleanup(project)?;
                }
                failed_launch(&directory, &mut report, &error.code, &error.message)?;
                return Err(error);
            }
        };
    let started = if service.borrowed {
        Ok(None)
    } else if let Some(plan) = &service.terminal {
        terminal::open(plan, &command, &directory.join("report.json")).map(|terminal| {
            detached = Some(terminal.detached);
            device = terminal.device;
            outputs = Some(terminal.outputs);
            delivering = Some(terminal.delivering);
            Some(terminal.child)
        })
    } else {
        spawn(&command).map(Some)
    };
    let mut app = match started {
        Ok(child) => child,
        Err(error) => {
            if let Some((snapshot, project)) = &secrets {
                snapshot.cleanup(project)?;
            }
            return failed_launch(
                &directory,
                &mut report,
                &error.code,
                &format!("Guard could not spawn the application ({})", error.message),
            );
        }
    };
    report.application = app
        .as_ref()
        .map(application_identity)
        .transpose()?
        .flatten();
    let running_since = Instant::now();
    if let Some(controller) = controller.as_mut() {
        controller.started();
    }
    report.phase = "running".into();
    let publication = crate::interface::trace::span("guard.application_receipt");
    save(&directory, &report)?;
    drop(publication);
    let outputs_for_app = app.as_mut().filter(|_| detached.is_none()).map(|app| {
        (
            drain(
                app.stdout.take().expect("application stdout"),
                directory.join("stdout.log"),
            ),
            drain(
                app.stderr.take().expect("application stderr"),
                directory.join("stderr.log"),
            ),
        )
    });
    let terminal = device.is_some();
    let follow = service.follow_process_groups;
    let mut last = Report {
        phase: String::new(),
        ..report.clone()
    };
    let mut next_probe = Instant::now();
    let mut probe: Option<(Child, Instant)> = None;
    let mut borrowed_probe_drains: Option<(JoinHandle<()>, JoinHandle<()>)> = None;
    let mut exited = false;
    let mut stopping: Option<Instant> = None;
    let mut clean_since = None;
    // A stalled terminal client is polled with backoff, never at the drain rate.
    let mut delivery_wait = Duration::from_millis(2);
    let mut known = std::collections::BTreeMap::new();
    if follow && let Some(application) = &report.application {
        known.insert(application.pid, application.clone());
    }
    // Watched but never signaled: members that became unreadable and the
    // children of unreadable members. Cleanup waits for them to exit.
    let mut unverifiable = std::collections::BTreeMap::new();
    let _supervising = crate::interface::trace::span("guard.supervise");
    loop {
        crate::interface::trace::count("guard.passes", 1);
        let timed_out = service.job
            && (!exited
                || (follow
                    && stopping.is_none()
                    && (!report.members.is_empty() || !unverifiable.is_empty())))
            && running_since.elapsed() >= Duration::from_millis(service.deadline_ms);
        if timed_out && !report.issues.iter().any(|issue| issue == "job_timeout") {
            report.issues.push("job_timeout".into());
        }
        let legacy_stop = receiver.try_iter().any(|s| s == "STOP");
        let controller_stop = match &mut controller {
            Some(controller) => {
                controller.poll(stopping.is_some() || signals.load(Ordering::SeqCst))
            }
            None => false,
        };
        let stop = (exited && service.terminal.is_some())
            || timed_out
            || signals.load(Ordering::SeqCst)
            || (legacy_stop
                && controller
                    .as_ref()
                    .is_none_or(super::controller::server::Server::legacy))
            || controller_stop
            || detached.as_ref().is_some_and(|d| d.load(Ordering::SeqCst));
        #[cfg(target_os = "macos")]
        {
            transfers.poll(&mut report, stop || stopping.is_some(), |report| {
                save(&directory, report)
            })?;
            known.retain(|_, member| !transfers.excludes(&report, member));
            unverifiable.retain(|_, member| !transfers.excludes(&report, member));
        }
        let begin_stop = stop && stopping.is_none();
        if begin_stop {
            stopping = Some(Instant::now());
            report.phase = "stopping".into();
            if app.is_none() {
                exited = true;
            }
            if !follow {
                let failures = match (&report.application, terminal) {
                    // A closed terminal hangs up the shell's own process group.
                    (Some(application), true) if !exited => native::hangup(application)
                        .err()
                        .map(|error| error.code)
                        .into_iter()
                        .collect(),
                    // The shell already exited: end the descendants it left behind.
                    (_, true) => signal_members(&report.members, false),
                    _ => native::signal(&report.guard, false, true)
                        .err()
                        .map(|error| error.code)
                        .into_iter()
                        .collect(),
                };
                note(&mut report, failures);
            }
        }
        // Keep the exited PTY leader unreaped while discovering its remaining
        // session. Its birth still anchors the numeric SID/PGID during this
        // sweep; after reaping, those numbers must never admit new members.
        let can_reap = if terminal && !exited {
            use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
            // BSD process metadata need not retain a zombie's original birth.
            // A non-reaping wait proves this is still our own waitable child.
            let status = waitid(
                WaitId::Pid(Pid::from_child(app.as_ref().expect("terminal application"))),
                WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
            )
            .map_err(std::io::Error::from)?;
            if status.is_some() {
                for member in native::session(app.as_ref().expect("terminal application").id())? {
                    known.entry(member.pid).or_insert(member);
                }
                true
            } else {
                false
            }
        } else {
            true
        };
        if !exited
            && can_reap
            && let Some(app) = &mut app
            && let Some(status) = app.try_wait()?
        {
            exited = true;
            report.exit_code = status.code();
            report.signal = status.signal();
            report.phase = "exited".into();
        }
        let mut members = native::group(report.guard.pid)?;
        if let Some(device) = device {
            for member in native::on_terminal(device)? {
                if !members.contains(&member) {
                    members.push(member);
                }
            }
        }
        if terminal
            && !exited
            && let Some(application) = &report.application
        {
            for member in native::group(application.pid)? {
                if !members.contains(&member) {
                    members.push(member);
                }
            }
        }
        sweep(&mut known, &mut unverifiable)?;
        report.members = members
            .into_iter()
            .filter(|m| m.pid != report.guard.pid)
            .collect();
        for member in &report.members {
            known.insert(member.pid, member.clone());
        }
        let mut parents = if follow {
            known.values().cloned().collect()
        } else {
            report.members.clone()
        };
        while let Some(parent) = parents.pop() {
            for child in native::children(&parent)? {
                #[cfg(target_os = "macos")]
                if transfers.excludes(&report, &child) {
                    continue;
                }
                if let std::collections::btree_map::Entry::Vacant(entry) = known.entry(child.pid) {
                    entry.insert(child.clone());
                    parents.push(child);
                }
            }
            if known.len() > 4096 {
                return Err(Error::new(
                    "process_capacity",
                    "descendant receipt capacity reached",
                ));
            }
        }
        // A process listed again as a verified member is no longer only watched.
        unverifiable.retain(|pid, _| !known.contains_key(pid));
        #[cfg(target_os = "macos")]
        transfers.retain_pending(&known);
        let mut handoff_pending = |member: &super::model::Native| {
            #[cfg(target_os = "macos")]
            return stopping.is_none() && transfers.awaiting_handoff(member);
            #[cfg(not(target_os = "macos"))]
            {
                let _ = member;
                false
            }
        };
        for member in known.values() {
            retain_member(
                &mut report,
                member,
                terminal || follow,
                &mut handoff_pending,
            )?;
        }
        // Known children that change groups remain evidenced; never replace their birth receipts.
        if let Some(application) = report.application.clone() {
            retain_member(&mut report, &application, terminal || follow, &mut |_| {
                false
            })?;
        }
        if begin_stop && follow {
            save(&directory, &report)?;
            let mut failures = Vec::new();
            for member in &report.members {
                let result = match native::member_group_membership(member, report.guard.pid) {
                    Ok(Some(false)) => native::signal(member, false, false),
                    Ok(_) => continue,
                    Err(error) => Err(error),
                };
                failures.extend(result.err().map(|error| error.code));
            }
            failures.extend(
                native::signal(&report.guard, false, true)
                    .err()
                    .map(|error| error.code),
            );
            note(&mut report, failures);
        }
        if let Some((child, started)) = &mut probe {
            if let Some(status) = child.try_wait()? {
                report.healthy = Some(status.success());
                report
                    .issues
                    .retain(|issue| issue != "probe_timeout" && !issue.starts_with("probe_exit: "));
                if service.borrowed && !status.success() {
                    report
                        .issues
                        .push(format!("probe_exit: readiness command ended with {status}"));
                }
                probe = None;
                next_probe = Instant::now() + Duration::from_millis(500);
            } else if started.elapsed() > Duration::from_secs(2) {
                if let Some(identity) = native::identity(child.id())? {
                    native::signal(&identity, true, false)?;
                }
                child.wait()?;
                report.healthy = Some(false);
                note(&mut report, vec!["probe_timeout".into()]);
                probe = None;
                next_probe = Instant::now() + Duration::from_millis(500);
            }
        }
        drop(
            borrowed_probe_drains
                .take_if(|(stdout, stderr)| stdout.is_finished() && stderr.is_finished()),
        );
        // Only one borrowed probe may write its logs at a time. An inherited
        // pipe must not stall readiness checks indefinitely.
        if stopping.is_none()
            && probe.is_none()
            && borrowed_probe_drains.is_some()
            && Instant::now() >= next_probe + OUTPUT_DRAIN_TIMEOUT
        {
            note(&mut report, vec!["unowned_output_holder".into()]);
        }
        if stopping.is_none()
            && !exited
            && probe.is_none()
            && borrowed_probe_drains.is_none()
            && Instant::now() >= next_probe
            && let Some(Probe::Exec { command }) = &service.probe
        {
            super::plan::verify_storage(path)?;
            let mut child = spawn(command)?;
            // Probe output uses the same private bounded sink without exposing it in inspection.
            let (stdout, stderr) = if service.borrowed {
                ("stdout.log", "stderr.log")
            } else {
                ("probe-stdout.log", "probe-stderr.log")
            };
            let drains = (
                drain(
                    child.stdout.take().expect("probe stdout"),
                    directory.join(stdout),
                ),
                drain(
                    child.stderr.take().expect("probe stderr"),
                    directory.join(stderr),
                ),
            );
            if service.borrowed {
                borrowed_probe_drains = Some(drains);
            }
            probe = Some((child, Instant::now()));
        }
        let delivery_pending = delivering
            .as_ref()
            .is_some_and(|count| count.load(Ordering::SeqCst) > 0);
        if let Some(started) = stopping {
            if started.elapsed() > Duration::from_secs(5) {
                let mut failures = signal_members(&report.members, true);
                if let Some(application) = &report.application
                    && !report.members.contains(application)
                {
                    match native::observe(application) {
                        Ok(native::Observation::Running) => failures.extend(
                            native::signal(application, true, false)
                                .err()
                                .map(|error| error.code),
                        ),
                        // Hub's own unreaped child: its handle is the authority.
                        #[cfg(target_os = "macos")]
                        Ok(native::Observation::Unreadable) if !exited => {
                            if let Some(app) = &mut app {
                                let _ = app.kill();
                            }
                        }
                        Ok(_) => {}
                        Err(error) => failures.push(error.code),
                    }
                }
                note(&mut report, failures);
            }
            if started.elapsed() > Duration::from_secs(10)
                && !(exited
                    && report.members.is_empty()
                    && unverifiable.is_empty()
                    && delivery_pending)
            {
                record_unverifiable(&mut report, &unverifiable)?;
                report.issues.push("cleanup_timeout".into());
                report.phase = "recovery_required".into();
                save(&directory, &report)?;
                break;
            }
        }
        if exited && report.members.is_empty() && unverifiable.is_empty() {
            let since = clean_since.get_or_insert_with(Instant::now);
            if delivery_pending {
                *since = Instant::now();
            }
            if probe.is_none()
                && borrowed_probe_drains.is_none()
                && outputs_for_app
                    .as_ref()
                    .is_none_or(|(stdout, stderr)| stdout.is_finished() && stderr.is_finished())
                && outputs
                    .as_ref()
                    .is_none_or(|outputs| outputs.load(Ordering::SeqCst) == 0)
            {
                report.cleaned = !report.issues.iter().any(|s| s == "process_escaped");
                if report.cleaned
                    && let Some((snapshot, project)) = &secrets
                {
                    snapshot.cleanup(project)?;
                }
                if stopping.is_some() {
                    report.phase = if report.cleaned {
                        "cleaned"
                    } else {
                        "recovery_required"
                    }
                    .into();
                }
                save(&directory, &report)?;
                break;
            }
            if since.elapsed() > OUTPUT_DRAIN_TIMEOUT {
                report.issues.push("unowned_output_holder".into());
                report.phase = "recovery_required".into();
                save(&directory, &report)?;
                break;
            }
        } else {
            clean_since = None;
        }
        if report != last {
            save(&directory, &report)?;
            last = report.clone();
        }
        // The application's exit wakes the guard at once. Afterwards, only
        // draining its output remains when nothing else is left, which takes
        // moments; remaining members are observed at the interval.
        if !exited && let Some(app) = &app {
            native::wait_exit(&[app.id()], Duration::from_millis(20));
        } else if exited && report.members.is_empty() && unverifiable.is_empty() {
            if delivery_pending {
                std::thread::sleep(delivery_wait);
                delivery_wait = (delivery_wait * 2).min(Duration::from_millis(200));
            } else {
                delivery_wait = Duration::from_millis(2);
                std::thread::sleep(delivery_wait);
            }
        } else {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    Ok(())
}

fn failed_launch(directory: &Path, report: &mut Report, code: &str, message: &str) -> Result<()> {
    report.issues.push(code.into());
    report.issues.push(crate::workspaces::model::one_line(
        &format!("{code}: {message}"),
        crate::workspaces::model::MAX_FAILURE_MESSAGE_CHARS,
    ));
    report.phase = "failed".into();
    report.cleaned = true;
    save(directory, report)
}

/// One-shot faults for the fixture-owned manager and its own guard.
#[cfg(debug_assertions)]
fn startup_fixture(name: &str) -> Result<()> {
    let Some(root) = std::env::var_os("HUB_TEST_USER_DIR") else {
        return Ok(());
    };
    let path = PathBuf::from(root).join(format!("guard-startup-{name}"));
    if !fs::metadata(&path).is_ok_and(|file| file.len() <= 32) {
        return Ok(());
    }
    let Ok(fault) = fs::read_to_string(&path) else {
        return Ok(());
    };
    let (next, remaining) = fault.split_once('\n').unwrap_or((&fault, ""));
    if remaining.is_empty() {
        fs::remove_file(path)?;
    } else {
        fs::write(path, remaining)?;
    }
    match next {
        "delay" => std::thread::sleep(Duration::from_secs(10)),
        "fail" => {
            return Err(Error::new(
                "process_guard_busy",
                "fixture guard folder is busy",
            ));
        }
        _ => {}
    }
    Ok(())
}

fn spawn(command: &Command) -> Result<Child> {
    process(command)?
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|cause| unspawned(&command.executable.path, &command.cwd.path, &cause))
}

/// A missing program, script interpreter or working folder all fail alike, so
/// the message names the program and the folder.
fn unspawned(executable: &Path, folder: &Path, cause: &std::io::Error) -> Error {
    Error::io(&format!("start {} in", executable.display()), folder, cause)
}

/// Drops known members that exited and moves those macOS now refuses to
/// describe, because they started a setuid program, to `unverifiable`. Those
/// stay watched, with the readable children they start, until they exit:
/// they never end supervision, are never signaled individually, and keep a
/// run from counting as cleaned while alive.
fn sweep(
    known: &mut std::collections::BTreeMap<u32, super::model::Native>,
    unverifiable: &mut std::collections::BTreeMap<u32, super::model::Native>,
) -> Result<()> {
    let mut left = Vec::new();
    for member in known.values() {
        match native::observe(member)? {
            native::Observation::Running => {}
            native::Observation::Gone => left.push(member.pid),
            #[cfg(target_os = "macos")]
            native::Observation::Unreadable => {
                left.push(member.pid);
                unverifiable.insert(member.pid, member.clone());
            }
        }
    }
    for pid in left {
        known.remove(&pid);
    }
    let mut pending: Vec<_> = unverifiable.values().cloned().collect();
    let mut checked = std::collections::BTreeSet::new();
    while let Some(process) = pending.pop() {
        if !checked.insert(process.pid) {
            continue;
        }
        let children = match native::observe(&process)? {
            native::Observation::Gone => {
                unverifiable.remove(&process.pid);
                continue;
            }
            native::Observation::Running => native::children(&process)?,
            #[cfg(target_os = "macos")]
            native::Observation::Unreadable => native::unverified_children(&process)?,
        };
        for child in children {
            if !known.contains_key(&child.pid) && !unverifiable.contains_key(&child.pid) {
                unverifiable.insert(child.pid, child.clone());
                pending.push(child);
            }
        }
        if unverifiable.len() > 4096 {
            return Err(Error::new(
                "process_capacity",
                "unverifiable process capacity reached",
            ));
        }
    }
    Ok(())
}

/// Signals each member that can still be verified, collecting failures
/// instead of stopping at the first. Unreadable members are left to
/// [`sweep`], which keeps watching them.
fn signal_members(members: &[super::model::Native], force: bool) -> Vec<String> {
    members
        .iter()
        .filter_map(|member| match native::observe(member) {
            Ok(native::Observation::Running) => native::signal(member, force, false)
                .err()
                .map(|error| error.code),
            Ok(_) => None,
            Err(error) => Some(error.code),
        })
        .collect()
}

/// Records each failure code once, however many ticks repeat it.
fn note(report: &mut Report, failures: Vec<String>) {
    for failure in failures {
        if !report.issues.contains(&failure) {
            report.issues.push(failure);
        }
    }
}

/// Keeps watched processes that outlived cleanup as escaped births, so the
/// run is not cleaned and recovery stays blocked until each is gone.
fn record_unverifiable(
    report: &mut Report,
    unverifiable: &std::collections::BTreeMap<u32, super::model::Native>,
) -> Result<()> {
    for process in unverifiable.values() {
        if report.escaped_members.contains(process) {
            continue;
        }
        if report.escaped_members.len() >= 4096 {
            return Err(Error::new(
                "process_escape_capacity",
                "escaped birth receipt capacity reached",
            ));
        }
        report.escaped_members.push(process.clone());
        if !report.issues.iter().any(|issue| issue == "process_escaped") {
            report.issues.push("process_escaped".into());
            report.escaped = Some(native::describe(process.pid));
        }
    }
    Ok(())
}

fn retain_member(
    report: &mut Report,
    member: &super::model::Native,
    follow: bool,
    handoff_pending: &mut impl FnMut(&super::model::Native) -> bool,
) -> Result<()> {
    // Job control and opt-in commands can move descendants into other process
    // groups. Verified descendants stay owned through their ancestry receipts.
    if follow {
        if !report.members.contains(member) && native::member_running(member)? {
            report.members.push(member.clone());
        }
        return Ok(());
    }
    if !report.members.contains(member)
        && let Some(inside) = native::member_group_membership(member, report.guard.pid)?
    {
        // Enumeration and ancestry scans are not atomic. A newly discovered child
        // may already belong to this group; a departed/zombie birth is not an escape.
        if inside || handoff_pending(member) {
            report.members.push(member.clone());
        } else {
            if !report.escaped_members.contains(member) {
                if report.escaped_members.len() >= 4096 {
                    return Err(Error::new(
                        "process_escape_capacity",
                        "escaped birth receipt capacity reached",
                    ));
                }
                report.escaped_members.push(member.clone());
            }
            if !report.issues.iter().any(|s| s == "process_escaped") {
                report.issues.push("process_escaped".into());
                report.escaped = Some(native::describe(member.pid));
            }
        }
    }
    Ok(())
}

fn save(directory: &Path, report: &Report) -> Result<()> {
    super::plan::verify_storage(
        &directory
            .parent()
            .expect("generation parent")
            .join("plan.json"),
    )?;
    storage::atomic(&directory.join("report.json"), &storage::encode(report)?)
}

/// Observes the native birth of a freshly spawned, unreaped child, retrying
/// briefly while the child is still live in case the kernel has not yet made
/// its BSD process metadata visible.
fn application_identity(child: &Child) -> Result<Option<super::model::Native>> {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(identity) = native::identity(child.id())? {
            return Ok(Some(identity));
        }
        let exited = waitid(
            WaitId::Pid(Pid::from_child(child)),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        )
        .map_err(std::io::Error::from)?
        .is_some();
        if exited {
            return Ok(None);
        }
        if Instant::now() >= deadline {
            return Err(Error::new(
                "process_identity",
                "application birth remained unavailable while the child was still live",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn drain(stream: impl Read + Send + 'static, path: PathBuf) -> JoinHandle<()> {
    std::thread::spawn(move || {
        if let Err(error) = write_log(stream, &path) {
            // A durable fault marker prevents a log failure being mistaken for healthy supervision.
            let _ = storage::atomic(
                &path.with_extension("error"),
                &storage::encode(&error.code).unwrap_or_default(),
            );
        }
    })
}

fn write_log(mut stream: impl Read, path: &Path) -> Result<()> {
    let mut file = open_log(path)?;
    let mut length = usize::try_from(file.metadata()?.len()).unwrap_or(LOG_LIMIT);
    let mut buffer = [0; 8192];
    loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        if length + count > LOG_LIMIT {
            drop(file);
            for index in (1..=2).rev() {
                let source = if index == 1 {
                    path.to_owned()
                } else {
                    path.with_extension("log.1")
                };
                let target = path.with_extension(format!("log.{index}"));
                if source.exists() {
                    storage::regular(&source)?;
                    if target.exists() {
                        storage::regular(&target)?;
                    }
                    fs::rename(source, target)?;
                }
            }
            file = open_log(path)?;
            let marker = b"[hub: older output rotated; at most three files retained]\n";
            file.write_all(marker)?;
            length = marker.len();
        }
        file.write_all(&buffer[..count])?;
        length += count;
    }
}

fn open_log(path: &Path) -> Result<File> {
    super::plan::verify_storage(
        &path
            .parent()
            .and_then(Path::parent)
            .expect("generation directory")
            .join("plan.json"),
    )?;
    if fs::symlink_metadata(path).is_ok() {
        storage::regular(path)?;
    }
    Ok(storage::options().create(true).append(true).open(path)?)
}
