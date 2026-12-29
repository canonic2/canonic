//! Product orchestration around Supervisor Kit's one-way ownership boundary.
use super::{CandidateStamp, DeferredRetry, Entry, OwnerEntry, Phase, Progress, Record};
use crate::{
    execution::process::{
        self,
        controller::{self, Action, Owner, Receipt},
        native,
    },
    workspaces::{
        engine::{Engine, lock},
        manager::admission::{Pin, runtime_error},
        model::{Error, IPC_VERSION, Result, RuntimeState, STATE_VERSION, id},
        storage::{self, Store},
    },
};
use canonic_supervisor_kit::{
    core::Admission,
    endpoint::{Lease, Root},
    frame,
    protocol::Identity,
    transfer::{self, Resource},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    os::unix::{
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) const CAPABILITY: &str = "hub-manager-handover-v1";
pub(crate) const UPGRADE_CAPABILITY: &str = "hub-manager-upgrade-v2";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Options {
    pub(crate) version: u32,
    pub(crate) candidate: PathBuf,
    #[serde(default)]
    pub(crate) selection: Option<super::Selection>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    version: u32,
    id: String,
    root_id: String,
    predecessor: String,
    channel: PathBuf,
    copies: PathBuf,
    candidate: Option<process::model::Native>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    owner: Owner,
    protocol: u32,
    state: u32,
    build: String,
    #[serde(default)]
    endpoint_checks: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    root_id: String,
    revision: u64,
    entries: Vec<Entry>,
    owners: Vec<OwnerEntry>,
    gateway: Option<crate::execution::routing::gateway::worker::Inventory>,
}
type ForegroundCopies = Vec<(OwnerEntry, UnixStream)>;

pub(crate) struct Bootstrap {
    pub(crate) identity: Identity,
    pub(crate) owner: Owner,
    pub(crate) attempt: String,
    pub(crate) deadline: Instant,
    pub(crate) owners: ForegroundCopies,
    gateway: Option<crate::execution::routing::gateway::worker::Inventory>,
}

fn failure(code: &str) -> Error {
    Error::new("handover_deferred", code)
}
fn phase(engine: &Engine, phase: &str) {
    if let Ok(mut progress) = lock(&engine.handover)
        && let Some(progress) = progress.as_mut()
    {
        progress.phase = phase.into();
    }
}
fn until(deadline: Instant, mut condition: impl FnMut() -> Result<bool>) -> Result<()> {
    while !condition()? {
        if Instant::now() >= deadline {
            return Err(failure("preparation did not settle within its budget"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}
fn read_until<T: serde::de::DeserializeOwned>(
    stream: &mut UnixStream,
    until: Instant,
) -> Result<T> {
    frame::read_json(&mut controller::Wire::new(stream, until), 4096)
        .map_err(|error| failure(&format!("candidate channel failed: {error}")))
}
fn read<T: serde::de::DeserializeOwned>(stream: &mut UnixStream) -> Result<T> {
    read_until(stream, Instant::now() + Duration::from_secs(3))
}
fn send(stream: &mut UnixStream, value: &impl Serialize) -> Result<()> {
    frame::write_json(
        &mut controller::Wire::new(stream, Instant::now() + Duration::from_secs(3)),
        value,
        4096,
    )
    .map_err(|error| failure(&format!("candidate channel failed: {error}")))
}
fn stream(path: &Path) -> Result<UnixStream> {
    canonic_supervisor_kit::endpoint::connect_local(path, Duration::from_secs(3))
        .map_err(|e| runtime_error(&e))
}
fn accept(listener: &UnixListener, deadline: Instant) -> Result<UnixStream> {
    loop {
        match listener.accept() {
            Ok((s, _)) => {
                s.set_nonblocking(false)?;
                s.set_read_timeout(Some(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_millis(1)),
                ))?;
                s.set_write_timeout(Some(Duration::from_secs(3)))?;
                canonic_supervisor_kit::endpoint::check_peer(&s).map_err(|e| runtime_error(&e))?;
                return Ok(s);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        if Instant::now() >= deadline {
            return Err(failure("candidate did not connect"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn listener(path: &Path) -> Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let l = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    l.set_nonblocking(true)?;
    Ok(l)
}
fn binding(ticket: &Ticket, successor: &str) -> transfer::Binding {
    transfer::Binding {
        transfer_id: ticket.id.clone(),
        predecessor: ticket.predecessor.clone(),
        successor: successor.into(),
    }
}
fn own() -> Result<process::model::Native> {
    native::identity(std::process::id())?.ok_or_else(|| failure("candidate identity unavailable"))
}
pub(super) fn image_digest(path: &Path, until: Instant) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let mut file = fs::File::open(path)?;
    if file.metadata()?.len() > 256 * 1024 * 1024 {
        return Err(failure("candidate image exceeds its validation bound"));
    }
    let mut hash = Sha256::new();
    let mut bytes = vec![0u8; 64 * 1024];
    loop {
        if Instant::now() >= until {
            return Err(failure("candidate validation budget expired"));
        }
        let count = file.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        hash.update(&bytes[..count]);
    }
    Ok(hash
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            write!(text, "{byte:02x}").expect("string write");
            text
        }))
}

/// One request reserves one coordinator, without retaining its control worker.
pub(crate) fn start(engine: &Arc<Engine>, request: &str, options: Options) -> Result<Value> {
    if options.version != 1
        || !crate::workspaces::model::valid_id(request)
        || !options.candidate.is_absolute()
        || options.candidate.as_os_str().len() > 4096
    {
        return Err(failure("unsupported handover request"));
    }
    native::supported()?;
    if let Some(selection) = &options.selection
        && (selection.protocol != IPC_VERSION
            || selection.state != STATE_VERSION
            || !crate::workspaces::manager::newer_build(
                &selection.build,
                env!("CARGO_PKG_VERSION"),
            ))
    {
        return Err(failure(
            "automatic candidate release or readers are incompatible",
        ));
    }
    let stamp = options
        .selection
        .as_ref()
        .and_then(|_| CandidateStamp::read(&options.candidate));
    let mut progress = lock(&engine.handover)?;
    if lock(&engine.store)?
        .state
        .handover
        .as_ref()
        .is_some_and(|record| record.id == request)
    {
        return Err(failure(
            "attempt is already committed; inspect handover_status",
        ));
    }
    if let Some(existing) = lock(&engine.handover_history)?.find(request) {
        if existing.candidate != options.candidate || existing.selection != options.selection {
            return Err(failure(
                "retained attempt ID has different selection inputs",
            ));
        }
        return Ok(json!(existing));
    }
    if let Some(existing) = progress.as_ref() {
        if existing.id == request {
            if existing.candidate != options.candidate || existing.selection != options.selection {
                return Err(failure(
                    "attempt ID was already used with another candidate",
                ));
            }
            return Ok(json!(existing));
        }
        if !matches!(existing.phase.as_str(), "deferred" | "failed") {
            if existing.candidate == options.candidate && existing.selection == options.selection {
                return Ok(json!(existing));
            }
            return Err(failure("another attempt owns handover"));
        }
    }
    if options.selection.is_some() {
        let now = Instant::now();
        let history = lock(&engine.handover_history)?;
        if let Some(existing) = progress
            .as_ref()
            .filter(|existing| existing.suppresses_retry(&options, stamp.as_ref(), now))
            .or_else(|| history.recent_deferral(&options, stamp.as_ref(), now))
        {
            return Ok(json!(existing));
        }
    }
    if let Some(previous) = progress.as_ref() {
        lock(&engine.handover_history)?.retain(previous.clone())?;
    }
    engine.pins.pin(Pin::Handover)?;
    *progress = Some(Progress {
        id: request.into(),
        phase: "preparing".into(),
        error: None,
        candidate: options.candidate.clone(),
        selection: options.selection.clone(),
        retry: None,
    });
    drop(progress);
    let reply = json!({"id":request,"phase":"preparing"});
    let engine = Arc::clone(engine);
    let request = request.to_owned();
    std::thread::spawn(move || prepare(&engine, &request, options, stamp));
    Ok(reply)
}

/// The detached preparation owns its hold until it records a bounded outcome.
fn prepare(engine: &Arc<Engine>, request: &str, options: Options, stamp: Option<CandidateStamp>) {
    let result = perform(
        engine,
        request,
        &options.candidate,
        options.selection.as_ref(),
    );
    if let Err(mut error) = result {
        let fenced = engine.pins.admission().snapshot().handover_fenced;
        if !fenced {
            if let Err(release) = super::endpoints::release(engine) {
                error
                    .context
                    .insert("endpoint_checks_release".into(), json!(release));
            }
            engine.succession.resume();
        }
        if let Ok(mut progress) = lock(&engine.handover) {
            if let Some(current) = progress.as_ref() {
                error.context.insert("phase".into(), json!(current.phase));
            }
            if serde_json::to_vec(&error).is_ok_and(|bytes| bytes.len() > 48 * 1024) {
                let phase = error.context.get("phase").cloned().unwrap_or(Value::Null);
                error.message = crate::workspaces::model::one_line(&error.message, 4096);
                error.context.clear();
                error.context.insert("phase".into(), phase);
                error.context.insert("details_omitted".into(), json!(true));
            }
            let retry = (!fenced && options.selection.is_some())
                .then(|| DeferredRetry::new(stamp, Instant::now()));
            *progress = Some(Progress {
                id: request.into(),
                phase: if fenced { "failed" } else { "deferred" }.into(),
                error: Some(error),
                candidate: options.candidate,
                selection: options.selection,
                retry,
            });
            if !fenced {
                let saved = (|| -> Result<()> {
                    let store = lock(&engine.store)?;
                    let mut history = lock(&engine.handover_history)?;
                    history.retain(progress.as_ref().expect("terminal outcome").clone())?;
                    history.flush(&store)
                })();
                if let Err(error) = saved {
                    eprintln!("hub manager: handover outcome persistence: {error}");
                    progress
                        .as_mut()
                        .expect("terminal outcome")
                        .error
                        .as_mut()
                        .expect("failed outcome")
                        .context
                        .insert("history_persistence".into(), json!(error.code));
                }
            }
            // Publish the terminal outcome and release its hold under the same
            // lock used by start. Otherwise a retry could reuse this pin before
            // the previous worker removes it.
            engine.pins.unpin(&Pin::Handover);
            return;
        }
    }
    engine.pins.unpin(&Pin::Handover);
}

fn progress_view(progress: &Progress, current: bool) -> Value {
    let mut value = json!(progress);
    value["current"] = json!(current);
    value
}

pub(crate) fn status(engine: &Engine, retained: bool) -> Result<Value> {
    if let Some(progress) = lock(&engine.handover)?.as_ref() {
        return Ok(progress_view(progress, true));
    }
    if retained
        && let Some(progress) = lock(&engine.handover_history)?.latest(env!("CARGO_PKG_VERSION"))
    {
        return Ok(progress_view(progress, false));
    }
    Ok(lock(&engine.store)?.state.handover.as_ref().map_or(
        Value::Null,
        |r| json!({"id":r.id,"phase":r.phase,"successor":r.successor,"current":false}),
    ))
}

pub(crate) fn lookup(engine: &Engine, request: &str) -> Result<Value> {
    if !crate::workspaces::model::valid_id(request) {
        return Err(failure("invalid handover selector"));
    }
    if let Some(progress) = lock(&engine.handover)?
        .as_ref()
        .filter(|progress| progress.id == request)
    {
        return Ok(progress_view(progress, true));
    }
    if let Some(progress) = lock(&engine.handover_history)?.find(request) {
        return Ok(progress_view(progress, false));
    }
    if let Some(record) = lock(&engine.store)?
        .state
        .handover
        .as_ref()
        .filter(|record| record.id == request)
    {
        return Ok(
            json!({"id":record.id,"phase":record.phase,"successor":record.successor,"current":false}),
        );
    }
    Err(Error::new(
        "handover_expired",
        "handover attempt is unknown or expired; no new attempt was started",
    ))
}

#[expect(
    clippy::too_many_lines,
    reason = "The complete eligibility and guard proof audit is kept together under one paused registry view"
)]
fn collect_inventory(
    engine: &Engine,
    deadline: Instant,
    attempt: &str,
) -> Result<(Inventory, Vec<(Receipt, Entry)>)> {
    let schedulers = lock(&engine.execution_workers)?.clone();
    if engine.pins.handover_blocked(&schedulers)
        || engine.reconciling.load(std::sync::atomic::Ordering::SeqCst)
        || !lock(&engine.copying)?.is_empty()
    {
        return Err(failure("administrative or recovery work has not settled"));
    }
    let (root, root_id, state) = {
        let store = lock(&engine.store)?;
        if store.poisoned || store.handover_fenced {
            return Err(failure("unsettled writer prevents transfer"));
        }
        (
            store.root.clone(),
            store.root_id.clone(),
            store.state.clone(),
        )
    };
    super::checkpoint::wait(&root, attempt, "inventory_io", deadline);
    // A degraded service stays until it recovers or someone stops it, so the
    // refusal names it and the action that clears it.
    if let Some(degraded) = state
        .executions
        .instances
        .values()
        .find(|i| i.phase == crate::execution::graph::InstancePhase::Degraded)
    {
        return Err(failure(&format!(
            "service {} (generation {}) is degraded; handover resumes when it passes its readiness check again or after `hub process stop` ends it",
            degraded.target, degraded.id
        )));
    }
    if state.executions.instances.values().any(|i| {
        !matches!(
            i.phase,
            crate::execution::graph::InstancePhase::Stopped
                | crate::execution::graph::InstancePhase::Running
                | crate::execution::graph::InstancePhase::Ready
        ) || (i.phase != crate::execution::graph::InstancePhase::Stopped
            && !state.runs.contains_key(&i.id))
    }) {
        return Err(failure(
            "an execution has not reached a stable native checkpoint",
        ));
    }
    if state
        .closures
        .values()
        .any(crate::workspaces::closure::Record::active)
    {
        return Err(failure("closure or unsettled writer prevents transfer"));
    }
    let mut selected = Vec::new();
    for run in state
        .runs
        .values()
        .filter(|r| r.state != RuntimeState::Stopped)
    {
        let Some(plan) = state.node_plans.get(&run.id) else {
            return Err(failure("legacy generation has no adoption path"));
        };
        verify_generation(run, plan)?;
        if run.manager_id != engine.manager_id
            || !matches!(run.state, RuntimeState::Running | RuntimeState::Starting)
            || run.stop_requested
        {
            return Err(failure(&format!(
                "generation {} is starting, stopping or owned by another manager",
                run.id
            )));
        }
        if plan.services.values().any(|s| s.maintenance.is_some()) {
            return Err(failure(&format!(
                "Compose maintenance (generation {}) is in progress; handover resumes after it finishes",
                run.id
            )));
        }
        for (target, observation) in &run.services {
            if Instant::now() >= deadline {
                return Err(failure("inventory preparation budget expired"));
            }
            let report = observation
                .report
                .as_ref()
                .ok_or_else(|| failure("native guard has no receipt"))?;
            let compose = plan.services[target].compose.is_some();
            // A Compose guard supervises engine objects, not a child: its
            // group transfers once creation is receipted and it is running.
            let settled = if compose {
                crate::execution::compose::guard_running(report)
                    && report
                        .compose
                        .as_ref()
                        .is_some_and(|receipt| receipt.sealed && receipt.creation_settled)
            } else {
                report
                    .application
                    .as_ref()
                    .is_some_and(|p| native::running(p).unwrap_or(false))
            };
            if compose && !settled {
                return Err(failure(&format!(
                    "Compose group {target} (generation {}) has not finished starting; handover resumes once it runs",
                    run.id
                )));
            }
            if report.cleaned
                || report.exit_code.is_some()
                || report.signal.is_some()
                || !report.issues.is_empty()
                || !native::running(&report.guard)?
                || !settled
                || process::guard_elsewhere(
                    &run.plan_path
                        .parent()
                        .expect("generation parent")
                        .join(target),
                    &report.guard,
                )?
            {
                return Err(failure(
                    "guard identity or application observation is unsettled",
                ));
            }
            let receipt = controller::load(run, target)?;
            // Guards from earlier builds supervise Compose without serving
            // their controller, so they never answer; a running guard of this
            // build answers within a few polls, even during a Docker call.
            // Only the timeout is observed, so the message names it first.
            let answer = if compose {
                deadline.min(Instant::now() + Duration::from_secs(3))
            } else {
                deadline
            };
            let reply =
                controller::call_until(&root, &receipt, &receipt.owner, Action::Status, answer)
                    .map_err(|error| {
                        if compose {
                            failure(&format!(
                                "Compose group {target} (generation {}) did not answer the handover within 3 seconds; a group started by an earlier Hub build transfers only after its next restart",
                                run.id
                            ))
                        } else {
                            error
                        }
                    })?;
            if (plan.services[target].job && reply.elapsed_ms.is_none())
                || !reply.accepted
                || reply.guard != report.guard
                || receipt.owner.manager != engine.manager_id
            {
                return Err(failure("guard refuses current controller"));
            }
            selected.push((
                receipt,
                Entry {
                    generation: run.id.clone(),
                    target: target.clone(),
                    guard: report.guard.clone(),
                },
            ));
        }
    }
    // Every owned unsettled operation must belong to the transferred execution
    // graph. Provider, copy, removal and repair effects cannot disappear here.
    if let Some(operation) = state.operations.values().find(|o| {
        !o.phase.terminal()
            && !state.executions.instances.contains_key(&o.id)
            && !state
                .executions
                .executions
                .values()
                .any(|e| e.operation_id == o.id)
    }) {
        return Err(failure(&format!(
            "operation {} is unsettled and has no transfer checkpoint; retry after it settles",
            operation.id
        )));
    }
    if selected.len() > 1024 {
        return Err(failure("guard inventory exceeds transfer capacity"));
    }
    let gateway = engine.gateway.inventory_until(deadline)?;
    verify_gateway(&state, gateway.as_ref().map(|(_, inventory)| inventory))?;
    let inv = Inventory {
        root_id: root_id.clone(),
        revision: state.sequence,
        entries: selected.iter().map(|(_, e)| e.clone()).collect(),
        gateway: gateway.as_ref().map(|(_, inventory)| inventory.clone()),
        owners: {
            let owners = lock(&engine.execution_owners)?;
            if owners.len() > super::V1_OWNER_LIMIT {
                return Err(failure(
                    "version-1 handover supports eight foreground owners; retry after some executions finish",
                ));
            }
            if owners.values().any(|owner| !owner.handover) {
                return Err(failure(
                    "an attached client has not declared pause-safe handover observation",
                ));
            }
            if owners.iter().any(|(id, owner)| {
                !owner.ready
                    || !state
                        .executions
                        .executions
                        .get(id)
                        .is_some_and(|execution| !execution.detached && !execution.phase.terminal())
            }) || state.executions.executions.values().any(|execution| {
                !execution.detached
                    && !execution.phase.terminal()
                    && !owners.contains_key(&execution.id)
            }) {
                return Err(failure(
                    "foreground ownership has not reached an acknowledged checkpoint",
                ));
            }
            owners
                .iter()
                .map(|(execution, owner)| OwnerEntry {
                    execution: execution.clone(),
                    token: owner.token.clone(),
                    process: owner.process.clone(),
                })
                .collect()
        },
    };
    if let Some((receipt, gateway)) = gateway {
        selected.push((
            receipt,
            Entry {
                generation: gateway.id,
                target: "gateway".into(),
                guard: gateway.process,
            },
        ));
    }
    if selected.len() > 1024 {
        return Err(failure("guard and gateway inventory exceeds capacity"));
    }
    if storage::encode(&inv)?.len() > 8 * 1024 * 1024 {
        return Err(failure("guard inventory exceeds transfer byte budget"));
    }
    let current = lock(&engine.store)?;
    if current.state.sequence != state.sequence
        || current.root_id != root_id
        || current.root != root
        || current.poisoned
        || current.handover_fenced
    {
        return Err(failure(
            "registry changed during guard inventory inspection",
        ));
    }
    Ok((inv, selected))
}

fn verify_generation(run: &process::model::Run, plan: &process::model::Plan) -> Result<()> {
    let (saved_plan, receipt) =
        process::plan::load_verified(&run.plan_path, Some(&run.plan_digest))?;
    if saved_plan != *plan || run.storage.as_ref() != Some(&receipt) {
        return Err(failure("generation storage or frozen plan changed"));
    }
    Ok(())
}

fn verify_gateway(
    state: &crate::workspaces::model::Registry,
    gateway: Option<&crate::execution::routing::gateway::worker::Inventory>,
) -> Result<()> {
    use crate::execution::routing::gateway::worker::{Route, Upstream};
    let mut expected = std::collections::BTreeMap::new();
    for run in state
        .runs
        .values()
        .filter(|run| run.state != RuntimeState::Stopped)
    {
        for route in run
            .routes
            .values()
            .filter(|route| route.state != "withdrawn")
        {
            let binding = Route {
                host: route.host.clone(),
                workspace: run.workspace_id.clone(),
                generation: run.id.clone(),
                upstream: (route.state == "published")
                    .then(|| Upstream::new(route.upstream, route.upstream_ipv6)),
            };
            if expected.insert(route.host.clone(), binding).is_some() {
                return Err(failure("gateway route inventory contains a collision"));
            }
        }
    }
    let expected: Vec<_> = expected.into_values().collect();
    match gateway {
        Some(gateway)
            if gateway.snapshot.port == state.gateway_port
                && gateway.snapshot.routes.len() <= 4096
                && gateway.snapshot.routes == expected =>
        {
            Ok(())
        }
        None if expected.is_empty() && state.gateway_port.is_none() => Ok(()),
        _ => Err(failure(
            "gateway routes or listener differ from registry inventory",
        )),
    }
}

struct Files {
    paths: Vec<PathBuf>,
}
impl Drop for Files {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
    }
}
struct Candidate(Option<Child>);
impl Drop for Candidate {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
struct Prepared<'a> {
    root: &'a Path,
    attempt: &'a str,
    guards: Vec<Receipt>,
    fenced: bool,
}
impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        if !self.fenced {
            let until = Instant::now() + Duration::from_secs(3);
            for r in &self.guards {
                let _ = controller::call_until(
                    self.root,
                    r,
                    &r.owner,
                    Action::Abort {
                        attempt: self.attempt.into(),
                    },
                    until,
                );
            }
        }
    }
}

struct Standby {
    files: Files,
    ticket: Ticket,
    copy_listener: UnixListener,
    child: Candidate,
    channel: UnixStream,
    hello: Hello,
}

struct CandidateImage {
    path: PathBuf,
    executable: process::model::Executable,
    published: Option<(String, fs::File)>,
}

impl CandidateImage {
    fn verify(candidate: &Path, deadline: Instant) -> Result<Self> {
        let path = candidate.canonicalize()?;
        let running = std::env::current_exe()?.canonicalize()?;
        let (path, published) = if path == running {
            (path, None)
        } else {
            let (image, digest, lease) =
                crate::interface::mcp::verify_handover_image(&running, &path, deadline)
                    .map_err(|error| failure(&error.to_string()))?;
            (image, Some((digest, lease)))
        };
        let executable = process::plan::executable_receipt(&path)?;
        Ok(Self {
            path,
            executable,
            published,
        })
    }
}

fn connect_candidate(
    engine: &Engine,
    root: &Path,
    attempt: &str,
    candidate: &CandidateImage,
    inventory: &Inventory,
    deadline: Instant,
    selection: Option<&super::Selection>,
) -> Result<Standby> {
    let endpoints = super::super::admission::endpoint_root(root)?;
    let mut files = Files { paths: Vec::new() };
    let channel = endpoints.path().join(format!("h{}.sock", &id()?[..6]));
    let copies = endpoints.path().join(format!("h{}.sock", &id()?[..6]));
    let listen = listener(&channel)?;
    files.paths.push(channel.clone());
    let copy_listener = listener(&copies)?;
    files.paths.push(copies.clone());
    let ticket_path = endpoints.path().join("handover.json");
    if ticket_path.exists() {
        let old: Ticket = storage::decode(&storage::read(&ticket_path)?)?;
        let completed_here = old.candidate.as_ref() == Some(&own()?)
            && lock(&engine.store)?
                .state
                .handover
                .as_ref()
                .is_some_and(|record| {
                    record.id == old.id
                        && record.phase == Phase::Active
                        && record.successor == engine.manager_id
                });
        if old
            .candidate
            .as_ref()
            .is_some_and(|p| native::observe(p).ok() != Some(native::Observation::Gone))
            && !completed_here
        {
            return Err(failure("a prior candidate is still alive"));
        }
        fs::remove_file(&ticket_path)?;
    }
    let mut ticket = Ticket {
        version: 1,
        id: attempt.into(),
        root_id: inventory.root_id.clone(),
        predecessor: engine.manager_id.clone(),
        channel,
        copies,
        candidate: None,
    };
    storage::atomic(&ticket_path, &storage::encode(&ticket)?)?;
    files.paths.push(ticket_path.clone());
    phase(engine, "candidate_validation");
    if process::plan::executable_receipt(&candidate.path)? != candidate.executable {
        return Err(failure("candidate executable changed before launch"));
    }
    let digest = match &candidate.published {
        Some((digest, _)) => digest.clone(),
        None => image_digest(&candidate.path, deadline)?,
    };
    let child = spawn_candidate(root, &candidate.path, attempt)?;
    let child = Candidate(Some(child));
    ticket.candidate = Some(
        native::identity(child.0.as_ref().expect("candidate").id())?
            .ok_or_else(|| failure("candidate birth unavailable"))?,
    );
    storage::atomic(&ticket_path, &storage::encode(&ticket)?)?;
    let mut channel = accept(&listen, deadline)?;
    phase(engine, "candidate_connected");
    #[cfg(target_os = "macos")]
    verify_candidate(&channel, &ticket, &candidate.path)?;
    let hello: Hello = read(&mut channel)?;
    if hello.owner.process != *ticket.candidate.as_ref().expect("candidate")
        || selection.is_some_and(|selection| {
            hello.build != selection.build
                || hello.protocol != selection.protocol
                || hello.state != selection.state
        })
        || hello.protocol != IPC_VERSION
        || hello.state != STATE_VERSION
        || hello.endpoint_checks != 1
        || process::plan::executable_receipt(&candidate.path)? != candidate.executable
        || image_digest(&candidate.path, deadline)? != digest
    {
        return Err(failure(
            "candidate image or state/client readers are incompatible",
        ));
    }
    Ok(Standby {
        files,
        ticket,
        copy_listener,
        child,
        channel,
        hello,
    })
}

fn spawn_candidate(root: &Path, candidate: &Path, attempt: &str) -> Result<Child> {
    Ok(Command::new(candidate)
        .args(["--project"])
        .arg(crate::workspaces::project::root_of(root))
        .args(["manager", "start"])
        .env("HUB_HANDOVER_ID", attempt)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(
            storage::options()
                .write(true)
                .create(true)
                .truncate(true)
                .open(root.join(storage::STARTUP_LOG))?,
        )
        .process_group(0)
        .spawn()?)
}

#[cfg(target_os = "macos")]
fn verify_candidate(channel: &UnixStream, ticket: &Ticket, candidate: &Path) -> Result<()> {
    let peer = nix::sys::socket::getsockopt(channel, nix::sys::socket::sockopt::LocalPeerPid)
        .map_err(|_| failure("candidate peer unavailable"))?;
    if u32::try_from(peer).ok() != ticket.candidate.as_ref().map(|p| p.pid) {
        return Err(failure("candidate peer differs from spawned process"));
    }
    let image =
        libproc::proc_pid::pidpath(peer).map_err(|_| failure("candidate image unavailable"))?;
    if Path::new(&image).canonicalize()? != candidate {
        return Err(failure("candidate executes another image"));
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "One ordered prepare/fence/commit/retire transaction retains its rollback guards until the irreversible boundary"
)]
fn perform(
    engine: &Arc<Engine>,
    attempt: &str,
    candidate: &Path,
    selection: Option<&super::Selection>,
) -> Result<()> {
    let budget = controller::handover_budget();
    let deadline = Instant::now() + budget;
    let root = lock(&engine.store)?.root.clone();
    super::checkpoint::wait(&root, attempt, "preparing", deadline);
    phase(engine, "installation_validation");
    let candidate = CandidateImage::verify(candidate, deadline)?;
    let quiescence = engine
        .pins
        .admission()
        .quiesce()
        .map_err(|error| runtime_error(&error))?;
    until(
        deadline,
        || Ok(engine.pins.admission().snapshot().work == 0),
    )?;
    super::endpoints::protect(engine)?;
    phase(engine, "pausing");
    engine.succession.pause(deadline)?;
    super::endpoints::protect(engine)?;
    phase(engine, "inventory");
    let (inventory, guards) = collect_inventory(engine, deadline, attempt)?;
    let Standby {
        files,
        ticket,
        copy_listener,
        mut child,
        mut channel,
        hello,
    } = connect_candidate(
        engine, &root, attempt, &candidate, &inventory, deadline, selection,
    )?;
    let mut prepared = Prepared {
        root: &root,
        attempt,
        guards: Vec::new(),
        fenced: false,
    };
    phase(engine, "guard_preparation");
    for (receipt, entry) in &guards {
        let reply = controller::call_until(
            &root,
            receipt,
            &receipt.owner,
            Action::Prepare {
                attempt: attempt.into(),
                successor: hello.owner.clone(),
            },
            deadline,
        )?;
        if !reply.accepted || reply.guard != entry.guard {
            return Err(failure("guard refused standby preparation"));
        }
        prepared.guards.push(receipt.clone());
    }
    send(&mut channel, &json!({"copy":attempt}))?;
    let mut snapshot =
        tempfile::NamedTempFile::new_in(ticket.channel.parent().expect("private channel parent"))?;
    snapshot.write_all(&storage::encode(&inventory)?)?;
    snapshot.flush()?;
    let readonly = fs::File::open(snapshot.path())?;
    let copy = accept(&copy_listener, deadline)?;
    phase(engine, "copying_inventory");
    let mut sender = transfer::Sender::new(
        copy,
        binding(&ticket, &hello.owner.manager),
        Duration::from_secs(3),
    )
    .map_err(|e| runtime_error(&e))?;
    sender
        .send(
            &Resource::File(readonly),
            json!({"digest":process::digest(&inventory)?}),
        )
        .map_err(|e| runtime_error(&e))?;
    for entry in &inventory.owners {
        let stream = {
            let owners = lock(&engine.execution_owners)?;
            let owner = owners
                .get(&entry.execution)
                .filter(|owner| owner.ready && owner.handover && owner.token == entry.token)
                .ok_or_else(|| failure("foreground owner changed before copying"))?;
            owner.stream.try_clone()?
        };
        sender
            .send(&Resource::LocalStream(stream), json!(entry))
            .map_err(|error| runtime_error(&error))?;
    }
    let ready: Value = loop {
        let message: Value = read_until(&mut channel, deadline).map_err(|mut error| {
            error.context.insert(
                "candidate_exit".into(),
                json!(
                    child
                        .0
                        .as_mut()
                        .and_then(|child| child.try_wait().ok().flatten())
                        .map(|status| status.to_string())
                ),
            );
            error
        })?;
        if let Some(stage) = message.get("stage").and_then(Value::as_str) {
            if !matches!(stage, "received" | "decoded" | "verified") {
                return Err(failure("unknown candidate stage"));
            }
            phase(engine, stage);
        } else {
            break message;
        }
    };
    phase(engine, "prepared");
    if ready != json!({"prepared":attempt}) {
        let mut error = failure("candidate did not validate standby inventory");
        error.context.insert("candidate".into(), ready);
        return Err(error);
    }
    super::checkpoint::wait(&root, attempt, "exported", deadline);
    super::endpoints::validate(engine, deadline)?;
    let (again, _) = collect_inventory(engine, deadline, attempt)?;
    if process::digest(&again)? != process::digest(&inventory)?
        || Instant::now() >= deadline
        || engine.stopping.load(std::sync::atomic::Ordering::SeqCst)
        || !native::running(&hello.owner.process)?
    {
        return Err(failure("inventory changed or drain preempted preparation"));
    }
    let mut quiescence = quiescence;
    quiescence.fence().map_err(|e| runtime_error(&e))?;
    phase(engine, "fenced");
    let activation = Instant::now() + budget;
    prepared.fenced = true;
    super::checkpoint::wait(&root, attempt, "fenced", activation);
    let commit_result = (|| {
        let (fenced_inventory, _) = collect_inventory(engine, activation, attempt)?;
        if process::digest(&fenced_inventory)? != process::digest(&inventory)? {
            return Err(failure("fenced inventory changed; reconciliation required"));
        }
        for (receipt, entry) in &guards {
            let remaining_ms = u32::try_from(
                activation
                    .saturating_duration_since(Instant::now())
                    .as_millis(),
            )
            .unwrap_or(0);
            let reply = controller::call_until(
                &root,
                receipt,
                &receipt.owner,
                Action::Fence {
                    attempt: attempt.into(),
                    remaining_ms,
                },
                activation,
            )?;
            if !reply.accepted || reply.guard != entry.guard {
                return Err(failure("guard fence failed; reconciliation required"));
            }
        }
        let record = Record {
            version: 1,
            id: attempt.into(),
            root_id: inventory.root_id,
            predecessor: engine.manager_id.clone(),
            successor: hello.owner.manager.clone(),
            process: hello.owner.process.clone(),
            revision: inventory.revision,
            digest: process::digest(&again)?,
            entries: inventory.entries,
            owners: inventory.owners,
            gateway: inventory.gateway,
            phase: Phase::Committed,
        };
        // A publication failure can be ambiguous: let the exact candidate
        // reconcile it rather than killing it after a possibly durable commit.
        child.0.take();
        lock(&engine.store)?.commit_handover(record)
    })();
    super::checkpoint::wait(&root, attempt, "durable_commit", activation);
    // The transferred guards are now responsible for their bounded planned gap.
    phase(engine, "releasing_workers");
    engine.succession.retire();
    let retirement = (|| {
        lock(&engine.store)?.handover_fenced = true;
        if super::checkpoint::retirement_error(&root, attempt) {
            return Err(failure("injected post-fence retirement failure"));
        }
        engine.retire_foreground()?;
        until(activation, || {
            Ok(lock(&engine.execution_workers)?.is_empty()
                && lock(&engine.execution_node_workers)?.is_empty())
        })
    })();
    // No fallible early return is allowed after fencing. Release writer locks
    // and owned files even if workers failed to settle. Exiting below releases
    // the kernel lease if admission cannot be safely retired.
    let released = lock(&engine.store).and_then(|mut store| {
        store.handover_fenced = true;
        store.release_handover_writer()
    });
    super::checkpoint::wait(&root, attempt, "writer_released", activation);
    phase(engine, "releasing_lease");
    // Retirement can let main return before this worker is scheduled again.
    // Finish old-path cleanup while its hold still prevents process exit.
    drop(files);
    engine.pins.unpin(&Pin::Handover);
    if let Err(error) = retirement
        .and(released)
        .and_then(|()| quiescence.commit().map_err(|e| runtime_error(&e)))
    {
        eprintln!("hub manager: fenced retirement failed; releasing process authority: {error}");
        std::process::exit(1);
    }
    phase(engine, "committed");
    let remaining_ms = u32::try_from(
        activation
            .saturating_duration_since(Instant::now())
            .as_millis(),
    )
    .unwrap_or(0);
    if commit_result.is_ok() {
        let _ = send(
            &mut channel,
            &json!({"committed":attempt,"remaining_ms":remaining_ms}),
        );
    }
    // Candidate waits for the server's last lease/reply references to settle.
    commit_result
}

/// Candidate bootstrap is inert until this exact spawned process is named.
pub(crate) fn bootstrap(root: &Path, runtime: &Root) -> Result<Option<Bootstrap>> {
    let Ok(attempt) = std::env::var("HUB_HANDOVER_ID") else {
        return Ok(None);
    };
    let path = runtime.path().join("handover.json");
    if !path.exists() {
        return Ok(None);
    }
    let deadline = Instant::now() + controller::handover_budget();
    let mut ticket: Ticket = storage::decode(&storage::read(&path)?)?;
    if ticket.id != attempt {
        return Ok(None);
    }
    until(deadline, || {
        ticket = storage::decode(&storage::read(&path)?)?;
        Ok(ticket.candidate.is_some())
    })?;
    if ticket.version != 1 || ticket.candidate.as_ref() != Some(&own()?) {
        return Err(failure("candidate ticket belongs to another process"));
    }
    let identity = Identity::new(env!("CARGO_PKG_VERSION").into(), IPC_VERSION, Vec::new())
        .map_err(|e| runtime_error(&e))?;
    let owner = Owner::new(identity.manager_id.clone())?;
    let mut control = stream(&ticket.channel)?;
    // The predecessor checks the format the candidate can read during
    // preparation. Only the committed successor opens a writer and converts it.
    let source = storage::handover_source(root)?;
    send(
        &mut control,
        &Hello {
            owner: owner.clone(),
            protocol: IPC_VERSION,
            state: source,
            build: env!("CARGO_PKG_VERSION").into(),
            endpoint_checks: 1,
        },
    )?;
    let ready: Value = read_until(&mut control, deadline)?;
    if ready != json!({"copy":attempt}) {
        return Err(failure("predecessor did not finish candidate validation"));
    }
    let (owners, gateway) = match validate_copy(root, &ticket, &identity, &mut control, source) {
        Ok(owners) => owners,
        Err(error) => {
            let _ = send(&mut control, &json!({"error":error}));
            return Err(error);
        }
    };
    send(&mut control, &json!({"prepared":attempt}))?;
    let remaining = await_commit(root, &ticket, &owner, &mut control)?;
    Ok(Some(Bootstrap {
        identity,
        owner,
        attempt,
        deadline: Instant::now() + remaining,
        owners,
        gateway,
    }))
}

#[expect(
    clippy::too_many_lines,
    reason = "One candidate audit proves receipt codecs and the complete copied inventory before fencing"
)]
fn validate_copy(
    root: &Path,
    ticket: &Ticket,
    identity: &Identity,
    control: &mut UnixStream,
    source: u32,
) -> Result<(
    ForegroundCopies,
    Option<crate::execution::routing::gateway::worker::Inventory>,
)> {
    let copies = stream(&ticket.copies)?;
    let mut receiver = transfer::Receiver::new(
        copies,
        binding(ticket, &identity.manager_id),
        Duration::from_secs(3),
    )
    .map_err(|e| runtime_error(&e))?;
    let (resource, metadata) = receiver.receive().map_err(|e| runtime_error(&e))?;
    send(control, &json!({"stage":"received"}))?;
    let Resource::File(mut file) = resource else {
        return Err(failure("candidate inventory is not a file"));
    };
    let metadata_file = file.metadata()?;
    if !metadata_file.is_file() || metadata_file.len() > 8 * 1024 * 1024 {
        return Err(failure("candidate inventory exceeds its bound"));
    }
    let mut bytes = vec![
        0;
        usize::try_from(metadata_file.len())
            .map_err(|_| failure("inventory length cannot be represented"))?
    ];
    file.read_exact(&mut bytes)?;
    let inventory: Inventory = storage::decode(&bytes)?;
    if inventory.owners.len() > super::V1_OWNER_LIMIT || !super::valid_owners(&inventory.owners) {
        return Err(failure("invalid foreground owner inventory"));
    }
    let mut owners = Vec::new();
    for entry in &inventory.owners {
        let (resource, metadata) = receiver.receive().map_err(|error| runtime_error(&error))?;
        let Resource::LocalStream(stream) = resource else {
            return Err(failure("foreground copy is not a local stream"));
        };
        if metadata != json!(entry) {
            return Err(failure("foreground copy differs from inventory"));
        }
        owners.push((entry.clone(), stream));
    }
    if source != STATE_VERSION {
        if !owners.is_empty() {
            return Err(failure(
                "foreground clients still need the source state format; retry after those executions finish",
            ));
        }
        if !inventory.entries.is_empty() || inventory.gateway.is_some() {
            return Err(failure(
                "running guards still need the source state format; retry after the old runtime settles",
            ));
        }
    }
    send(control, &json!({"stage":"decoded"}))?;
    let state = Store::snapshot(root)?;
    if state.version != source || storage::handover_source(root)? != source {
        return Err(failure("source state format changed during preparation"));
    }
    verify_gateway(&state, inventory.gateway.as_ref())?;
    if let Some(gateway) = &inventory.gateway {
        let receipt = controller::gateway(root)?;
        if receipt.generation != gateway.id
            || receipt.owner.manager != ticket.predecessor
            || !native::running(&gateway.process)?
        {
            return Err(failure("standby gateway differs from inventory"));
        }
    }
    let mut expected = Vec::new();
    for run in state
        .runs
        .values()
        .filter(|run| run.state != RuntimeState::Stopped)
    {
        let plan = state
            .node_plans
            .get(&run.id)
            .ok_or_else(|| failure("inventory generation has no frozen plan"))?;
        verify_generation(run, plan)?;
        for (target, observation) in &run.services {
            let receipt = controller::load(run, target)?;
            if receipt.owner.manager != ticket.predecessor {
                return Err(failure(
                    "candidate guard reader or authority differs from predecessor",
                ));
            }
            expected.push(Entry {
                generation: run.id.clone(),
                target: target.clone(),
                guard: observation
                    .guard
                    .clone()
                    .ok_or_else(|| failure("inventory has an unreceipted guard"))?,
            });
        }
    }
    send(control, &json!({"stage":"verified"}))?;
    if inventory.root_id != ticket.root_id
        || inventory.revision != state.sequence
        || metadata["digest"] != process::digest(&inventory)?
        || inventory.entries != expected
        || inventory
            .owners
            .iter()
            .map(|owner| &owner.execution)
            .collect::<BTreeSet<_>>()
            != state
                .executions
                .executions
                .values()
                .filter(|execution| !execution.detached && !execution.phase.terminal())
                .map(|execution| &execution.id)
                .collect::<BTreeSet<_>>()
        || inventory.entries.iter().any(|e| {
            state
                .runs
                .get(&e.generation)
                .and_then(|r| r.services.get(&e.target))
                .and_then(|o| o.guard.as_ref())
                != Some(&e.guard)
        })
    {
        return Err(failure("candidate inventory differs from validated state"));
    }
    Ok((owners, inventory.gateway))
}

fn await_commit(
    root: &Path,
    ticket: &Ticket,
    owner: &Owner,
    control: &mut UnixStream,
) -> Result<Duration> {
    // A lost notification is reconciled from the durable record, never replayed.
    let budget = controller::handover_budget();
    control.set_read_timeout(Some(budget + budget))?;
    let notice: Result<Value> = read_until(control, Instant::now() + budget + budget);
    // A lost reply permits durable reconciliation, but never renews any guard's
    // earlier local fence deadline. Every adoption still proves a live fence.
    let remaining = notice
        .ok()
        .and_then(|notice| notice.get("remaining_ms").and_then(Value::as_u64))
        .map(Duration::from_millis)
        .filter(|remaining| *remaining <= controller::HANDOVER_BUDGET)
        .unwrap_or(budget);
    let state = Store::snapshot(root)?;
    if !state.handover.as_ref().is_some_and(|r| {
        r.id == ticket.id
            && r.successor == owner.manager
            && r.process == owner.process
            && r.phase == Phase::Committed
    }) {
        return Err(failure("no committed transfer names this candidate"));
    }
    Ok(remaining)
}

#[expect(
    clippy::too_many_lines,
    reason = "One activation orders durable authority, guard adoption and foreground holds before readiness"
)]
pub(crate) fn adopt(
    root: &Path,
    lease: &Arc<Lease>,
    mut bootstrap: Bootstrap,
    admission: Admission,
) -> Result<Arc<Engine>> {
    let mut store = Store::open_leased(root, lease)?;
    let (entries, selected) = store.update(|state| {
        let record = state
            .handover
            .as_mut()
            .ok_or_else(|| failure("transfer barrier missing"))?;
        if record.id != bootstrap.attempt
            || record.successor != bootstrap.owner.manager
            || record.process != bootstrap.owner.process
            || record.phase != Phase::Committed
            || record.gateway != bootstrap.gateway
        {
            return Err(failure("transfer barrier differs from candidate"));
        }
        record.phase = Phase::Adopting;
        let entries = record.entries.clone();
        if record.owners
            != bootstrap
                .owners
                .iter()
                .map(|(entry, _)| entry.clone())
                .collect::<Vec<_>>()
        {
            return Err(failure(
                "committed foreground owners differ from standby copies",
            ));
        }
        let selected: BTreeSet<_> = entries.iter().map(|e| e.generation.clone()).collect();
        verify_gateway(state, bootstrap.gateway.as_ref())?;
        for id in &selected {
            verify_generation(&state.runs[id], &state.node_plans[id])?;
        }
        Ok((entries, selected))
    })?;
    for entry in &entries {
        let run = &store.state.runs[&entry.generation];
        let receipt = controller::load(run, &entry.target)?;
        let adopted = adopt_guard(root, &receipt, &bootstrap, &entry.guard);
        if !adopted
            && !controller::adopt_completed(run, &entry.target, &entry.guard, &bootstrap.owner)?
        {
            return Err(failure("guard adoption failed; cleanup must reconcile"));
        }
        super::checkpoint::wait(
            root,
            &bootstrap.attempt,
            "partial_adoption",
            bootstrap.deadline,
        );
    }
    if let Some(gateway) = &bootstrap.gateway {
        let receipt = controller::gateway(root)?;
        if !adopt_guard(root, &receipt, &bootstrap, &gateway.process) {
            return Err(failure("gateway adoption failed; reconciliation required"));
        }
    }
    if Instant::now() >= bootstrap.deadline {
        return Err(failure(
            "activation budget expired; reconciliation required",
        ));
    }
    let manager = bootstrap.owner.manager.clone();
    store.update(|state| {
        for id in &selected {
            if let Some(run) = state.runs.get_mut(id) {
                run.manager_id.clone_from(&manager);
            }
            if let Some(instance) = state.executions.instances.get_mut(id) {
                instance.manager_id.clone_from(&manager);
            }
        }
        let unfinished: Vec<String> = state
            .executions
            .executions
            .values()
            .filter(|e| !e.phase.terminal())
            .map(|e| e.id.clone())
            .collect();
        for id in unfinished {
            state
                .executions
                .executions
                .get_mut(&id)
                .expect("execution")
                .manager_id
                .clone_from(&manager);
        }
        let pending: Vec<String> = state
            .operations
            .values()
            .filter(|o| !o.phase.terminal())
            .map(|o| o.id.clone())
            .collect();
        for id in pending {
            state
                .operations
                .get_mut(&id)
                .expect("operation")
                .manager_id
                .clone_from(&manager);
        }
        Ok(())
    })?;
    let pins = super::super::admission::Pins::new(admission);
    store.pin_owned_work(&pins, bootstrap.owner.manager.clone())?;
    let engine = Arc::new(Engine::from_store(
        store,
        bootstrap.owner.manager.clone(),
        pins,
    )?);
    super::checkpoint::wait(
        root,
        &bootstrap.attempt,
        "activation_resources",
        bootstrap.deadline,
    );
    if let Some(gateway) = &bootstrap.gateway {
        engine.gateway.restore(gateway, bootstrap.deadline)?;
    }
    engine.restore_foreground(std::mem::take(&mut bootstrap.owners))?;
    super::endpoints::validate(&engine, bootstrap.deadline)?;
    super::endpoints::release(&engine)?;
    let plans = {
        let store = lock(&engine.store)?;
        selected
            .iter()
            .map(|id| store.state.node_plans[id].clone())
            .collect()
    };
    engine.launch_nodes(plans)?;
    let workspaces = {
        let store = lock(&engine.store)?;
        selected
            .iter()
            .map(|id| store.state.runs[id].workspace_id.clone())
            .collect::<BTreeSet<_>>()
    };
    for workspace in workspaces {
        engine.start_execution_worker(&workspace)?;
    }
    {
        let mut store = lock(&engine.store)?;
        store.update(|state| {
            state.handover.as_mut().expect("barrier").phase = Phase::Active;
            Ok(())
        })?;
    }
    let recorded = (|| -> Result<()> {
        let store = lock(&engine.store)?;
        let mut history = lock(&engine.handover_history)?;
        history.retain(Progress {
            id: bootstrap.attempt.clone(),
            phase: "active".into(),
            error: None,
            candidate: std::env::current_exe()?.canonicalize()?,
            selection: None,
            retry: None,
        })?;
        history.flush(&store)
    })();
    if let Err(error) = recorded {
        eprintln!("hub manager: active handover history unavailable: {error}");
    }
    Ok(engine)
}

fn adopt_guard(
    root: &Path,
    receipt: &Receipt,
    bootstrap: &Bootstrap,
    guard: &process::model::Native,
) -> bool {
    let accepted = |reply: controller::Reply| reply.accepted && reply.guard == *guard;
    if controller::call_until(
        root,
        receipt,
        &bootstrap.owner,
        Action::Adopt {
            attempt: bootstrap.attempt.clone(),
        },
        bootstrap.deadline,
    )
    .is_ok_and(accepted)
    {
        return true;
    }
    // A lost reply can follow a committed owner change. Status authenticates
    // this exact successor against the guard's current receipt; it changes no
    // authority and never repeats the adoption effect or renews its deadline.
    controller::call_until(
        root,
        receipt,
        &bootstrap.owner,
        Action::Status,
        bootstrap.deadline,
    )
    .is_ok_and(accepted)
}
