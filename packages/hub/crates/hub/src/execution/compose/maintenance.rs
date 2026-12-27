//! Finite commands on exact owned containers, serialized with group cleanup.

use super::recreate::Recreation;
#[cfg(unix)]
use super::{
    Command, Members, Object, Plan, Receipt, Report, process, recreate, resources, storage,
};
#[cfg(any(unix, test))]
use super::{Error, Result};
use crate::features::configuration::model::ComposeStep as ConfiguredStep;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Maintenance {
    pub(crate) generation: String,
    pub(crate) target: String,
    pub(crate) service: Option<String>,
    pub(crate) steps: Vec<Step>,
    /// The member's settings for [`Step::Recreate`], frozen at admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) recreation: Option<Recreation>,
}

/// Private execution request. Group controls need no member selector; commands do.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) target: String,
    pub(crate) service: Option<String>,
    pub(crate) steps: Vec<Step>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Step {
    Exec(Vec<String>),
    ExecAuto(Vec<String>),
    ExecDirect(Vec<String>),
    Restart { wait_ready: bool },
    Recreate { wait_ready: bool },
    Pause,
    Resume { wait_ready: bool },
}

impl From<&ConfiguredStep> for Step {
    fn from(step: &ConfiguredStep) -> Self {
        match step {
            ConfiguredStep::Exec(argv) => Self::Exec(argv.clone()),
            ConfiguredStep::ExecDirect(argv) => Self::ExecDirect(argv.clone()),
            ConfiguredStep::Restart { wait_ready } => Self::Restart {
                wait_ready: *wait_ready,
            },
        }
    }
}

#[cfg(unix)]
impl Request {
    /// Whether this operation applies a member's current configuration.
    pub(crate) fn recreates(&self) -> bool {
        self.steps
            .iter()
            .any(|step| matches!(step, Step::Recreate { .. }))
    }
}

#[cfg(any(unix, test))]
impl Request {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.target.is_empty() || self.steps.is_empty() || self.steps.len() > 32 {
            return Err(Error::new(
                "compose_operation",
                "select a target and 1–32 steps",
            ));
        }
        if let Some(service) = &self.service {
            crate::features::configuration::validate_compose_service(service, "/service")
                .map_err(|(_, message)| Error::new("compose_service", message))?;
        }
        for step in &self.steps {
            if !matches!(step, Step::Pause | Step::Resume { .. }) && self.service.is_none() {
                return Err(Error::new(
                    "compose_service",
                    "exec, restart and recreate require a member",
                ));
            }
            if let Step::Exec(argv) | Step::ExecAuto(argv) | Step::ExecDirect(argv) = step {
                crate::features::configuration::validate_compose_argv(argv, "/exec")
                    .map_err(|(_, message)| Error::new("compose_operation", message))?;
            }
        }
        if self.steps.iter().any(|step| {
            matches!(
                step,
                Step::Pause | Step::Resume { .. } | Step::Recreate { .. }
            )
        }) && self.steps.len() != 1
        {
            return Err(Error::new(
                "compose_operation",
                "pause, resume and recreate must be the only step",
            ));
        }
        Ok(())
    }
}

/// Written before remote launch. Retained until remote process-group absence is
/// verified, including after a lost Docker response or a killed Hub guard.
#[cfg(unix)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Remote {
    container: Object,
    directory: String,
}

/// Engine identity for a direct exec, written before sending its start request.
#[cfg(unix)]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Direct {
    container: Object,
    id: String,
}

#[cfg(unix)]
#[derive(Deserialize)]
#[serde(untagged)]
enum ContainerOperation {
    Guarded(Remote),
    Direct(Direct),
}

#[cfg(unix)]
const CONTAINER_OPERATION: &str = "container-operation.json";
pub(crate) const DIRECT_EXEC_FALLBACK: &str = "compose_direct_exec_fallback";

#[cfg(unix)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Restart {
    container: Object,
    started_at: serde_json::Value,
}

#[cfg(unix)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PauseIntent {
    container: Object,
    paused: bool,
}

#[cfg(unix)]
pub(super) struct Group {
    /// The group's plan with the current settings of its recreated members.
    pub(super) plan: Plan,
    pub(super) command: Command,
    checkout: PathBuf,
    pub(super) directory: PathBuf,
    pub(super) receipt: Receipt,
    probe: Option<crate::execution::process::model::Probe>,
}

#[cfg(unix)]
impl Maintenance {
    /// Whether a group control affects `service`: the selected member, or every
    /// long-running member when none is selected.
    fn selects(&self, service: &str, completed: &std::collections::BTreeSet<String>) -> bool {
        !completed.contains(service) && self.service.as_deref().is_none_or(|s| s == service)
    }

    fn group(&self, directory: &Path) -> Result<Group> {
        if !crate::workspaces::model::valid_id(&self.generation) {
            return Err(Error::new("compose_operation", "invalid source generation"));
        }
        let own = super::super::process::plan::verify_storage(
            &directory.parent().expect("generation").join("plan.json"),
        )?;
        let path = directory
            .parent()
            .and_then(Path::parent)
            .expect("generations")
            .join(&self.generation)
            .join("plan.json");
        let receipt = super::super::process::plan::verify_storage(&path)?;
        if receipt.workspace_id != own.workspace_id
            || receipt.root_id != own.root_id
            || receipt.generation_id != self.generation
        {
            return Err(Error::new(
                "compose_operation",
                "source belongs to another workspace",
            ));
        }
        let mut source: super::super::process::model::Plan =
            super::super::process::plan::load(&path, &receipt.plan_digest)?;
        let service = source
            .services
            .remove(&self.target)
            .ok_or_else(|| Error::new("compose_operation", "source target missing"))?;
        let plan = service
            .compose
            .ok_or_else(|| Error::new("compose_operation", "source is not Compose"))?;
        if self.service.as_ref().is_some_and(|service| {
            plan.model["services"].get(service).is_none()
                || super::resolve::completed_services(&plan.model).contains(service)
        }) {
            return Err(Error::new(
                "compose_service",
                "select a long-running member of this Compose target",
            ));
        }
        let directory = path.parent().expect("source generation").join(&self.target);
        let report: Report = storage::decode(&storage::read(&directory.join("report.json"))?)?;
        let mut receipt = report
            .compose
            .ok_or_else(|| Error::new("compose_not_running", "source has no container receipts"))?;
        if !receipt.sealed || !receipt.creation_settled {
            return Err(Error::new(
                "compose_not_running",
                "source is not a settled live group",
            ));
        }
        let members = Members::load(&directory)?;
        members.admit(&mut receipt);
        Ok(Group {
            plan: members.apply(&plan).into_owned(),
            command: service.command,
            checkout: source.checkout.path,
            directory,
            receipt,
            probe: service.probe,
        })
    }
}

#[cfg(unix)]
pub(super) fn lock_group(directory: &Path, cancelled: &impl Fn() -> bool) -> Result<File> {
    let path = directory.join("maintenance.lock");
    let file = storage::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    storage::regular(&path)?;
    loop {
        if cancelled() {
            return Err(Error::new(
                "compose_cancelled",
                "container operation cancelled while waiting for the group",
            ));
        }
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(50)),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

#[cfg(unix)]
pub(super) fn pending(directory: &Path) -> Result<()> {
    if std::fs::read_dir(directory)?.any(|entry| {
        entry.map_or(true, |entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // An operation has no effects before its blocker has its final name, so
            // a write that was cut short owns nothing.
            name.starts_with("maintenance-owner-") && !name.ends_with(".pending")
        })
    }) {
        return Err(Error::new(
            "compose_maintenance_pending",
            "container operation still owns remote completion; recover its operation before stopping the group",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn blocker(group: &Group, directory: &Path) -> PathBuf {
    group.directory.join(format!(
        "maintenance-owner-{}",
        directory
            .parent()
            .and_then(Path::file_name)
            .expect("generation")
            .to_string_lossy()
    ))
}

#[cfg(unix)]
pub(super) fn retire_local(group: &Group, directory: &Path, receipt: &Path) -> Result<()> {
    for path in [blocker(group, directory), receipt.to_path_buf()] {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(unix)]
impl Group {
    fn stopping(&self) -> bool {
        storage::read(&self.directory.join("report.json"))
            .and_then(|b| storage::decode::<Report>(&b))
            .map_or(true, |r| {
                r.cleaned
                    || matches!(
                        r.phase.as_str(),
                        "stopping" | "cleaned" | "failed" | "recovery_required"
                    )
            })
    }

    fn container(&self, service: &str) -> Result<Object> {
        let (live, _) = resources::inspect(&self.plan, &self.command)?;
        resources::consistent(&self.receipt, &live)?;
        live.containers
            .values()
            .find(|c| {
                c.labels
                    .get("com.docker.compose.service")
                    .map(String::as_str)
                    == Some(service)
            })
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    "compose_container_missing",
                    "owned service container is absent",
                )
            })
    }

    pub(super) fn state(&self, container: &Object, deadline: Instant) -> Result<serde_json::Value> {
        self.plan
            .engine_with_timeout(&self.command, call(deadline)?)?;
        Ok(resources::diagnostic_containers(
            &self.plan,
            &self.command,
            &[container],
            call(deadline)?,
        )?
        .remove(0))
    }

    fn exec(
        &self,
        container: &Object,
        args: &[&str],
        deadline: Instant,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Vec<u8>> {
        self.state(container, deadline)?;
        let mut command = vec!["container", "exec", container.id.as_str()];
        command.extend_from_slice(args);
        process::run(
            &self.command,
            &self.plan.endpoint,
            &command,
            call(deadline)?,
            cancelled,
        )
    }
}

/// One Docker call's timeout: what remains of `deadline`, at most ten seconds.
#[cfg(unix)]
fn call(deadline: Instant) -> Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(Error::new(
            "compose_timeout",
            "container operation deadline exceeded",
        ));
    }
    Ok(remaining.min(Duration::from_secs(10)))
}

/// Settling a known completion and recovering an unknown one may run past the
/// operation's deadline, with a fresh bounded budget per Docker call and no
/// cancellation, so remote effects are always reconciled.
#[cfg(unix)]
pub(super) fn recovery() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

/// How far away an operation without a deadline puts its `Instant`: beyond any
/// real run, and small enough for every platform's clock to represent.
#[cfg(unix)]
const UNBOUNDED: Duration = Duration::from_hours(100 * 365 * 24);

/// The operation's deadline. A command without one (`NO_DEADLINE_MS`) or with
/// one past `UNBOUNDED` ends only on completion, `STOP` or cancellation.
#[cfg(unix)]
fn operation_deadline(started: Instant, timeout_ms: u64) -> Instant {
    started + Duration::from_millis(timeout_ms).min(UNBOUNDED)
}

/// The remote GNU `timeout` duration for what remains of `deadline`; `0`
/// disables it when the operation has no deadline.
#[cfg(unix)]
fn remote_budget(deadline: Instant) -> String {
    let budget = deadline.saturating_duration_since(Instant::now());
    if budget > UNBOUNDED / 2 {
        "0".into()
    } else {
        format!("{}s", budget.as_secs_f64().max(0.001))
    }
}

#[cfg(unix)]
pub(crate) fn run_maintenance(
    operation: &Maintenance,
    directory: &Path,
    report: &mut Report,
    receiver: &Receiver<String>,
    signals: &AtomicBool,
    timeout_ms: u64,
) -> Result<()> {
    let started = Instant::now();
    let deadline = operation_deadline(started, timeout_ms);
    for stream in ["stdout", "stderr"] {
        let path = directory.join(format!("{stream}.log"));
        if !path.exists() {
            storage::atomic(&path, b"")?;
        }
    }
    let stopped = std::cell::Cell::new(false);
    let cancelled = || {
        if signals.load(Ordering::SeqCst) || receiver.try_iter().any(|s| s == "STOP") {
            stopped.set(true);
        }
        stopped.get() || Instant::now() >= deadline
    };
    let held = operation
        .group(directory)
        .and_then(|group| lock_group(&group.directory, &cancelled));
    let result = (|| {
        held.as_ref().map_err(Clone::clone)?;
        // The operation that held the lock before this one can have recreated a member.
        let group = &operation.group(directory)?;
        pending(&group.directory)?;
        let cancelled = || cancelled() || group.stopping();
        if cancelled() {
            return Err(Error::new(
                "compose_cancelled",
                "source is stopping or operation was cancelled",
            ));
        }
        report.phase = "running".into();
        save(directory, report)?;
        let (code, started) = perform(group, operation, directory, report, deadline, &cancelled)?;
        if code == 0 {
            await_observation(group, operation, started.as_deref(), deadline, &cancelled);
        }
        Ok(code)
    })();
    // A lost launch/stop reply leaves a remote receipt. Never release the
    // borrowing execution until a fresh container-side observation settles it.
    let cleanup = recover_maintenance(operation, directory);
    drop(held);
    report.cleaned = cleanup.is_ok();
    // The operation's own failure comes first: a cleanup failure often follows
    // from it and must not hide it.
    match result {
        Ok(code) => report.exit_code = Some(code),
        Err(error) => {
            report.exit_code = (error.code != "compose_direct_exec_unverified").then_some(1);
            report.issues.push(error.code.clone());
            report.issues.push(error.to_string());
        }
    }
    if let Err(error) = cleanup {
        report.issues.push(error.to_string());
    }
    if Instant::now() >= deadline {
        report.issues.push("job_timeout".into());
    }
    report.phase = if report.cleaned {
        "exited"
    } else {
        "recovery_required"
    }
    .into();
    save(directory, report)
}

/// Returns the operation's exit code and the start Docker confirmed for a restarted
/// or recreated member.
#[cfg(unix)]
fn perform(
    group: &Group,
    operation: &Maintenance,
    directory: &Path,
    report: &mut Report,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<(i32, Option<String>)> {
    match operation.steps.as_slice() {
        [Step::Pause | Step::Resume { .. }] => {
            return Ok((
                control(group, operation, directory, deadline, cancelled)?,
                None,
            ));
        }
        [Step::Recreate { wait_ready }] => {
            let started = recreate::recreate(
                group,
                operation,
                directory,
                *wait_ready,
                deadline,
                cancelled,
            )?;
            return Ok((0, Some(started)));
        }
        _ => {}
    }
    let container = group.container(
        operation
            .service
            .as_deref()
            .ok_or_else(|| Error::new("compose_service", "member required"))?,
    )?;
    perform_steps(
        group,
        &container,
        directory,
        &operation.steps,
        deadline,
        cancelled,
        || {
            if !report
                .issues
                .iter()
                .any(|issue| issue == DIRECT_EXEC_FALLBACK)
            {
                report.issues.push(DIRECT_EXEC_FALLBACK.into());
                save(directory, report)?;
            }
            Ok(())
        },
    )
}

/// Returns the last exit code and the start Docker confirmed for the last restart.
#[cfg(unix)]
fn perform_steps(
    group: &Group,
    container: &Object,
    directory: &Path,
    steps: &[Step],
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
    mut record_fallback: impl FnMut() -> Result<()>,
) -> Result<(i32, Option<String>)> {
    #[cfg(not(unix))]
    let _ = &mut record_fallback;
    let mut restarted = None;
    for (index, step) in steps.iter().enumerate() {
        interrupted(deadline, cancelled, "container sequence")?;
        let code = match step {
            Step::Exec(argv) => execute(
                group, container, directory, index, argv, deadline, cancelled,
            )?,
            Step::ExecAuto(argv) => {
                match execute(
                    group, container, directory, index, argv, deadline, cancelled,
                ) {
                    #[cfg(unix)]
                    Err(error) if error.code == "exec_prerequisite_missing" => {
                        save_output(
                            directory,
                            "stderr",
                            format!(
                                "Hub: {}. Using direct Docker exec. Cancelling Hub may leave the container command running.\n",
                                error.message
                            ).as_bytes(),
                        )?;
                        record_fallback()?;
                        execute_direct(group, container, directory, argv, deadline, cancelled)?
                    }
                    result => result?,
                }
            }
            #[cfg(unix)]
            Step::ExecDirect(argv) => {
                execute_direct(group, container, directory, argv, deadline, cancelled)?
            }
            #[cfg(not(unix))]
            Step::ExecDirect(_) => {
                return Err(Error::new(
                    "runtime_platform",
                    "direct Docker exec requires a Unix socket",
                ));
            }
            Step::Restart { wait_ready } => {
                restarted = Some(restart(
                    group,
                    container,
                    directory,
                    *wait_ready,
                    deadline,
                    cancelled,
                )?);
                continue;
            }
            Step::Pause | Step::Resume { .. } | Step::Recreate { .. } => {
                return Err(Error::new(
                    "compose_operation",
                    "controls cannot be mixed with member commands",
                ));
            }
        };
        if code != 0 {
            return Ok((code, restarted));
        }
    }
    Ok((0, restarted))
}

#[cfg(unix)]
fn execute_direct(
    group: &Group,
    container: &Object,
    directory: &Path,
    argv: &[String],
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<i32> {
    use super::direct_exec;

    group.state(container, deadline)?;
    let endpoint = &group.plan.endpoint;
    let id = direct_exec::create(endpoint, &container.id, argv, deadline, cancelled)?;
    interrupted(deadline, cancelled, "direct exec before start")?;
    let receipt = directory.join(CONTAINER_OPERATION);
    let direct = Direct {
        id,
        container: container.clone(),
    };
    storage::atomic(&receipt, &storage::encode(&direct)?)?;
    storage::atomic(
        &blocker(group, directory),
        b"direct exec completion pending",
    )?;

    let (stdout, stderr) = direct_exec::attach(endpoint, &direct.id, deadline, cancelled)
        .map_err(|error| direct_unverified(&error))?;
    let code = direct_exec::exit_code(endpoint, &container.id, &direct.id, deadline, cancelled)
        .map_err(|error| direct_unverified(&error))?;
    save_output(directory, "stdout", &stdout)?;
    save_output(directory, "stderr", &stderr)?;
    retire_local(group, directory, &receipt)?;
    Ok(code)
}

#[cfg(unix)]
fn direct_unverified(error: &Error) -> Error {
    Error::new(
        "compose_direct_exec_unverified",
        format!(
            "Direct exec completion could not be verified; the container command may still be running ({error})"
        ),
    )
}

/// Checks the deadline before cancellation, because the operation's
/// cancellation also reports an expired deadline.
#[cfg(unix)]
pub(super) fn interrupted(
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
    operation: &str,
) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(Error::new(
            "compose_timeout",
            format!("{operation} deadline exceeded"),
        ));
    }
    if cancelled() {
        return Err(Error::new(
            "compose_cancelled",
            format!("{operation} cancelled"),
        ));
    }
    Ok(())
}

/// Polls start at 250 ms and double up to 5 s while the observation is unchanged.
#[cfg(unix)]
pub(super) fn backoff(interval: Duration, changed: bool) -> Duration {
    if changed {
        Duration::from_millis(250)
    } else {
        (interval * 2).min(Duration::from_secs(5))
    }
}

/// Waits `interval`, returning early at the deadline or on cancellation, which
/// is checked every 250 ms.
#[cfg(unix)]
pub(super) fn pause(interval: Duration, deadline: Instant, cancelled: &impl Fn() -> bool) {
    let until = (Instant::now() + interval).min(deadline);
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || cancelled() {
            return;
        }
        std::thread::sleep(left.min(Duration::from_millis(250)));
    }
}

#[cfg(unix)]
fn save(directory: &Path, report: &Report) -> Result<()> {
    super::verify_directory(directory)?;
    storage::atomic(&directory.join("report.json"), &storage::encode(report)?)
}

/// Journal each state change separately. Unknown delivery pins the source until
/// a fresh exact-object observation proves that change completed; never replay it.
#[expect(
    clippy::too_many_lines,
    reason = "One group control preflights the entire selection before journaling and settling each exact-container effect"
)]
#[cfg(unix)]
fn control(
    group: &Group,
    operation: &Maintenance,
    directory: &Path,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<i32> {
    let (paused, wait_ready) = match operation.steps.as_slice() {
        [Step::Pause] => (true, false),
        [Step::Resume { wait_ready }] => (false, *wait_ready),
        _ => return Err(Error::new("compose_operation", "invalid control steps")),
    };
    let (live, _) = resources::inspect_until(&group.plan, &group.command, deadline)?;
    resources::consistent(&group.receipt, &live)?;
    let completed = super::resolve::completed_services(&group.plan.model);
    let selected: Vec<_> = live
        .containers
        .values()
        .filter(|object| {
            object
                .labels
                .get("com.docker.compose.service")
                .is_some_and(|service| operation.selects(service, &completed))
        })
        .collect();
    let expected = operation.service.as_ref().map_or_else(
        || {
            group.plan.model["services"]
                .as_object()
                .map_or(0, serde_json::Map::len)
                .saturating_sub(completed.len())
        },
        |_| 1,
    );
    if selected.is_empty() || selected.len() != expected {
        return Err(Error::new(
            "compose_container_missing",
            "selected group members are absent",
        ));
    }
    // Preflight the complete selection before changing any member.
    if wait_ready
        && operation.service.is_none()
        && matches!(
            group.probe,
            Some(crate::execution::process::model::Probe::Exec { .. })
        )
    {
        return Err(Error::new(
            "compose_probe",
            "group resume wait does not support exec readiness",
        ));
    }
    for container in &selected {
        let state = group.state(container, deadline)?;
        if state["Running"] != true {
            return Err(Error::new(
                "compose_not_running",
                "pause/resume requires running containers",
            ));
        }
        if wait_ready && operation.service.is_some() && state["Health"]["Status"].as_str().is_none()
        {
            return Err(Error::new(
                "compose_healthcheck",
                "member --wait-ready requires an enabled health check",
            ));
        }
    }
    for container in &selected {
        interrupted(deadline, cancelled, "container control")?;
        if group.state(container, deadline)?["Paused"] == paused {
            continue;
        }
        let intent = directory.join("pause-operation.json");
        storage::atomic(
            &intent,
            &storage::encode(&PauseIntent {
                container: (*container).clone(),
                paused,
            })?,
        )?;
        storage::atomic(
            &blocker(group, directory),
            b"pause/resume completion pending",
        )?;
        match process::launched(
            &group.command,
            &group.plan.endpoint,
            &[
                "container",
                if paused { "pause" } else { "unpause" },
                &container.id,
            ],
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(10)),
            cancelled,
        ) {
            Err(error) => {
                retire_local(group, directory, &intent)?;
                return Err(error);
            }
            Ok(result) => {
                if result.is_err()
                    && group
                        .state(container, deadline)
                        .is_ok_and(|state| state["Running"] == false)
                {
                    // A non-zero Docker exit can be a lost reply. Only retire
                    // here when exact observation proves pause cannot persist.
                    retire_local(group, directory, &intent)?;
                }
                result?;
            }
        }
        loop {
            interrupted(deadline, cancelled, "container control")?;
            if group.state(container, deadline)?["Paused"] == paused {
                retire_local(group, directory, &intent)?;
                break;
            }
            pause(Duration::from_millis(250), deadline, cancelled);
        }
    }
    if wait_ready {
        let mut interval = Duration::from_millis(250);
        loop {
            interrupted(deadline, cancelled, "container resume readiness")?;
            let ready = if operation.service.is_some() {
                // Member selection was already checked to contain exactly one container.
                let state = group.state(selected[0], deadline)?;
                state["Running"] == true
                    && state["Paused"] == false
                    && state["Health"]["Status"] == "healthy"
            } else {
                // Combine the guard's verified Docker readiness with a fresh
                // authored HTTP/TCP probe, without loading workspace history.
                source_ready(group, deadline)?
            };
            if ready {
                break;
            }
            pause(interval, deadline, cancelled);
            interval = backoff(interval, false);
        }
    }
    Ok(0)
}

/// How long a settled pause, resume or restart waits for the group's monitor to
/// save it. The monitor answers with its next full Docker observation, after any
/// it is already making, and each takes several seconds on a loaded machine. A
/// monitor that stopped answering is reported by its own failure path.
#[cfg(unix)]
const OBSERVATION_WAIT: Duration = Duration::from_secs(30);

/// Asks the group's monitor for a fresh observation and waits until its saved
/// receipt shows every selected member in the state the operation's last pause,
/// resume, restart or recreation left it in, so the result reports the state
/// Docker confirmed. `started` is the start confirmed for a restarted or
/// recreated member. An operation that only ran commands returns at once. The
/// containers have already changed: a monitor that stops, cannot be asked, or
/// does not answer in time, and a saved report that cannot be read, leave the
/// result to the monitor's next observation instead of failing the operation.
#[cfg(unix)]
fn await_observation(
    group: &Group,
    operation: &Maintenance,
    started: Option<&str>,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) {
    let Some(change) = operation.steps.iter().rev().find(|step| {
        !matches!(
            step,
            Step::Exec(_) | Step::ExecAuto(_) | Step::ExecDirect(_)
        )
    }) else {
        return;
    };
    let shows = |status: &super::ContainerStatus| match change {
        Step::Restart { wait_ready } | Step::Recreate { wait_ready } => {
            status.started_at.as_deref() == started
                && (!wait_ready || status.health.as_deref() == Some("healthy"))
        }
        step => status.paused == matches!(step, Step::Pause),
    };
    let completed = super::resolve::completed_services(&group.plan.model);
    let deadline = deadline.min(Instant::now() + OBSERVATION_WAIT);
    if storage::atomic(&group.directory.join(super::OBSERVE_REQUEST), b"").is_err() {
        return;
    }
    loop {
        let saved = storage::read(&group.directory.join("report.json"))
            .and_then(|bytes| storage::decode::<Report>(&bytes));
        let observed = saved
            .ok()
            .and_then(|report| report.compose)
            .is_some_and(|receipt| {
                let mut selected = receipt
                    .statuses
                    .iter()
                    .filter(|(service, _)| operation.selects(service, &completed))
                    .peekable();
                selected.peek().is_some() && selected.all(|(_, status)| shows(status))
            });
        if observed || cancelled() || Instant::now() >= deadline {
            return;
        }
        pause(Duration::from_millis(50), deadline, cancelled);
    }
}

#[cfg(unix)]
fn source_ready(group: &Group, deadline: Instant) -> Result<bool> {
    use crate::execution::process::{model::Probe, probes};
    let (receipt, healthy) = resources::inspect_until(&group.plan, &group.command, deadline)?;
    resources::consistent(&group.receipt, &receipt)?;
    if !healthy || receipt.paused() {
        return Ok(false);
    }
    Ok(match &group.probe {
        Some(Probe::Http { port, path }) => probes::answer_until(
            *port,
            Some(path),
            deadline.min(Instant::now() + Duration::from_secs(2)),
        )
        .is_ok(),
        Some(Probe::Tcp { port }) => probes::answer_until(
            *port,
            None,
            deadline.min(Instant::now() + Duration::from_secs(2)),
        )
        .is_ok(),
        Some(Probe::Exec { .. }) => {
            return Err(Error::new(
                "compose_probe",
                "group resume wait does not support exec readiness",
            ));
        }
        Some(Probe::Compose) | None => true,
    })
}

/// Returns the new `StartedAt` that Docker confirmed.
#[cfg(unix)]
fn restart(
    group: &Group,
    container: &Object,
    directory: &Path,
    wait: bool,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<String> {
    let before = group.state(container, deadline)?;
    if wait && before["Health"]["Status"].as_str().is_none() {
        return Err(Error::new(
            "compose_healthcheck",
            "--wait-ready requires an enabled container health check",
        ));
    }
    if before["StartedAt"].as_str().is_none() {
        return Err(Error::new(
            "compose_output",
            "container start identity missing",
        ));
    }
    let intent = directory.join("restart-operation.json");
    storage::atomic(
        &intent,
        &storage::encode(&Restart {
            container: container.clone(),
            started_at: before["StartedAt"].clone(),
        })?,
    )?;
    storage::atomic(&blocker(group, directory), b"restart completion pending")?;
    // A refusal before Docker was spawned proves no restart was requested, so
    // recovery must not wait for a `StartedAt` change that cannot happen.
    // Without `--time`, Docker applies the container's own stop grace period.
    match process::launched(
        &group.command,
        &group.plan.endpoint,
        &["container", "restart", &container.id],
        deadline.saturating_duration_since(Instant::now()),
        cancelled,
    ) {
        Err(refused) => {
            retire_local(group, directory, &intent)?;
            return Err(refused);
        }
        Ok(result) => {
            result?;
        }
    }
    let mut interval = Duration::ZERO;
    let mut last = None;
    loop {
        interrupted(deadline, cancelled, "container restart")?;
        let state = group.state(container, deadline)?;
        if state["Running"] == true
            && let Some(started) = state["StartedAt"].as_str()
            && before["StartedAt"] != started
            && (!wait || state["Health"]["Status"] == "healthy")
        {
            retire_local(group, directory, &intent)?;
            return Ok(started.to_owned());
        }
        let observed = (
            state["Running"].clone(),
            state["StartedAt"].clone(),
            state["Health"]["Status"].clone(),
        );
        interval = backoff(interval, last.as_ref() != Some(&observed));
        last = Some(observed);
        pause(interval, deadline, cancelled);
    }
}

#[cfg(unix)]
const PREREQUISITES: &str = r#"for tool in setsid timeout cat head mkfifo mkdir mv date touch rm sleep; do command -v "$tool" >/dev/null || { printf '%s' "$tool"; exit 0; }; done
case "$(timeout --version 2>/dev/null)" in *'GNU coreutils'*) ;; *) printf '%s' 'GNU timeout'; exit 0;; esac
test -r /proc/self/stat || { printf '%s' '/proc/self/stat'; exit 0; }
umask 077
mkdir -- "$1" 2>/dev/null || printf '%s' 'a writable /tmp'"#;

/// Checks the member's tools, then creates the operation's remote folder.
#[cfg(unix)]
fn prepare(
    group: &Group,
    remote: &Remote,
    directory: &Path,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    group.state(&remote.container, deadline)?;
    let args = [
        "container",
        "exec",
        &remote.container.id,
        "/bin/sh",
        "-c",
        PREREQUISITES,
        "hub",
        &remote.directory,
    ];
    let started = Instant::now();
    let timeout = call(deadline)?;
    let (missing, stderr, status) = process::exited(
        &group.command,
        &group.plan.endpoint,
        &args,
        timeout,
        cancelled,
    )?;
    if !status.success() {
        if missing_shell(&stderr) {
            return Err(missing_prerequisite("/bin/sh"));
        }
        save_output(directory, "stderr", &stderr)?;
        return Err(process::failed(
            &args,
            started.elapsed(),
            timeout,
            status,
            &stderr,
        ));
    }
    if !missing.is_empty() {
        let name = std::str::from_utf8(&missing)
            .ok()
            .filter(|name| {
                [
                    "setsid",
                    "timeout",
                    "cat",
                    "head",
                    "mkfifo",
                    "mkdir",
                    "mv",
                    "date",
                    "touch",
                    "rm",
                    "sleep",
                    "GNU timeout",
                    "/proc/self/stat",
                    "a writable /tmp",
                ]
                .contains(name)
            })
            .ok_or_else(|| Error::new("compose_output", "invalid exec prerequisite response"))?;
        return Err(missing_prerequisite(name));
    }
    Ok(())
}

#[cfg(unix)]
fn missing_prerequisite(name: &str) -> Error {
    Error::new(
        "exec_prerequisite_missing",
        format!("Container is missing {name} for supervised exec"),
    )
}

#[cfg(unix)]
fn missing_shell(stderr: &[u8]) -> bool {
    let stderr = String::from_utf8_lossy(stderr);
    (stderr.contains("exec: \"/bin/sh\"") || stderr.contains("exec /bin/sh:"))
        && (stderr.contains("no such file or directory")
            || stderr.contains("executable file not found"))
}

/// Runs the Docker call that submits a member command or recreates a member. A
/// failure's own stderr goes to the operation's private log, which the public
/// error points to.
#[cfg(unix)]
pub(super) fn submit(
    group: &Group,
    directory: &Path,
    args: &[&str],
    timeout: Duration,
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    let started = Instant::now();
    let (_, stderr, status) = process::exited(
        &group.command,
        &group.plan.endpoint,
        args,
        timeout,
        cancelled,
    )?;
    if status.success() {
        return Ok(());
    }
    save_output(directory, "stderr", &stderr)?;
    Err(process::failed(
        args,
        started.elapsed(),
        timeout,
        status,
        &stderr,
    ))
}

#[cfg(unix)]
fn execute(
    group: &Group,
    container: &Object,
    directory: &Path,
    index: usize,
    argv: &[String],
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<i32> {
    let generation = directory
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error::new("compose_operation", "operation identity missing"))?;
    let remote = Remote {
        container: container.clone(),
        directory: format!("/tmp/.hub-exec-{generation}-{index}"),
    };
    // Prerequisites, including the remote folder, fail before remote authority is
    // journaled or a user command is submitted, so they never retain the group.
    // GNU timeout owns a finite process group on the daemon host.
    prepare(group, &remote, directory, deadline, cancelled)?;
    storage::atomic(
        &directory.join(CONTAINER_OPERATION),
        &storage::encode(&remote)?,
    )?;
    storage::atomic(
        &blocker(group, directory),
        b"remote command completion pending",
    )?;
    let seconds = remote_budget(deadline);
    let mut invocation = vec![
        "container",
        "exec",
        "--detach",
        &container.id,
        "setsid",
        "/bin/sh",
        "-c",
        include_str!("maintenance-launch.sh"),
        "hub",
        &remote.directory,
        &seconds,
    ];
    invocation.extend(argv.iter().map(String::as_str));
    submit(group, directory, &invocation, call(deadline)?, cancelled)?;
    let mut interval = Duration::ZERO;
    let mut last = String::new();
    let code = loop {
        interrupted(deadline, cancelled, "container command")?;
        let status = remote_status(group, &remote, false, deadline, cancelled)?;
        if let Some(code) = status.strip_prefix("done ") {
            break code
                .trim()
                .parse::<i32>()
                .map_err(|_| Error::new("compose_output", "invalid container exit status"))?;
        }
        if status.trim() == "unknown" {
            return Err(Error::new(
                "compose_exec_cleanup",
                "container command left an unverified process group",
            ));
        }
        interval = backoff(interval, status != last);
        last = status;
        pause(interval, deadline, cancelled);
    };
    // Completion is known: settling it is recovery work, which keeps the exit
    // status of a command that finished at the deadline.
    capture(group, &remote, directory)?;
    retire(group, &remote, directory)?;
    Ok(code)
}

#[cfg(unix)]
fn remote_status(
    group: &Group,
    remote: &Remote,
    cancel: bool,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<String> {
    let bytes = group.exec(
        &remote.container,
        &[
            "/bin/sh",
            "-c",
            include_str!("maintenance-status.sh"),
            "hub",
            &remote.directory,
            if cancel { "cancel" } else { "observe" },
        ],
        deadline,
        cancelled,
    )?;
    String::from_utf8(bytes)
        .map_err(|_| Error::new("compose_output", "invalid container operation status"))
}

#[cfg(unix)]
fn capture(group: &Group, remote: &Remote, directory: &Path) -> Result<()> {
    for stream in ["stdout", "stderr"] {
        let bytes = group.exec(
            &remote.container,
            &["cat", "--", &format!("{}/{stream}", remote.directory)],
            recovery(),
            &|| false,
        )?;
        save_output(directory, stream, &bytes)?;
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn save_output(directory: &Path, stream: &str, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let path = directory.join(format!("{stream}.log"));
    if path.exists() {
        storage::regular(&path)?;
    }
    let mut file = storage::options().create(true).append(true).open(path)?;
    let remaining = (4 * 1024 * 1024_u64).saturating_sub(file.metadata()?.len());
    file.write_all(&bytes[..bytes.len().min(usize::try_from(remaining).unwrap_or(0))])?;
    Ok(())
}

#[cfg(unix)]
fn retire(group: &Group, remote: &Remote, directory: &Path) -> Result<()> {
    // Keep the remote cancellation tombstone: an unacknowledged detached exec
    // can arrive late. Its wrapper must still see cancellation before launch.
    group.exec(
        &remote.container,
        &[
            "/bin/sh",
            "-c",
            "touch \"$1/cancel\"; rm -f -- \"$1/stdout\" \"$1/stderr\" \"$1/out\" \"$1/err\"",
            "hub",
            &remote.directory,
        ],
        recovery(),
        &|| false,
    )?;
    retire_local(group, directory, &directory.join(CONTAINER_OPERATION))
}

#[cfg(unix)]
fn recover_pause(group: &Group, directory: &Path) -> Result<()> {
    let pause = directory.join("pause-operation.json");
    if pause.exists() {
        let intent: PauseIntent = storage::decode(&storage::read(&pause)?)?;
        let (live, _) = resources::inspect(&group.plan, &group.command)?;
        resources::consistent(&group.receipt, &live)?;
        match live.containers.get(&intent.container.id) {
            None => retire_local(group, directory, &pause)?,
            Some(container) if *container == intent.container => {
                let state = group.state(container, recovery())?;
                if state["Paused"] == intent.paused || state["Running"] == false {
                    retire_local(group, directory, &pause)?;
                } else {
                    return Err(Error::new(
                        "compose_control_unknown",
                        "pause/resume completion is unknown; source retained",
                    ));
                }
            }
            _ => {
                return Err(Error::new(
                    "compose_control_unknown",
                    "pause/resume completion is unknown; source retained",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn recover_maintenance(operation: &Maintenance, directory: &Path) -> Result<()> {
    let restart = directory.join("restart-operation.json");
    let path = directory.join(CONTAINER_OPERATION);
    if !directory.join("pause-operation.json").exists()
        && !restart.exists()
        && !directory.join(recreate::OPERATION).exists()
        && !path.exists()
    {
        return Ok(());
    }
    let mut group = operation.group(directory)?;
    if let std::borrow::Cow::Owned(command) =
        resources::recovery_command(&group.plan, &group.command, &group.checkout)?
    {
        group.command = command;
    }
    recover_pause(&group, directory)?;
    recreate::recover(&group, operation, directory)?;
    if restart.exists() {
        let intent: Restart = storage::decode(&storage::read(&restart)?)?;
        let (live, _) = resources::inspect(&group.plan, &group.command)?;
        resources::consistent(&group.receipt, &live)?;
        let Some(container) = live.containers.get(&intent.container.id) else {
            retire_local(&group, directory, &restart)?;
            return Ok(());
        };
        if *container != intent.container {
            return Err(Error::new(
                "compose_receipt_mismatch",
                "restart container changed",
            ));
        }
        // Docker finishes an accepted restart after its client is gone, and can
        // spend the container's whole stop grace period before the new start.
        let grace = resources::container_grace(&group.plan, &group.command, container)?;
        let deadline = Instant::now() + grace + Duration::from_secs(8);
        loop {
            let state = group.state(container, recovery())?;
            if state["StartedAt"] != intent.started_at && state["Restarting"] != true {
                retire_local(&group, directory, &restart)?;
                break;
            }
            if Instant::now() >= deadline {
                return Err(Error::new(
                    "compose_restart_unknown",
                    "restart completion is unknown; source group retained",
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    if !path.exists() {
        return Ok(());
    }
    let saved: ContainerOperation = storage::decode(&storage::read(&path)?)?;
    let remote = match saved {
        ContainerOperation::Guarded(remote) => remote,
        ContainerOperation::Direct(direct) => {
            return recover_direct(&group, directory, &path, &direct);
        }
    };
    let (live, _) = resources::inspect(&group.plan, &group.command)?;
    resources::consistent(&group.receipt, &live)?;
    let Some(live) = live.containers.get(&remote.container.id) else {
        retire_local(&group, directory, &path)?;
        return Ok(());
    };
    if *live != remote.container {
        return Err(Error::new(
            "compose_receipt_mismatch",
            "remote command container changed",
        ));
    }
    if group.state(live, recovery())?["Running"] == false {
        retire_local(&group, directory, &path)?;
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let status = remote_status(&group, &remote, true, recovery(), &|| false)?;
        if status.starts_with("done ") {
            capture(&group, &remote, directory)?;
            return retire(&group, &remote, directory);
        }
        if Instant::now() >= deadline {
            return Err(Error::new(
                "compose_exec_cleanup",
                "remote command completion is unknown; source group retained",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(unix)]
fn recover_direct(group: &Group, directory: &Path, path: &Path, direct: &Direct) -> Result<()> {
    let (live, _) = resources::inspect(&group.plan, &group.command)?;
    resources::consistent(&group.receipt, &live)?;
    if let Some(container) = live.containers.get(&direct.container.id) {
        if *container != direct.container {
            return Err(Error::new(
                "compose_receipt_mismatch",
                "direct exec container changed",
            ));
        }
        let state = group.state(container, recovery())?;
        if state["Running"] != false {
            super::direct_exec::exit_code(
                &group.plan.endpoint,
                &container.id,
                &direct.id,
                recovery(),
                &|| false,
            )
            .map_err(|error| direct_unverified(&error))?;
        }
    }
    retire_local(group, directory, path)
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
