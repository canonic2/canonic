//! Registration workflows; short registry transactions and independent workspace ownership.

use super::{
    model::{
        Action, Attach, Binding, Error, Identity, Operation, Phase, Project,
        RECEIPT_VERSION as VERSION, Result, RuntimeState, Workspace, id, now, transition,
    },
    storage::{self, Store},
};
use crate::checkout::git;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

#[cfg_attr(
    not(unix),
    expect(
        dead_code,
        reason = "only the Unix workspace manager opens and runs an engine"
    )
)]
pub(crate) struct Engine {
    pub(crate) state_binding: super::model::StateBinding,
    pub(crate) store: Mutex<Store>,
    /// The store's committed versions: reads that change nothing take the
    /// latest one instead of the store's lock, so they never wait behind a
    /// commit, its flush or a coordinator holding the lock across effects.
    versions: storage::Versions,
    locks: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
    pub(crate) manager_id: String,
    pub(crate) stopping: AtomicBool,
    pub(crate) succession: Arc<super::manager::handover::Gate>,
    pub(crate) handover: Mutex<Option<super::manager::handover::Progress>>,
    pub(crate) handover_history: Mutex<super::manager::handover::History>,
    /// Admission and the holds that keep this owner alive for owned work.
    pub(crate) pins: Arc<super::manager::admission::Pins>,
    /// When an empty manager's grace ends, as its exit policy last computed.
    pub(crate) idle_deadline: Arc<Mutex<Option<std::time::Instant>>>,
    pub(crate) diagnostics: Mutex<super::inspection::diagnostics::Log>,
    pub(crate) runtime_launches: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) runtime_recoveries:
        Mutex<BTreeMap<String, crate::execution::coordination::CleanupAttempt>>,
    /// Whether this owner serves requests and so reconciles automatically.
    pub(crate) reconciles: AtomicBool,
    /// Whether an automatic reconciliation pass is running.
    pub(crate) reconciling: AtomicBool,
    /// Whether a pass was requested while one ran; that pass then plans again.
    pub(crate) reconcile_again: AtomicBool,
    /// The next timed retry of blocked records, while one is scheduled.
    pub(crate) blocked_retry: Mutex<super::reconciliation::Retry>,
    /// Each creating operation's current copy, by operation ID. Kept in memory
    /// only, so live progress adds no registry commits.
    pub(crate) copying: Mutex<BTreeMap<String, crate::checkout::copy_coordination::Copying>>,
    /// Removals that forget their workspace record, by operation ID: the last
    /// view while forgetting runs, then its outcome. Finished outcomes are
    /// also persisted in `removal-forgets.json` so later `operation_show`
    /// reads and retries still answer after manager exit or handover.
    pub(crate) removal_forgets: Mutex<super::removal::forgets::Forgets>,
    /// Recent removal previews by digest. A confirmation that names one is
    /// admitted when stopping work only deleted entries it listed.
    pub(crate) reviewed_inventories: Mutex<Vec<(String, super::removal::Inventory)>>,
    /// Gate removal plans, by digest, that Gate last reported live and no
    /// removal attempt has acted on since. Memory only and bounded.
    pub(crate) live_gate_plans: Mutex<Vec<String>>,
    /// Accepted registrations waiting for one of [`PREPARATION_WORKERS`].
    preparations: Mutex<Preparations>,
    /// Workspaces whose agent recovery failed when this manager opened the
    /// project state, with the error; their agent requests refuse until a later
    /// start recovers them.
    pub(crate) agent_recoveries: BTreeMap<String, super::Error>,
    #[cfg(unix)]
    pub(crate) execution_workers: Mutex<BTreeSet<String>>,
    #[cfg(unix)]
    pub(crate) closure_workers: Mutex<BTreeSet<String>>,
    /// Removal requests of closures cancelled here before they were recorded.
    /// A closure's worker may still be sending one, so admission refuses them.
    pub(crate) withdrawn_removals: Mutex<BTreeSet<String>>,
    #[cfg(unix)]
    pub(crate) execution_node_workers: Mutex<BTreeSet<String>>,
    #[cfg(unix)]
    pub(crate) execution_owners: Mutex<BTreeMap<String, ExecutionOwner>>,
    /// Signalled when a run's observed state is published, so execution
    /// schedulers pass at once rather than at their next interval.
    pub(crate) run_changes: Wake,
    pub(crate) gateway: Arc<crate::execution::routing::gateway::Gateway>,
    /// Test-only crash point: a cleanup stops silently there, as if its manager died.
    #[cfg(test)]
    pub(crate) crash: Mutex<Option<String>>,
    /// Test-only rendezvous between workspace selection and execution admission.
    #[cfg(test)]
    pub(crate) runtime_admission_pause: Mutex<Option<Arc<std::sync::Barrier>>>,
    /// Test-only rendezvous, taken once, between target planning and its commit.
    #[cfg(test)]
    pub(crate) runtime_commit_pause: Mutex<Option<Arc<std::sync::Barrier>>>,
    /// Test-only rendezvous at content I/O boundaries, outside the store lock.
    #[cfg(test)]
    pub(crate) content_io_hook: Mutex<Option<crate::features::task::coordination::ContentIoHook>>,
    /// Test-only call as a preparation worker takes an operation, before its work.
    #[cfg(test)]
    pub(crate) preparation_hook: Mutex<Option<PreparationHook>>,
}

/// Ends a test's manager so its state can be opened again. A reply can arrive
/// before the worker that sent it lets go of the engine, and the writer lease
/// goes with the last holder.
#[cfg(all(test, unix))]
pub(crate) fn release(engine: Arc<Engine>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while Arc::strong_count(&engine) > 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "a manager worker did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    drop(engine);
}

/// Test-only callback a preparation worker runs with the operation it took.
#[cfg(test)]
pub(crate) type PreparationHook = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// Registration preparations a manager runs at once. Later registrations are
/// accepted at once and wait, in order, for a free worker.
pub(crate) const PREPARATION_WORKERS: usize = 8;

/// One queued preparation: a fresh registration's work or a retry's.
type PreparationJob = Box<dyn FnOnce() + Send>;

/// The preparations waiting to run, by operation ID, and how many workers run.
#[derive(Default)]
struct Preparations {
    queue: std::collections::VecDeque<(String, PreparationJob)>,
    workers: usize,
}

impl Preparations {
    /// The next queued preparation; on an empty queue, frees the calling
    /// worker's slot under the same lock, so a preparation queued meanwhile
    /// starts a worker.
    fn next(queue: &Mutex<Self>) -> Option<(String, PreparationJob)> {
        let mut preparations = queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = preparations.queue.pop_front();
        if next.is_none() {
            preparations.workers -= 1;
        }
        next
    }
}

/// A counter that waiters sleep on until it moves: a loop reads `current`
/// before inspecting state, then waits for a later count or its interval, so a
/// change made after the read is never missed.
#[derive(Default)]
pub(crate) struct Wake {
    count: Mutex<u64>,
    changed: std::sync::Condvar,
}

impl Wake {
    #[cfg(unix)]
    pub(crate) fn current(&self) -> u64 {
        self.count.lock().map_or(0, |count| *count)
    }

    pub(crate) fn notify(&self) {
        if let Ok(mut count) = self.count.lock() {
            *count += 1;
        }
        self.changed.notify_all();
    }

    /// Returns once the count differs from `seen` or `interval` has passed,
    /// and whether a change ended the wait.
    #[cfg(unix)]
    pub(crate) fn wait(&self, seen: u64, interval: std::time::Duration) -> bool {
        let Ok(count) = self.count.lock() else {
            std::thread::sleep(interval);
            return false;
        };
        self.changed
            .wait_timeout_while(count, interval, |count| *count == seen)
            .is_ok_and(|(_, timeout)| !timeout.timed_out())
    }
}

/// A foreground execution's owner channel: the connection that admitted it.
#[cfg(unix)]
pub(crate) struct ExecutionOwner {
    /// Identifies this registration, so a stale release cannot remove a successor.
    pub(crate) token: String,
    pub(crate) stream: std::os::unix::net::UnixStream,
    /// A PTY owner's native incarnation when the channel was registered.
    pub(crate) process: Option<crate::execution::process::model::Native>,
    /// The transferred connection's runtime guard, once its admission reply
    /// was delivered; dropping it frees the connection's slot and hold.
    pub(crate) connection: Option<canonic_supervisor_kit::connection::Connection>,
    /// Admission completed, including when the socket came from a predecessor.
    pub(crate) ready: bool,
    /// The original reader declared pause-safe final outcome observation.
    pub(crate) handover: bool,
}

#[cfg(unix)]
impl ExecutionOwner {
    /// Ends the owner channel; the client observes EOF.
    pub(crate) fn close(self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

/// A new workspace's initial content, written before the registry lock is taken.
/// Dropping it deletes the new workspace's content folder only when registration
/// is known not to have published it, after the caller has released the lock.
pub(crate) struct PreparedContent {
    workspace_id: String,
    reference: crate::features::task::storage::Reference,
    root: PathBuf,
    kept: std::cell::Cell<bool>,
}

impl PreparedContent {
    /// Prepares `initial` for a new workspace ID; nothing without initial content.
    pub(crate) fn prepare(
        engine: &Engine,
        initial: Option<&crate::features::task::initial::Initial>,
    ) -> Result<Option<Self>> {
        let Some(initial) = initial else {
            return Ok(None);
        };
        let root = lock(&engine.store)?.root.clone();
        let workspace_id = id()?;
        let document = initial.document(&workspace_id)?;
        let reference = crate::features::task::storage::prepare(&root, &document, None)?;
        Ok(Some(Self {
            workspace_id,
            reference,
            root,
            kept: std::cell::Cell::new(false),
        }))
    }

    /// The new workspace's ID; its prepared content enters `state`. Initial
    /// content that was not prepared outside the lock is refused.
    fn claim(
        prepared: Option<&Self>,
        arguments: &Attach,
        state: &mut super::model::Registry,
    ) -> Result<String> {
        match prepared {
            Some(prepared) => {
                state
                    .planning
                    .insert(prepared.workspace_id.clone(), prepared.reference.clone());
                Ok(prepared.workspace_id.clone())
            }
            None if arguments.initial.is_some() => Err(Error::new(
                "corrupt_state",
                "initial workspace content was not prepared before registration",
            )),
            None => id(),
        }
    }
}

impl Drop for PreparedContent {
    fn drop(&mut self) {
        // The folder is new and named by a fresh workspace ID; only its own
        // recorded identity authorizes deleting it.
        if !self.kept.get() && storage::verify(&self.reference.directory).is_ok() {
            let _ = std::fs::remove_dir_all(
                self.root.join("workspace-content").join(&self.workspace_id),
            );
        }
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    mutex.lock().map_err(|_| {
        Error::new(
            "recovery_required",
            "lifecycle owner failed; restart and inspect",
        )
    })
}

/// The `manager_busy` refusal for a busy report from [`Engine::blockers`].
#[cfg(unix)]
pub(crate) fn busy_error(blockers: &Value) -> Error {
    let mut error = Error::new(
        "manager_busy",
        blockers["message"]
            .as_str()
            .unwrap_or("manager owns work; retry after it settles"),
    );
    error.context.insert(
        "blocking_executions".into(),
        blockers["blocking_executions"].clone(),
    );
    error
}

impl Engine {
    /// The owned work that keeps this owner running, as a refused retirement
    /// and `manager status` report it. Holds, not this report, decide whether
    /// the manager may exit; the report names what those holds stand for.
    #[cfg(unix)]
    pub(crate) fn blockers(&self) -> Result<Value> {
        let store = lock(&self.store)?;
        let pending: Vec<_> = store
            .state
            .operations
            .live()
            .map(|(_, operation)| operation)
            .filter(|operation| {
                operation.manager_id == self.manager_id && !operation.phase.terminal()
            })
            .map(|operation| format!("operation {}", operation.id))
            .collect();
        let runs: Vec<_> = store
            .state
            .runs
            .live()
            .map(|(_, run)| run)
            .filter(|run| {
                storage::run_holds_owner(
                    &store.state,
                    run,
                    &self.manager_id,
                    storage::OwnerMode::Manager,
                )
            })
            .map(|run| {
                format!(
                    "{} generation {} ({:?})",
                    store
                        .state
                        .address(&store.state.workspaces[&run.workspace_id]),
                    run.id,
                    run.state
                )
            })
            .collect();
        let executions: Vec<_> = store
            .state
            .executions
            .executions
            .live()
            .filter(|(_, execution)| {
                execution.manager_id == self.manager_id && !execution.phase.terminal()
            })
            .map(|(id, _)| id.clone())
            .collect();
        let recoveries = lock(&self.runtime_recoveries)?.len();
        #[cfg(unix)]
        let workers = lock(&self.execution_workers)?.len()
            + lock(&self.closure_workers)?.len()
            + lock(&self.execution_node_workers)?.len()
            + lock(&self.execution_owners)?.len();
        #[cfg(not(unix))]
        let workers = 0;
        let owned = recoveries > 0 || workers > 0 || !pending.is_empty() || !runs.is_empty();
        let message = if owned {
            format!(
                "manager owns {}; {} recovery workers; {} execution workers/owners. Stop active work with hub process stop -w WORKSPACE, finish or cancel pending operations, and inspect cleanup with hub manager blocker list before retrying hub manager stop",
                executions
                    .iter()
                    .map(|execution| format!("execution {execution}"))
                    .chain(pending)
                    .chain(runs)
                    .collect::<Vec<_>>()
                    .join(", "),
                recoveries,
                workers
            )
        } else {
            "manager has queued or in-flight requests; retry after they settle".into()
        };
        Ok(json!({
            "owned_work": owned,
            "message": message,
            "blocking_executions": executions,
            "retained_workspaces": store.state.workspaces.len(),
            "retained_recovery": store.state.runs.live().count(),
        }))
    }

    /// Opens project state in this process, which takes the project's lease and
    /// admits requests at once; no endpoint is bound.
    #[cfg(unix)]
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let admission = canonic_supervisor_kit::core::Admission::new();
        admission.ready();
        Self::start(Store::open(path)?, id()?, admission)
    }

    /// Opens project state for a manager holding `lease`, as incarnation
    /// `manager_id`; its driver opens admission once endpoints are bound.
    #[cfg(unix)]
    pub(crate) fn open_manager(
        path: &Path,
        lease: &Arc<canonic_supervisor_kit::endpoint::Lease>,
        manager_id: String,
        admission: canonic_supervisor_kit::core::Admission,
    ) -> Result<Self> {
        Self::start(Store::open_leased(path, lease)?, manager_id, admission)
    }

    /// Startup replay under the lease: a lost manager's unfinished work is
    /// marked interrupted before this owner admits anything; the owner's
    /// [`Engine::settle_interrupted`] then settles it.
    #[cfg(unix)]
    fn start(
        mut store: Store,
        manager_id: String,
        admission: canonic_supervisor_kit::core::Admission,
    ) -> Result<Self> {
        // Marks a lost owner's unfinished work interrupted; startup with none
        // commits nothing.
        store.update(|state| {
            if let Some(record) = state.handover.as_mut().filter(|r| r.pending()) {
                // A normal startup is crash reconciliation, never implicit adoption.
                record.phase = super::manager::handover::Phase::Failed;
            }
            state.controls.retain(|_, record| {
                !matches!(
                    record.action,
                    super::manager::control::Action::RetireIfEmpty { .. }
                )
            });
            let unfinished: Vec<String> = state
                .executions
                .executions
                .live()
                .filter(|(_, execution)| !execution.phase.terminal())
                .map(|(id, _)| id.clone())
                .collect();
            for id in unfinished {
                let execution = state.executions.executions.get_mut(&id).expect("execution");
                execution.phase = crate::execution::graph::ExecutionPhase::RecoveryRequired;
                execution.reason.get_or_insert_with(|| "interrupted".into());
                let operation = state
                    .operations
                    .get_mut(&execution.operation_id)
                    .expect("execution operation");
                if !operation.phase.terminal() {
                    operation.phase = Phase::RecoveryRequired;
                }
            }
            let active: Vec<String> = state
                .executions
                .instances
                .live()
                .map(|(id, _)| id.clone())
                .collect();
            for id in active {
                if let Some(run) = state.runs.get_mut(&id) {
                    crate::execution::hooks::interrupt(&mut run.hooks);
                }
                state
                    .executions
                    .instances
                    .get_mut(&id)
                    .expect("instance")
                    .phase = crate::execution::graph::InstancePhase::RecoveryRequired;
            }
            Ok(())
        })?;
        let agent_recoveries = crate::features::agents::coordination::recover(&mut store);
        super::removal::retention::delete_unrecorded_folders(
            &store.root_id,
            &store.root,
            &store.state,
        );
        storage::history::delete_orphans(&store.root, &store.state);
        if let Err(error) = super::removal::retention::archive_removed(&mut store) {
            eprintln!("hub manager: removed workspaces' history kept in the registry: {error}");
        }
        let pins = super::manager::admission::Pins::new(admission);
        store.pin_owned_work(&pins, manager_id.clone())?;
        Ok(Self {
            agent_recoveries,
            ..Self::from_store(store, manager_id, pins)?
        })
    }

    /// An offline preview has no lifecycle startup or authority to write state.
    pub(crate) fn inspection(path: &Path) -> Result<Self> {
        Self::from_store(
            Store::inspection(path)?,
            id()?,
            super::manager::admission::Pins::new(canonic_supervisor_kit::core::Admission::new()),
        )
    }

    pub(crate) fn from_store(
        store: Store,
        manager_id: String,
        pins: Arc<super::manager::admission::Pins>,
    ) -> Result<Self> {
        let succession = Arc::default();
        #[cfg(unix)]
        let gateway = Arc::new(crate::execution::routing::gateway::Gateway::new(
            store.root.clone(),
            manager_id.clone(),
            Arc::clone(&succession),
        ));
        #[cfg(not(unix))]
        let gateway = Arc::default();
        let mut handover_history =
            super::manager::handover::History::open(&store.root, &store.root_id)?;
        if let Some(record) = store
            .state
            .handover
            .as_ref()
            .filter(|record| record.phase == super::manager::handover::Phase::Failed)
        {
            let mut outcome = handover_history.find(&record.id).cloned().unwrap_or(
                super::manager::handover::Progress {
                    id: record.id.clone(),
                    phase: "failed".into(),
                    error: None,
                    candidate: PathBuf::new(),
                    selection: None,
                    #[cfg(unix)]
                    retry: None,
                },
            );
            outcome.phase = "failed".into();
            handover_history.retain(outcome)?;
            if store.owns_writer() {
                handover_history.flush(&store)?;
            }
        }
        let removal_forgets = super::removal::forgets::Forgets::load(
            &store.root,
            &store.root_id,
            &store.state,
            store.owns_writer(),
        );
        Ok(Self {
            state_binding: store.manager_binding(),
            diagnostics: Mutex::new(super::inspection::diagnostics::Log::open(
                storage::binding(&store.root)?,
            )?),
            versions: store.versions(),
            store: Mutex::new(store),
            locks: Mutex::new(BTreeMap::new()),
            manager_id,
            stopping: AtomicBool::new(false),
            succession,
            handover: Mutex::new(None),
            handover_history: Mutex::new(handover_history),
            pins,
            idle_deadline: Arc::default(),
            runtime_launches: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            runtime_recoveries: Mutex::new(BTreeMap::new()),
            reconciles: AtomicBool::new(false),
            reconciling: AtomicBool::new(false),
            reconcile_again: AtomicBool::new(false),
            blocked_retry: Mutex::default(),
            copying: Mutex::new(BTreeMap::new()),
            removal_forgets: Mutex::new(removal_forgets),
            reviewed_inventories: Mutex::new(Vec::new()),
            live_gate_plans: Mutex::new(Vec::new()),
            preparations: Mutex::default(),
            agent_recoveries: BTreeMap::new(),
            #[cfg(unix)]
            execution_workers: Mutex::new(BTreeSet::new()),
            #[cfg(unix)]
            closure_workers: Mutex::new(BTreeSet::new()),
            withdrawn_removals: Mutex::new(BTreeSet::new()),
            #[cfg(unix)]
            execution_node_workers: Mutex::new(BTreeSet::new()),
            #[cfg(unix)]
            execution_owners: Mutex::new(BTreeMap::new()),
            run_changes: Wake::default(),
            gateway,
            #[cfg(test)]
            crash: Mutex::new(None),
            #[cfg(test)]
            content_io_hook: Mutex::new(None),
            #[cfg(test)]
            runtime_admission_pause: Mutex::new(None),
            #[cfg(test)]
            runtime_commit_pause: Mutex::new(None),
            #[cfg(test)]
            preparation_hook: Mutex::new(None),
        })
    }

    /// Binds the project's enabled gateway at manager startup; a refusal stays visible in status.
    #[cfg(unix)]
    pub(crate) fn start_gateway(&self) -> Result<()> {
        if let Some(port) = lock(&self.store)?.state.gateway_port
            && let Err(error) = self.gateway.listen(port)
        {
            eprintln!("hub manager: {error}");
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Exhaustive protocol dispatch keeps registration and runtime requests on one lifecycle owner"
    )]
    pub(crate) fn dispatch(self: &Arc<Self>, action: Action) -> Result<Value> {
        // Each mutating command retries records still waiting to settle. A
        // cancellation does not first retry what it is about to cancel.
        #[cfg(unix)]
        if super::manager::transport::mutation(&action)
            && !matches!(
                action,
                Action::Recover { .. } | Action::Cancel { .. } | Action::ForgetExecution { .. }
            )
        {
            self.settle_interrupted();
        }
        match action {
            Action::WorkflowContext {
                workspace,
                directory,
            } => self.workflow_context(workspace.as_deref(), &directory),
            Action::Agent { name, input } => self.agent(&name, &input),
            // Without a manager connection the command observes itself.
            Action::Planning {
                name,
                input,
                origin,
            } if name == "agent_report" => self.agent_message(
                &input,
                origin,
                |state, workspace| {
                    #[cfg(unix)]
                    return crate::workspaces::closure::caller::Caller::current()
                        .workspace_hosts(state, workspace);
                    #[cfg(not(unix))]
                    {
                        let _ = (state, workspace);
                        Vec::new()
                    }
                },
                |_, _| Ok(false),
            ),
            Action::Planning {
                name,
                input,
                origin,
            } => self.planning_from(&name, &input, origin),
            Action::Ping => Ok(
                json!({"manager_id":self.manager_id,"protocol":super::model::IPC_VERSION,"state_version":super::model::STATE_VERSION,"binary_version":env!("CARGO_PKG_VERSION"),"root_id":self.state_binding.root_id,"state_capability":self.state_binding.capability()}),
            ),
            #[cfg(unix)]
            Action::TargetInputs {
                workspace,
                targets,
                config,
            } => self.target_inputs(&workspace, &targets, config.as_deref()),
            #[cfg(unix)]
            Action::AdHoc { input } => self.start_ad_hoc(&input),
            #[cfg(unix)]
            Action::RestartTarget { workspace, execution, target, request_id } => {
                self.restart_target(&workspace, &execution, &target, &request_id)
            }
            #[cfg(unix)]
            Action::ComposeRead { selection, query } => self.compose_read(&selection, &query),
            #[cfg(unix)]
            Action::RunTargets {
                workspace,
                targets,
                request_id,
                detach,
                show_private,
                environment,
                overrides,
                config,
                reviewed_startup,
            } => self.run_targets(
                &workspace,
                &targets,
                &request_id,
                detach,
                show_private,
                &environment,
                &overrides,
                config.as_deref(),
                reviewed_startup.as_deref(),
            ),
            #[cfg(unix)]
            Action::Execution { execution } => self.execution_view(&execution),
            #[cfg(unix)]
            Action::ForgetExecution { execution, confirm } => {
                self.forget_execution(&execution, confirm.as_deref())
            }
            #[cfg(unix)]
            Action::CheckReplacement { execution, environment, config } => {
                use crate::execution::coordination::ReplacementEnvironment;
                let environment = environment.as_ref().map_or(
                    ReplacementEnvironment::Keys,
                    ReplacementEnvironment::Supplied,
                );
                self.assess_compose_replacement(&execution, environment, config.as_deref())
            }
            #[cfg(unix)]
            Action::StopExecution { execution, reason } => {
                let reason = reason.as_deref().unwrap_or("user_stop");
                if !matches!(reason, "user_stop" | "interrupt") {
                    return Err(Error::new("invocation", "invalid execution stop reason"));
                }
                self.stop_execution(&execution, reason)
            }
            #[cfg(unix)]
            Action::StopWorkspace {
                workspace,
                request_id,
            } => self.stop_workspace_executions(&workspace, &request_id),
            #[cfg(not(unix))]
            Action::TargetInputs { .. }
            | Action::AdHoc { .. }
            | Action::RestartTarget { .. }
            | Action::ComposeRead { .. }
            | Action::RunTargets { .. }
            | Action::Execution { .. }
            | Action::ForgetExecution { .. }
            | Action::CheckReplacement { .. }
            | Action::StopExecution { .. }
            | Action::StopWorkspace { .. } => Err(Error::new(
                "runtime_platform",
                "explicit target supervision requires native Unix support",
            )),
            Action::Attach {
                initial,
                name,
                project,
                checkout,
                request_id,
                gate,
            } => {
                // Hub is consulted before any registry lock is taken.
                let gate = if gate {
                    Some(crate::checkout::gate::attach_intent(&checkout)?)
                } else {
                    None
                };
                let moved = self.attach_moved(&super::relocation::Request {
                    name: &name,
                    project: &project,
                    checkout: &checkout,
                    id: &request_id,
                    gate: gate.as_ref(),
                    initial: initial.as_ref(),
                })?;
                if let Some(operation) = moved {
                    return self.operation(&operation.id);
                }
                let (operation, fresh) = self.reserve_attachment_with_content(
                    name,
                    &project,
                    &checkout,
                    &request_id,
                    gate,
                    initial,
                )?;
                if fresh {
                    self.spawn(operation.id.clone(), operation.generation_id.clone());
                }
                self.activate_existing_root(&operation)?;
                self.operation(&operation.id)
            }
            Action::LogPage {workspace,operation,service,stream,cursor,limit,tail}=>{
                let store=match operation.as_deref() {Some(operation)=>self.version_with(operation)?,None=>self.version()};
                super::inspection::logs::page(&store.root,&store.state,&super::inspection::logs::Selection {
                    workspace:&workspace,operation:operation.as_deref(),service:service.as_deref(),stream:&stream,
                },cursor.as_deref(),limit,tail,false)
            },
            Action::List { removed } => self.list(removed),
            Action::Collection {name,workspace,page,filters,removed,details} => {
                if name=="process_url" {return self.urls_page(workspace.as_deref().unwrap_or_default(),&page);}
                let store=self.version();
                let list_view=|workspace:&Workspace| {
                    if workspace.removal.is_some() {return Ok(super::removal::tombstone_view(&store.root,&store.state,workspace));}
                    let operation=&store.state.operations[&workspace.operation_id];
                    let mut view=workspace_view(&store.root,store.poisoned,workspace,operation,self.orphan(operation),Observations::List)?;
                    super::removal::show_unfinished(&mut view,workspace,unfinished_removal(&store,workspace));
                    view["address"]=json!(store.state.address(workspace));
                    view["work"]=crate::features::task::storage::summary(&store.state,&workspace.id);
                    if details {
                        self.runtime_view(&mut view,workspace.runtime_id.as_ref().and_then(|id|store.state.runs.get(id)));
                        merge_target_summary(&mut view,target_summary(&store.state,workspace,&self.manager_id));
                    }
                    Ok(view)
                };
                super::pagination::read_with(&store.root,&store.state,super::pagination::Query{name:&name,workspace:workspace.as_deref(),page:&page,filters:&filters,removed,details},Some(&self.manager_id),Some(&list_view))
            },
            Action::SelectWorkspace { directory, routing } => {
                let store = lock(&self.store)?;
                super::selection_view(&store.state, &directory, routing)
            }
            Action::Logs {
                workspace,
                service,
                stream,
            } => self.runtime_logs(&workspace, &service, &stream),
            Action::Create {
                selection,
                initial,
                name,
                project,
                destination,
                branch,
                new_branch,
                revision,
                repo_from,
                request_id,
                gate,
                copy,
            } => {
                let (operation, fresh) = if gate {
                    if revision.is_some() {
                        return Err(invalid_selector(Error::new(
                            "gate_branch",
                            "a combined Gate checkout takes a revision per repository; use --repo-from REPOSITORY=REVISION instead of --from (MCP: repo_from instead of from)",
                        )));
                    }
                    self.reserve_gate_selected(
                        name,
                        &project,
                        &destination,
                        &branch,
                        &repo_from,
                        &request_id,
                        initial,
                        copy,
                        selection.as_ref(),
                    )?
                } else {
                    if !repo_from.is_empty() {
                        return Err(invalid_selector(Error::new(
                            "creation_arguments",
                            "--repo-from requires the Gate provider; select --provider gate",
                        )));
                    }
                    self.reserve_git_selected(
                        name,
                        &project,
                        &destination,
                        &branch,
                        new_branch,
                        revision.as_deref(),
                        &request_id,
                        initial,
                        copy,
                        selection.as_ref(),
                    )?
                };
                if fresh {
                    self.spawn(operation.id.clone(), operation.generation_id.clone());
                }
                self.activate_existing_root(&operation)?;
                self.operation(&operation.id)
            }
            Action::Prepare {
                workspace,
                selection,
                request_id,
            } => self.prepare_workspace(&workspace, &selection, &request_id).map_err(|mut error| {
                if !error.context.contains_key("next_actions") {
                    let root = lock(&self.store).ok().map(|store| store.root.clone());
                    if let Some(root) = root {
                        error.context.insert("next_actions".into(), json!([{"tool":"operation_show","arguments":{"id":selection.operation,"project":super::project::root_of(&root)},
                            "command":super::project::command(&root, &format!("operation show {}", selection.operation)),
                            "actor":"agent","confirmation_required":false,"prerequisites":"Read-only inspection; resolve the refusal's prerequisite before retrying revised preparation."}]));
                    }
                }
                error
            }),
            Action::Forget { workspace } => self.forget_workspace(&workspace),
            Action::Cleanup {
                workspace,
                selection,
                confirm,
                request_id,
            } => self.cleanup_selected(&workspace, &selection, confirm.as_deref(), &request_id),
            Action::Remove {
                workspace,
                discard_changes,
                delete_checkout,
                confirm,
                request_id,
            } => self.remove_workspace(
                &workspace,
                delete_checkout,
                discard_changes,
                confirm.as_deref(),
                &request_id,
            ),
            Action::DataReset {
                workspace,
                confirm,
                request_id,
            } => self.reset_data(&workspace, confirm.as_deref(), &request_id),
            Action::Status { workspace } => self.status(&workspace),
            Action::WorkspaceRuntime { workspace } => self.workspace_runtime(&workspace),
            Action::Operation { operation } => self.operation(&operation),
            Action::OperationProgress { operation } => self.operation_view(&operation, false),
            Action::Cancel {
                operation,
                generation,
                reason,
                origin,
            } => self.cancel(&operation, generation.as_deref(), reason.as_deref(), origin),
            Action::Recover {
                operation,
                generation,
                settle_compose_creation,
            } => {
                if lock(&self.store)?
                    .state
                    .operations
                    .get(&operation)
                    .is_some_and(|op| op.detail.as_deref() == Some("copied_instance"))
                {
                    return Err(Error::new(
                        "copied_instance",
                        "Copied operations cannot be recovered; start a new operation in this instance.",
                    ));
                }
                #[cfg(unix)]
                if let Some(result) = self.recover_closure(&operation, &generation)? {
                    return Ok(result);
                }
                #[cfg(unix)]
                {
                    let store = lock(&self.store)?;
                    let execution = if store.state.executions.executions.contains_key(&operation) {
                        Some(operation.clone())
                    } else {
                        store
                            .state
                            .operations
                            .get(&operation)
                            .filter(|operation| {
                                operation.runtime_command.as_deref() == Some("run_targets")
                            })
                            .map(|operation| operation.generation_id.clone())
                    };
                    drop(store);
                    if let Some(execution) = execution {
                        return self.recover_execution_record(&execution, &generation);
                    }
                }
                let (runtime, cleanup) = lock(&self.store)?
                    .state
                    .operations
                    .get(&operation)
                    .map_or((false, false), |o| {
                        (o.runtime_id.is_some(), o.cleanup.is_some())
                    });
                // Compose creation settlement applies to runtime generations only;
                // other operations ignore it.
                if runtime {
                    return self.request_runtime_recovery(
                        &operation,
                        &generation,
                        settle_compose_creation,
                    );
                }
                if cleanup {
                    return self.recover_cleanup(&operation, &generation);
                }
                self.retry_registration(&operation, &generation, None)
            }
            Action::Recovery => {
                let store = lock(&self.store)?;
                let mut value = self.unsettled_records(&store);
                value["write_failure"] = json!(store.poisoned);
                value["recovery_plan"] = super::recovery::plan(&value, None);
                Ok(value)
            }
            Action::GatewayEnable { port } => self.enable_gateway(port),
            Action::GatewayDisable => {
                self.gateway.close()?;
                let mut store = lock(&self.store)?;
                store.update(|state| {
                    state.gateway_port = None;
                    Ok(())
                })?;
                let configured = store.state.gateway_port;
                drop(store);
                self.gateway.status(configured)
            }
            Action::GatewayStatus => {
                let configured = lock(&self.store)?.state.gateway_port;
                self.gateway.status(configured)
            }
            Action::Urls { workspace } => self.urls(&workspace),
            Action::WorkspaceUrls { workspace, checkout } => {
                self.workspace_urls(workspace.as_deref(), &checkout)
            }
            #[cfg(unix)]
            Action::CommandInputs {
                workspace,
                named_command,
                config,
            } => self.command_inputs(&workspace, named_command.as_deref(), config.as_deref()),
            #[cfg(unix)]
            Action::Read {
                workspace,
                operation,
                service,
                stream,
                offset,
            } => self.read_output(
                &workspace,
                operation.as_deref(),
                service.as_deref(),
                &stream,
                offset,
            ),
            #[cfg(not(unix))]
            Action::CommandInputs { .. } | Action::Read { .. } | Action::ReadTail { .. } => Err(
                Error::new("runtime_platform", "commands require a Unix host"),
            ),
            #[cfg(unix)]
            Action::ReadTail {
                workspace,
                operation,
                service,
                stream,
                limit,
            } => {
                let store = match operation.as_deref() {
                    Some(operation) => self.version_with(operation)?,
                    None => self.version(),
                };
                super::inspection::logs::read(
                    &store.root,
                    &store.state,
                    &super::inspection::logs::Selection {
                        workspace: &workspace,
                        operation: operation.as_deref(),
                        service: service.as_deref(),
                        stream: &stream,
                    },
                    super::inspection::logs::Position::Tail(limit),
                    false,
                )
            }
        }
    }

    fn orphan(&self, operation: &Operation) -> bool {
        !operation.phase.terminal() && operation.manager_id != self.manager_id
    }

    /// Records a lost owner left unsettled, and blocked records, as the
    /// reconciliation plan reads them.
    pub(crate) fn unsettled_records(&self, store: &Store) -> Value {
        // Every unsettled record is live; retained history is never read.
        let operations: Vec<_> = store
            .state
            .operations
            .live()
            .map(|(_, operation)| operation)
            .filter(|operation| {
                (self.orphan(operation) || operation.phase == Phase::RecoveryRequired)
                    && !crate::checkout::preparation::superseded(&store.state, operation)
                    && !(crate::checkout::preparation::managed(operation)
                        && crate::checkout::preparation::selection_required(operation))
            })
            .cloned()
            .collect();
        let state = &store.state;
        let candidates: BTreeMap<&String, &crate::execution::process::model::Run> = state
            .runs
            .live()
            .chain(
                state
                    .executions
                    .instances
                    .live()
                    .filter_map(|(id, _)| state.runs.get_key_value(id)),
            )
            .collect();
        let runtimes: Vec<_> = candidates
            .into_values()
            .filter(|run| {
                run.state == RuntimeState::RecoveryRequired
                    || (run.state != RuntimeState::Stopped && run.manager_id != self.manager_id)
                    // A target node records unresolved cleanup on its instance.
                    || state.executions.instances.get(&run.id).is_some_and(|instance| {
                        instance.phase == crate::execution::graph::InstancePhase::RecoveryRequired
                    })
            })
            .collect();
        let executions: Vec<_> = state
            .executions
            .executions
            .live()
            .map(|(_, execution)| execution)
            .filter(|execution| {
                execution.phase == crate::execution::graph::ExecutionPhase::RecoveryRequired
                    || (!execution.phase.terminal() && execution.manager_id != self.manager_id)
            })
            .map(super::inspection::execution_record)
            .collect();
        let closures: Vec<_> = store
            .state
            .closures
            .values()
            .filter(|close| close.barrier())
            .collect();
        json!({"operations":operations,"runtimes":runtimes,"executions":executions,"closures":closures})
    }

    /// Resumes an interrupted or blocked registration with its recorded intent,
    /// in the background, as creation runs:
    /// Git or Gate preparation can outlast a request. The reply waits for one
    /// of the [`PREPARATION_WORKERS`] slots, so refusals before any effect
    /// still return as errors. Once effects begin, the reply waits briefly for
    /// the outcome; slower work returns the pending operation for the client
    /// to follow.
    pub(crate) fn retry_registration(
        self: &Arc<Self>,
        operation: &str,
        generation: &str,
        admitted_workspace: Option<&str>,
    ) -> Result<Value> {
        enum Progress {
            Begun,
            Done(Result<()>),
        }
        let (sender, progress) = std::sync::mpsc::channel();
        let begun = sender.clone();
        let engine = Arc::clone(self);
        let (id, current) = (operation.to_owned(), generation.to_owned());
        let admitted_workspace = admitted_workspace.map(str::to_owned);
        // Queued with fresh registrations, so a retry never runs while every
        // worker is busy. A panic drops `sender`, and the reply reads the
        // operation as recovery left it.
        self.queue_preparation(
            operation.to_owned(),
            Box::new(move || {
                let begun = || {
                    let _ = begun.send(Progress::Begun);
                };
                let result = (|| {
                    if let Some(workspace) = admitted_workspace {
                        // A duplicate may hold the lock while reading the accepted
                        // receipt. Let it finish before claiming this pinned retry.
                        let mutex = engine.workspace_lock(&workspace)?;
                        let _guard = lock(&mutex)?;
                        engine.work_locked(&id, &current, true, begun)
                    } else {
                        engine.work_after(&id, &current, true, begun)
                    }
                })();
                if let Err(error) = &result
                    && error.code != "stale_generation"
                    && error.code != "operation_busy"
                    && let Err(record_error) = engine.record_failure(&id, &current, error)
                {
                    eprintln!("hub manager: {error}; recording failure: {record_error}");
                }
                let _ = sender.send(Progress::Done(result));
            }),
        );
        let mut outcome = progress.recv().ok();
        if matches!(outcome, Some(Progress::Begun)) {
            outcome = progress
                .recv_timeout(std::time::Duration::from_secs(2))
                .ok();
        }
        if let Some(Progress::Done(Err(error))) = outcome {
            return Err(error);
        }
        self.operation(operation)
    }

    /// Preparation workers running now.
    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn preparation_workers(&self) -> usize {
        lock(&self.preparations).map_or(0, |preparations| preparations.workers)
    }

    /// Queues an accepted registration's preparation, starting a worker while
    /// fewer than [`PREPARATION_WORKERS`] run. The operation stays accepted,
    /// and holds this manager, until a worker takes it.
    pub(crate) fn spawn(self: &Arc<Self>, operation: String, generation: String) {
        let engine = Arc::clone(self);
        let id = operation.clone();
        self.queue_preparation(
            id,
            Box::new(move || {
                if let Err(error) = engine.work(&operation, &generation, false)
                    && let Err(record_error) =
                        engine.record_failure(&operation, &generation, &error)
                {
                    eprintln!("hub manager: {error}; recording failure: {record_error}");
                }
            }),
        );
    }

    /// Runs `job`, which prepares `operation`, on one of the
    /// [`PREPARATION_WORKERS`], in order with every other queued preparation.
    /// Fresh registrations and retries share this queue: both run Git or Gate,
    /// and a retry with a thread of its own would bypass the limit.
    fn queue_preparation(self: &Arc<Self>, operation: String, job: PreparationJob) {
        let mut preparations = self
            .preparations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        preparations.queue.push_back((operation, job));
        if preparations.workers >= PREPARATION_WORKERS {
            return;
        }
        preparations.workers += 1;
        drop(preparations);
        let engine = Arc::clone(self);
        std::thread::spawn(move || {
            while let Some((operation, job)) = Preparations::next(&engine.preparations) {
                // A panic leaves its operation as a crash would, for recovery to
                // settle, and the worker goes on with the queue.
                let prepared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    #[cfg(test)]
                    {
                        let hook = lock(&engine.preparation_hook)
                            .ok()
                            .and_then(|hook| hook.clone());
                        if let Some(hook) = hook {
                            hook(&operation);
                        }
                    }
                    job();
                }));
                if prepared.is_err() {
                    eprintln!("hub manager: preparing operation {operation} panicked");
                }
            }
        });
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn reserve(
        &self,
        name: String,
        project: &Path,
        checkout: &Path,
        request: &str,
    ) -> Result<(Operation, bool)> {
        self.reserve_attachment(name, project, checkout, request, None)
    }

    /// Reserves an attachment; a Hub intent marks a ready Hub workspace root.
    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn reserve_attachment(
        &self,
        name: String,
        project: &Path,
        checkout: &Path,
        request: &str,
        gate: Option<crate::checkout::gate::Intent>,
    ) -> Result<(Operation, bool)> {
        self.reserve_attachment_with_content(name, project, checkout, request, gate, None)
    }

    pub(crate) fn reserve_attachment_with_content(
        &self,
        name: String,
        project: &Path,
        checkout: &Path,
        request: &str,
        gate: Option<crate::checkout::gate::Intent>,
        initial: Option<crate::features::task::initial::Initial>,
    ) -> Result<(Operation, bool)> {
        super::model::creation_arguments(&name, request)?;
        // Validates the content; declared before the registry guard, so its
        // cleanup runs after the guard is released.
        let prepared = PreparedContent::prepare(self, initial.as_ref())?;
        let mut store = lock(&self.store)?;
        if self.stopping.load(Ordering::SeqCst) {
            return Err(Error::new("manager_stopping", "manager is shutting down"));
        }
        store.state.refuse_retained_request(request)?;
        if let Some(existing) = store.state.requested_operation(request) {
            let project = project
                .canonicalize()
                .unwrap_or_else(|_| project.to_owned());
            let checkout = checkout
                .canonicalize()
                .unwrap_or_else(|_| checkout.to_owned());
            if existing.arguments.as_ref().is_some_and(|arguments| {
                arguments.name == name
                    // A moved checkout is attached again without repeating the
                    // content its workspace started with.
                    && (initial.is_none() || arguments.initial == initial)
                    && arguments.git.is_none()
                    && arguments.gate.is_some() == gate.is_some()
                    && arguments.project.path == project
                    && arguments.checkout.path == checkout
            }) {
                return Ok((existing.clone(), false));
            }
            return Err(Error::new(
                "request_conflict",
                "request ID already has different arguments",
            ));
        }
        let arguments = Attach {
            selection: None,
            continuation: None,
            initial,
            name,
            project: storage::binding(project)?,
            checkout: storage::binding(checkout)?,
            git: None,
            gate,
            copy: Vec::new(),
        };
        super::project::ensure_registrable(&store.root, &arguments.project, &arguments.checkout)?;
        for project in store.state.projects.values() {
            same_location(&project.source, &arguments.project)?;
        }
        // Retirement frees a checkout except while its confirmed cleanup owns it.
        super::removal::ensure_checkout_available(&store.state, &arguments.checkout.path)?;
        let mut existing = None;
        for workspace in store
            .state
            .workspaces
            .values()
            .filter(|s| s.removal.is_none())
        {
            same_location(&workspace.checkout, &arguments.checkout)?;
            if !workspace.checkout.same(&arguments.checkout) {
                continue;
            }
            let project = &store.state.projects[&workspace.project_id];
            if workspace.provider != provider_name(&arguments)
                || workspace.name != arguments.name
                || !project.source.same(&arguments.project)
            {
                return Err(Error::new(
                    "checkout_bound",
                    "checkout is already bound to another workspace",
                ));
            }
            let operation = &store.state.operations[&workspace.operation_id];
            if operation
                .arguments
                .as_ref()
                .and_then(|args| args.initial.as_ref())
                != arguments.initial.as_ref()
            {
                return Err(Error::new(
                    "request_conflict",
                    "workspace exists with different initial content; use hub workspace update instead",
                ));
            }
            existing = Some(operation.clone());
            break;
        }
        if let Some(operation) = existing {
            store.update(|state| {
                state.requests.insert(request.into(), operation.id.clone());
                Ok(())
            })?;
            return Ok((operation, false));
        }
        self.register(&mut store, &arguments, request, prepared.as_ref())
    }

    /// Registers a workspace under the caller's registry lock. Initial content is
    /// prepared by the caller beforehand, so no content file I/O happens here.
    /// Registration never waits for capacity: [`Self::spawn`] queues its
    /// preparation behind the ones already running.
    pub(crate) fn register(
        &self,
        store: &mut Store,
        arguments: &Attach,
        request: &str,
        prepared: Option<&PreparedContent>,
    ) -> Result<(Operation, bool)> {
        let committed = store.update(|state| {
            let root = super::root::reserve(state, arguments, &self.manager_id)?;
            let mut operation =
                insert_registration(state, arguments, request, prepared, &self.manager_id)?;
            operation.root_workspace = Some(root.unwrap_or_else(|| super::model::RootWorkspace {
                workspace_id: Some(operation.workspace_id.clone()),
                outcome: "created".into(),
            }));
            state.operations.insert(request.into(), operation.clone());
            prepared.inspect(|prepared| prepared.kept.set(true));
            Ok(operation)
        });
        // A failed append/sync is uncertain, and a failed snapshot can follow
        // a durable journal publication. Only an unpoisoned, unreferenced body
        // is safe for PreparedContent's destructor to reclaim.
        prepared.inspect(|prepared| {
            prepared
                .kept
                .set(store.poisoned || store.state.planning.contains_key(&prepared.workspace_id));
        });
        Ok((committed?, true))
    }

    pub(crate) fn workspace_lock(&self, id: &str) -> Result<Arc<Mutex<()>>> {
        let mut locks = lock(&self.locks)?;
        // Only callers and waiters keep a second strong reference. Retire idle
        // entries so failed creation IDs do not accumulate over manager lifetime.
        locks.retain(|_, mutex| Arc::strong_count(mutex) > 1);
        Ok(Arc::clone(
            locks
                .entry(id.into())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        ))
    }

    pub(crate) fn begin(
        &self,
        operation: &str,
        generation: &str,
        recover: bool,
    ) -> Result<Option<(Operation, Workspace, PathBuf, String)>> {
        let store = lock(&self.store)?;
        let (root, root_id) = (store.root.clone(), store.root_id.clone());
        // Settled or refused begins change nothing and commit nothing; the
        // effect begins once its claim is durable.
        let begun = Store::commit_released(store, |state| {
            let op = state
                .operations
                .get_mut(operation)
                .ok_or_else(|| Error::new("operation_missing", "operation ID is not registered"))?;
            if op.detail.as_deref() == Some("copied_instance") {
                return Err(Error::new(
                    "copied_instance",
                    "This operation belongs to the source instance and cannot be recovered; start a new operation.",
                ));
            }
            if op.generation_id != generation {
                return Err(Error::new(
                    "stale_generation",
                    "operation generation differs",
                ));
            }
            let workspace = state
                .workspaces
                .get_mut(&op.workspace_id)
                .ok_or_else(|| Error::new("corrupt_state", "workspace receipt is missing"))?;
            if workspace.operation_id != operation {
                return Err(Error::new(
                    "stale_operation",
                    "workspace has another lifecycle owner",
                ));
            }
            if matches!(op.phase, Phase::Succeeded | Phase::Cancelled) {
                return Ok(None);
            }
            if !recover && (self.orphan(op) || op.phase != Phase::Accepted) {
                return Err(Error::new(
                    "recovery_required",
                    "interrupted operation is settled by the next Hub owner, not this request",
                ));
            }
            storage::verify(&op.attach().project)?;
            // A provider-created checkout does not exist until its effect runs.
            if op.attach().git.is_none() && !creates_gate_workspace(op.attach()) {
                storage::verify(&workspace.checkout)?;
            }
            if op.cancellation_requested && op.phase == Phase::Accepted {
                op.phase = Phase::Cancelled;
                workspace.state = RuntimeState::Stopped;
                return Ok(None);
            }
            let previous = op.clone();
            op.manager_id.clone_from(&self.manager_id);
            op.phase = Phase::EffectPending;
            Ok(Some((previous, workspace.clone())))
        })?;
        Ok(begun.map(|(previous, workspace)| (previous, workspace, root, root_id)))
    }

    pub(crate) fn work(&self, operation: &str, generation: &str, recover: bool) -> Result<()> {
        self.work_after(operation, generation, recover, || {})
    }

    /// Runs registration work; `begun` runs once the operation owns its effect
    /// (or has nothing left to do), before any provider or provisioning effect.
    pub(crate) fn work_after(
        &self,
        operation: &str,
        generation: &str,
        recover: bool,
        begun: impl FnOnce(),
    ) -> Result<()> {
        let workspace_id = lock(&self.store)?
            .state
            .operations
            .get(operation)
            .ok_or_else(|| Error::new("operation_missing", "operation ID is not registered"))?
            .workspace_id
            .clone();
        let mutex = self.workspace_lock(&workspace_id)?;
        let _workspace = mutex
            .try_lock()
            .map_err(|_| Error::new("operation_busy", "workspace mutation is in progress"))?;
        self.work_locked(operation, generation, recover, begun)
    }

    /// Run with the workspace mutation lock held. Admission rechecks the journal
    /// so a dependency completed by another worker has no further effects.
    pub(crate) fn work_locked(
        &self,
        operation: &str,
        generation: &str,
        recover: bool,
        begun: impl FnOnce(),
    ) -> Result<()> {
        self.prepare_root(operation, recover)?;
        let owned = self.begin(operation, generation, recover)?;
        begun();
        let Some((op, workspace, root, root_id)) = owned else {
            return Ok(());
        };
        let mut workspace = workspace;
        let managed = op.attach().git.is_some() || creates_gate_workspace(op.attach());
        if let Some(intent) = &op.attach().git {
            self.prepare_git(&op, &mut workspace, intent, recover)?;
        }
        if let Some(intent) = &op.attach().gate {
            self.prepare_gate(&op, &mut workspace, intent)?;
        }
        self.copy_paths(&op, &mut workspace)?;
        // A checkout other than the project folder names its project, so Hub
        // run inside it finds this state.
        let project_root = root
            .ends_with(super::project::STATE)
            .then(|| super::project::root_of(&root));
        let mut agent_setup = None;
        if let Some(project_root) = project_root {
            let project = super::project::Location {
                root: project_root.to_owned(),
                state: root.clone(),
                linked_checkout: None,
            };
            super::project::link(&workspace.checkout.path, &project, &root_id, &workspace.id)?;
            // A checkout Hub created starts with the project's private agent
            // configuration, as a copied folder would; attached folders are
            // the user's own and get at most Shield's setup, below.
            if managed {
                use crate::integrations::agent_config::{directory_access, publication::checkout};

                let path = &workspace.checkout.path;
                agent_setup = checkout::seed(&project.root, path)
                    .unwrap_or_else(|_| Some(checkout::Outcome::PublicationFailed.into()))
                    .or_else(|| checkout::configure(&project.root, path));
                // Reconcile first so a handover withdraws Hub's directory
                // grants before Shield starts. Shield owns its own review and
                // can finish routine setup even if another integration cannot.
                directory_access::reconcile(&project.root, path);
                if crate::integrations::shield::setup_unreported(path) {
                    directory_access::record_handover(&project.root, path);
                }
            }
        }
        if managed
            && !self.run_checkout_hooks(
                &op,
                &workspace,
                &root.join("workspaces").join(&workspace.data_id),
            )?
        {
            return self.finish_registration(operation, generation, None, agent_setup);
        }
        let receipt = provision(
            &root,
            &root_id,
            &workspace,
            &op,
            recover
                && if managed {
                    root.join("workspaces").join(&workspace.data_id).exists()
                } else {
                    op.phase != Phase::Accepted
                },
        )?;
        // Last, so recovery of an attachment interrupted here finds its
        // provisioned workspace.
        if !managed && let Some(project) = project_root {
            shield_attached_worktree(&root, project, &workspace);
        }
        self.finish_registration(operation, generation, Some(receipt), agent_setup)
    }

    pub(super) fn finish_registration(
        &self,
        operation: &str,
        generation: &str,
        receipt: Option<Identity>,
        agent_setup: Option<crate::integrations::agent_config::publication::checkout::Setup>,
    ) -> Result<()> {
        Store::commit_released(lock(&self.store)?, |state| {
            let op = state
                .operations
                .get_mut(operation)
                .ok_or_else(|| Error::new("operation_missing", "operation ID is not registered"))?;
            let workspace = state
                .workspaces
                .get_mut(&op.workspace_id)
                .ok_or_else(|| Error::new("corrupt_state", "workspace record is missing"))?;
            transition(
                workspace.state,
                RuntimeState::Stopped,
                &op.generation_id,
                generation,
            )?;
            if workspace.operation_id != operation || op.phase != Phase::EffectPending {
                return Err(Error::new(
                    "stale_operation",
                    "operation is no longer the lifecycle owner",
                ));
            }
            if receipt.is_none() && !op.cancellation_requested {
                return Err(Error::new(
                    "stale_operation",
                    "workspace cancellation is no longer pending",
                ));
            }
            op.phase = if op.cancellation_requested {
                Phase::Cancelled
            } else {
                Phase::Succeeded
            };
            op.detail = None;
            op.message = None;
            op.failure_context.clear();
            op.checkout_agent_setup = agent_setup.as_ref().map(|setup| setup.outcome);
            op.checkout_agent_setup_reason = agent_setup.and_then(|setup| setup.reason);
            workspace.state = RuntimeState::Stopped;
            workspace.data_receipt = receipt;
            Ok(())
        })
    }

    pub(crate) fn record_failure(
        &self,
        operation: &str,
        generation: &str,
        error: &Error,
    ) -> Result<()> {
        Store::commit_released(lock(&self.store)?, |state| {
            let op = state
                .operations
                .get_mut(operation)
                .ok_or_else(|| Error::new("operation_missing", "operation ID is not registered"))?;
            if op.generation_id != generation {
                return Err(Error::new(
                    "stale_generation",
                    "failure belongs to another generation",
                ));
            }
            if state
                .workspaces
                .get(&op.workspace_id)
                .is_none_or(|workspace| workspace.operation_id != operation)
            {
                return Err(Error::new(
                    "stale_operation",
                    "failure belongs to a superseded preparation",
                ));
            }
            // Retired copied intent stays retired even when a recovery worker
            // records its refusal or a dependency failure.
            if op.detail.as_deref() == Some("copied_instance") {
                return Ok(());
            }
            op.phase = if crate::checkout::hooks::blocked(error) {
                Phase::Failed
            } else {
                Phase::RecoveryRequired
            };
            op.detail = Some(error.code.clone());
            op.failure_context.clone_from(&error.context);
            op.message = Some(super::model::one_line(
                &error.message,
                super::model::MAX_FAILURE_MESSAGE_CHARS,
            ));
            state
                .workspaces
                .get_mut(&op.workspace_id)
                .ok_or_else(|| Error::new("corrupt_state", "workspace record missing"))?
                .state = RuntimeState::RecoveryRequired;
            Ok(())
        })
    }

    /// Cancels exact work; `generation` defaults to the operation's current one.
    /// An agent request takes `reason` to acknowledge an unknown outcome.
    fn cancel(
        &self,
        operation: &str,
        generation: Option<&str>,
        reason: Option<&str>,
        origin: super::model::Origin,
    ) -> Result<Value> {
        let agent_workspace =
            crate::features::agents::read::locate(&lock(&self.store)?.state, operation)
                .map(|workspace| workspace.id.clone());
        if let Some(workspace) = agent_workspace {
            return self.agent_cancel(&workspace, operation, reason, origin);
        }
        #[cfg(unix)]
        if let Some(result) = self.cancel_closure(operation, generation.unwrap_or(operation))? {
            return Ok(result);
        }
        Store::commit_released(lock(&self.store)?, |state| {
            let op = state
                .operations
                .get_mut(operation)
                .ok_or_else(|| Error::new("operation_missing", "operation ID is not registered"))?;
            if generation.is_some_and(|generation| op.generation_id != generation) {
                return Err(Error::new(
                    "stale_generation",
                    "cancellation targets another generation",
                ));
            }
            if matches!(
                op.runtime_command.as_deref(),
                Some("stop_executions" | "restart_target")
            ) {
                return Err(Error::new(
                    "operation_not_cancellable",
                    "an admitted workspace stop or service restart must settle; cancelling the wait does not undo it",
                ));
            }
            if !matches!(
                op.phase,
                Phase::Succeeded | Phase::Cancelled | Phase::Failed
            ) {
                op.cancellation_requested = true;
                if state.executions.executions.contains_key(operation) {
                    state.executions.cancel(operation, "interrupt")?;
                }
            }
            Ok(())
        })?;
        self.operation(operation)
    }

    pub(crate) fn operation(&self, id: &str) -> Result<Value> {
        self.operation_view(id, true)
    }

    /// The registry as of the latest commit, for reads that change nothing.
    pub(crate) fn version(&self) -> Arc<storage::Version> {
        self.versions.current()
    }

    /// [`Engine::version`] with the retained history of the workspace that
    /// holds `id`, when only its history does; the version itself otherwise.
    pub(crate) fn version_with(&self, id: &str) -> Result<Arc<storage::Version>> {
        let version = self.version();
        match storage::history::with_history_of(&version.state, &version.root, id)? {
            None => Ok(version),
            Some(state) => Ok(Arc::new(version.with_state(state))),
        }
    }

    /// Operations owned by the execution/control/closure coordinators.
    fn owned_operation(&self, id: &str) -> Result<Option<Value>> {
        let version = self.version_with(id)?;
        let state = &version.state;
        if let Some(close) = state.closures.values().find(|close| close.id == id) {
            return Ok(Some(close.view(state)));
        }
        #[cfg(unix)]
        if state.controls.contains_key(id) {
            return self.control_operation(id).map(Some);
        }
        #[cfg(unix)]
        let id = state.requests.get(id).map_or(id, String::as_str);
        #[cfg(unix)]
        if state.executions.executions.contains_key(id) {
            return self.execution_view(id).map(Some);
        }
        Ok(None)
    }

    fn operation_view(&self, id: &str, observe_repositories: bool) -> Result<Value> {
        let mut result = self.registered_operation_view(id, observe_repositories);
        if let Ok(view) = &mut result {
            self.report_kept_branches(view);
        }
        super::removal::with_forget_outcome(self, id, result)
    }

    pub(crate) fn registered_operation_view(
        &self,
        id: &str,
        observe_repositories: bool,
    ) -> Result<Value> {
        if let Some(result) = self.owned_operation(id)? {
            return Ok(result);
        }
        if let Some(result) = self.agent_operation(id, observe_repositories)? {
            return Ok(result);
        }
        let version = self.version_with(id)?;
        let state = &version.state;
        let id = state.requests.get(id).map_or(id, String::as_str);
        let op = state
            .operations
            .get(id)
            .ok_or_else(|| Error::new("operation_missing", "operation ID is not registered"))?;
        let mut op = op.clone();
        if op.runtime_command.as_deref() == Some("stop_executions") {
            return Ok(
                json!({"operation":op,"workspace_id":op.workspace_id,"address":state.address(&state.workspaces[&op.workspace_id]),"executions":state.stop_sets[&op.id],"stop_requested":true}),
            );
        }
        #[cfg(unix)]
        if op.runtime_command.as_deref() == Some("run_targets") {
            return self.execution_view(&op.generation_id);
        }
        let poisoned = version.poisoned;
        if self.orphan(&op) || poisoned {
            op.phase = Phase::RecoveryRequired;
        }
        if op.runtime_command.as_deref() == Some("restart_target") {
            let mut result = super::inspection::restart_view(state, &op, true);
            result["write_failure"] = json!(poisoned);
            return Ok(result);
        }
        let workspace = &state.workspaces[&op.workspace_id];
        if workspace.removal.is_some() {
            let view = super::removal::tombstone_view(&version.root, state, workspace);
            return Ok(json!({"operation":op,"workspace":view,"write_failure":poisoned}));
        }
        let orphan = self.orphan(&state.operations[id]);
        let address = state.address(workspace);
        let work = crate::features::task::storage::summary(state, &workspace.id);
        let runtime = workspace
            .runtime_id
            .as_ref()
            .and_then(|id| state.runs.get(id));
        let run = op.runtime_id.as_ref().and_then(|id| state.runs.get(id));
        let command = run
            .filter(|run| run.consumer.is_some())
            .map(|run| command_view(run, &self.manager_id));
        let targets = target_summary(state, workspace, &self.manager_id);
        //A command operation references its workspace's registration arguments.
        let viewed = Operation {
            arguments: state.arguments(&op).cloned(),
            ..op.clone()
        };
        let mut view = workspace_view(
            &version.root,
            poisoned,
            workspace,
            &viewed,
            orphan,
            if observe_repositories {
                Observations::Full
            } else {
                Observations::Progress
            },
        )?;
        super::removal::show_unfinished(
            &mut view,
            workspace,
            unfinished_removal(&version, workspace),
        );
        view["address"] = json!(address);
        view["work"] = work;
        self.runtime_view(&mut view, runtime);
        merge_target_summary(&mut view, targets);
        let mut value = json!({"operation":op,"workspace":view,"write_failure":poisoned});
        super::root::decorate(&mut value, &op);
        if let Some(recovery) = op.failure_context.get("recovery") {
            value["recovery"] = recovery.clone();
        }
        if let Some(preparation) = value["workspace"].get("preparation").cloned() {
            value["preparation"] = preparation;
        }
        if let Some(run) = run.filter(|run| state.executions.instances.contains_key(&run.id)) {
            value["generation"] = json!({"id":run.id,"state":run.state,"failure":run.failure,"cleanup_errors":run.cleanup_errors,"ports_released":run.ports_released});
        }
        if let Some(command) = command {
            value["command"] = command;
        }
        if let Some(generation) = &op.runtime_id {
            self.runtime_cleanup_activity(&mut value, state, generation, run)?;
        }
        if let Some(copying) = lock(&self.copying)?.get(&op.id) {
            value["copying"] = json!(copying);
        }
        Ok(value)
    }

    fn runtime_cleanup_activity(
        &self,
        value: &mut Value,
        state: &super::model::Registry,
        generation: &str,
        run: Option<&crate::execution::process::model::Run>,
    ) -> Result<()> {
        let stopping = run.is_some_and(|run| {
            matches!(
                run.state,
                RuntimeState::Stopping | RuntimeState::RecoveryRequired
            )
        }) || state
            .executions
            .instances
            .get(generation)
            .is_some_and(|instance| {
                instance.phase == crate::execution::graph::InstancePhase::RecoveryRequired
            });
        #[cfg(unix)]
        let runtime_worker = stopping && lock(&self.execution_node_workers)?.contains(generation);
        #[cfg(not(unix))]
        let runtime_worker = false;
        let attempt = lock(&self.runtime_recoveries)?.get(generation).cloned();
        value["recovery_pending"] = json!(attempt.is_some());
        value["cleanup_in_progress"] = json!(attempt.is_some() || runtime_worker);
        if let Some(attempt) = attempt {
            value["cleanup_attempt"] = json!(attempt);
        } else if runtime_worker {
            value["cleanup_worker"] = json!("runtime_worker");
        }
        if stopping && let Some(retry) = lock(&self.blocked_retry)?.scheduled_at {
            value["next_retry_at"] = json!(retry);
        }
        Ok(())
    }

    fn list(&self, removed: bool) -> Result<Value> {
        // Views are built from the latest committed version, without the
        // store's lock; checkout and data verification, which use the
        // filesystem and Git, read copies of only the records they need.
        let (root, poisoned, sequence, projects, tombstones, listed) = {
            let version = self.version();
            let state = &version.state;
            // Removed-workspace records are built only when asked for.
            let tombstones: Vec<_> = state
                .workspaces
                .values()
                .filter(|workspace| removed && workspace.removal.is_some())
                .map(|workspace| super::removal::tombstone_view(&version.root, state, workspace))
                .collect();
            let listed: Vec<_> = state
                .workspaces
                .values()
                .filter(|workspace| workspace.removal.is_none())
                .map(|workspace| Listed {
                    workspace: workspace.clone(),
                    registration: state.operations[&workspace.operation_id].clone(),
                    address: state.address(workspace),
                    work: crate::features::task::storage::summary(state, &workspace.id),
                    run: workspace
                        .runtime_id
                        .as_ref()
                        .and_then(|id| state.runs.get(id))
                        .cloned(),
                    targets: target_summary(state, workspace, &self.manager_id),
                    removing: unfinished_removal(&version, workspace),
                })
                .collect();
            (
                version.root.clone(),
                version.poisoned,
                state.sequence,
                json!(state.projects.values().collect::<Vec<_>>()),
                tombstones,
                listed,
            )
        };
        let workspaces = listed
            .into_iter()
            .map(|listed| {
                let mut view = workspace_view(
                    &root,
                    poisoned,
                    &listed.workspace,
                    &listed.registration,
                    self.orphan(&listed.registration),
                    Observations::List,
                )?;
                super::removal::show_unfinished(&mut view, &listed.workspace, listed.removing);
                view["address"] = json!(listed.address);
                view["work"] = listed.work;
                self.runtime_view(&mut view, listed.run.as_ref());
                merge_target_summary(&mut view, listed.targets);
                Ok(view)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(
            json!({"projects":projects,"workspaces":workspaces,"tombstones":tombstones,"sequence":sequence,"write_failure":poisoned}),
        )
    }

    /// Inspect execution state from the manager's committed version without
    /// observing the checkout, configuration or agents.
    fn workspace_runtime(&self, id: &str) -> Result<Value> {
        use super::model::Tag;

        let _traced = crate::interface::trace::span("workspace.runtime_state");
        let version = self.version();
        let state = &version.state;
        let workspace = state.workspace_by_id(id)?;
        if workspace.removal.is_some() {
            return Ok(json!({"state":"removed","live":true}));
        }
        let legacy = workspace
            .runtime_id
            .as_ref()
            .and_then(|id| state.runs.get(id));
        let runtime = if legacy.is_some_and(|run| {
            run.manager_id != self.manager_id && run.state != RuntimeState::Stopped
        }) {
            RuntimeState::Stopping
        } else if version.poisoned {
            RuntimeState::RecoveryRequired
        } else {
            workspace.state
        };
        let has_executions = state.retained(id).executions != 0
            || state
                .executions
                .executions
                .find(Tag::Workspace, id)
                .next()
                .is_some();
        let runtime = if has_executions && runtime != RuntimeState::RecoveryRequired {
            let active: Vec<_> = state
                .executions
                .instances
                .find(Tag::Workspace, id)
                .map(|(_, instance)| instance)
                .filter(|instance| {
                    instance.phase != crate::execution::graph::InstancePhase::Stopped
                })
                .collect();
            json!(target_runtime_state(state, &active, &self.manager_id))
        } else {
            json!(runtime)
        };
        Ok(json!({"state":runtime,"live":true}))
    }

    /// [`Engine::status_in`] of the latest committed version, read without
    /// the store's lock. The checkout is observed after that version was read,
    /// so a problem it finds may be the effect of a later commit, such as a
    /// removal deleting the workspace link; the view is rebuilt from a newer
    /// version when one was published meanwhile.
    fn status(&self, selector: &str) -> Result<Value> {
        let mut version = self.version();
        for _ in 0..2 {
            let view = self.status_in(&version, selector)?;
            let latest = self.version();
            if view.get("checkout_problem").is_none()
                || latest.state.sequence == version.state.sequence
            {
                return Ok(view);
            }
            version = latest;
        }
        self.status_in(&version, selector)
    }

    /// The workspace's own view with its agent setup, or its unfinished
    /// removal in place of what that removal's deletions break.
    fn live_view(
        &self,
        version: &storage::Version,
        workspace: &Workspace,
        operation: &Operation,
    ) -> Result<Value> {
        let removing = unfinished_removal(version, workspace);
        // Provider and setup checks say nothing about a checkout being deleted.
        let deleting = removing
            .as_ref()
            .is_some_and(super::removal::deletes_checkout);
        let mut view = workspace_view(
            &version.root,
            version.poisoned,
            workspace,
            operation,
            self.orphan(operation),
            if deleting {
                Observations::Progress
            } else {
                Observations::Full
            },
        )?;
        if !deleting {
            super::inspection::observe_agent_setup(&mut view, &version.root, workspace, operation);
        }
        super::removal::show_unfinished(&mut view, workspace, removing);
        Ok(view)
    }

    fn status_in(&self, version: &storage::Version, selector: &str) -> Result<Value> {
        let store = version;
        let workspace = store.state.recorded_workspace(selector)?;
        if workspace.removal.is_some() {
            return Ok(super::removal::tombstone_view(
                &store.root,
                &store.state,
                workspace,
            ));
        }
        let workspace = workspace.clone();
        let operation = store.state.operations[&workspace.operation_id].clone();
        let root = store.root.clone();
        let runtime = workspace
            .runtime_id
            .as_ref()
            .and_then(|id| store.state.runs.get(id))
            .cloned();
        let legacy_commands = store
            .state
            .runs
            .find(super::model::Tag::Workspace, &workspace.id)
            .map(|(_, run)| run)
            .filter(|run| run.consumer.is_some());
        let modern_commands = store
            .state
            .executions
            .executions
            .find(super::model::Tag::Workspace, &workspace.id)
            .map(|(_, execution)| execution)
            .filter(|execution| execution.command_kind.is_some());
        let retained = legacy_commands.clone().count()
            + modern_commands.clone().count()
            + store.state.retained(&workspace.id).commands;
        let legacy_commands = legacy_commands.filter(|run| run.state != RuntimeState::Stopped);
        let modern_commands = modern_commands.filter(|execution| {
            store.state.runs[&execution.roots["command"]].state != RuntimeState::Stopped
        });
        let commands_total = legacy_commands.clone().count() + modern_commands.clone().count();
        let commands: Vec<_> = legacy_commands
            .map(|run| command_view(run, &self.manager_id))
            .chain(modern_commands.filter_map(|execution| {
                super::inspection::execution_command(&store.state, execution)
            }))
            .take(16)
            .collect();
        let mut target_recipes: Vec<_> = store
            .state
            .executions
            .executions
            .find(super::model::Tag::Workspace, &workspace.id)
            .map(|(_, execution)| execution)
            .filter(|execution| {
                execution.nodes.iter().any(|generation| {
                    store.state.executions.instances[generation].phase
                        != crate::execution::graph::InstancePhase::Stopped
                })
            })
            .filter_map(|execution| execution.configuration_digest.clone())
            .collect();
        let address = store.state.address(&workspace);
        let targets = target_summary(&store.state, &workspace, &self.manager_id);
        let work = crate::features::task::storage::summary(&store.state, &workspace.id);
        let closure = store
            .state
            .closures
            .get(&workspace.id)
            .map(|close| close.view(&store.state));
        let task = store.state.planning.get(&workspace.id).cloned();
        let mut view = self.live_view(store, &workspace, &operation)?;
        view["address"] = json!(address);
        self.runtime_view(&mut view, runtime.as_ref());
        merge_target_summary(&mut view, targets);
        view["commands"] = json!({"active":commands,"active_total":commands_total,"active_tool":"process_list","retained":retained});
        view["work"] = work;
        if let Some(closure) = closure {
            view["closure"] = closure;
        }
        // All active configurations share one current-recipe observation.
        if let Some(run) = runtime
            .as_ref()
            .filter(|run| run.state != RuntimeState::Stopped)
        {
            target_recipes.push(run.inputs_digest.clone());
        }
        target_configuration_drift(&mut view, &workspace, &target_recipes);
        if let Some(copying) = lock(&self.copying)?.get(&operation.id) {
            view["copying"] = json!(copying);
        }
        view["agents"] = super::inspection::status::agents(&root, &workspace, task.as_ref());
        super::pagination::workspace_preview(&mut view);
        Ok(view)
    }
}

/// Refuses a registration whose name a live workspace in the project already uses.
fn refuse_name_conflict(
    state: &super::model::Registry,
    project_id: &str,
    arguments: &Attach,
) -> Result<()> {
    let Some(existing) = state
        .workspaces
        .values()
        .find(|s| s.removal.is_none() && s.project_id == project_id && s.name == arguments.name)
    else {
        return Ok(());
    };
    let mut error = Error::new(
        "name_conflict",
        format!(
            "workspace {} already exists at {}; inspect hub workspace show -w {} or choose a different workspace name",
            arguments.name,
            existing.checkout.path.display(),
            existing.id
        ),
    );
    error
        .context
        .insert("workspace_id".into(), json!(existing.id));
    error
        .context
        .insert("checkout".into(), json!(existing.checkout.path));
    Err(error)
}

/// What `workspace list` needs of one live workspace for checkout and data
/// verification: its own records and the views already built from the registry.
struct Listed {
    workspace: Workspace,
    registration: Operation,
    address: String,
    work: Value,
    run: Option<crate::execution::process::model::Run>,
    targets: Option<Value>,
    removing: Option<Value>,
}

fn target_summary(
    state: &super::model::Registry,
    workspace: &Workspace,
    manager: &str,
) -> Option<Value> {
    use super::model::Tag;
    use crate::execution::graph::InstancePhase;
    // Only this workspace's records, whatever other workspaces retain.
    let executions: Vec<_> = state
        .executions
        .executions
        .find(Tag::Workspace, &workspace.id)
        .map(|(_, execution)| execution)
        .collect();
    // Retained history counts toward the totals from the registry's
    // directory, without reading the workspace's segment.
    let retained = state.retained(&workspace.id);
    let (retained_executions, retained_instances) = (retained.executions, retained.instances);
    if executions.is_empty() && retained_executions == 0 {
        return None;
    }
    let instances: Vec<_> = state
        .executions
        .instances
        .find(Tag::Workspace, &workspace.id)
        .map(|(_, instance)| instance)
        .collect();
    let active: Vec<_> = instances
        .iter()
        .copied()
        .filter(|instance| instance.phase != InstancePhase::Stopped)
        .collect();
    let runtime_state = target_runtime_state(state, &active, manager);
    let routes: BTreeMap<_, _> = active
        .iter()
        .flat_map(|instance| state.runs[&instance.id].routes.iter())
        .collect();
    let services: BTreeMap<_, _> = active
        .iter()
        .flat_map(|instance| state.runs[&instance.id].services.iter())
        .collect();
    let ports: BTreeMap<_, _> = active
        .iter()
        .flat_map(|instance| state.runs[&instance.id].ports.iter())
        .collect();
    let endpoints: BTreeMap<_, _> = active
        .iter()
        .flat_map(|instance| state.runs[&instance.id].endpoints.iter())
        .collect();
    let instances_total = instances.len() + retained_instances;
    let executions_total = executions.len() + retained_executions;
    let instances: Vec<_> = instances
        .iter()
        .take(16)
        .map(|instance| super::inspection::instance_view(state, &instance.id))
        .collect();
    Some(
        json!({"state":runtime_state,"executions":executions.into_iter().take(16).map(super::inspection::execution_record).collect::<Vec<_>>(),"executions_total":executions_total,"executions_tool":"process_list","instances":instances,"instances_total":instances_total,"instances_tool":"process_list","runtime":{"state":runtime_state,"services":services,"ports":ports,"routes":routes,"endpoints":endpoints}}),
    )
}

fn target_runtime_state(
    state: &super::model::Registry,
    active: &[&crate::execution::graph::Instance],
    manager: &str,
) -> &'static str {
    use crate::execution::graph::InstancePhase;
    // Only cleanup blocked by an outside condition asks for attention; a lost
    // owner's instances and processes still exiting are being settled.
    if active.iter().any(|instance| {
        instance.phase == InstancePhase::RecoveryRequired
            && state
                .runs
                .get(&instance.id)
                .is_none_or(crate::execution::process::model::Run::cleanup_blocked)
    }) {
        "recovery_required"
    } else if active.iter().any(|instance| {
        instance.manager_id != manager || instance.phase == InstancePhase::RecoveryRequired
    }) {
        "stopping"
    } else if active.iter().any(|instance| {
        instance.phase == InstancePhase::Degraded
            && state.runs.get(&instance.id).is_none_or(|run| {
                run.failure.is_some()
                    || run.services.values().any(|s| s.phase == "unhealthy")
                    || !run.services.values().any(|s| s.phase == "paused")
            })
    }) {
        "degraded"
    } else if active
        .iter()
        .any(|instance| instance.phase == InstancePhase::Stopping)
    {
        "stopping"
    } else if active.iter().any(|instance| {
        state
            .runs
            .get(&instance.id)
            .is_some_and(|run| run.services.values().any(|s| s.phase == "paused"))
    }) {
        "paused"
    } else if active.iter().any(|instance| {
        matches!(
            instance.phase,
            InstancePhase::Preparing | InstancePhase::Starting
        )
    }) {
        "starting"
    } else if active.is_empty() {
        "stopped"
    } else {
        "running"
    }
}

/// A provider/option conflict keeps its code and reports the selector category.
fn invalid_selector(mut error: Error) -> Error {
    error
        .context
        .insert("category".into(), json!("invalid_selector"));
    error
}

fn merge_target_summary(view: &mut Value, summary: Option<Value>) {
    if let Some(Value::Object(summary)) = summary {
        let invalid = view["state"] == "recovery_required";
        for (key, value) in summary {
            if !(key == "state" && invalid) {
                view[&key] = value;
            }
        }
    }
}

/// A command generation's redacted result: no command line, environment or tokens.
pub(crate) fn command_view(run: &crate::execution::process::model::Run, manager: &str) -> Value {
    let consumer = run.consumer.as_ref().expect("command generation");
    let report = run.services.get("command").and_then(|s| s.report.as_ref());
    let state = if run.manager_id != manager && run.state != RuntimeState::Stopped {
        json!("stopping")
    } else {
        json!(run.state)
    };
    json!({
        "id": run.id,
        "operation_id": run.operation_id,
        "kind": consumer.kind,
        "name": consumer.named_command,
        "binding": consumer.binding,
        "state": state,
        "phase": run.services.get("command").map(|s| s.phase.clone()),
        "exit_code": report.and_then(|r| r.exit_code),
        "signal": report.and_then(|r| r.signal),
        "failure": run.failure,
        "cleanup_errors": run.cleanup_errors,
        "timeout_ms": consumer.timeout_ms,
    })
}

/// Whether a registration delegates workspace creation to Hub.
pub(crate) fn creates_gate_workspace(arguments: &Attach) -> bool {
    arguments
        .gate
        .as_ref()
        .is_some_and(|gate| gate.parent.is_some())
}

/// The provider a registration's arguments select.
pub(crate) fn provider_name(arguments: &Attach) -> &'static str {
    if arguments.git.is_some() {
        "git"
    } else if arguments.gate.is_some() {
        "gate"
    } else {
        "directory"
    }
}

/// A recorded folder is its path. Two observations made in this process can
/// still show one directory under two paths, or a replacement at one path.
pub(crate) fn same_location(old: &Binding, new: &Binding) -> Result<()> {
    if old.identity.is_unset() || new.identity.is_unset() {
        return Ok(());
    }
    if (old.path == new.path) != old.identity.matches(&new.identity) {
        return Err(Error::new(
            "path_replaced",
            "a registered directory moved or was replaced; explicit rebind is required",
        ));
    }
    Ok(())
}

/// The workspace's unfinished removal, unless a failed state write leaves its
/// progress unknown.
fn unfinished_removal(version: &storage::Version, workspace: &Workspace) -> Option<Value> {
    if version.poisoned {
        return None;
    }
    super::removal::unfinished(&version.root, &version.state, &workspace.id)
}

/// Progress checks native directory identity; explicit reads may inspect Git.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Observations {
    Progress,
    List,
    Full,
}

fn workspace_view(
    root: &Path,
    poisoned: bool,
    workspace: &Workspace,
    operation: &Operation,
    orphan: bool,
    observations: Observations,
) -> Result<Value> {
    let mut value = serde_json::to_value(workspace)
        .map_err(|_| Error::new("state_encoding", "workspace cannot be encoded"))?;
    crate::checkout::base::decorate(&mut value, operation);
    value["saved_state"] = json!(workspace.state);
    let git = operation.arguments.as_ref().and_then(|a| a.git.as_ref());
    let gate = operation.arguments.as_ref().and_then(|a| a.gate.as_ref());
    let gate_unreceipted = gate.is_some() && workspace.gate_receipt.is_none();
    let not_created = (gate_unreceipted && git::absent(&workspace.checkout.path).is_ok())
        || (git.is_some()
            && operation.phase == Phase::Cancelled
            && workspace.git_directory.is_none());
    let preparing = git.is_some()
        && workspace.git_receipt.is_none()
        && matches!(operation.phase, Phase::Accepted | Phase::EffectPending)
        && !orphan;
    let checkout = if not_created {
        git::absent(&workspace.checkout.path)
    } else if let Some(intent) = git
        && observations != Observations::Progress
    {
        workspace
            .git_receipt
            .as_ref()
            .ok_or_else(|| Error::new("git_unreceipted", "checkout not published"))
            .and_then(|receipt| git::inspect(intent, receipt))
    } else {
        storage::verify(&workspace.checkout)
    };
    let data_path = root.join("workspaces").join(&workspace.data_id);
    let data = data_verified(workspace, &data_path);
    if checkout.is_err() || data == Some(false) {
        let findings =
            storage::assessment::workspace(root, workspace, operation.arguments.as_ref());
        if !findings.is_empty() {
            value["diagnostics"] = json!(findings);
        }
    }
    if orphan {
        value["reconciliation"] = json!("pending");
    }
    if poisoned || (checkout.is_err() && !preparing) || data == Some(false) {
        value["state"] = json!("recovery_required");
    }
    value["checkout_observation"] = json!(if preparing {
        "unreceipted"
    } else if not_created && checkout.is_ok() {
        "not_created"
    } else if gate_unreceipted {
        "unreceipted"
    } else if checkout.is_ok() {
        "verified"
    } else {
        "missing_or_replaced"
    });
    value["data_observation"] = json!(match data {
        Some(true) => "verified",
        Some(false) => "missing_or_replaced",
        None => "unreceipted",
    });
    value["data_path"] = json!(data_path.join("data"));
    value["generation_id"] = Value::Null;
    value["observed_at"] = json!(now());
    super::inspection::registration_failure(&mut value, root, workspace, operation);
    if let Some(intent) = gate {
        crate::checkout::gate::decorate(
            &mut value,
            intent,
            workspace.gate_receipt.as_ref(),
            observations == Observations::Full,
        );
    }
    if observations != Observations::Progress
        && operation.phase == Phase::Succeeded
        && checkout.is_ok()
    {
        verify_workspace_link(&mut value, root, workspace);
    }
    let fresh = observations == Observations::Full
        || (observations == Observations::List
            && gate.is_none_or(|_| {
                workspace
                    .gate_receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.report["ready"] == true)
            }));
    crate::checkout::preparation::view::decorate(
        &mut value,
        root,
        workspace,
        operation,
        !orphan && !poisoned,
        fresh,
    );
    Ok(value)
}

fn verify_workspace_link(value: &mut Value, root: &Path, workspace: &Workspace) {
    if !root.ends_with(super::project::STATE)
        || workspace.checkout.path == super::project::root_of(root)
    {
        return;
    }
    let link = super::project::link_owner(&workspace.checkout.path).and_then(|owner| {
        let expected = (storage::root_id(root)?, workspace.id.clone());
        if owner.as_ref() != Some(&expected)
            || super::project::locate(&workspace.checkout.path, false)?.state != root
        {
            return Err(Error::new("workspace_link", "checkout workspace link is missing or names another workspace/project; inspect hub doctor and repair before relying on readiness"));
        }
        Ok(())
    });
    if let Err(error) = link {
        value["checkout_problem"] = json!({"code":error.code,"message":error.message});
        value["state"] = json!("recovery_required");
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u32,
    root_id: String,
    workspace_id: String,
    operation_id: String,
    generation_id: String,
    /// Recorded by formats 8 and 9 and ignored: a marker names its owner by ID.
    #[serde(default, skip_serializing_if = "Identity::is_unset")]
    identity: Identity,
}

fn data_verified(workspace: &Workspace, data_path: &Path) -> Option<bool> {
    workspace.data_receipt.as_ref().map(|receipt| {
        storage::identity(data_path).is_ok_and(|identity| identity.matches(receipt))
            && workspace.paths.iter().all(|(name, binding)| {
                binding.path == data_path.join(name) && storage::verify(binding).is_ok()
            })
    })
}

/// Sets up Shield in the attached `workspace` when it is a linked worktree of
/// `project`, whose state folder is `root`. Attaching succeeds whatever comes
/// of it: Shield's readiness reports a step that remains.
fn shield_attached_worktree(root: &Path, project: &Path, workspace: &Workspace) {
    use crate::integrations::{
        agent_config::{directory_access, publication::checkout},
        shield,
    };

    let path = &workspace.checkout.path;
    if shield::detected(path)
        && super::checkouts::is_attached_worktree(root, workspace)
        && checkout::configure_shield(project, path)
        && shield::setup_unreported(path)
    {
        directory_access::record_handover(project, path);
    }
}

pub(crate) fn provision(
    root: &Path,
    root_id: &str,
    workspace: &Workspace,
    operation: &Operation,
    recover: bool,
) -> Result<Identity> {
    let root_binding = storage::root_receipt(root, root_id)?;
    storage::directory(&root.join("workspaces"))?;
    let path = root.join("workspaces").join(&workspace.data_id);
    if recover {
        storage::identity(&path)?;
        let marker: Marker = storage::receipt(root, &path.join("owner.json"))?;
        if !matches!(marker.version, 8 | VERSION)
            || marker.root_id != root_id
            || marker.workspace_id != workspace.id
            || marker.operation_id != operation.id
            || marker.generation_id != operation.generation_id
        {
            return Err(Error::new(
                "ownership_ambiguous",
                "workspace directory does not match its durable ownership marker",
            ));
        }
    } else {
        if std::fs::symlink_metadata(&path).is_ok() {
            return Err(Error::new(
                "ownership_ambiguous",
                "workspace storage already exists without a receipt",
            ));
        }
        storage::directory(&path)?;
        let marker = Marker {
            version: VERSION,
            root_id: root_id.into(),
            workspace_id: workspace.id.clone(),
            operation_id: operation.id.clone(),
            generation_id: operation.generation_id.clone(),
            identity: Identity::default(),
        };
        storage::verify(&root_binding)?;
        storage::atomic(&path.join("owner.json"), &storage::encode(&marker)?)?;
    }
    for name in ["data", "config", "cache"] {
        storage::verify(&root_binding)?;
        storage::directory(&path.join(name))?;
    }
    storage::identity(&path)
}

fn target_configuration_drift(view: &mut Value, workspace: &Workspace, target_recipes: &[String]) {
    if !target_recipes.is_empty() {
        let current =
            crate::features::configuration::load(&workspace.checkout.path, &BTreeMap::new())
                .ok()
                .and_then(|config| crate::execution::process::digest(&config.recipe).ok());
        view["configuration_changed"] = json!(
            target_recipes
                .iter()
                .any(|digest| Some(digest) != current.as_ref())
        );
    }
}

/// Inserts accepted intent into the caller's transaction; no filesystem effects.
pub(crate) fn insert_registration(
    state: &mut super::model::Registry,
    arguments: &Attach,
    request: &str,
    prepared: Option<&PreparedContent>,
    manager_id: &str,
) -> Result<Operation> {
    let project_id = state
        .projects
        .values()
        .find(|p| p.source.same(&arguments.project))
        .map_or(id()?, |p| p.id.clone());
    refuse_name_conflict(state, &project_id, arguments)?;
    state.projects.get_or_insert_with(&project_id, || Project {
        id: project_id.clone(),
        source: arguments.project.clone(),
        label: None,
    });
    let workspace_id = PreparedContent::claim(prepared, arguments, state)?;
    let operation = Operation {
        id: request.into(),
        workspace_id: workspace_id.clone(),
        generation_id: id()?,
        manager_id: manager_id.to_owned(),
        arguments: Some(arguments.clone()),
        phase: Phase::Accepted,
        cancellation_requested: false,
        detail: None,
        message: None,
        failure_context: BTreeMap::new(),
        checkout_hooks: None,
        checkout_agent_setup: None,
        checkout_agent_setup_reason: None,
        runtime_id: None,
        runtime_command: None,
        root_workspace: None,
        cleanup: None,
    };
    state.workspaces.insert(
        workspace_id.clone(),
        Workspace {
            id: workspace_id.clone(),
            project_id,
            name: arguments.name.clone(),
            checkout: arguments.checkout.clone(),
            provider: provider_name(arguments).into(),
            state: RuntimeState::Preparing,
            operation_id: request.into(),
            data_id: workspace_id,
            data_receipt: None,
            created_at: now(),
            git_receipt: None,
            git_directory: None,
            gate_receipt: None,
            runtime_id: None,
            paths: BTreeMap::new(),
            removal: None,
            released_volumes: Vec::new(),
            copies: None,
        },
    );
    state.operations.insert(request.into(), operation.clone());
    state.requests.insert(request.into(), operation.id.clone());

    Ok(operation)
}

#[cfg(test)]
#[cfg(unix)]
mod summary_tests {
    use super::*;

    #[test]
    fn a_wake_returns_on_a_change_after_its_read_and_otherwise_after_the_interval() {
        let wake = Arc::new(Wake::default());
        let interval = std::time::Duration::from_secs(20);
        // A change between the read and the wait is not missed.
        let seen = wake.current();
        wake.notify();
        let started = std::time::Instant::now();
        wake.wait(seen, interval);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        // Another thread's change wakes a waiter.
        let seen = wake.current();
        let notifier = {
            let wake = Arc::clone(&wake);
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(50));
                wake.notify();
            })
        };
        let started = std::time::Instant::now();
        wake.wait(seen, interval);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        notifier.join().unwrap();
        // Without a change, the interval ends the wait.
        let started = std::time::Instant::now();
        wake.wait(wake.current(), std::time::Duration::from_millis(100));
        assert!(started.elapsed() >= std::time::Duration::from_millis(100));
    }

    #[test]
    fn reads_finish_while_a_writer_holds_the_store_and_see_each_commit() {
        let root = assert_fs::TempDir::new().unwrap();
        let project = root.join("project");
        let checkout = root.join("checkout");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&checkout).unwrap();
        let engine = Arc::new(Engine::open(&root.join("state")).unwrap());
        let operation = engine
            .reserve("acme".into(), &project, &checkout, &id().unwrap())
            .unwrap()
            .0;
        // A coordinator holds the store, as across a commit and its flush.
        let mut store = lock(&engine.store).unwrap();
        let (sender, received) = std::sync::mpsc::channel();
        let reader = Arc::clone(&engine);
        let selector = operation.workspace_id.clone();
        let checkout = store.state.workspaces[&selector].checkout.path.clone();
        let id = operation.id.clone();
        let reading = std::thread::spawn(move || {
            let read = (
                reader.list(false).map(|list| list["sequence"].clone()),
                reader.status(&selector).map(|view| view["address"].clone()),
                reader
                    .operation(&id)
                    .map(|view| view["operation"]["id"].clone()),
                reader.urls(&selector),
                reader.workspace_urls(Some(&selector), &checkout),
            );
            sender.send(read).unwrap();
        });
        let (list, status, viewed, urls, linked_urls) = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("reads finish without the store's lock");
        reading.join().unwrap();
        assert_eq!(list.unwrap(), json!(store.state.sequence));
        assert_eq!(status.unwrap(), json!("project#acme"));
        assert_eq!(viewed.unwrap(), json!(operation.id));
        let urls = urls.unwrap();
        assert_eq!(urls["workspace_id"], json!(operation.workspace_id));
        assert_eq!(linked_urls.unwrap(), urls);
        // Each commit is the version the next read sees.
        store
            .update(|state| {
                state.gateway_port = Some(4317);
                Ok(())
            })
            .unwrap();
        let sequence = store.state.sequence;
        drop(store);
        let version = engine.version();
        assert_eq!(version.state.sequence, sequence);
        assert_eq!(version.state.gateway_port, Some(4317));
        assert!(!version.poisoned);
    }

    #[test]
    fn paused_services_do_not_hide_unhealthy_services_in_workspace_summary() {
        let root = assert_fs::TempDir::new().unwrap();
        let project = root.join("project");
        let checkout = root.join("checkout");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&checkout).unwrap();
        let engine = Engine::open(&root.join("state")).unwrap();
        let operation = engine
            .reserve("acme".into(), &project, &checkout, &id().unwrap())
            .unwrap()
            .0;
        let mut state = lock(&engine.store).unwrap().state.clone();
        let workspace = state.workspaces[&operation.workspace_id].clone();
        let manager = &engine.manager_id;
        state.executions.executions.insert("e".into(), serde_json::from_value(json!({
            "id":"e","operation_id":"o","workspace_id":workspace.id,"manager_id":manager,
            "request_digest":"d","detached":true,"phase":"running","roots":{"stack":"g"},
            "nodes":["g"],"service_references":["g"],"references_released":false,"reason":null,"failure":null
        })).unwrap());
        state.executions.instances.insert("g".into(), serde_json::from_value(json!({
            "id":"g","creator_execution":"e","workspace_id":workspace.id,"manager_id":manager,
            "target":"stack","kind":"service","fingerprint":"d","dependencies":{},
            "service_references":[],"phase":"degraded","exit_code":null,"failure":null,"cleanup_errors":[]
        })).unwrap());
        state.runs.insert(
            "g".into(),
            serde_json::from_value(json!({
                "id":"g","workspace_id":workspace.id,"operation_id":"o","manager_id":manager,
                "plan_path":"plan","plan_digest":"d","inputs_digest":"d","environment_digest":"d",
                "environment_keys":[],"state":"degraded","stop_requested":false,"failure":null,
                "cleanup_errors":[],"storage":null,
                "services":{"stack":{"phase":"paused","guard":null,"report":null},
                            "web":{"phase":"unhealthy","guard":null,"report":null}}
            }))
            .unwrap(),
        );
        assert_eq!(
            target_summary(&state, &workspace, manager).unwrap()["state"],
            "degraded"
        );
        state
            .runs
            .get_mut("g")
            .unwrap()
            .services
            .get_mut("web")
            .unwrap()
            .phase = "ready".into();
        assert_eq!(
            target_summary(&state, &workspace, manager).unwrap()["state"],
            "paused"
        );
    }
}
