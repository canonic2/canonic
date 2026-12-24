//! Dependency scheduling and process receipts under the existing workspace owner.

use super::{
    BTreeMap, Engine, Error, Phase, Plan, Result, Run, RuntimeState, Value, lock, storage,
};
use crate::execution::compose;
use crate::execution::graph::ExecutionPhase;
use crate::execution::process::model::{Observation, Probe, Report};
use crate::execution::process::{self, native};
use crate::execution::routing::ports;
use crate::features::configuration::hooks::Event;
use crate::features::configuration::model::Condition;
use crate::workspaces::model::Registry;
use serde_json::json;
use std::{
    io::{self, Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

mod hooks;
mod restart;

struct Guard {
    child: Option<Child>,
    birth: process::model::Native,
    input: Option<ChildStdin>,
    root: PathBuf,
    controller: process::controller::Receipt,
    stopping: bool,
    succession: std::sync::Arc<crate::workspaces::manager::handover::Gate>,
    started: Instant,
    lease: Option<LaunchLease>,
    listeners: Listeners,
    readiness_loss: ReadinessLoss,
    network: process::probes::Answer,
    docker_listeners: compose::listeners::Observer,
}

/// A running service may be temporarily unavailable during rebuilds. When it
/// refuses or rejects a probe, suspend its routes immediately and report it
/// `starting`. When its verified listener only answers too late, it is busy:
/// keep its phase and routes. Continuous failure of either kind for its
/// authored readiness timeout reports it `unhealthy` and the run degraded.
/// Readiness loss never fails consumers or stops processes: only process exit,
/// listener or ownership failures and explicit stops end a running generation.
#[derive(Default)]
struct ReadinessLoss(Option<Instant>);

impl ReadinessLoss {
    fn expired(&mut self, now: Instant, ready: Option<bool>, timeout: Duration) -> bool {
        if ready != Some(false) {
            self.0 = None;
            return false;
        }
        now.duration_since(*self.0.get_or_insert(now)) >= timeout
    }
}

/// The first wait between listener inspections of a ready service.
const LISTENER_BACKOFF_START: Duration = Duration::from_millis(500);
/// The longest wait between listener inspections of a ready service.
const LISTENER_BACKOFF_MAX: Duration = Duration::from_secs(5);

/// When a service's HTTP/TCP readiness, and for a native service its listener
/// ownership, are next inspected; the previous verified success is reused
/// between due checks.
/// Startup inspects on every loop. Once the generation runs and a service's
/// verified listeners stay unchanged, each wait doubles from
/// [`LISTENER_BACKOFF_START`] to [`LISTENER_BACKOFF_MAX`]; any change or
/// unobserved inspection returns to every loop.
#[derive(Default)]
struct Listeners {
    due: Option<Instant>,
    interval: Duration,
}

impl Listeners {
    /// Whether this loop may reuse the last verified inspection.
    fn waiting(&self, now: Instant) -> bool {
        self.due.is_some_and(|due| now < due)
    }

    /// Schedules the next inspection after one that ran at `now`.
    fn inspected(&mut self, now: Instant, steady: bool) {
        if steady {
            self.interval = if self.interval.is_zero() {
                LISTENER_BACKOFF_START
            } else {
                (self.interval * 2).min(LISTENER_BACKOFF_MAX)
            };
            self.due = Some(now + self.interval);
        } else {
            *self = Self::default();
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.succession.retired() {
            return;
        }
        // The owned child handle remains an obligation until reaped, including
        // failed handshakes. EOF requests guard cleanup without PID-only signals.
        drop(self.input.take());
        if let Some(child) = &mut self.child {
            let _ = child.wait();
        } else {
            let _ = self.stop();
        }
    }
}

impl Guard {
    /// The guard's process ID while it still runs, for waiting on its exit.
    fn running_pid(&mut self) -> Option<u32> {
        if self.exited().unwrap_or(true) {
            return None;
        }
        Some(
            self.child
                .as_ref()
                .map_or(self.birth.pid, std::process::Child::id),
        )
    }

    fn exited(&mut self) -> Result<bool> {
        match &mut self.child {
            Some(child) => Ok(child.try_wait()?.is_some()),
            None => Ok(native::observe(&self.birth)? == native::Observation::Gone),
        }
    }
    fn stop(&mut self) -> Result<()> {
        if self.stopping || self.exited()? {
            return Ok(());
        }
        if let Some(mut input) = self.input.take() {
            match input.write_all(b"STOP\n") {
                Ok(()) => {}
                // A fast finite command can finish between the birth check
                // and this write. Its final report owns the real exit status.
                Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
                Err(error) => return Err(error.into()),
            }
            self.stopping = true;
            return Ok(());
        }
        if self.exited()? {
            return Ok(());
        }
        let reply = match process::controller::call(
            &self.root,
            &self.controller,
            &self.controller.owner,
            process::controller::Action::Stop,
        ) {
            Ok(reply) => reply,
            // The guard can finish its normal cleanup during the exchange.
            Err(_) if self.exited()? => return Ok(()),
            Err(error) => return Err(error),
        };
        if !reply.accepted || reply.guard != self.birth {
            return Err(Error::new(
                "guard_authority",
                "guard refused this controller",
            ));
        }
        self.stopping = true;
        Ok(())
    }
}

struct LaunchLease(std::sync::Arc<std::sync::atomic::AtomicUsize>);
impl Drop for LaunchLease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Engine {
    fn run_snapshot(&self, generation: &str) -> Result<Run> {
        saved_run(&lock(&self.store)?.state, generation).cloned()
    }

    /// Records a generation observation. A loop observation without a phase
    /// can change only its run, its workspace summary or its instance; those typed
    /// records are compared under the store lock first, and the registry is
    /// cloned only to commit a change.
    pub(super) fn publish_run(
        &self,
        observed: &Run,
        phase: Option<Phase>,
        message: Option<&str>,
    ) -> Result<bool> {
        self.publish_run_with_restart(observed, phase, message, None)
    }

    fn publish_run_with_restart(
        &self,
        observed: &Run,
        phase: Option<Phase>,
        message: Option<&str>,
        restart_phase: Option<Phase>,
    ) -> Result<bool> {
        let mut store = lock(&self.store)?;
        let current = &store.state;
        let target = current.executions.instances.contains_key(&observed.id);
        let saved = current
            .runs
            .get(&observed.id)
            .ok_or_else(|| Error::new("runtime_missing", "generation missing"))?;
        // A missing owner record refuses this observation rather than
        // panicking with the store held, which would poison it for every caller.
        let workspace = current.workspaces.get(&saved.workspace_id);
        if saved.manager_id != self.manager_id
            || (!target
                && workspace
                    .is_none_or(|workspace| workspace.runtime_id.as_ref() != Some(&saved.id)))
        {
            return Err(Error::new("stale_generation", "runtime owner changed"));
        }
        // A monitor observation taken before stop admission cannot overwrite
        // stopping state or complete the newer stop operation as startup success.
        if (saved.stop_requested && !observed.stop_requested)
            || (phase == Some(Phase::Succeeded)
                && !saved.stop_requested
                && current
                    .operations
                    .get(&saved.operation_id)
                    .is_some_and(|operation| operation.cancellation_requested))
        {
            return Ok(false);
        }
        let run = observed_run(saved, observed);
        let changed = restart_phase.is_some()
            || phase.is_some()
            || run != *saved
            || if target {
                super::executions::observed_target(current, observed)?
                    != current.executions.instances[&observed.id]
            } else {
                workspace.is_none_or(|workspace| workspace.state != run.state)
            };
        let mut pending = None;
        if changed {
            // Changes the touched records in place; an observation that
            // changes nothing commits nothing. Other commits may join its
            // flush once the store is released.
            let ((), queued) = store.update_pending(|state| {
                if let Some(phase) = phase {
                    let op = state
                        .operations
                        .get_mut(&run.operation_id)
                        .expect("runtime operation");
                    op.phase = phase;
                    op.detail.clone_from(&run.failure);
                    let message = message.map(str::to_owned).or_else(|| {
                        let failure = run.failure.as_deref().filter(|_| phase.terminal())?;
                        launch_message(failure, &run.services)
                    });
                    if let Some(message) = message {
                        use crate::workspaces::model::{MAX_FAILURE_MESSAGE_CHARS, one_line};
                        op.message = Some(one_line(&message, MAX_FAILURE_MESSAGE_CHARS));
                    }
                    if phase.terminal() && run.stop_requested {
                        let starts: Vec<String> = state
                            .operations
                            .live()
                            .filter(|(_, operation)| {
                                operation.runtime_id.as_ref() == Some(&run.id)
                                    && operation.runtime_command.as_deref() == Some("start")
                                    && !operation.phase.terminal()
                            })
                            .map(|(id, _)| id.clone())
                            .collect();
                        for id in starts {
                            let operation = state.operations.get_mut(&id).expect("start operation");
                            operation.phase = if phase == Phase::Succeeded {
                                Phase::Cancelled
                            } else {
                                phase
                            };
                            operation.detail.clone_from(&run.failure);
                        }
                    }
                }
                if !target {
                    state
                        .workspaces
                        .get_mut(&run.workspace_id)
                        .expect("runtime workspace")
                        .state = run.state;
                }
                state.runs.insert(run.id.clone(), run);
                super::restart::publish(state, observed, phase, restart_phase);
                if target {
                    super::executions::observe_target(state, observed)?;
                    super::executions::settle_recovered_executions(state, &self.manager_id);
                }
                Ok(())
            })?;
            pending = Some(queued);
        }
        let finished = self.finished_owners(&store.state, &observed.workspace_id, true)?;
        drop(store);
        // Owners hear that their execution finished only once it is durable.
        if let Some(pending) = pending {
            pending.wait()?;
        }
        self.finish_run_publication(observed, changed);
        self.close_execution_owners(&finished)?;
        Ok(true)
    }

    fn finish_run_publication(&self, observed: &Run, changed: bool) {
        if observed.state == RuntimeState::Stopped {
            process::temporary::retire(&observed.plan_path);
        }
        if changed {
            self.run_changes.notify();
        }
    }

    pub(super) fn runtime_error(&self, generation: &str, error: &Error) -> Result<()> {
        let mut run = self.run_snapshot(generation)?;
        while let Some(next) = &run.next_generation {
            run = self.run_snapshot(next)?;
        }
        self.withdraw_routes(&mut run);
        let mut clean = run.ports_released
            && run
                .services
                .values()
                .all(|s| s.guard.is_none() || s.report.as_ref().is_some_and(|r| r.cleaned));
        if clean {
            let plan = lock(&self.store)?.state.node_plans.get(&run.id).cloned();
            if let Some(plan) = plan
                && let Err(error) =
                    compose::cleanup_inputs(&plan, &process::plan::project_of(&run.plan_path)?)
            {
                run.cleanup_errors.push(error.code);
                clean = false;
            }
        }
        run.state = if clean {
            RuntimeState::Stopped
        } else {
            RuntimeState::RecoveryRequired
        };
        let primary = run.failure.is_none();
        if primary {
            run.failure = Some(error.code.clone());
        } else {
            run.cleanup_errors.push(error.code.clone());
        }
        self.publish_run(
            &run,
            Some(if clean {
                Phase::Failed
            } else {
                Phase::RecoveryRequired
            }),
            (primary
                && matches!(
                    error.code.as_str(),
                    "process_handshake" | "runtime_executable"
                ))
            .then_some(error.message.as_str()),
        )
        .map(|_| ())
    }

    pub(super) fn drive_attempt(&self, generation: &str, plan: &Plan) -> Result<bool> {
        let mut run = self.run_snapshot(generation)?;
        if run.storage.is_none() {
            self.prepare_storage(&mut run, plan)?;
        }
        // Admission already durably owns the node plan and exact storage path.
        // The next publication commits storage and native birth together before
        // RUN; intermediate file/launch phases need no duplicate registry write.
        self.drive_services(generation, plan, run)
    }

    /// Creates a generation's private directories, plan and owner receipt.
    pub(super) fn prepare_storage(&self, run: &mut Run, plan: &Plan) -> Result<()> {
        let generation = run.id.clone();
        let parent = run.plan_path.parent().expect("generation path");
        let generations = parent.parent().expect("generations path");
        let workspace = lock(&self.store)?.state.workspaces[&run.workspace_id].clone();
        let data = generations.parent().expect("workspace root");
        // A command in a never-started workspace has no recorded path identities
        // yet; the paths must still exist and be owner-private.
        let owned = process::plan::owned_paths(data)?;
        if !storage::matches_identity(data, workspace.data_receipt.as_ref())?
            || (!workspace.paths.is_empty()
                && !crate::workspaces::model::Binding::same_map(&owned, &workspace.paths))
            || (workspace.paths.is_empty() && run.consumer.is_none())
        {
            return Err(Error::new(
                "path_replaced",
                "managed application paths changed before execution",
            ));
        }
        storage::directory(generations)?;
        if parent.exists() {
            return Err(Error::new(
                "runtime_storage",
                "unreceipted generation directory already exists",
            ));
        }
        storage::directory(parent)?;
        storage::directory(&parent.join(".tmp"))?;
        process::plan::write(&run.plan_path, plan, &run.plan_digest)?;
        for name in plan.services.keys() {
            storage::directory(&parent.join(name))?;
        }
        let root = data
            .parent()
            .and_then(Path::parent)
            .expect("project state root");
        let receipt = crate::execution::process::model::GenerationReceipt {
            root_id: plan.root_id.clone(),
            workspace_id: plan.workspace_id.clone(),
            generation_id: generation.clone(),
            plan_digest: run.plan_digest.clone(),
            root: storage::binding(root)?,
            data: storage::binding(data)?,
            directory: storage::binding(parent)?,
            services: plan
                .services
                .keys()
                .map(|name| Ok((name.clone(), storage::binding(&parent.join(name))?)))
                .collect::<Result<BTreeMap<_, _>>>()?,
            paths: {
                let mut paths = process::plan::owned_paths(data)?;
                paths.insert("tmp".into(), storage::binding(&parent.join(".tmp"))?);
                paths
            },
        };
        process::plan::write_receipt(&run.plan_path, &receipt)?;
        #[cfg(target_os = "macos")]
        process::temporary::prepare(parent, plan)?;
        run.storage = Some(receipt);
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "One generation loop orders cancellation, dependency admission, readiness and owned cleanup"
    )]
    fn drive_services(&self, generation: &str, plan: &Plan, mut run: Run) -> Result<bool> {
        let mut guards: BTreeMap<String, Guard> = BTreeMap::new();
        let (root, ad_hoc) = {
            let store = lock(&self.store)?;
            (store.root.clone(), ad_hoc_command(&store.state, generation))
        };
        for (name, observation) in &run.services {
            if let Some(birth) = &observation.guard {
                let controller = process::controller::load(&run, name)?;
                if controller.owner.manager != self.manager_id {
                    return Err(Error::new(
                        "guard_authority",
                        "generation was not adopted by this controller",
                    ));
                }
                let observed = Instant::now();
                let status = process::controller::call(
                    &root,
                    &controller,
                    &controller.owner,
                    process::controller::Action::Status,
                );
                let elapsed = if let Ok(status) = status {
                    if !status.accepted || status.guard != *birth {
                        return Err(Error::new(
                            "guard_authority",
                            "adopted guard cannot prove its elapsed execution time",
                        ));
                    }
                    match status.elapsed_ms {
                        Some(elapsed) => elapsed,
                        None if !plan.services[name].job => 0,
                        None => {
                            return Err(Error::new(
                                "guard_protocol",
                                "guard has no execution clock",
                            ));
                        }
                    }
                } else if process::controller::completed(&run, name, birth)? {
                    // Adoption already rotated controller authority. A finite
                    // command may finish before this worker starts: its exact
                    // final receipt replaces the now-unavailable live clock.
                    0
                } else {
                    return Err(Error::new(
                        "guard_protocol",
                        "adopted live guard cannot report its execution clock",
                    ));
                };
                let started = observed
                    .checked_sub(Duration::from_millis(elapsed))
                    .ok_or_else(|| {
                        Error::new(
                            "guard_protocol",
                            "guard execution clock exceeds host uptime",
                        )
                    })?;
                guards.insert(
                    name.clone(),
                    Guard {
                        child: None,
                        birth: birth.clone(),
                        input: None,
                        root: root.clone(),
                        controller,
                        stopping: false,
                        succession: std::sync::Arc::clone(&self.succession),
                        started,
                        lease: None,
                        listeners: Listeners::default(),
                        readiness_loss: ReadinessLoss::default(),
                        network: process::probes::Answer::default(),
                        docker_listeners: compose::listeners::Observer::default(),
                    },
                );
            }
        }
        let mut stopping = false;
        let mut retry_cancelled = false;
        'supervise: loop {
            let Some(pass) = self.succession.enter() else {
                return Ok(false);
            };
            let (cancelled, restart_phase, after_ready_recorded) = {
                let store = lock(&self.store)?;
                let current = saved_run(&store.state, generation)?;
                let cancelled = store
                    .state
                    .operations
                    .get(&current.operation_id)
                    .ok_or_else(|| {
                        Error::new("operation_missing", "generation operation is absent")
                    })?
                    .cancellation_requested;
                run.stop_requested = current.stop_requested;
                stopping |= cancelled || run.stop_requested;
                let restart_phase = current
                    .restart
                    .as_ref()
                    .filter(|_| !stopping)
                    .map(|id| store.state.operations[id].phase);
                (
                    cancelled,
                    restart_phase,
                    current.hooks.contains_key(&Event::AfterReady),
                )
            };
            if restart_phase == Some(Phase::Accepted) {
                self.stop_for_restart(plan, &mut run, &mut guards)?;
                drop(pass);
                let running: Vec<_> = guards.values_mut().filter_map(Guard::running_pid).collect();
                native::wait_exit(&running, Duration::from_millis(50));
                continue;
            }
            let was_running = matches!(run.state, RuntimeState::Running | RuntimeState::Degraded);
            if stopping {
                observe_cleanup(&mut run, &mut guards)?;
            } else {
                observe(plan, &mut run, &mut guards, was_running, ad_hoc)?;
                let mut refresh_after_ready = false;
                // A cleanup receipt for a finite command precedes the result
                // that releases its dependencies and wakes its caller.
                for (name, service) in &plan.services {
                    let observed = &run.services[name];
                    if service.job
                        && observed.report.as_ref().is_some_and(|report| {
                            report.cleaned
                                && (report.exit_code.is_some() || report.signal.is_some())
                        })
                    {
                        self.target_hook(Event::AfterCompletion, plan, &run, name)?;
                    } else if service.hooks.contains_key(&Event::AfterReady)
                        && !after_ready_recorded
                        && (observed.phase == "ready"
                            || (service.compose.is_some()
                                && observed.phase == "running"
                                && observed
                                    .report
                                    .as_ref()
                                    .is_some_and(|report| report.healthy == Some(true))))
                    {
                        self.target_hook(Event::AfterReady, plan, &run, name)?;
                        refresh_after_ready = true;
                    }
                }
                if refresh_after_ready {
                    observe(plan, &mut run, &mut guards, was_running, ad_hoc)?;
                }
            }
            if run.failure.is_some() && !was_running {
                stopping = true;
            }
            // Routes withdraw before any lease release below, so a neighbor that
            // later receives a released port can never be reached through them.
            self.sync_routes(plan, &mut run, stopping);
            if stopping {
                for guard in guards.values_mut() {
                    guard.stop()?;
                }
                run.state = RuntimeState::Stopping;
                // Commands using this generation's endpoints end before its leases.
                self.stop_bound_commands(generation)?;
                let (commands, commands_unverified) = self.bound_commands(generation)?;
                if commands == 0
                    && guards
                        .values_mut()
                        .all(|guard| guard.exited().unwrap_or(false))
                {
                    observe_cleanup(&mut run, &mut guards)?;
                    let processes_clean = run
                        .services
                        .values()
                        .all(|s| s.guard.is_none() || s.report.as_ref().is_some_and(|r| r.cleaned));
                    if commands_unverified
                        && !run
                            .cleanup_errors
                            .iter()
                            .any(|e| e == "command_cleanup_unverified")
                    {
                        run.cleanup_errors.push("command_cleanup_unverified".into());
                    }
                    let mut clean = processes_clean && !commands_unverified;
                    if clean {
                        // A refused hook or cancelled launch may leave inputs
                        // behind without a guard to consume or clean them.
                        if let Some(snapshot) = &plan.secrets
                            && let Err(error) = process::plan::project_of(&run.plan_path)
                                .and_then(|project| snapshot.cleanup(&project))
                        {
                            run.cleanup_errors.push(error.code);
                            clean = false;
                        }
                    }
                    if clean {
                        if !run.ports_released {
                            run.cleanup_errors.extend(ports::release(&run.ports));
                            run.ports_released = run.cleanup_errors.is_empty();
                        }
                        clean = run.ports_released;
                        if clean {
                            for value in run.endpoints.values_mut() {
                                *value = "released".into();
                            }
                            for (name, service) in &plan.services {
                                let report = run.services[name].report.as_ref();
                                if service.job
                                    && !cancelled
                                    && !run.stop_requested
                                    && report.is_some_and(|r| {
                                        r.cleaned && (r.exit_code.is_some() || r.signal.is_some())
                                    })
                                {
                                    self.target_hook(Event::AfterCompletion, plan, &run, name)?;
                                } else if !service.job
                                    && report.is_some_and(|r| {
                                        r.application.is_some()
                                            || r.compose.is_some()
                                            || service.borrowed && r.healthy.is_some()
                                    })
                                {
                                    self.target_hook(Event::AfterStop, plan, &run, name)?;
                                }
                            }
                        }
                    }
                    run.state = if clean {
                        RuntimeState::Stopped
                    } else {
                        RuntimeState::RecoveryRequired
                    };
                    if !processes_clean {
                        run.cleanup_errors.push("process_cleanup_unverified".into());
                    }
                    let phase = if !clean {
                        Phase::RecoveryRequired
                    } else if cancelled || (retry_cancelled && !run.stop_requested) {
                        Phase::Cancelled
                    } else if run.stop_requested {
                        Phase::Succeeded
                    } else {
                        Phase::Failed
                    };
                    if self.publish_run(&run, Some(phase), None)? {
                        return Ok(false);
                    }
                    // Stop intent can advance while we reap the last child.
                    // Keep supervising until that request gets its final receipt.
                    continue 'supervise;
                }
            } else {
                let pending: Vec<_> = plan
                    .services
                    .iter()
                    .filter(|(name, service)| {
                        run.services[*name].phase == "pending"
                            && service.dependencies.iter().all(|(dependency, condition)| {
                                let phase = run.services[dependency].phase.as_str();
                                match condition {
                                    Condition::Ready => phase == "ready",
                                    Condition::Started => matches!(
                                        phase,
                                        "ready" | "running" | "starting" | "unhealthy"
                                    ),
                                    Condition::Completed => phase == "completed",
                                }
                            })
                    })
                    .map(|(name, _)| name.clone())
                    .collect();
                for name in pending {
                    if !self.target_hook(Event::BeforeLaunch, plan, &run, &name)? {
                        run.failure = Some(format!("{name}: before_launch hook failed"));
                        if restart_phase.is_some() {
                            run.services.get_mut(&name).expect("planned service").phase =
                                "failed".into();
                            run.state = RuntimeState::Degraded;
                            break;
                        }
                        stopping = true;
                        continue 'supervise;
                    }
                    if self
                        .runtime_launches
                        .try_update(
                            std::sync::atomic::Ordering::SeqCst,
                            std::sync::atomic::Ordering::SeqCst,
                            |count| (count < 8).then_some(count + 1),
                        )
                        .is_err()
                    {
                        break;
                    }
                    let lease = LaunchLease(std::sync::Arc::clone(&self.runtime_launches));
                    run.services.get_mut(&name).expect("planned service").phase =
                        "launching".into();
                    let _authorization = crate::interface::trace::span("guard.authorization");
                    let Some((guard, report)) = launch(self, &run, &name, lease, &root)? else {
                        retry_cancelled = true;
                        stopping = true;
                        continue 'supervise;
                    };
                    run.services.get_mut(&name).expect("planned service").guard =
                        Some(report.guard.clone());
                    run.services.get_mut(&name).expect("planned service").report = Some(report);
                    let phase = restart_phase.is_none().then_some(Phase::EffectPending);
                    self.publish_run(&run, phase, None)?;
                    guards.insert(name.clone(), guard);
                    // Publication of closure and authorization of application
                    // launch share the store lock. A guard admitted earlier may
                    // still start, but receives STOP and launches no application.
                    let store = lock(&self.store)?;
                    let guard = guards.get_mut(&name).expect("new guard");
                    let decision: &[u8] = if launch_allowed(&store.state, generation)? {
                        b"RUN\n"
                    } else {
                        b"STOP\n"
                    };
                    let authorization = guard
                        .input
                        .as_mut()
                        .expect("guard channel")
                        .write_all(decision);
                    drop(store);
                    authorization
                        .map_err(|error| authorization_error(&run, &name, guard, &error))?;
                }
                let ready = plan.services.iter().all(|(name, service)| {
                    if service.job {
                        run.services[name].phase == "completed"
                    } else {
                        matches!(run.services[name].phase.as_str(), "ready" | "running")
                    }
                });
                let finite = plan.services.values().all(|service| service.job);
                let mut reaped = true;
                if ready && finite {
                    for guard in guards.values_mut() {
                        reaped &= guard.exited()?;
                    }
                }
                if ready && reaped && !was_running {
                    run.state = if plan.services.values().all(|s| s.job) {
                        RuntimeState::Stopped
                    } else {
                        RuntimeState::Running
                    };
                    if run.state == RuntimeState::Stopped {
                        run.cleanup_errors.extend(ports::release(&run.ports));
                        run.ports_released = run.cleanup_errors.is_empty();
                        if !run.ports_released {
                            return Err(Error::new(
                                "port_lease_mismatch",
                                "completed jobs retained unresolved leases",
                            ));
                        }
                    }
                    let published = self.publish_run(&run, Some(Phase::Succeeded), None)?;
                    if run.state == RuntimeState::Stopped && published {
                        return Ok(false);
                    }
                }
            }
            if !stopping
                || saved_run(&lock(&self.store)?.state, generation)?.state != RuntimeState::Stopping
            {
                let outcome = restart_phase.and_then(|_| restart::replacement_outcome(&run));
                self.publish_run_with_restart(&run, None, None, outcome)?;
            }
            drop(pass);
            // A guard's exit ends the wait at once; otherwise observe again
            // at the supervision interval.
            let running: Vec<u32> = guards.values_mut().filter_map(Guard::running_pid).collect();
            let exited = native::wait_exit(&running, Duration::from_millis(50));
            crate::interface::trace::count(
                if exited {
                    "supervision.exit_wakes"
                } else {
                    "supervision.interval_wakes"
                },
                1,
            );
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Recovery orders native cleanup, engine-bound Compose reconciliation and final lease release under the same owner"
    )]
    pub(crate) fn recover_runtime(
        &self,
        operation: &str,
        generation: &str,
        settle: bool,
    ) -> Result<()> {
        let (mut run, phase) = {
            let store = lock(&self.store)?;
            let op = super::recovery_operation(&store.state, operation, generation)?;
            let run = &store.state.runs[op.runtime_id.as_ref().expect("runtime operation")];
            self.check_recovery_owner(run)?;
            let phase = store.state.operations[&run.operation_id].phase;
            (run.clone(), phase)
        };
        let mut errors = Vec::new();
        let mut diagnostics = Vec::new();
        // A copied project carries the generation's receipts, but its guards
        // serve the original. Recovery here then signals nothing and releases
        // no lease or container the original still uses; it only settles this
        // copy's records.
        let generation_folder = run.plan_path.parent().expect("plan parent");
        let mut elsewhere = false;
        for (name, observation) in &run.services {
            if let Some(guard) = &observation.guard
                && process::guard_elsewhere(&generation_folder.join(name), guard)?
            {
                elsewhere = true;
                diagnostics.push(json!({"target":name,"identity":guard,"status":"running_elsewhere","action":"not_signaled",
                    "next_action":"This generation runs from another copy of the project; stop it there. This copy settled its record without signaling processes or releasing ports or containers."}));
            }
        }
        let plan: Option<Plan> = if run.storage.is_some() && !elsewhere {
            let plan = process::plan::load(&run.plan_path, &run.plan_digest)?;
            Some(plan)
        } else {
            None
        };
        if !elsewhere && run.services.values().any(|service| service.guard.is_some()) {
            if plan.is_none() {
                process::plan::verify_storage(&run.plan_path)?;
            }
            process::controller::recovery::check(&run)?;
        }
        for (name, observation) in &mut run.services {
            let Some(guard) = &observation.guard else {
                continue;
            };
            if elsewhere {
                continue;
            }
            let mut report = read_report(&run.plan_path, name)?;
            if report.guard != *guard || report.generation_id != generation {
                errors.push("process_receipt_mismatch".into());
                continue;
            }
            compose::retain_report(
                &mut report,
                observation.report.as_ref(),
                &generation_folder.join(name),
            )?;
            match recover_guard(observation, &mut report, &mut errors) {
                Ok(processes) => diagnostics.push(json!({"target":name,"processes":processes})),
                Err(error) => {
                    errors.push(error.code.clone());
                    diagnostics.push(json!({"target":name,"status":"observation_or_signal_failed","error":error,
                        "next_action":"Inspect the reported native error and retained process receipts before retrying; do not infer that the process stopped."}));
                }
            }
            let service = plan
                .as_ref()
                .and_then(|plan| plan.services.get(name).map(|service| (plan, service)));
            if let Some(operation) = service.and_then(|(_, service)| service.maintenance.as_ref())
                && errors.is_empty()
                && !native::running(&report.guard)?
                && let Err(error) =
                    compose::recover_maintenance(operation, &generation_folder.join(name))
            {
                report.cleaned = false;
                errors.push(error.code.clone());
                diagnostics.push(compose_cleanup_error(name, &error));
            }
            if report.compose.is_some()
                && errors.is_empty()
                && report.cleaned
                && !native::running(&report.guard)?
            {
                let (plan, service) = service
                    .ok_or_else(|| Error::new("runtime_plan", "Compose recovery plan missing"))?;
                if let Some(compose) = &service.compose {
                    self.cleanup_progress(generation, "checking_compose")?;
                    if let Err(error) = compose::recover(
                        compose,
                        &service.command,
                        &plan.checkout.path,
                        &mut report,
                        &generation_folder.join(name),
                        settle,
                    ) {
                        report.cleaned = false;
                        errors.push(error.code.clone());
                        diagnostics.push(compose_cleanup_error(name, &error));
                    }
                }
            }
            observation.report = Some(report);
        }
        run.manager_id.clone_from(&self.manager_id);
        self.cleanup_progress(generation, "settling_receipts")?;
        let previous = run.cleanup_errors.len();
        self.withdraw_routes(&mut run);
        errors.extend(run.cleanup_errors.drain(previous..));
        if errors.is_empty() && !elsewhere {
            let snapshot = match &plan {
                Some(plan) => plan.secrets.clone(),
                None => lock(&self.store)?
                    .state
                    .node_plans
                    .get(&run.id)
                    .and_then(|plan| plan.secrets.clone()),
            };
            if let Some(snapshot) = snapshot
                && let Err(error) = snapshot.cleanup(&process::plan::project_of(&run.plan_path)?)
            {
                errors.push(error.code);
            }
        }
        if errors.is_empty() {
            // The original still holds the leases a copy carries.
            if !elsewhere {
                errors.extend(ports::release(&run.ports));
            }
            run.ports_released = errors.is_empty();
            if run.ports_released {
                for value in run.endpoints.values_mut() {
                    *value = "released".into();
                }
            }
        }
        run.cleanup_errors = errors;
        run.state = if run.cleanup_errors.is_empty() {
            RuntimeState::Stopped
        } else {
            RuntimeState::RecoveryRequired
        };
        let recovery = self.completed_recovery(
            generation,
            json!({
                "status": if run.state == RuntimeState::Stopped { "settled" } else { "blocked" },
                "targets": diagnostics,
            }),
        )?;
        // Reconciliation transfers the generation's administrative owner only.
        crate::workspaces::storage::Store::commit_released(lock(&self.store)?, |state| {
            super::save_recovery(
                state
                    .operations
                    .get_mut(operation)
                    .expect("runtime operation"),
                recovery,
            );
            let target = state.executions.instances.contains_key(generation);
            let saved = state.runs.get_mut(generation).expect("runtime record");
            saved.manager_id.clone_from(&self.manager_id);
            saved.state = RuntimeState::RecoveryRequired;
            if saved.consumer.is_none() && !target {
                state
                    .workspaces
                    .get_mut(&saved.workspace_id)
                    .expect("runtime workspace")
                    .state = RuntimeState::RecoveryRequired;
            }
            Ok(())
        })?;
        let stop = lock(&self.store)?.state.operations[&run.operation_id]
            .runtime_command
            .as_deref()
            == Some("stop");
        let resolved = recovered_phase(run.state, phase, stop);
        if run.consumer.is_some() {
            self.publish_command(&run, Some(resolved))?;
        } else {
            self.publish_run(&run, Some(resolved), None)?;
        }
        Ok(())
    }
}

fn compose_cleanup_error(target: &str, error: &Error) -> Value {
    let action = match error.code.as_str() {
        "compose_engine_unavailable" => {
            "Check Docker connectivity from Hub to the recorded endpoint."
        }
        "compose_engine_changed" => "Restore the recorded Docker engine at its original endpoint.",
        "compose_executable_changed" => {
            "Check the installed Docker CLI from the recorded launch environment."
        }
        _ => "Inspect the reported Compose check and its retained receipts.",
    };
    json!({"target":target,"status":"compose_cleanup_blocked","cleanup_error":error,
        "next_action":format!("{action} Hub retries cleanup automatically.")})
}

fn saved_run<'a>(state: &'a Registry, generation: &str) -> Result<&'a Run> {
    state
        .runs
        .get(generation)
        .ok_or_else(|| Error::new("runtime_missing", "generation is absent"))
}

/// The saved run with an observation's mutable fields. The adapter report
/// retains changing descendant receipts; a report that differs only in its
/// members keeps the saved members, so a watcher spawning another child does
/// not rewrite the registry journal.
fn observed_run(saved: &Run, observed: &Run) -> Run {
    let mut run = saved.clone();
    run.services.clone_from(&observed.services);
    for (name, service) in &mut run.services {
        if let (Some(old), Some(new)) = (
            saved.services[name].report.as_ref(),
            service.report.as_mut(),
        ) {
            let members = new.members.clone();
            new.members.clone_from(&old.members);
            if new != old {
                new.members = members;
            }
        }
    }
    run.state = observed.state;
    run.failure.clone_from(&observed.failure);
    run.failure_code = observed.failure_code;
    run.cleanup_errors.clone_from(&observed.cleanup_errors);
    run.storage.clone_from(&observed.storage);
    run.endpoints.clone_from(&observed.endpoints);
    run.routes.clone_from(&observed.routes);
    run.ports_released = observed.ports_released;
    run
}

/// Why the guard could not launch the failed `run`, when its report says so.
#[cfg(target_os = "macos")]
pub(crate) fn launch_detail(run: &Run) -> Option<String> {
    launch_message(run.failure.as_deref()?, &run.services)
}

fn launch_message(failure: &str, services: &BTreeMap<String, Observation>) -> Option<String> {
    services.iter().find_map(|(name, service)| {
        let (code, message) = service.report.as_ref()?.launch_failure()?;
        let matches = (services.len() == 1 && failure == code)
            || failure
                .strip_prefix(name)
                .and_then(|rest| rest.strip_prefix(": "))
                == Some(code);
        matches.then(|| {
            if code == "process_handshake" {
                format!("{name}: {message}")
            } else {
                message.into()
            }
        })
    })
}

fn authorization_error(run: &Run, name: &str, guard: &Guard, error: &io::Error) -> Error {
    let message =
        format!("{name}: Manager could not send launch authorization to the guard ({error})");
    let detail = read_report(&run.plan_path, name).ok().filter(|report| {
        report.guard == guard.birth && report.generation_id == run.id && report.service == name
    });
    let detail = detail.as_ref().and_then(Report::launch_failure);
    Error::new(
        "process_handshake",
        match detail {
            Some(("process_handshake", detail)) => format!("{message}. {detail}"),
            _ => message,
        },
    )
}

fn recover_guard(
    observation: &mut Observation,
    report: &mut Report,
    errors: &mut Vec<String>,
) -> Result<Vec<Value>> {
    let mut diagnostics = Vec::new();
    // The last registry observation may contain evidence newer than a surviving
    // private report. An escape cannot be resolved merely by re-reading that file.
    if let Some(previous) = &observation.report {
        #[cfg(target_os = "macos")]
        for transfer in &previous.transferred {
            if !report.transferred.contains(transfer) {
                report.transferred.push(transfer.clone());
            }
        }
        for member in &previous.escaped_members {
            if !report.escaped_members.contains(member) {
                report.escaped_members.push(member.clone());
            }
        }
        if report.escaped.is_none() {
            report.escaped.clone_from(&previous.escaped);
        }
        for issue in &previous.issues {
            if matches!(
                issue.as_str(),
                "process_escaped" | "unowned_output_holder" | "process_escape_capacity"
            ) && !report.issues.contains(issue)
            {
                report.issues.push(issue.clone());
            }
        }
    }
    #[cfg(target_os = "macos")]
    reconcile_transfers(report);
    if native::running(&report.guard)? {
        let process = described(&report.guard);
        native::signal(&report.guard, false, true)?;
        errors.push("process_cleanup_pending".into());
        diagnostics.push(json!({"identity":report.guard,"process":process,"status":"termination_requested",
            "next_action":"Hub retries after the process exits; if it persists, quit it or inspect the guard and its retained receipts."}));
        return Ok(diagnostics);
    }
    let live = native::group(report.guard.pid)?;
    let mut known = report.members.clone();
    if let Some(previous) = &observation.report {
        for member in previous.members.iter().chain(previous.application.iter()) {
            if !known.contains(member) {
                known.push(member.clone());
            }
        }
    }
    if let Some(application) = &report.application
        && !known.contains(application)
    {
        known.push(application.clone());
    }
    for member in &live {
        if !known.contains(member) {
            errors.push("process_ownership_unknown".into());
            diagnostics.push(json!({"identity":member,"process":described(member),"status":"ownership_unknown","action":"not_signaled",
                "next_action":"Inspect ownership evidence; a group number alone does not authorize signaling this process."}));
        }
    }
    let mut pending = !live.is_empty();
    let force = hang_up_or_force(observation, report, &mut diagnostics);
    // Once the anchor is gone, a bare group number provides no ownership.
    // Recheck every saved birth, including applications observed before the
    // first membership scan and members that changed groups before guard loss.
    for member in &known {
        #[cfg(target_os = "macos")]
        if process::ownership::transferred(report, member) {
            continue;
        }
        if !report.escaped_members.contains(member) && native::running(member)? {
            let process = described(member);
            native::signal(member, force, false)?;
            pending = true;
            diagnostics.push(if force {
                json!({"identity":member,"process":process,"status":"termination_forced",
                    "next_action":"Hub retries after the process exits; if it persists, quit this process or inspect its retained receipts."})
            } else {
                json!({"identity":member,"process":process,"status":"termination_requested",
                    "next_action":"Hub retries by itself and then forces verified processes that are still running to stop."})
            });
        }
    }
    let escaped = recover_escapes(report, errors)?;
    if escaped {
        diagnostics.push(json!({"status":"escape_unresolved","identities":report.escaped_members,
            "next_action":"Inspect escaped process receipts; recovery requires every retained escaped birth to be verifiably absent."}));
    }
    if pending {
        errors.push("process_cleanup_pending".into());
    }
    if !pending && !escaped {
        report.cleaned = true;
        report.phase = "stopped".into();
        observation.phase = "stopped".into();
    } else {
        report.cleaned = false;
        if pending {
            report.phase = "stopping".into();
        }
    }
    Ok(diagnostics)
}

/// The program, parent and terminal of a verified process before recovery
/// signals it, so its diagnostic names what the user sees in `ps`; null when
/// it cannot be described.
fn described(member: &process::model::Native) -> Value {
    native::seen(member).ok().flatten().map_or(Value::Null, |seen| {
        json!({"pid":member.pid,"parent_pid":seen.parent,"command":seen.command,"terminal":seen.terminal})
    })
}

/// Whether recovery after guard loss forces remaining verified births. Graceful
/// termination was already requested when the guard was stopping or an earlier
/// recovery asked. Otherwise a terminal shell that outlived its guard is hung
/// up, as closing its terminal does: an interactive shell ignores SIGTERM but
/// passes a hangup to its jobs. An ordinary service stays in the guard's group.
/// A hangup that cannot be checked or sent is reported, and the ordinary
/// termination request still follows.
fn hang_up_or_force(
    observation: &Observation,
    report: &Report,
    diagnostics: &mut Vec<Value>,
) -> bool {
    let force = report.phase == "stopping"
        || observation
            .report
            .as_ref()
            .is_some_and(|previous| previous.phase == "stopping");
    if !force
        && let Some(application) = &report.application
        && !report.escaped_members.contains(application)
        && let Err(error) = native::leads_terminal_session(application).and_then(|leader| {
            if leader {
                native::hangup(application)
            } else {
                Ok(())
            }
        })
    {
        diagnostics.push(json!({"identity":application,"status":"hangup_failed","error":error,
            "next_action":"Hub sent the ordinary termination request instead; if the shell keeps running, Hub's next retry forces it."}));
    }
    force
}

#[cfg(target_os = "macos")]
fn reconcile_transfers(report: &mut process::model::Report) {
    let explained = !report.escaped_members.is_empty()
        && report
            .escaped_members
            .iter()
            .all(|member| process::ownership::transferred(report, member));
    report.escaped_members = report
        .escaped_members
        .iter()
        .filter(|member| !process::ownership::transferred(report, member))
        .cloned()
        .collect();
    if explained {
        report.issues.retain(|issue| issue != "process_escaped");
        report.escaped = None;
    }
}

/// Escape receipts are observations, never signal authority from a diagnostic PID.
fn recover_escapes(report: &mut Report, errors: &mut Vec<String>) -> Result<bool> {
    let mut escaped = report.issues.iter().any(|s| {
        matches!(
            s.as_str(),
            "unowned_output_holder" | "process_escape_capacity"
        )
    });
    if report.issues.iter().any(|s| s == "process_escaped") || !report.escaped_members.is_empty() {
        // Without saved births, absence cannot be established from a diagnostic
        // string or an empty live-member list.
        let mut unresolved = report.escaped_members.is_empty();
        for member in &report.escaped_members {
            // An unreadable birth may be a watched process that started a
            // setuid program: unresolved until it exits, never assumed gone.
            if native::observe(member)? != native::Observation::Gone {
                unresolved = true;
                errors.push(format!(
                    "process_escape_unresolved ({})",
                    native::describe(member.pid)
                ));
            }
        }
        if unresolved {
            escaped = true;
        } else {
            report.issues.retain(|issue| issue != "process_escaped");
            report.escaped = None;
            report.escaped_members.clear();
        }
    }
    if escaped
        && !errors
            .iter()
            .any(|error| error.starts_with("process_escape_unresolved"))
    {
        errors.push("process_escape_unresolved".into());
    }
    Ok(escaped)
}

fn recovered_phase(state: RuntimeState, phase: Phase, stop: bool) -> Phase {
    if state == RuntimeState::RecoveryRequired {
        if phase.terminal() {
            phase
        } else {
            Phase::RecoveryRequired
        }
    } else if phase == Phase::RecoveryRequired {
        if stop {
            Phase::Succeeded
        } else {
            Phase::Failed
        }
    } else if phase.terminal() {
        phase
    } else {
        Phase::Cancelled
    }
}

struct LaunchFailure {
    message: String,
    retryable: bool,
}

impl LaunchFailure {
    fn permanent(message: String) -> Self {
        Self {
            message,
            retryable: false,
        }
    }

    fn at(step: &str, error: impl std::fmt::Display) -> Self {
        Self::permanent(format!("{step} ({error})"))
    }
}

fn launch(
    engine: &Engine,
    run: &Run,
    service: &str,
    lease: LaunchLease,
    root: &Path,
) -> Result<Option<(Guard, Report)>> {
    let attempt = || launch_attempt(run, service, root, &engine.manager_id);
    let failed = |message| Error::new("process_handshake", format!("{service}: {message}"));
    let (mut child, controller, report, started) = match attempt() {
        Ok(started) => started,
        Err(first) => {
            if !first.retryable {
                return Err(failed(first.message));
            }
            if !launch_allowed(&lock(&engine.store)?.state, &run.id)? {
                return Ok(None);
            }
            crate::interface::trace::count("handshake.retries", 1);
            attempt().map_err(|second| {
                failed(format!(
                    "{}. Retry failed: {}",
                    first.message, second.message
                ))
            })?
        }
    };
    let input = child.stdin.take();
    drop(child.stdout.take());
    Ok(Some((
        Guard {
            child: Some(child),
            birth: report.guard.clone(),
            input,
            root: root.to_owned(),
            controller,
            stopping: false,
            succession: std::sync::Arc::clone(&engine.succession),
            started,
            lease: Some(lease),
            listeners: Listeners::default(),
            readiness_loss: ReadinessLoss::default(),
            network: process::probes::Answer::default(),
            docker_listeners: compose::listeners::Observer::default(),
        },
        report,
    )))
}

fn launch_allowed(state: &Registry, generation: &str) -> Result<bool> {
    let current = state
        .runs
        .get(generation)
        .ok_or_else(|| Error::new("runtime_missing", "generation is absent"))?;
    if current.stop_requested
        || state
            .operations
            .get(&current.operation_id)
            .is_none_or(|operation| operation.cancellation_requested)
        || crate::workspaces::closure::admit(state, &current.workspace_id).is_err()
    {
        return Ok(false);
    }
    if current.restart.is_some() && !state.executions.wanted(generation) {
        return Ok(false);
    }
    // An ad hoc command owner can stop the execution before the scheduler
    // has copied that stop to its node.
    if current.consumer.is_some() {
        return Ok(state
            .executions
            .instances
            .get(generation)
            .and_then(|node| state.executions.executions.get(&node.creator_execution))
            .is_some_and(|execution| {
                !execution.phase.terminal()
                    && execution.phase != ExecutionPhase::Stopping
                    && state
                        .operations
                        .get(&execution.operation_id)
                        .is_some_and(|operation| !operation.cancellation_requested)
            }));
    }
    Ok(true)
}

fn launch_attempt(
    run: &Run,
    service: &str,
    root: &Path,
    manager: &str,
) -> std::result::Result<(Child, process::controller::Receipt, Report, Instant), LaunchFailure> {
    let executable = std::env::current_exe().map_err(|error| {
        LaunchFailure::at("Manager could not locate the guard executable", error)
    })?;
    let (controller, reservation) = process::controller::create(root, run, service, manager)
        .map_err(|error| {
            LaunchFailure::at("Manager could not prepare the guard controller", error)
        })?;
    let cleanup = |failure: LaunchFailure| match reservation.cleanup() {
        Ok(()) => failure,
        Err(error) => LaunchFailure::permanent(format!(
            "{}. Manager could not clean the guard socket ({error})",
            failure.message
        )),
    };
    crate::interface::trace::spawned("hub".as_ref());
    let mut child = Command::new(executable)
        .arg("--json")
        .arg("process-guard")
        .arg(&run.plan_path)
        .arg(service)
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|error| {
            cleanup(LaunchFailure {
                message: format!("Manager could not spawn the guard ({error})"),
                retryable: matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                ),
            })
        })?;
    let started = Instant::now();
    let report = wait_guard(run, service, &mut child, started).map_err(|failure| {
        // RUN was never sent. Close the permission pipe and reap this
        // exact child before reusing the generation or controller slot.
        match reap_unauthorized(&mut child) {
            Ok(()) => cleanup(failure),
            Err(error) => LaunchFailure::permanent(format!(
                "{}. Manager could not reap the unauthorized guard ({error})",
                failure.message
            )),
        }
    })?;
    Ok((child, controller, report, started))
}

fn reap_unauthorized(child: &mut Child) -> io::Result<()> {
    drop(child.stdin.take());
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    native::wait_exit(&[child.id()], Duration::from_millis(100));
    if child.try_wait()?.is_none()
        && let Err(error) = child.kill()
        && child.try_wait()?.is_none()
    {
        return Err(error);
    }
    child.wait().map(|_| ())
}

/// The guard can record an exit while the manager's observation remains paused.
#[cfg(target_os = "macos")]
pub(crate) fn application_exit_observed(run: &Run, name: &str) -> bool {
    let Some(observation) = run.services.get(name) else {
        return false;
    };
    if observation.report.as_ref().is_some_and(|report| {
        report.exit_code.is_some()
            || report.signal.is_some()
            || report.application.as_ref().is_some_and(|application| {
                matches!(native::observe(application), Ok(native::Observation::Gone))
            })
    }) {
        return true;
    }
    let Some(guard) = observation.guard.as_ref() else {
        return false;
    };
    // Use the private report only as exit evidence. The manager still owns
    // recording the execution's failure and exit status.
    read_report(&run.plan_path, name).is_ok_and(|report| {
        report.guard == *guard
            && report.generation_id == run.id
            && report.service == name
            && (report.exit_code.is_some() || report.signal.is_some())
    })
}

fn read_report(plan: &Path, name: &str) -> Result<Report> {
    process::plan::verify_storage(plan)?;
    storage::decode(&storage::read(&report_path(plan, name))?)
}

fn report_path(plan: &Path, name: &str) -> PathBuf {
    plan.parent()
        .expect("plan parent")
        .join(name)
        .join("report.json")
}

fn wait_guard(
    run: &Run,
    name: &str,
    child: &mut Child,
    started: Instant,
) -> std::result::Result<Report, LaunchFailure> {
    let _waiting = crate::interface::trace::span("guard.waiting_report");
    let deadline = started + Duration::from_secs(3);
    // The guard renames each report into its service folder; a watch made
    // before the first read wakes on that rename. Without one, poll.
    let path = report_path(&run.plan_path, name);
    let watch = path.parent().and_then(native::DirectoryWatch::new);
    #[cfg(debug_assertions)]
    let pause_observation_until = std::env::var_os("HUB_TEST_USER_DIR")
        .filter(|root| {
            std::fs::remove_file(Path::new(root).join(format!("guard-observe-{name}"))).is_ok()
        })
        .map(|_| Instant::now() + Duration::from_secs(10));
    loop {
        if let Some(status) = child.try_wait().map_err(|error| {
            LaunchFailure::at("Manager could not check whether the guard exited", error)
        })? {
            return Err(guard_exited(child, status));
        }
        #[cfg(debug_assertions)]
        if let Some(remaining) =
            pause_observation_until.and_then(|until| until.checked_duration_since(Instant::now()))
        {
            // Keep RUN withheld until the owned child has a wait status. A
            // native exit notification only wakes the next status check.
            native::wait_exit(&[child.id()], remaining.min(Duration::from_millis(20)));
            continue;
        }
        let rejected = match std::fs::symlink_metadata(&path) {
            Ok(_) => {
                let report = read_report(&run.plan_path, name).map_err(|error| {
                    LaunchFailure::at("Manager could not read the guard startup receipt", error)
                })?;
                let exact = report.guard.pid == child.id()
                    && report.generation_id == run.id
                    && report.service == name;
                if exact
                    && report.phase == "waiting"
                    && native::matches(&report.guard).map_err(|error| {
                        LaunchFailure::at(
                            "Manager could not verify the guard's native identity",
                            error,
                        )
                    })?
                {
                    return Ok(report);
                }
                // A timed-out attempt may have left its receipt while exiting.
                // It cannot authorize a replacement, which must publish its own.
                Some("Manager saw a startup receipt that did not match the waiting guard")
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(LaunchFailure::at(
                    "Manager could not check the guard startup receipt",
                    error,
                ));
            }
        };
        if Instant::now() >= deadline {
            return Err(LaunchFailure {
                message: rejected
                    .unwrap_or("Manager timed out after 3 seconds waiting for the guard to publish its startup receipt")
                    .into(),
                retryable: rejected.is_none(),
            });
        }
        let changed = if let Some(watch) = &watch {
            watch.wait(Duration::from_millis(50))
        } else {
            std::thread::sleep(Duration::from_millis(10));
            false
        };
        crate::interface::trace::count(
            if changed {
                "handshake.change_wakes"
            } else {
                "handshake.interval_wakes"
            },
            1,
        );
    }
}

fn guard_exited(child: &mut Child, status: ExitStatus) -> LaunchFailure {
    // Before RUN the guard has no application that can inherit this pipe.
    // Its CLI failure envelope contains the startup error, never app output.
    let detail = child
        .stdout
        .take()
        .and_then(|output| serde_json::from_reader::<_, Value>(output.take(8192)).ok())
        .and_then(|mut envelope| {
            serde_json::from_value::<Error>(envelope.pointer_mut("/error/context")?.take()).ok()
        });
    let message = format!("Guard exited before launch authorization ({status})");
    LaunchFailure::permanent(match detail {
        Some(error) => format!("{message}: {error}"),
        None => message,
    })
}

fn fatal_guard_issue(issues: &[String], exec_probe: bool) -> Option<(&str, &str)> {
    let index = issues.iter().position(|issue| {
        issue != compose::DIRECT_EXEC_FALLBACK
            && (!exec_probe || (issue != "probe_timeout" && !issue.starts_with("probe_exit: ")))
    })?;
    let code = issues[index].as_str();
    let detail = issues.get(index + 1).map(String::as_str).filter(|detail| {
        detail
            .strip_prefix(code)
            .and_then(|suffix| suffix.strip_prefix(": "))
            .is_some_and(|message| {
                matches!(
                    code,
                    "compose_engine_unavailable"
                        | "compose_engine_changed"
                        | "compose_failed"
                        | "exec_prerequisite_missing"
                        | "compose_direct_exec_unverified"
                ) || message.starts_with("Compose startup: ")
                    || message.starts_with("Compose monitoring: ")
            })
    });
    Some((code, detail.unwrap_or(code)))
}

fn guard_failure(
    name: &str,
    issue: Option<(&str, &str)>,
    escaped: Option<&str>,
    single_target: bool,
) -> String {
    match (issue, escaped) {
        (Some(("process_escaped", _)), Some(escaped)) => {
            format!("{name}: process_escaped ({escaped})")
        }
        (Some(("process_handshake", _)), _) if single_target => "process_handshake".into(),
        (Some((_, detail)), _) => format!("{name}: {detail}"),
        (None, _) => format!("{name}: process_failed"),
    }
}

fn startup_readiness_failure(
    name: &str,
    report_phase: &str,
    elapsed: Duration,
    deadline_ms: u64,
    rejection: Option<String>,
) -> Option<String> {
    if elapsed <= Duration::from_millis(deadline_ms) {
        return None;
    }
    let reason = if report_phase == compose::STARTUP_ENGINE_PROBE_PHASE {
        Some(format!(
            "`docker info` verification was still in progress at the {deadline_ms} ms readiness deadline"
        ))
    } else {
        rejection
    };
    Some(match reason {
        Some(reason) => format!("{name}: readiness_failed ({reason})"),
        None => format!("{name}: readiness_failed"),
    })
}

/// Whether a generation runs an ad hoc exec or shell, as its creating
/// execution recorded at admission. Such a program ends its execution: it
/// never waits for descendants it followed into other process groups.
fn ad_hoc_command(state: &Registry, generation: &str) -> bool {
    state
        .executions
        .instances
        .get(generation)
        .and_then(|instance| state.executions.executions.get(&instance.creator_execution))
        .is_some_and(|execution| execution.command_kind.is_some())
}

/// `ad_hoc` ends a followed job at program exit (see [`ad_hoc_command`]).
#[expect(
    clippy::too_many_lines,
    reason = "one observation combines process, endpoint and readiness evidence before choosing its phase"
)]
fn observe(
    plan: &Plan,
    run: &mut Run,
    guards: &mut BTreeMap<String, Guard>,
    was_running: bool,
    ad_hoc: bool,
) -> Result<()> {
    let single_target = run.services.len() == 1;
    for (name, guard) in guards {
        let report = read_report(&run.plan_path, name)?;
        let saved = run.services.get_mut(name).expect("planned service");
        if saved.guard.as_ref() != Some(&report.guard) || report.generation_id != run.id {
            return Err(Error::new(
                "process_receipt_mismatch",
                "guard observation differs from its receipt",
            ));
        }
        let service = &plan.services[name];
        // An exec attempt timeout is readiness evidence, not a guard failure.
        // Keep every other issue fatal, including one recorded after a timeout.
        let fatal_issue = fatal_guard_issue(
            &report.issues,
            matches!(&service.probe, Some(Probe::Exec { .. })),
        );
        if service.compose.is_some()
            && saved
                .report
                .as_ref()
                .is_some_and(|r| r.phase == "provisioning")
            && report.phase != "provisioning"
        {
            guard.started = Instant::now();
        }
        let exited = guard.exited()?;
        let mut failure = None;
        let mut failure_code = None;
        let mut endpoints_ready = true;
        let mut unobserved = false;
        let mut busy = false;
        let previous = saved.phase.clone();
        // Ready services reuse verified listener and network-readiness evidence
        // until their shared backoff expires; guard reports stay on this loop.
        // A Compose service reuses only while Docker still reports it healthy.
        // An unhealthy service follows the same schedule but reuses nothing:
        // between due checks it stays unhealthy without inspecting.
        let now = Instant::now();
        let steady = was_running && matches!(previous.as_str(), "ready" | "running" | "unhealthy");
        let docker = service.docker_listener.as_ref();
        let docker_changed = !exited
            && fatal_issue.is_none()
            && docker.is_some_and(|plan| guard.docker_listeners.poll(plan));
        let waiting = steady && !docker_changed && guard.listeners.waiting(now);
        let idle = waiting && previous == "unhealthy";
        let compose_healthy = report.compose.is_some() && report.healthy == Some(true);
        let paused = report
            .compose
            .as_ref()
            .is_some_and(compose::Receipt::paused);
        if paused || previous == "paused" {
            guard.readiness_loss = ReadinessLoss::default();
            guard.listeners = Listeners::default();
            guard.started = now;
        }
        let reuse = waiting
            && !idle
            && (service.compose.is_none() || compose_healthy)
            && service.ports.iter().all(|port| {
                run.endpoints.get(port).is_some_and(|status| {
                    endpoint_ready(
                        status,
                        service.route.is_some(),
                        docker.is_some_and(|docker| docker.publishes(plan.ports[port].port)),
                    )
                })
            });
        let skip = reuse || idle;
        let followed = if service.follow_process_groups {
            report.members.as_slice()
        } else {
            &[]
        };
        let mut listeners_changed = false;
        let mut network = if !paused
            && !skip
            && !service.job
            && !exited
            && report.exit_code.is_none()
            && report.signal.is_none()
            && report.phase != "failed"
            && fatal_issue.is_none()
        {
            // Only startup has a deadline that can cut an attempt short; readiness
            // loss after startup never fails, so each attempt keeps two seconds.
            let budget = Duration::from_secs(2);
            let budget = if was_running {
                budget
            } else {
                Duration::from_millis(service.deadline_ms)
                    .saturating_sub(guard.started.elapsed())
                    .min(budget)
            };
            let docker_verified = service
                .compose
                .as_ref()
                .map(|_| compose_healthy)
                .or_else(|| {
                    let (Some(Probe::Http { port, .. } | Probe::Tcp { port }), Some(plan)) =
                        (&service.probe, docker)
                    else {
                        return None;
                    };
                    guard
                        .docker_listeners
                        .status(plan, *port)
                        .map(|status| ports::verified_loopback(status).is_some())
                });
            observe_network(
                service.probe.as_ref(),
                guard,
                &report.guard,
                followed,
                docker_verified,
                service.allow_unverified_listener,
                budget,
            )
        } else {
            None
        };
        let network_pending = network
            .as_ref()
            .is_some_and(|observation| !observation.sampled);
        for port in &service.ports {
            if skip && service.compose.is_none() {
                continue;
            }
            if service.compose.is_some() {
                let member_ready = service.routes.values().any(|route| {
                    &route.port == port
                        && report.compose.as_ref().is_some_and(|receipt| {
                            receipt.healthy_services.contains(&route.service)
                        })
                });
                run.endpoints.insert(
                    port.clone(),
                    if compose_healthy || member_ready {
                        "verified"
                    } else {
                        "pending"
                    }
                    .into(),
                );
                endpoints_ready &= compose_healthy;
                continue;
            }
            let number = plan.ports[port].port;
            let delegated = docker.and_then(|plan| guard.docker_listeners.status(plan, number));
            if network_pending && delegated.is_none() {
                continue;
            }
            let status = match delegated.or_else(|| {
                network
                    .as_ref()
                    .filter(|observed| observed.port == number)
                    .and_then(|observed| observed.listener)
            }) {
                Some(status) => status,
                None => process::probes::ownership_with_members(number, &report.guard, followed)?,
            };
            listeners_changed |=
                run.endpoints.insert(port.clone(), status.into()).as_deref() != Some(status);
            endpoints_ready &= endpoint_ready(status, service.route.is_some(), delegated.is_some());
            unobserved |= status == "unobserved";
            if status == "foreign" {
                failure = Some(format!("port_conflict:{port}"));
            } else if status == "unsafe_bind" {
                failure = Some(format!("{port}: unsafe_bind"));
            }
        }
        saved.phase = if failure.is_some() {
            "failed"
        } else if report.phase == "failed" || fatal_issue.is_some() {
            if service.job && fatal_issue.is_some_and(|(code, _)| code == "job_timeout") {
                failure_code = Some(process::model::FailureCode::JobTimeout);
            }
            failure = Some(guard_failure(
                name,
                fatal_issue,
                report.escaped.as_deref(),
                single_target,
            ));
            "failed"
        } else if report.phase == "waiting" && !exited {
            "starting"
        } else if service.compose.is_some() && report.phase == "provisioning" && !exited {
            "provisioning"
        } else if service.job {
            if report.cleaned && report.exit_code == Some(0) {
                "completed"
            } else if report.exit_code.is_some_and(|c| c != 0) || report.signal.is_some() {
                failure = Some(format!("{name}: job_failed"));
                "failed"
            } else if report.exit_code.is_some()
                && !report.members.is_empty()
                && service.terminal.is_none()
                && (!service.follow_process_groups || ad_hoc)
            {
                failure = Some(format!("{name}: job_descendants"));
                "failed"
            } else if (!service.follow_process_groups
                || report.exit_code.is_none()
                || !report.members.is_empty())
                && guard.started.elapsed() > Duration::from_millis(service.deadline_ms)
            {
                failure = Some(format!("{name}: job_timeout"));
                failure_code = Some(process::model::FailureCode::JobTimeout);
                "failed"
            } else {
                "running"
            }
        } else if exited || report.exit_code.is_some() || report.signal.is_some() {
            failure = Some(format!("{name}: service_exited"));
            "exited"
        } else if paused {
            "paused"
        } else if idle {
            "unhealthy"
        } else {
            let sampled = !network_pending;
            let observed = network.take().map_or_else(
                || {
                    readiness(
                        service.probe.as_ref(),
                        report.healthy,
                        reuse,
                        &report.guard,
                        service
                            .compose
                            .as_ref()
                            .map(|_| endpoints_ready && compose_healthy),
                    )
                },
                |observed| observed.health,
            );
            let mut rejection = observed
                .as_ref()
                .err()
                .map(ToString::to_string)
                .or_else(|| {
                    report
                        .issues
                        .iter()
                        .rev()
                        .find_map(|issue| {
                            if issue == "probe_timeout" {
                                Some(issue.clone())
                            } else {
                                issue.strip_prefix("probe_exit: ").map(str::to_owned)
                            }
                        })
                });
            if rejection.is_none() && !endpoints_ready && docker.is_some_and(|docker| {
                service.ports.iter().any(|name| guard.docker_listeners.status(docker, plan.ports[name].port)
                    .is_some_and(|status| ports::verified_loopback(status).is_none()))
            }) {
                rejection = Some("Docker listener needs one running container matching the configured label selectors and publishing the allocated port".into());
            }
            if let Some(receipt) = report
                .compose
                .as_ref()
                .filter(|_| report.healthy != Some(true))
                .filter(|receipt| !receipt.pending.is_empty())
            {
                rejection = Some(format!(
                    "Compose readiness pending: {}",
                    receipt
                        .pending
                        .iter()
                        .map(|(service, reason)| format!("{service}: {reason}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            busy = endpoints_ready
                && observed
                    .as_ref()
                    .is_err_and(process::probes::unanswered);
            let probed = observed.unwrap_or(Some(false));
            unobserved |= probed.is_none();
            let ready = endpoints_ready && probed == Some(true);
            let loss_expired = sampled
                && guard.readiness_loss.expired(
                    now,
                    (!unobserved).then_some(ready),
                    Duration::from_millis(service.deadline_ms),
                );
            if ready {
                if service.probe.is_some() {
                    "ready"
                } else {
                    "running"
                }
            } else if unobserved
                && was_running
                && matches!(previous.as_str(), "ready" | "running" | "unhealthy")
            {
                // A timed-out ownership inspection is unknown, not endpoint loss.
                // Keep the last verified phase; the route stays suspended because
                // its endpoint is not verified, and the next loop observes again.
                previous.as_str()
            } else if busy
                && was_running
                && !loss_expired
                && matches!(previous.as_str(), "ready" | "running")
            {
                previous.as_str()
            } else if was_running && (loss_expired || previous == "unhealthy") {
                // Sustained loss after readiness degrades the run; its processes,
                // consumers and leases stay until the service recovers or stops.
                "unhealthy"
            } else if !was_running
                && let Some(reason) = startup_readiness_failure(
                    name,
                    &report.phase,
                    guard.started.elapsed(),
                    service.deadline_ms,
                    rejection,
                )
            {
                failure = Some(reason);
                "unhealthy"
            } else {
                "starting"
            }
        }
        .into();
        let directory = run.plan_path.parent().expect("plan parent").join(name);
        if std::fs::read_dir(directory)?
            .any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|s| s == "error")))
        {
            failure = Some(format!("{name}: log_io"));
            failure_code = None;
        }
        if !network_pending {
            let unchanged = steady
                && !unobserved
                && !busy
                && !listeners_changed
                && failure.is_none()
                && saved.phase == previous;
            if !skip {
                guard.listeners.inspected(now, unchanged);
            } else if !unchanged {
                guard.listeners = Listeners::default();
            }
        }
        saved.report = Some(report);
        // Running commands and PTYs have finished startup even while their
        // guards continue to own the child.
        if matches!(
            saved.phase.as_str(),
            "ready" | "running" | "completed" | "failed" | "exited" | "unhealthy" | "paused"
        ) {
            guard.lease.take();
        }
        if let Some(failure) = failure {
            if run.failure.is_none() {
                run.failure = Some(failure);
                run.failure_code = failure_code;
            }
            if was_running {
                run.state = RuntimeState::Degraded;
            }
        }
    }
    // Readiness loss alone degrades a running generation reversibly; a recorded
    // failure keeps it degraded until consumers settle.
    if was_running && run.failure.is_none() {
        run.state = if run
            .services
            .values()
            .any(|s| matches!(s.phase.as_str(), "unhealthy" | "paused"))
        {
            RuntimeState::Degraded
        } else {
            RuntimeState::Running
        };
    }
    Ok(())
}

/// One fresh native check serves both the declared endpoint and its matching
/// readiness probe. The ownership observation always follows the network answer;
/// no evidence survives this observation pass.
struct NetworkObservation {
    port: u16,
    listener: Option<&'static str>,
    health: Result<Option<bool>>,
    sampled: bool,
}

fn endpoint_ready(status: &str, routed: bool, delegated: bool) -> bool {
    if delegated {
        return ports::verified_loopback(status).is_some();
    }
    matches!(status, "verified" | "verified_ipv6")
        || (!routed && (status == "unverified" || ports::verified_loopback(status).is_some()))
}

fn observe_network(
    probe: Option<&Probe>,
    guard: &mut Guard,
    native: &process::model::Native,
    followed: &[process::model::Native],
    docker_verified: Option<bool>,
    allow_unverified: bool,
    timeout: Duration,
) -> Option<NetworkObservation> {
    let (port, path) = match probe? {
        Probe::Http { port, path } => (*port, Some(path.as_str())),
        Probe::Tcp { port } => (*port, None),
        _ => return None,
    };
    if docker_verified == Some(false) {
        return Some(NetworkObservation {
            port,
            listener: None,
            health: Ok(Some(false)),
            sampled: true,
        });
    }
    let Some(answer) = guard.network.poll(port, path, timeout) else {
        return Some(NetworkObservation {
            port,
            listener: Some("unobserved"),
            health: Ok(None),
            sampled: false,
        });
    };
    let mut listener = None;
    let health = answer.and_then(|()| {
        if docker_verified == Some(true) {
            return Ok(Some(true));
        }
        let status = match process::probes::ownership_with_members(port, native, followed) {
            Ok("waiting" | "unobserved" | "unobservable") | Err(_) if allow_unverified => {
                listener = Some("unverified");
                return Ok(Some(true));
            }
            result => result?,
        };
        listener = Some(status);
        process::probes::network_health(status)
    });
    Some(NetworkObservation {
        port,
        listener,
        health,
        sampled: true,
    })
}

/// Cached success is valid only while the caller's steady-state ownership
/// schedule permits reuse; due checks still perform fresh socket and birth checks.
fn readiness(
    probe: Option<&Probe>,
    healthy: Option<bool>,
    reuse: bool,
    guard: &process::model::Native,
    compose_verified: Option<bool>,
) -> Result<Option<bool>> {
    if let Some(verified) = compose_verified {
        if !verified {
            return Err(Error::new(
                "runtime_probe",
                "Compose resource/endpoint verification pending",
            ));
        }
        // Docker publishes through a process outside the native guard group.
        // The adapter's inspected receipts and bindings supply ownership.
        return match probe {
            Some(Probe::Http { .. } | Probe::Tcp { .. }) if reuse => Ok(Some(true)),
            Some(Probe::Http { port, path }) => {
                process::probes::answer(*port, Some(path)).map(|()| Some(true))
            }
            Some(Probe::Tcp { port }) => process::probes::answer(*port, None).map(|()| Some(true)),
            _ => Ok(Some(probe.is_none() || healthy == Some(true))),
        };
    }
    match probe {
        None => Ok(Some(true)),
        Some(Probe::Exec { .. } | Probe::Compose) => Ok(Some(healthy == Some(true))),
        Some(Probe::Http { .. } | Probe::Tcp { .. }) if reuse => Ok(Some(true)),
        Some(Probe::Http { port, path }) => process::probes::network(*port, Some(path), guard),
        Some(Probe::Tcp { port }) => process::probes::network(*port, None, guard),
    }
}

fn observe_cleanup(run: &mut Run, guards: &mut BTreeMap<String, Guard>) -> Result<()> {
    for (name, guard) in guards {
        let report = read_report(&run.plan_path, name)?;
        let saved = run.services.get_mut(name).expect("planned service");
        if saved.guard.as_ref() != Some(&report.guard) || report.generation_id != run.id {
            return Err(Error::new(
                "process_receipt_mismatch",
                "cleanup observation differs from receipt",
            ));
        }
        saved.phase.clone_from(&report.phase);
        saved.report = Some(report);
        guard.lease.take();
    }
    Ok(())
}

pub(crate) mod commands;
#[cfg(all(test, target_os = "macos"))]
mod tests;
