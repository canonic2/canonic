//! The CLI side of manager IPC on the background runtime: connect, start,
//! in-process owners, ordinary requests, controls and foreground ownership.

mod server;
mod upgrade;

use super::admission::runtime_error;
use crate::workspaces::engine::Engine;
use crate::workspaces::model::{Action, Error, IPC_VERSION as VERSION, Result};
use crate::workspaces::storage;
use crate::workspaces::storage::STARTUP_LOG;
use canonic_supervisor_kit::{
    Error as RuntimeError, client,
    endpoint::Root,
    launch::{Launcher, Spawn},
    protocol::{Code, Control, Identity, Reply, Request},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    os::unix::net::UnixStream,
    path::Path,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

const IO_TIMEOUT: Duration = Duration::from_secs(3);
/// Owner readers that wait for committed results across coordinator pauses.
const OWNER_HANDOVER: &str = "hub-foreground-handover-v1";
const WORKSPACE_RUNTIME: &str = "hub-workspace-runtime-v1";
const COMPOSE_REPLACEMENT: &str = "hub-compose-replacement-v2";
const SAVED_LOG_TAIL: &str = "hub-saved-log-tail-v1";
const PROCESS_RESTART: &str = "hub-process-restart-v1";
const PROCESS_LIST_RUNNING: &str = "hub-process-list-running-v1";
/// The manager records an agent terminal's kind on its execution.
const AGENT_TERMINAL_KIND: &str = "hub-agent-terminal-kind-v1";
/// The manager runs an exec in a folder below the checkout root.
const EXEC_CWD: &str = "hub-exec-cwd-v1";
/// The manager recreates one Compose member from the current configuration.
const MEMBER_RECREATE: &str = "hub-member-recreate-v1";
const EXACT_WORKSPACE: &str = "hub-exact-workspace-v1";
/// The manager computes removal and data-reset inventories using unpinned Gate
/// Git targets and archived generation temporary folders.
const REMOVAL_INVENTORY: &str = "hub-removal-inventory-v1";
/// The manager approves a checkout's Codex hooks at launch, in any workspace.
const CODEX_HOOK_APPROVAL: &str = "hub-codex-hook-approval-v1";
/// The manager accepts append-only task additions without `if_revision`.
const TASK_OPTIONAL_REVISION: &str = "hub-task-optional-revision-v1";
/// The manager supports compact/detailed `workspace_list` rows and `--branch` filtering.
const WORKSPACE_LIST_OPTIONS: &str = "hub-workspace-list-options-v1";
/// The manager runs the checkout hook commands the user approved. An earlier
/// one skips them.
const CHECKOUT_HOOK_APPROVAL: &str = "hub-checkout-hook-approval-v1";

fn removal_inventory_upgrade_error(identity: &Identity) -> Error {
    upgrade_refusal(
        identity,
        "this manager uses an earlier cleanup inventory format; run hub manager drain or let its work finish, then retry with the updated Hub",
    )
}

fn upgrade_refusal(identity: &Identity, message: &str) -> Error {
    let mut error = upgrade_required(identity, message);
    error.context.insert("request_sent".into(), json!(false));
    error
}

fn is_task_mutation(name: &str, input: &crate::features::task::model::Input) -> bool {
    !crate::features::task::api::read_only(name) && !input.preview && name != "agent_report"
}

/// An earlier manager refuses Codex hooks this build approves, and names a
/// manual launch. Updating the manager is the recovery instead.
fn codex_hook_refusal(error: Error, manager: &Identity) -> Error {
    if manager
        .capabilities
        .iter()
        .any(|capability| capability == CODEX_HOOK_APPROVAL)
        || !matches!(
            error.code.as_str(),
            "agent_hook_review_required" | "invocation"
        )
    {
        return error;
    }
    upgrade_required(
        manager,
        "this manager is from an earlier Hub that can't approve Codex hooks at launch; run hub manager drain or let its work finish, then retry",
    )
}

fn upgrade_required(identity: &Identity, message: &str) -> Error {
    let mut error = Error::new("manager_upgrade_required", message);
    error
        .context
        .insert("manager_id".into(), json!(identity.manager_id));
    error
        .context
        .insert("manager_build".into(), json!(identity.build));
    error
}

/// Refuses a serving manager that does not compute this build's cleanup
/// inventory digest, before stopping running work or sending a confirmation.
pub(crate) fn require_removal_inventory(root: &Path) -> Result<()> {
    let root = std::path::absolute(root)?;
    let runtime = runtime_root(&root)?;
    if let Some((identity, _)) = identify(&runtime)
        && identity.protocol == VERSION
        && !identity
            .capabilities
            .iter()
            .any(|cap| cap == REMOVAL_INVENTORY)
    {
        return Err(removal_inventory_upgrade_error(&identity));
    }
    Ok(())
}

fn exact_workspace_requirement(action: &Action) -> Vec<String> {
    if action.selects_exact_workspace() {
        vec![EXACT_WORKSPACE.to_owned()]
    } else {
        Vec::new()
    }
}

/// Reply deadline for requests performing provider checks, above the tool bound.
/// It also bounds manager startup, which replays project state before readiness.
const PROVIDER_ADMISSION: Duration = Duration::from_secs(35);
// Base admission can inspect Gate's public source/caller entries and spend one
// shared 30-second transport budget before acceptance.
const BASE_ADMISSION: Duration = Duration::from_secs(125);

/// One ordinary request's payload inside the runtime's request envelope.
#[expect(
    clippy::large_enum_variant,
    reason = "decoded once per request and dropped after dispatch"
)]
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Payload {
    Action(Action),
    Caller(crate::workspaces::closure::caller::Request),
}

/// The runtime root holding the manager lease and sockets of project state
/// `root`. Hub's own path bound is stricter than the runtime's, so every
/// project can host a manager.
fn runtime_root(root: &Path) -> Result<Root> {
    let endpoints = crate::workspaces::project::endpoints(root)?;
    crate::workspaces::project::check_socket(&endpoints.join("manager.sock"))?;
    let runtime = super::admission::explicit_root(&endpoints)?;
    // A legacy manager holds the same lease but cannot understand this
    // runtime's framing. Never send it an ordinary request or call it absent.
    // Its control endpoint distinguishes it from a current manager starting
    // before both of its endpoints have been bound.
    if !runtime.socket(true).exists()
        && runtime.socket(false).exists()
        && runtime.path().join("ctl.sock").exists()
        && runtime.leased().map_err(|error| runtime_error(&error))?
    {
        let mut error = Error::new(
            "protocol_version",
            "a manager from an older Hub holds this project; stop it with the Hub build that started it, then retry",
        );
        error.context.insert("request_sent".into(), json!(false));
        return Err(error);
    }
    Ok(runtime)
}

/// Refuses project state `root` when no manager of this build could serve it,
/// so a caller can check before writing anything. It starts and creates nothing.
pub(crate) fn check_host(root: &Path) -> Result<()> {
    runtime_root(&std::path::absolute(root)?).map(drop)
}

/// Refuses a launch in a project without Hub state: it has no workspace to run
/// in, and starting a manager would only initialize the folder. A manager that
/// already holds the endpoint, as after the project moved, gives its own refusal.
fn require_workspaces(root: &Path, runtime: &Root, action: &Action) -> Result<()> {
    if matches!(
        action,
        Action::TargetInputs { .. }
            | Action::CommandInputs { .. }
            | Action::RunTargets { .. }
            | Action::AdHoc { .. }
    ) && !runtime.leased().unwrap_or(false)
    {
        storage::require_workspaces(root)?;
    }
    Ok(())
}

fn options(io: Duration) -> client::Options {
    client::Options {
        readiness: PROVIDER_ADMISSION,
        io,
        ..client::Options::default()
    }
}

/// No serving manager can belong to a project whose state is still absent.
fn state_requirement(root: &Path) -> Result<String> {
    Ok(storage::manager_binding(root)?.map_or_else(
        || "hub-state-uninitialized".into(),
        |binding| binding.capability(),
    ))
}

/// After a refusal, whether the state's capability changed since `required`
/// was read, which a manager started in between does; `required` then holds
/// the current one. The refusal precedes the handler, so the caller resends
/// once without repeating work.
fn refreshed<T>(
    reply: &std::result::Result<T, RuntimeError>,
    root: &Path,
    required: &mut String,
) -> bool {
    if !matches!(reply, Err(RuntimeError::Incompatible)) {
        return false;
    }
    match state_requirement(root) {
        Ok(current) if current != *required => {
            *required = current;
            true
        }
        _ => false,
    }
}

fn identity_mismatch() -> Error {
    let mut error = Error::new(
        "manager_identity_mismatch",
        "the endpoint belongs to another project state; preserve the existing manager and use its recorded project location before retrying",
    );
    error.context.insert("request_sent".into(), json!(false));
    error
}

/// A missing capability or another protocol is a definite runtime refusal,
/// before the product handler runs. Probe only on refusal to tell an older or
/// newer Hub build's manager from one bound to other state.
fn bound_error(error: &RuntimeError, root: &Path, runtime: &Root, required: &str) -> Error {
    if matches!(error, RuntimeError::Incompatible)
        && let Some((identity, draining)) = identify(runtime)
    {
        if identity.protocol < VERSION {
            return outdated(root, runtime, &identity, draining);
        }
        if identity.protocol > VERSION {
            return newer_manager(&identity);
        }
        if !identity
            .capabilities
            .iter()
            .any(|capability| capability == required)
        {
            return identity_mismatch();
        }
    }
    exchange_error(error)
}

/// The answering manager's identity in any lifecycle, and whether it is
/// draining or exiting, from the runtime's built-in identity control. Unlike
/// [`client::connect`], it describes a draining manager, which answers
/// read-only controls while its work settles.
fn identify(runtime: &Root) -> Option<(Identity, bool)> {
    let reply = client::control(
        runtime,
        &built_in_request("identity", None).ok()?,
        &options(IO_TIMEOUT),
    )
    .ok()?;
    if reply.code.is_some() {
        return None;
    }
    let draining = matches!(
        reply.data["lifecycle"].as_str(),
        Some("draining" | "exiting")
    );
    Some((serde_json::from_value(reply.data).ok()?, draining))
}

/// An older Hub build's manager that still owns work. Its work is never
/// stopped implicitly: the user drains it, and the next command starts this
/// build's manager, which converts the project state. A draining manager is
/// already leaving, so its refusal asks it nothing about handover.
fn outdated(root: &Path, runtime: &Root, older: &Identity, draining: bool) -> Error {
    let drain = crate::workspaces::project::command(root, "manager drain");
    let build = &older.build;
    let mut error = if draining {
        let status = crate::workspaces::project::command(root, "manager status");
        let mut error = Error::new(
            "manager_outdated",
            format!(
                "a manager from an older Hub build ({build}) is draining its work in this project; no request was sent. Run {status} to see what it waits for, then retry"
            ),
        );
        error.context.insert("draining".into(), json!(true));
        error
    } else {
        let transfer = upgrade::transfer(runtime, older);
        let reason = match &transfer {
            upgrade::Transfer::Unsupported => format!(
                "a manager from an older Hub build ({build}) still runs work and cannot negotiate this upgrade"
            ),
            upgrade::Transfer::Deferred(reason) => format!(
                "a manager from an older Hub build ({build}) still runs work that cannot move to this build yet: {reason}"
            ),
            upgrade::Transfer::Untried => format!(
                "a manager from an older Hub build ({build}) still runs work; this request cannot reach it, and a change such as starting or stopping a process moves its work to this build"
            ),
        };
        let mut error = Error::new(
            "manager_outdated",
            format!(
                "{reason}. No request was sent. Let its work finish naturally, or run {drain} to stop it intentionally, then retry"
            ),
        );
        if let upgrade::Transfer::Deferred(reason) = transfer {
            error
                .context
                .insert("handover_blocker".into(), json!(reason));
        }
        error
    };
    for (key, value) in [
        ("request_sent", json!(false)),
        ("manager_id", json!(older.manager_id)),
        ("manager_build", json!(older.build)),
        ("manager_protocol", json!(older.protocol)),
        ("supported_protocol", json!(VERSION)),
        ("recovery_command", json!(drain)),
    ] {
        error.context.insert(key.into(), value);
    }
    error
}

/// This build never retires or drains a newer build's manager.
fn newer_manager(newer: &Identity) -> Error {
    let mut error = Error::new(
        "protocol_version",
        format!(
            "a manager from a newer Hub build ({}) runs this project; no request was sent. Use that Hub build, or retry after its manager exits",
            newer.build
        ),
    );
    error.context.insert("request_sent".into(), json!(false));
    error
        .context
        .insert("manager_build".into(), json!(newer.build));
    error
}

/// A runtime built-in control, addressed to incarnation `manager` where the
/// action needs one. Built-ins require no Hub capability or protocol, so they
/// reach a manager from any Hub build.
fn built_in_request(action: &str, manager: Option<&str>) -> Result<Control> {
    Ok(Control {
        control_version: canonic_supervisor_kit::protocol::CONTROL_VERSION,
        request_id: crate::workspaces::model::id()?,
        action: action.into(),
        requires: Vec::new(),
        manager_id: manager.map(str::to_owned),
        arguments: Value::Null,
    })
}

/// Sends the runtime's built-in control `action` (`status`, `retire_if_empty`
/// or `drain`) without starting a manager. `hub manager` uses it for a manager
/// from an older Hub build, which refuses Hub's own controls.
pub(crate) fn built_in(root: &Path, action: &str, manager: Option<&str>) -> Result<Value> {
    let runtime = runtime_root(&std::path::absolute(root)?)?;
    if !runtime.socket(true).exists() {
        return Err(Error::new(
            "manager_unavailable",
            "control endpoint is unavailable: no manager is running",
        ));
    }
    let reply = client::control(
        &runtime,
        &built_in_request(action, manager)?,
        &options(IO_TIMEOUT),
    )
    .map_err(|error| exchange_error(&error))?;
    product_reply(reply)
}

/// Replaces a manager from an older Hub build: an idle one retires and this
/// waits for it to exit, so the caller can start this build's manager. One
/// that owns work keeps it, and the caller is refused with the drain command.
fn hand_over(root: &Path, runtime: &Root, older: &Identity) -> Result<()> {
    let retirement = client::control(
        runtime,
        &built_in_request("retire_if_empty", Some(&older.manager_id))?,
        &options(IO_TIMEOUT),
    );
    match retirement {
        // A stale-incarnation refusal means it was already replaced.
        Ok(reply) if reply.code == Some(Code::StaleManager) => {}
        Ok(reply) if reply.code.is_some() => return product_reply(reply).map(|_| ()),
        Ok(reply) if reply.data["retired"] != true => {
            return Err(outdated(root, runtime, older, false));
        }
        Ok(_) | Err(RuntimeError::Absent | RuntimeError::Starting | RuntimeError::Draining) => {}
        Err(error) => return Err(exchange_error(&error)),
    }
    let deadline = Instant::now() + PROVIDER_ADMISSION;
    let mut delay = Duration::from_millis(5);
    // A manager finishing its exit can drop the probe; only absence or a
    // successor proves it is gone.
    while !exited(root, Some(&older.manager_id)).unwrap_or(false) {
        if Instant::now() >= deadline {
            return Err(start_failure(
                root,
                "the older Hub build's manager retired but did not exit",
            ));
        }
        std::thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_millis(250));
    }
    Ok(())
}

/// After a refusal before dispatch, whether an older Hub build's manager was
/// answering here and is gone now, so the request can be resent once to this
/// build's manager without repeating work.
fn replaced_older<T>(
    reply: &std::result::Result<T, RuntimeError>,
    root: &Path,
    runtime: &Root,
) -> Result<bool> {
    if !matches!(reply, Err(RuntimeError::Incompatible)) {
        return Ok(false);
    }
    match running(runtime)? {
        Some(identity) if identity.protocol < VERSION => {
            hand_over(root, runtime, &identity)?;
            Ok(true)
        }
        Some(_) => Ok(false),
        // It exited after refusing.
        None => Ok(true),
    }
}

/// The running manager's identity, without starting one. `None` means no
/// manager is serving: absent, draining or exiting, or an in-process owner
/// holds project state. Inspection then reads committed records, and launches
/// wait for the retiring manager to exit.
fn running(root: &Root) -> Result<Option<canonic_supervisor_kit::protocol::Identity>> {
    // Without an endpoint no manager serves; a directory Hub never prepared
    // (not owner-private) is then simply absent, not a refused endpoint.
    if !root.socket(true).exists() {
        return Ok(None);
    }
    match client::connect(root, None, &options(IO_TIMEOUT)) {
        Ok(identity) => Ok(Some(identity)),
        Err(RuntimeError::Absent | RuntimeError::Starting | RuntimeError::Draining) => Ok(None),
        Err(error) => Err(runtime_error(&error)),
    }
}

/// Whether the manager incarnation `manager_id` has exited, from the runtime's
/// built-in identity, which reads no Hub state. A draining manager has not;
/// absence, a starting successor or another incarnation proves it has. With
/// no `manager_id`, any answering manager is a successor.
pub(crate) fn exited(root: &Path, manager_id: Option<&str>) -> Result<bool> {
    let runtime = runtime_root(&std::path::absolute(root)?)?;
    if !runtime.socket(true).exists() {
        return Ok(true);
    }
    match client::connect(&runtime, None, &options(IO_TIMEOUT)) {
        Ok(identity) => Ok(manager_id.is_none_or(|id| identity.manager_id != id)),
        Err(RuntimeError::Absent | RuntimeError::Starting) => Ok(true),
        Err(RuntimeError::Draining) => Ok(false),
        Err(error) => Err(runtime_error(&error)),
    }
}

/// Observes the manager that accepted a drain without launching another one.
/// A timed-out identity query is inconclusive even near the wait deadline.
pub(crate) fn drain_exited(root: &Path, manager: Option<&str>, deadline: Instant) -> Result<bool> {
    let runtime = runtime_root(&std::path::absolute(root)?)?;
    if !runtime.socket(true).exists() {
        return Ok(true);
    }
    let request = built_in_request("identity", None)?;
    match client::control_before(&runtime, &request, &options(IO_TIMEOUT), deadline) {
        Ok(reply) => {
            let departed = manager.is_none_or(|manager| manager != reply.manager_id);
            product_reply(reply)?;
            Ok(departed)
        }
        Err(RuntimeError::Absent) => Ok(true),
        Err(RuntimeError::Draining) => Ok(false),
        Err(error) => Err(exchange_error(&error)),
    }
}

fn absolute_targets(action: &mut Action) -> Result<()> {
    if let Action::Attach {
        project, checkout, ..
    }
    | Action::Create {
        project,
        destination: checkout,
        ..
    } = action
    {
        *project = std::path::absolute(&*project)?;
        *checkout = std::path::absolute(&*checkout)?;
    }
    Ok(())
}

/// How long a command waits for another command's in-process owner to release
/// project state, or for a manager to appear, before refusing.
const STATE_WAIT: Duration = Duration::from_mins(2);

type LocalOwners = BTreeMap<std::path::PathBuf, Arc<Engine>>;

thread_local! {
    /// Commands and MCP handlers run synchronously on their worker thread.
    /// Only the call that opened an owner waits for and releases its work.
    static LOCAL: RefCell<LocalOwners> = const { RefCell::new(BTreeMap::new()) };
    /// True on scoped batch worker threads borrowing the parent thread's local owner.
    static BORROWED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The snapshot this thread's removal and reset reviews read.
    static REVIEW: RefCell<Option<Snapshot>> = const { RefCell::new(None) };
}

/// A read-only engine and the project state folder it read.
type Snapshot = (std::path::PathBuf, Arc<Engine>);

/// Makes one thread's removal and reset reviews read a shared snapshot, so a
/// batch replays the project's journal once instead of once per item. The
/// confirmed request still checks the live state.
pub(crate) struct Review {
    previous: Option<Snapshot>,
    // The snapshot is set for the thread that made this guard.
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl Review {
    pub(crate) fn share(root: &Path, engine: &Arc<Engine>) -> Result<Self> {
        let snapshot = (std::path::absolute(root)?, Arc::clone(engine));
        Ok(Self {
            previous: REVIEW.with(|review| review.borrow_mut().replace(snapshot)),
            _thread: std::marker::PhantomData,
        })
    }

    /// The shared snapshot of `root`, when `action` is a review that reads it.
    fn of(root: &Path, action: &Action) -> Option<Arc<Engine>> {
        if !matches!(
            action,
            Action::Cleanup { confirm: None, .. } | Action::DataReset { confirm: None, .. }
        ) {
            return None;
        }
        REVIEW.with(|review| {
            review
                .borrow()
                .as_ref()
                .filter(|(shared, _)| shared == root)
                .map(|(_, engine)| Arc::clone(engine))
        })
    }
}

impl Drop for Review {
    fn drop(&mut self) {
        REVIEW.with(|review| *review.borrow_mut() = self.previous.take());
    }
}

/// Other calls may inspect an owner without inheriting its lifetime or write
/// authority. Weak references neither retain the lease nor delay cleanup.
static OBSERVERS: Mutex<BTreeMap<std::path::PathBuf, Weak<Engine>>> = Mutex::new(BTreeMap::new());

/// Whether this call runs a lifecycle owner in-process: accepted
/// operations then end with the command, not in a manager.
pub(crate) fn local_active() -> bool {
    LOCAL.with(|owners| !owners.borrow().is_empty())
}

/// Ends this call's in-process owners once their accepted operations and
/// workers settle, releasing each project's writer lease. Dropping the guard
/// that [`Local::enter`] returns calls it.
fn finish_local() {
    let owners = LOCAL.with(|owners| std::mem::take(&mut *owners.borrow_mut()));
    for (root, engine) in owners {
        while engine.pins.busy() {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Finished workers release their handles; the lease goes with the last.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&engine) > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        OBSERVERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&root);
    }
}

/// Scopes in-process owners to one command, for the CLI and for each MCP call.
pub(crate) struct Local {
    previous: LocalOwners,
    borrowed: bool,
    // A scope must finish on the thread whose owners it contains.
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Scoped guard on a batch worker thread that shares the parent's in-process
/// owner without taking responsibility for tearing it down.
pub(crate) struct BorrowedLocal {
    previous: LocalOwners,
    previous_borrowed: bool,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl Local {
    pub(crate) fn enter() -> Self {
        if BORROWED.with(std::cell::Cell::get) {
            return Self {
                previous: BTreeMap::new(),
                borrowed: true,
                _thread: std::marker::PhantomData,
            };
        }
        Self {
            previous: LOCAL.with(|owners| std::mem::take(&mut *owners.borrow_mut())),
            borrowed: false,
            _thread: std::marker::PhantomData,
        }
    }

    /// Borrows an already-opened in-process `Engine` on a scoped worker thread.
    pub(crate) fn borrow(root: std::path::PathBuf, engine: Arc<Engine>) -> BorrowedLocal {
        let previous = LOCAL.with(|owners| {
            let mut map = owners.borrow_mut();
            let prev = std::mem::take(&mut *map);
            map.insert(root, engine);
            prev
        });
        let previous_borrowed = BORROWED.with(|flag| flag.replace(true));
        BorrowedLocal {
            previous,
            previous_borrowed,
            _thread: std::marker::PhantomData,
        }
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        if self.borrowed {
            return;
        }
        finish_local();
        LOCAL.with(|owners| *owners.borrow_mut() = std::mem::take(&mut self.previous));
    }
}

impl Drop for BorrowedLocal {
    fn drop(&mut self) {
        BORROWED.with(|flag| flag.set(self.previous_borrowed));
        LOCAL.with(|owners| *owners.borrow_mut() = std::mem::take(&mut self.previous));
    }
}

/// Opens or reuses an in-process `Engine` for `root` when no background manager
/// is serving, so parallel batch workers share one writer lease instead of
/// contending with one another.
pub(crate) fn share_local(root: &Path) -> Option<(std::path::PathBuf, Arc<Engine>)> {
    let root = std::path::absolute(root).ok()?;
    if let Some(existing) = LOCAL.with(|owners| owners.borrow().get(&root).cloned()) {
        return Some((root, existing));
    }
    let runtime = runtime_root(&root).ok()?;
    if running(&runtime).ok().flatten().is_some() {
        return None;
    }
    match open_local(&root, &runtime, true) {
        Ok(Owner::Local(engine)) => Some((root, engine)),
        Ok(Owner::Manager) | Err(_) => None,
    }
}

/// Requests that need no process after the command ends. Without a manager
/// they run in-process; runs, execs, shells and the gateway need a manager.
/// So do creation and preparation: they fetch, copy files and run setup hooks,
/// possibly for minutes, and an in-process owner would hold the project's only
/// writer lease throughout. A manager prepares several checkouts at once.
fn in_process(action: &Action) -> bool {
    matches!(
        action,
        Action::Planning { .. }
            | Action::Attach { .. }
            | Action::Forget { .. }
            | Action::Remove { .. }
            | Action::Cleanup { .. }
            | Action::DataReset { .. }
            | Action::Cancel { .. }
            | Action::Recover { .. }
            | Action::StopWorkspace { .. }
            | Action::StopExecution { .. }
            | Action::ForgetExecution { .. }
            | Action::GatewayDisable
    )
}

enum Owner {
    Local(Arc<Engine>),
    Manager,
}

fn project_busy(root: &Path) -> Error {
    let doctor = crate::workspaces::project::command(root, "doctor");
    let mut error = Error::new(
        "project_busy",
        format!(
            "another Hub process held this project's state for {} seconds and no manager was serving; no request was sent. It is a manager still starting or a hub command working in this project. Retry when it finishes; if this persists, run {doctor}",
            STATE_WAIT.as_secs()
        ),
    );
    error.context.insert("request_sent".into(), json!(false));
    error
}

/// The writer found a committed transfer. Wait without either writer lock
/// for that exact successor to serve, or retry writer admission after it exits.
fn await_successor(error: Error, runtime: &Root, deadline: Instant) -> Result<bool> {
    use crate::execution::process::native::{Observation, observe};
    let process = serde_json::from_value(
        error
            .context
            .get("successor_process")
            .cloned()
            .unwrap_or_default(),
    );
    let (Ok(process), Some(successor)) = (
        process,
        error.context.get("successor").and_then(Value::as_str),
    ) else {
        return Err(error);
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(error);
        }
        if runtime.socket(true).exists() {
            let timeout = IO_TIMEOUT.min(remaining);
            let options = client::Options {
                readiness: timeout,
                ..options(timeout)
            };
            if client::connect(runtime, None, &options)
                .is_ok_and(|identity| identity.manager_id == successor)
            {
                return Ok(true);
            }
        }
        if observe(&process)? == Observation::Gone {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(50).min(remaining));
    }
}

/// Opens project state in-process, or reaches a manager that started
/// meanwhile. Another command's in-process owner is waited for, bounded.
fn open_local(root: &Path, runtime: &Root, reconcile: bool) -> Result<Owner> {
    let deadline = Instant::now() + STATE_WAIT;
    loop {
        match Engine::open(root) {
            Ok(engine) => {
                let engine = Arc::new(engine);
                // The command's own request follows settled records.
                if reconcile {
                    engine.settle_interrupted_within(Duration::from_secs(20));
                }
                LOCAL.with(|owners| {
                    owners
                        .borrow_mut()
                        .insert(root.to_owned(), Arc::clone(&engine));
                });
                OBSERVERS
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(root.to_owned(), Arc::downgrade(&engine));
                return Ok(Owner::Local(engine));
            }
            Err(error) if error.code == "manager_busy" => {
                if running(runtime)?.is_some() {
                    return Ok(Owner::Manager);
                }
                if Instant::now() >= deadline {
                    return Err(project_busy(root));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) if error.code == "handover_pending" => {
                if await_successor(error, runtime, deadline)? {
                    return Ok(Owner::Manager);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn local_dispatch(engine: &Arc<Engine>, action: Action) -> Result<Value> {
    let _work = mutation(&action)
        .then(|| engine.pins.admission().enter(false))
        .transpose()
        .map_err(|error| runtime_error(&error))?;
    engine.dispatch(action)
}

#[cfg(test)]
fn request(root: &Path, action: Action, launch: bool) -> Result<Value> {
    request_with(root, action, launch, true)
}

/// The command's own engine, or a concurrent engine available to readers only.
fn local_owner(root: &Path, read_only: bool) -> Option<Arc<Engine>> {
    let owner = LOCAL.with(|owners| owners.borrow().get(root).cloned());
    if owner.is_some() || !read_only {
        return owner;
    }
    OBSERVERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(root)
        .and_then(Weak::upgrade)
}

/// Sends `action` to the project's manager. Without one, inspection reads
/// committed records; `in_process` requests run in this process; others start
/// a manager when `launch` allows. `local` false always uses a manager, for
/// work that must continue after the command returns.
pub(crate) fn request_with(
    root: &Path,
    action: Action,
    launch: bool,
    local: bool,
) -> Result<Value> {
    request_waiting(root, action, launch, local, None)
}

/// [`request_with`] for a deletion or preparation: `wait` is checked again before each send,
/// because starting a manager can outlast it, and shortens the reply deadline.
pub(crate) fn request_waiting(
    root: &Path,
    action: Action,
    launch: bool,
    local: bool,
    wait: Option<&crate::workspaces::Wait<'_>>,
) -> Result<Value> {
    send_request(root, action, launch, local, wait, true, None)
}

pub(crate) fn request_for_run(
    root: &Path,
    action: Action,
    image: Option<crate::workspaces::ManagerImage<'_>>,
) -> Result<Value> {
    send_request(root, action, true, true, None, true, image)
}

/// [`request_with`]; `replace_older` allows one resend after an idle manager
/// from an older Hub build hands the project over.
#[expect(
    clippy::too_many_lines,
    reason = "One dispatch orders readiness, definite-refusal retries and uncertain-outcome reconciliation"
)]
fn send_request(
    root: &Path,
    mut action: Action,
    launch: bool,
    local: bool,
    wait: Option<&crate::workspaces::Wait<'_>>,
    replace_older: bool,
    image: Option<crate::workspaces::ManagerImage<'_>>,
) -> Result<Value> {
    if let Action::Create {
        name, request_id, ..
    }
    | Action::Attach {
        name, request_id, ..
    } = &action
    {
        crate::workspaces::model::creation_arguments(name, request_id)?;
    }
    absolute_targets(&mut action)?;
    if let Action::Planning { name, input, .. } = &mut action
        && is_task_mutation(name, input)
        && input.request_id.is_none()
    {
        input.request_id = Some(crate::workspaces::model::id()?);
    }
    // A continuation carries its own position and works with the original LogPage shape.
    if let Action::LogPage {
        cursor: Some(_),
        tail,
        ..
    } = &mut action
    {
        *tail = None;
    }
    if let Action::Collection { name, page, .. } = &mut action
        && matches!(name.as_str(), "process_list" | "process_list_running")
    {
        page.limit
            .get_or_insert(crate::features::pagination::PROCESS_LIMITS.default);
    }
    let root = std::path::absolute(root)?;
    validate_request_paths(&root, &action)?;
    // An older serving manager may still treat a preview as a mutation.
    if crate::workspaces::inspection::is_preview(&action) {
        if let Some(engine) = Review::of(&root, &action) {
            return engine.dispatch(action);
        }
        return crate::workspaces::inspection::inspect(&root, &action);
    }
    let runtime = match runtime_root(&root) {
        Err(error)
            if (error.code == "socket_path"
                && crate::workspaces::inspection::supports(&action))
                || (error.code == "protocol_version"
                    && matches!(action, Action::WorkspaceRuntime { .. })) =>
        {
            return crate::workspaces::inspection::inspect(&root, &action);
        }
        other => other?,
    };
    require_workspaces(&root, &runtime, &action)?;
    // A batch worker borrowing an in-process owner may use it for reads and
    // in-process mutations, never to bypass the manager for actions that must
    // run in a manager (such as workspace creation, preparation or detached work).
    let borrowed = BORROWED.with(std::cell::Cell::get);
    let can_use_local = !borrowed || !mutation(&action) || (local && in_process(&action));
    if can_use_local && let Some(engine) = local_owner(&root, !mutation(&action)) {
        if engine.state_binding.capability() != state_requirement(&root)? {
            return Err(identity_mismatch());
        }
        return local_dispatch(&engine, action);
    }
    let budget = upgrade::Budget::new();
    let admission = upgrade::SelectionMode::for_action(&action, image);
    let select = upgrade::eligible(&action, launch);
    if select && admission.before_execution() {
        return RunSelection {
            root: &root,
            runtime: &runtime,
            budget,
            admission,
        }
        .request(&action);
    }
    let offer = launch && mutation(&action);
    let mut manager = if select {
        upgrade::ensure(&root, &runtime, budget.deadline(), admission)?
    } else {
        None
    };
    let deadline = reply_deadline(&action);
    let request_id = request_identity(&action).map(str::to_owned);
    let operation_id = match &action {
        Action::Operation { operation } | Action::OperationProgress { operation } => {
            Some(operation.clone())
        }
        _ => None,
    };
    let mut envelope = envelope(
        request_id.clone(),
        Payload::Action(action.clone()),
        vec![state_requirement(&root)?],
    )?;
    let capability = match &action {
        _ if action.selects_exact_workspace() => Some(EXACT_WORKSPACE),
        Action::WorkspaceRuntime { .. } => Some(WORKSPACE_RUNTIME),
        Action::CheckReplacement { .. } => Some(COMPOSE_REPLACEMENT),
        Action::LogPage { tail: Some(_), .. } => Some(SAVED_LOG_TAIL),
        Action::RestartTarget { .. } => Some(PROCESS_RESTART),
        Action::Cleanup {
            confirm: Some(_), ..
        }
        | Action::DataReset {
            confirm: Some(_), ..
        } => Some(REMOVAL_INVENTORY),
        Action::Collection { name, .. } if name == "process_list_running" => {
            Some(PROCESS_LIST_RUNNING)
        }
        Action::Collection {
            name,
            filters,
            details,
            ..
        } if name == "workspace_list" && (*details || filters.branch.is_some()) => {
            Some(WORKSPACE_LIST_OPTIONS)
        }
        Action::Planning { name, input, .. }
            if input.if_revision.is_none() && is_task_mutation(name, input) =>
        {
            Some(TASK_OPTIONAL_REVISION)
        }
        Action::Create { .. } | Action::Prepare { .. }
            if crate::checkout::hooks::approval::applies(crate::workspaces::project::root_of(
                &root,
            )) =>
        {
            Some(CHECKOUT_HOOK_APPROVAL)
        }
        _ => None,
    };
    if capability == Some(CHECKOUT_HOOK_APPROVAL)
        && let Some(earlier) = &manager
        && !earlier
            .capabilities
            .iter()
            .any(|cap| cap == CHECKOUT_HOOK_APPROVAL)
    {
        manager = upgrade::ensure(
            &root,
            &runtime,
            budget.deadline(),
            upgrade::SelectionMode::Required,
        )?;
        envelope.requires[0] = state_requirement(&root)?;
    }
    envelope.requires.extend(capability.map(str::to_owned));
    let deliver = |envelope: &Request| {
        let _traced = crate::interface::trace::span("ipc.request");
        let deadline = wait.and_then(|wait| wait.deadline).map_or(deadline, |end| {
            let left = end.saturating_duration_since(Instant::now());
            deadline.min(left.max(Duration::from_secs(1)))
        });
        client::call(&runtime, envelope, &options(deadline))
    };
    let prepares = matches!(
        action,
        Action::Create { .. } | Action::Attach { .. } | Action::Prepare { .. }
    );
    let still_waited = || match wait {
        Some(wait) if prepares => wait.admit_preparation(),
        Some(wait) => wait.admit_deletion(),
        None => Ok(()),
    };
    // Send to a serving manager directly. Absent, starting and draining are
    // definite refusals before admission, so falling back cannot repeat work.
    // Without an endpoint no manager serves; a directory Hub never prepared
    // (not owner-private) is then simply absent, not a refused endpoint.
    still_waited()?;
    let mut first = if runtime.socket(true).exists() {
        deliver(&envelope)
    } else {
        Err(RuntimeError::Absent)
    };
    if matches!(&first, Err(RuntimeError::Draining)) && select {
        // Refused before admission: a transfer that began after preflight can
        // be joined without replaying an uncertain user mutation.
        manager = upgrade::ensure(&root, &runtime, budget.deadline(), admission)?;
        envelope.requires[0] = state_requirement(&root)?;
        still_waited()?;
        first = deliver(&envelope);
    }
    let reply = match first {
        Err(error @ (RuntimeError::Absent | RuntimeError::Starting | RuntimeError::Draining)) => {
            if capability == Some(PROCESS_LIST_RUNNING)
                && (!matches!(error, RuntimeError::Absent)
                    || runtime.leased().map_err(|error| runtime_error(&error))?)
            {
                let mut error = Error::new(
                    "manager_unavailable",
                    "retry hub process list --running after the manager finishes starting or draining",
                );
                error.context.insert("request_sent".into(), json!(false));
                return Err(error);
            }
            if crate::workspaces::inspection::supports(&action) {
                return crate::workspaces::inspection::inspect(&root, &action);
            }
            if matches!(action, Action::Urls { .. } | Action::WorkspaceUrls { .. }) {
                return Err(Error::new(
                    "manager_unavailable",
                    "live endpoints need an existing manager; explicitly run a target first",
                ));
            }
            if !launch {
                return Err(Error::new(
                    "manager_unavailable",
                    "manager is not reachable: no manager is serving",
                ));
            }
            if local && in_process(&action) {
                let reconcile = !matches!(action, Action::ForgetExecution { .. });
                let waiting = Instant::now();
                if let Owner::Local(engine) = open_local(&root, &runtime, reconcile)? {
                    return local_dispatch(&engine, action);
                }
                budget.exclude(waiting.elapsed());
                // The successor that served meanwhile may be an older release.
                if select {
                    manager = upgrade::ensure(&root, &runtime, budget.deadline(), admission)?;
                }
            } else {
                manager = Some(launch_manager(&root, &runtime, &budget, admission)?);
            }
            // A fresh manager creates format.json before it announces readiness.
            envelope.requires[0] = state_requirement(&root)?;
            still_waited()?;
            deliver(&envelope)
        }
        other => other,
    };
    let reply = if refreshed(&reply, &root, &mut envelope.requires[0]) {
        deliver(&envelope)
    } else {
        reply
    };
    if matches!(reply, Err(RuntimeError::Incompatible))
        && let Some(capability) = capability
        && let Some((identity, draining)) = identify(&runtime)
        && (identity.protocol != VERSION
            || (identity.capabilities.contains(&envelope.requires[0])
                && !identity.capabilities.iter().any(|cap| cap == capability)))
    {
        if matches!(
            capability,
            PROCESS_RESTART
                | REMOVAL_INVENTORY
                | TASK_OPTIONAL_REVISION
                | WORKSPACE_LIST_OPTIONS
                | CHECKOUT_HOOK_APPROVAL
        ) {
            if identity.protocol != VERSION {
                return Err(bound_error(
                    &RuntimeError::Incompatible,
                    &root,
                    &runtime,
                    &envelope.requires[0],
                ));
            }
            return Err(match capability {
                PROCESS_RESTART => {
                    let mut error = Error::new(
                        "manager_upgrade_required",
                        "this manager cannot restart a process service in place; stop its execution from the current workspace and run the targets with the updated Hub",
                    );
                    error.context.insert("request_sent".into(), json!(false));
                    error
                }
                REMOVAL_INVENTORY => removal_inventory_upgrade_error(&identity),
                TASK_OPTIONAL_REVISION => upgrade_refusal(
                    &identity,
                    "this manager requires if_revision on task additions; pass if_revision, or run hub manager drain or let its work finish and retry with the updated Hub",
                ),
                CHECKOUT_HOOK_APPROVAL => upgrade_refusal(
                    &identity,
                    "this manager is from an earlier Hub that skips the checkout hook commands you approved; run hub manager drain or let its work finish, then retry with the updated Hub",
                ),
                _ => upgrade_refusal(
                    &identity,
                    "this manager does not support workspace list --details or --branch; omit those options, or run hub manager drain or let its work finish and retry with the updated Hub",
                ),
            });
        }
        if capability == SAVED_LOG_TAIL && identity.protocol == VERSION && !draining {
            // The retained manager verified this state and still serves it.
            // This reader uses the same committed run state and file cursor
            // codec, so a live tail can continue through the older manager.
            let observer = Arc::new(Engine::inspection(&root)?);
            if observer.state_binding.capability() != envelope.requires[0] {
                return Err(identity_mismatch());
            }
            return local_dispatch(&observer, action);
        }
        if capability != PROCESS_LIST_RUNNING {
            return crate::workspaces::inspection::inspect(&root, &action);
        }
        if identity.protocol == VERSION {
            let mut error = Error::new(
                "manager_upgrade_required",
                "this manager does not support the running-process filter. Run hub process list without --running, or let the manager's work finish and start your next target with the updated Hub",
            );
            error.context.insert("request_sent".into(), json!(false));
            error
                .context
                .insert("manager_id".into(), json!(identity.manager_id));
            error
                .context
                .insert("manager_build".into(), json!(identity.build));
            return Err(error);
        }
    }
    if replace_older
        && capability != Some(PROCESS_LIST_RUNNING)
        && let Some(result) = after_older(&reply, &root, &runtime, &action, launch, local, wait)
    {
        return result;
    }
    match reply {
        Ok(reply) => {
            if offer {
                upgrade::offer(&runtime, manager.as_ref(), &reply, &envelope.requires[0]);
            }
            product_reply(reply)
        }
        Err(error) => {
            let failure = reply_failure(
                bound_error(&error, &root, &runtime, &envelope.requires[0]),
                operation_id.as_deref(),
            );
            delivery_result(&root, &action, &error, failure, request_id.as_deref())
        }
    }
}

/// After a refusal before dispatch: resends `action` once when an idle older
/// Hub build's manager handed over, or reads saved state for inspection while
/// a busy one keeps its work. `None` leaves the refusal to the caller.
fn after_older<T>(
    reply: &std::result::Result<T, RuntimeError>,
    root: &Path,
    runtime: &Root,
    action: &Action,
    launch: bool,
    local: bool,
    wait: Option<&crate::workspaces::Wait<'_>>,
) -> Option<Result<Value>> {
    match replaced_older(reply, root, runtime) {
        Ok(true) => Some(send_request(
            root,
            action.clone(),
            launch,
            local,
            wait,
            false,
            None,
        )),
        Ok(false) => None,
        Err(error)
            if error.code == "manager_outdated"
                && crate::workspaces::inspection::supports(action) =>
        {
            Some(crate::workspaces::inspection::inspect(root, action))
        }
        Err(error) => Some(Err(error)),
    }
}

type ManagerDelivery<T> = (Identity, std::result::Result<T, RuntimeError>);

/// A process run selects the release and the project writer together. Retries
/// keep the original request ID and never adopt a replacement's capability
/// until that replacement passes the same release selection.
struct RunSelection<'a> {
    root: &'a Path,
    runtime: &'a Root,
    budget: upgrade::Budget,
    admission: upgrade::SelectionMode<'a>,
}

impl RunSelection<'_> {
    fn select(&self, launch: bool) -> Result<Option<(Identity, String)>> {
        loop {
            let deadline = self.budget.deadline();
            let manager = match upgrade::ensure(self.root, self.runtime, deadline, self.admission)?
            {
                Some(manager) if manager.protocol == VERSION => Some(manager),
                Some(older) => {
                    hand_over(self.root, self.runtime, &older)?;
                    None
                }
                None => None,
            };
            let manager = match manager {
                Some(manager) => manager,
                None if launch => {
                    launch_manager(self.root, self.runtime, &self.budget, self.admission)?
                }
                None => return Ok(None),
            };
            let required = state_requirement(self.root)?;
            if manager.capabilities.contains(&required) {
                return Ok(Some((manager, required)));
            }
            // A rotation between identity and the state read proves nothing
            // about the successor's release. An unchanged manager is foreign.
            if identify(self.runtime)
                .is_some_and(|(current, _)| current.manager_id == manager.manager_id)
            {
                return Err(identity_mismatch());
            }
        }
    }

    fn deliver<T>(
        &self,
        request: &mut Request,
        launch: bool,
        owner: bool,
        exchange: impl Fn(&Request) -> std::result::Result<T, RuntimeError>,
    ) -> Result<Option<ManagerDelivery<T>>> {
        let capabilities = std::mem::take(&mut request.requires);
        let mut retried = false;
        loop {
            let Some((manager, required)) = self.select(launch)? else {
                return Ok(None);
            };
            request.requires = vec![required];
            request.requires.extend(capabilities.iter().cloned());
            if owner && manager.capabilities.iter().any(|c| c == OWNER_HANDOVER) {
                request.requires.push(OWNER_HANDOVER.into());
            }
            let reply = exchange(request);
            let refused = matches!(
                &reply,
                Err(RuntimeError::Absent | RuntimeError::Starting | RuntimeError::Draining)
            ) || (matches!(&reply, Err(RuntimeError::Incompatible))
                && state_requirement(self.root)
                    .is_ok_and(|current| current != request.requires[0]));
            if retried || !refused {
                return Ok(Some((manager, reply)));
            }
            retried = true;
        }
    }

    fn request(self, action: &Action) -> Result<Value> {
        let inspect = crate::workspaces::inspection::supports(action);
        let request_id = request_identity(action).map(str::to_owned);
        let deadline = reply_deadline(action);
        let mut request = envelope(
            request_id.clone(),
            Payload::Action(action.clone()),
            exact_workspace_requirement(action),
        )?;
        let Some((_, reply)) = self.deliver(&mut request, !inspect, false, |request| {
            let _traced = crate::interface::trace::span("ipc.request");
            client::call(self.runtime, request, &options(deadline))
        })?
        else {
            return crate::workspaces::inspection::inspect(self.root, action);
        };
        match reply {
            Ok(reply) => product_reply(reply),
            Err(error) => {
                let failure = bound_error(&error, self.root, self.runtime, &request.requires[0]);
                delivery_result(self.root, action, &error, failure, request_id.as_deref())
            }
        }
    }
}

/// A refused or lost request, reconciled by its request ID when the outcome is unknown.
fn delivery_failure(
    root: &Path,
    error: &RuntimeError,
    failure: Error,
    request_id: Option<&str>,
) -> Error {
    if let Some(id) = request_id
        && matches!(
            error,
            RuntimeError::OutcomeUnknown(_) | RuntimeError::Envelope
        )
    {
        return upgrade::reconcile(root, failure, id);
    }
    failure
}

/// Like [`delivery_failure`], returning the saved outcome when a task mutation
/// already committed before its reply was lost.
fn delivery_result(
    root: &Path,
    action: &Action,
    error: &RuntimeError,
    failure: Error,
    request_id: Option<&str>,
) -> Result<Value> {
    if let Some(id) = request_id
        && matches!(
            error,
            RuntimeError::OutcomeUnknown(_) | RuntimeError::Envelope
        )
        && let Action::Planning { input, .. } = action
    {
        return upgrade::reconcile_task(root, input, failure, id);
    }
    Err(delivery_failure(root, error, failure, request_id))
}

/// An ordinary request envelope, keyed by the action's stable request ID or
/// a fresh correlation ID for actions without one.
fn envelope(
    request_id: Option<String>,
    mut payload: Payload,
    requires: Vec<String>,
) -> Result<Request> {
    // Earlier managers hash external-host starts without an explicit default.
    if let Payload::Action(Action::Agent { name, input }) = &mut payload
        && name == "agent_start"
        && input.shield_mode.as_deref() == Some("default")
    {
        input.shield_mode = None;
    }
    Ok(Request {
        protocol: VERSION,
        request_id: request_id.map_or_else(crate::workspaces::model::id, Ok)?,
        requires,
        payload: serde_json::to_value(payload)?,
    })
}

/// A product reply's result, or its structured Hub error.
fn product_reply(reply: Reply) -> Result<Value> {
    match reply.code {
        None => Ok(reply.data),
        Some(Code::Product) => Err(serde_json::from_value::<Error>(reply.data)
            .unwrap_or_else(|_| Error::new("manager_protocol", "invalid manager error reply"))),
        Some(Code::StaleManager) => Err(Error::new(
            "stale_manager",
            "the request targets another manager incarnation",
        )),
        Some(Code::FrameTooLarge) => Err(Error::new(
            "protocol_limit",
            "response exceeds 1 MiB; narrow the requested inventory",
        )),
        Some(code) => Err(Error::new(
            "manager_protocol",
            format!("manager refused the request: {code:?}"),
        )),
    }
}

fn control_reply(reply: Reply) -> Result<Value> {
    if reply.code == Some(Code::UnknownAction) {
        return Err(Error::new(
            "manager_control_unsupported",
            "the manager does not support this control",
        ));
    }
    product_reply(reply)
}

/// Hub's error for a failed exchange. Only ambiguous delivery marks a request
/// as sent. A foreground handoff can carry a complete product error reply.
fn exchange_error(error: &RuntimeError) -> Error {
    match error {
        RuntimeError::OutcomeUnknown(_) => {
            let mut error = Error::new(
                "manager_timeout",
                "timed out waiting for the manager's reply",
            );
            error.context.insert("request_sent".into(), json!(true));
            error
        }
        // A malformed acknowledgement or result may follow admission.
        RuntimeError::Envelope => {
            let mut error = Error::new("manager_protocol", "the manager's reply was malformed");
            error.context.insert("request_sent".into(), json!(true));
            error
        }
        RuntimeError::HandoffRefused(reply) => product_reply((**reply).clone())
            .err()
            .unwrap_or_else(|| Error::new("manager_protocol", "manager refused ownership")),
        other => {
            let mut error = runtime_error(other);
            if matches!(other, RuntimeError::Io(cause) if cause.kind() == std::io::ErrorKind::PermissionDenied)
                || matches!(
                    other,
                    RuntimeError::Unix(nix::errno::Errno::EPERM | nix::errno::Errno::EACCES)
                )
            {
                error.manager_access_denied = true;
                error.message = format!(
                    "OS denied access to the Hub manager before sending the request: {}",
                    error.message
                );
            }
            error
        }
    }
}

fn reply_deadline(action: &Action) -> Duration {
    match action {
        // Two bounded host identity probes can precede a provider inventory.
        Action::Remove {
            delete_checkout: true,
            ..
        }
        | Action::Cleanup { .. } => Duration::from_secs(90),
        Action::Agent { .. } => Duration::from_mins(1),
        Action::Planning { name, input, .. }
            if !crate::features::task::api::read_only(name) && !input.preview =>
        {
            PROVIDER_ADMISSION
        }
        Action::ComposeRead { .. } | Action::CheckReplacement { .. } => PROVIDER_ADMISSION,
        Action::Create { .. } | Action::Prepare { .. } => BASE_ADMISSION,
        _ if provider_admission(action) => PROVIDER_ADMISSION,
        _ => IO_TIMEOUT,
    }
}

fn request_identity(action: &Action) -> Option<&str> {
    match action {
        Action::Create { request_id, .. }
        | Action::Prepare { request_id, .. }
        | Action::Attach { request_id, .. }
        | Action::Remove { request_id, .. }
        | Action::Cleanup { request_id, .. }
        | Action::DataReset { request_id, .. }
        | Action::RunTargets { request_id, .. }
        | Action::RestartTarget { request_id, .. }
        | Action::StopWorkspace { request_id, .. } => Some(request_id),
        Action::AdHoc { input } => Some(&input.request_id),
        Action::Planning { name, input, .. } if is_task_mutation(name, input) => {
            input.request_id.as_deref()
        }
        _ => None,
    }
}

fn reply_failure(mut error: Error, operation_id: Option<&str>) -> Error {
    if let Some(id) = operation_id {
        error.message = format!(
            "{}; operation {id} may still be running; inspect hub operation show {id}",
            error.message
        );
        error.context.insert("operation_id".into(), json!(id));
    }
    error
}

/// Provider admission, runtime and command admission (which re-check a Git or
/// Gate checkout), explicit repository observations and cleanup inventories run
/// bounded tools before replying; progress polls keep the short deadline.
fn provider_admission(action: &Action) -> bool {
    matches!(
        action,
        Action::Create { .. }
            | Action::Prepare { .. }
            | Action::Status { .. }
            | Action::Operation { .. }
            | Action::AdHoc { .. }
            | Action::RunTargets { .. }
            | Action::TargetInputs { .. }
            | Action::Attach { gate: true, .. }
            | Action::Recover { .. }
            | Action::CommandInputs { .. }
            | Action::Remove {
                delete_checkout: true,
                ..
            }
            // Forgetting observes retained volumes on their Docker engine.
            | Action::Forget { .. }
            | Action::DataReset { .. }
            | Action::Cleanup { .. }
    )
}

/// Starts `hub manager start` detached, with this command's environment, and
/// reports a helper that exits during startup instead of waiting out readiness.
struct Helper<'a> {
    root: std::path::PathBuf,
    runtime: Root,
    admission: upgrade::SelectionMode<'a>,
}

impl Launcher for Helper<'_> {
    /// A helper that loses the lease exits successfully. Wait for the winner's
    /// endpoint; when the winner was an in-process owner that has since
    /// released project state, start again instead of waiting out readiness.
    fn start(&self) -> canonic_supervisor_kit::Result<()> {
        let _traced = crate::interface::trace::span("manager.start");
        let deadline = Instant::now() + PROVIDER_ADMISSION;
        while !self.launch(deadline)? {
            while !self.runtime.socket(true).exists() && self.runtime.leased()? {
                if Instant::now() >= deadline {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if self.runtime.socket(true).exists() || Instant::now() >= deadline {
                return Ok(());
            }
        }
        Ok(())
    }
}

impl Helper<'_> {
    /// Starts one helper: `true` once its endpoint exists or the deadline
    /// passes, `false` when it lost the lease to another owner. A refused
    /// startup fails at once with the manager's own error.
    fn launch(&self, deadline: Instant) -> canonic_supervisor_kit::Result<bool> {
        use std::os::unix::fs::OpenOptionsExt;
        crate::interface::trace::spawned("hub".as_ref());
        let log_path = self.root.join(STARTUP_LOG);
        let log = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
            .open(&log_path)?;
        let spawn = Spawn {
            args: vec![
                "--json".into(),
                "--project".into(),
                crate::workspaces::project::root_of(&self.root).into(),
                "manager".into(),
                "start".into(),
            ],
            environment: std::env::vars_os()
                .filter(|(key, _)| {
                    use crate::features::agents::shield::{HANDOFF_ENV, TOKEN_ENV};
                    if key == HANDOFF_ENV || key == TOKEN_ENV {
                        return false;
                    }
                    #[cfg(target_os = "macos")]
                    if key == crate::execution::process::ownership::VARIABLE {
                        return crate::execution::process::ownership::inherited().is_some();
                    }
                    let _ = key;
                    true
                })
                .collect(),
            log,
            directory: "/".into(),
        };
        let child = match self.admission.pinned_image() {
            Some((_, image)) => spawn.start_reaped_from(image)?,
            None => spawn.start_reaped()?,
        };
        while Instant::now() < deadline {
            if child.is_finished() {
                return match child.join() {
                    Ok(Ok(status)) if status.success() => Ok(false),
                    Ok(Ok(status)) => Err(std::io::Error::other(format!(
                        "manager exited during startup ({status}){}",
                        startup_error(&log_path)
                    ))
                    .into()),
                    Ok(Err(error)) => Err(error.into()),
                    Err(_) => Err(std::io::Error::other("manager reaper failed").into()),
                };
            }
            if self.runtime.socket(true).exists() {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(true)
    }
}

/// `: <message>` from the failed manager's JSON error, or its last output
/// line; empty when it printed nothing. Reads a bounded tail of the log.
fn startup_error(log: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 64 * 1024;
    let mut text = Vec::new();
    let read = std::fs::File::open(log).and_then(|mut file| {
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(TAIL)))?;
        file.read_to_end(&mut text)
    });
    if read.is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&text);
    let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let reported = lines.clone().rev().find_map(|line| {
        let value: Value = serde_json::from_str(line).ok()?;
        value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    match reported.or_else(|| lines.clone().next_back().map(str::to_owned)) {
        Some(message) => format!(": {}", message.chars().take(500).collect::<String>()),
        None => String::new(),
    }
}

fn start_failure(root: &Path, detail: &str) -> Error {
    let doctor = crate::workspaces::project::command(root, "doctor");
    let mut error = Error::new(
        "manager_start",
        format!(
            "{detail}; no workspace request was sent. Retry the same command; if this persists, run {doctor}"
        ),
    );
    error.context.insert(
        "project".into(),
        json!(crate::workspaces::project::root_of(root)),
    );
    error.context.insert("request_sent".into(), json!(false));
    error
}

/// Starts or reaches the project's manager. A manager on another IPC protocol
/// is refused rather than replaced. While another command's in-process owner
/// holds the lease, keep waiting until a manager serves, bounded. That wait
/// leaves `budget` for selecting the manager that then serves.
fn launch_manager(
    root: &Path,
    runtime: &Root,
    budget: &upgrade::Budget,
    admission: upgrade::SelectionMode<'_>,
) -> Result<Identity> {
    let root = storage::prepare(root)?;
    storage::check_format(&root)?;
    runtime.prepare().map_err(|error| runtime_error(&error))?;
    let helper = Helper {
        root: root.clone(),
        runtime: runtime.clone(),
        admission,
    };
    let deadline = Instant::now() + STATE_WAIT;
    let mut replaced = false;
    loop {
        let waiting = Instant::now();
        let observed = {
            let _traced = crate::interface::trace::span("manager.readiness");
            client::connect_observed(runtime, Some(&helper), &options(IO_TIMEOUT))
        };
        budget.exclude(waiting.elapsed());
        match observed {
            Ok(observed) if observed.identity.protocol == VERSION => {
                let selection = budget.deadline();
                if let Some(identity) =
                    upgrade::select(&root, runtime, selection, admission, Some(observed))?
                    && identity.protocol == VERSION
                {
                    return Ok(identity);
                }
                if Instant::now() >= deadline {
                    return Err(project_busy(&root));
                }
                // A retiring manager keeps answering until it exits.
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(observed) if observed.identity.protocol < VERSION && !replaced => {
                hand_over(&root, runtime, &observed.identity)?;
                replaced = true;
            }
            Ok(observed) if observed.identity.protocol < VERSION => {
                return Err(outdated(&root, runtime, &observed.identity, false));
            }
            Ok(observed) => return Err(newer_manager(&observed.identity)),
            Err(RuntimeError::Starting) if runtime.leased().unwrap_or(false) => {
                if Instant::now() >= deadline {
                    return Err(project_busy(&root));
                }
            }
            Err(RuntimeError::Starting) => {
                return Err(start_failure(
                    &root,
                    &format!(
                        "manager did not become ready within {} seconds",
                        PROVIDER_ADMISSION.as_secs()
                    ),
                ));
            }
            Err(RuntimeError::Io(error)) => return Err(start_failure(&root, &error.to_string())),
            Err(error) => return Err(runtime_error(&error)),
        }
    }
}

pub(super) fn prospective_root(path: &Path) -> Result<std::path::PathBuf> {
    if path
        .components()
        .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(Error::new(
            "data_root",
            "data root must not contain parent traversal",
        ));
    }
    let mut ancestor = path;
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        suffix.push(
            ancestor
                .file_name()
                .ok_or_else(|| Error::new("data_root", "root has no existing ancestor"))?,
        );
        ancestor = ancestor
            .parent()
            .ok_or_else(|| Error::new("data_root", "root has no parent"))?;
    }
    let mut resolved = ancestor.canonicalize()?;
    for part in suffix.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

pub(crate) fn serve(root: &Path) -> Result<()> {
    server::serve(root)
}

#[cfg(test)]
mod tests;

/// The runtime control for one of Hub's controls: built-in identity
/// probes and retirement, or a Hub extension carrying the action's fields.
fn control_request(
    action: &super::control::Action,
    request_id: String,
    manager: Option<String>,
    requirement: String,
) -> Result<Control> {
    let (name, arguments, manager_id) = match action {
        super::control::Action::RetireIfEmpty { manager_id } => (
            "retire_if_empty".to_owned(),
            Value::Null,
            Some(manager_id.clone()),
        ),
        super::control::Action::Identity => ("details".to_owned(), Value::Null, None),
        other => {
            let mut fields = serde_json::to_value(other)?;
            let name = fields
                .as_object_mut()
                .and_then(|fields| fields.remove("command"))
                .and_then(|name| name.as_str().map(str::to_owned))
                .ok_or_else(|| Error::new("control_frame", "control action has no name"))?;
            (name, fields, None)
        }
    };
    Ok(Control {
        control_version: canonic_supervisor_kit::protocol::CONTROL_VERSION,
        request_id,
        action: name,
        requires: vec![requirement],
        manager_id: manager_id.or(manager),
        arguments,
    })
}

/// Sends a manager control over the reserved control endpoint; it never
/// starts a manager. A refused retirement reports the manager's blockers.
pub(crate) fn control(
    root: &Path,
    action: &super::control::Action,
    request_id: Option<&str>,
) -> Result<Value> {
    let _traced = crate::interface::trace::span("ipc.control");
    let runtime = runtime_root(&std::path::absolute(root)?)?;
    let retire = matches!(action, super::control::Action::RetireIfEmpty { .. });
    let mutation = matches!(
        action,
        super::control::Action::StopExecution { .. }
            | super::control::Action::RecoverGeneration { .. }
    );
    if !runtime.socket(true).exists() {
        return Err(Error::new(
            "manager_unavailable",
            "control endpoint is unavailable: no manager is running",
        ));
    }
    let request_id =
        request_id.map_or_else(crate::workspaces::model::id, |id| Ok(id.to_owned()))?;
    let mut request = control_request(action, request_id.clone(), None, state_requirement(root)?)?;
    let mut reply = client::control(&runtime, &request, &options(IO_TIMEOUT));
    if refreshed(&reply, root, &mut request.requires[0]) {
        reply = client::control(&runtime, &request, &options(IO_TIMEOUT));
    }
    let reply = reply.map_err(|error| {
        let failure = match &error {
            RuntimeError::Absent | RuntimeError::Starting => Error::new(
                "manager_unavailable",
                format!("control endpoint is unavailable: {error}"),
            ),
            other => bound_error(other, root, &runtime, &request.requires[0]),
        };
        delivery_failure(
            root,
            &error,
            failure,
            mutation.then_some(request_id.as_str()),
        )
    })?;
    let data = control_reply(reply)?;
    if retire {
        if data["retired"] == true {
            return Ok(json!({"shutdown":true}));
        }
        return Err(crate::workspaces::engine::busy_error(&data["blockers"]));
    }
    Ok(data)
}

/// Best-effort inspection of incarnation `manager` while a stop or drain waits.
pub(crate) fn observe_manager(
    root: &Path,
    manager: &str,
    action: &super::control::Action,
    deadline: Instant,
) -> Result<Value> {
    let runtime = runtime_root(&std::path::absolute(root)?)?;
    let request = control_request(
        action,
        crate::workspaces::model::id()?,
        Some(manager.into()),
        state_requirement(root)?,
    )?;
    let reply = client::control_before(&runtime, &request, &options(IO_TIMEOUT), deadline)
        .map_err(|error| exchange_error(&error))?;
    if reply.manager_id != manager {
        return Err(Error::new("stale_manager", "the observed manager exited"));
    }
    control_reply(reply)
}

/// Asks incarnation `manager` to drain: it refuses new work, stops the
/// executions it owns and exits once admitted work and cleanup settle.
/// The runtime admits a drain on the capability alone, which a copy of the
/// state carries, so callers first confirm the incarnation with Hub's own
/// `details` control, which refuses when the manager's state left this path.
pub(crate) fn drain(root: &Path, manager: &str) -> Result<Value> {
    let runtime = runtime_root(&std::path::absolute(root)?)?;
    let mut request = Control {
        control_version: canonic_supervisor_kit::protocol::CONTROL_VERSION,
        request_id: crate::workspaces::model::id()?,
        action: "drain".into(),
        requires: vec![state_requirement(root)?],
        manager_id: Some(manager.into()),
        arguments: Value::Null,
    };
    let mut reply = client::control(&runtime, &request, &options(IO_TIMEOUT));
    if refreshed(&reply, root, &mut request.requires[0]) {
        reply = client::control(&runtime, &request, &options(IO_TIMEOUT));
    }
    let reply = reply.map_err(|error| match error {
        RuntimeError::Absent | RuntimeError::Starting => Error::new(
            "manager_unavailable",
            format!("control endpoint is unavailable: {error}"),
        ),
        other => bound_error(&other, root, &runtime, &request.requires[0]),
    })?;
    product_reply(reply)
}

/// Stops through a caller-context request: a workspace-wide stop on the ordinary
/// endpoint, which may wait on workspace admission, or an exact execution stop on
/// the reserved control endpoint, where the manager verifies this peer.
pub(crate) fn caller_request(
    root: &Path,
    request: crate::workspaces::closure::caller::Request,
) -> Result<Value> {
    let _traced = crate::interface::trace::span("ipc.caller");
    let runtime = runtime_root(&std::path::absolute(root)?)?;
    let unanswered = |error: RuntimeError, requirement: &str, id: Option<&str>| {
        let failure = match &error {
            RuntimeError::Absent | RuntimeError::Starting => Error::new(
                "manager_unavailable",
                format!("manager is not reachable: {error}"),
            ),
            other => bound_error(other, root, &runtime, requirement),
        };
        delivery_failure(root, &error, failure, id)
    };
    match request.action {
        crate::workspaces::closure::caller::Action::Execution { request: control } => {
            let id = control.request_id.clone();
            let mut wire =
                control_request(&control.action, id.clone(), None, state_requirement(root)?)?;
            wire.arguments["hints"] = serde_json::to_value(&request.hints)?;
            wire.arguments["allow_self_stop"] = json!(request.allow_self_stop);
            let mut reply = client::control(&runtime, &wire, &options(IO_TIMEOUT));
            if refreshed(&reply, root, &mut wire.requires[0]) {
                reply = client::control(&runtime, &wire, &options(IO_TIMEOUT));
            }
            let reply = reply.map_err(|error| unanswered(error, &wire.requires[0], Some(&id)))?;
            product_reply(reply)
        }
        crate::workspaces::closure::caller::Action::Workspace { ref request_id, .. }
        | crate::workspaces::closure::caller::Action::Close { ref request_id, .. } => {
            let id = request_id.clone();
            let deadline = caller_deadline(&request.action);
            let mut wire = envelope(
                Some(id.clone()),
                Payload::Caller(request),
                vec![state_requirement(root)?],
            )?;
            let mut reply = client::call(&runtime, &wire, &options(deadline));
            if refreshed(&reply, root, &mut wire.requires[0]) {
                reply = client::call(&runtime, &wire, &options(deadline));
            }
            let reply = reply.map_err(|error| unanswered(error, &wire.requires[0], Some(&id)))?;
            product_reply(reply)
        }
        // Read-only: nothing can have been admitted.
        crate::workspaces::closure::caller::Action::Context { .. } => {
            let mut wire = envelope(
                None,
                Payload::Caller(request),
                vec![state_requirement(root)?],
            )?;
            let mut reply = client::call(&runtime, &wire, &options(IO_TIMEOUT));
            if refreshed(&reply, root, &mut wire.requires[0]) {
                reply = client::call(&runtime, &wire, &options(IO_TIMEOUT));
            }
            let reply = reply.map_err(|error| unanswered(error, &wire.requires[0], None))?;
            product_reply(reply)
        }
    }
}

fn caller_deadline(action: &crate::workspaces::closure::caller::Action) -> Duration {
    // A close that deletes resources runs their inventory checks first.
    if let crate::workspaces::closure::caller::Action::Close {
        delete_checkout,
        selection,
        ..
    } = action
        && (*delete_checkout || selection.as_ref().is_some_and(|s| !s.is_empty()))
    {
        Duration::from_secs(90)
    } else {
        PROVIDER_ADMISSION
    }
}

/// Admits a foreground execution and keeps its connection as the owner
/// channel: closing the returned stream releases the execution.
pub(crate) fn begin_execution(root: &Path, action: Action) -> Result<(Value, UnixStream)> {
    begin_execution_with(root, action, None)
}

pub(crate) fn begin_execution_with(
    root: &Path,
    action: Action,
    image: Option<crate::workspaces::ManagerImage<'_>>,
) -> Result<(Value, UnixStream)> {
    begin_execution_cancellable(root, action, image, None)
}

pub(crate) fn begin_execution_cancellable(
    root: &Path,
    action: Action,
    image: Option<crate::workspaces::ManagerImage<'_>>,
    cancelled: Option<&(dyn Fn() -> bool + Sync)>,
) -> Result<(Value, UnixStream)> {
    begin_foreground(root, action, image, cancelled, None)
}

/// Stop dispatching when interrupted and revoke a pending owner on SIGINT.
pub(crate) fn begin_batch_execution(
    root: &Path,
    action: Action,
    interrupted: &std::sync::atomic::AtomicBool,
) -> Result<(Value, UnixStream)> {
    let cancelled = || interrupted.load(std::sync::atomic::Ordering::SeqCst);
    begin_foreground(root, action, None, Some(&cancelled), Some(interrupted))
}

fn begin_foreground(
    root: &Path,
    action: Action,
    image: Option<crate::workspaces::ManagerImage<'_>>,
    cancelled: Option<&(dyn Fn() -> bool + Sync)>,
    before_send: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(Value, UnixStream)> {
    if !matches!(
        action,
        Action::RunTargets { detach: false, .. } | Action::AdHoc { .. }
    ) {
        return Err(Error::new(
            "invocation",
            "foreground execution request required",
        ));
    }
    if let Action::AdHoc { input } = &action
        && let Err(mut error) =
            crate::features::agents::shield::refuse_launch_environment(&input.environment)
    {
        error.context.insert("request_sent".into(), json!(false));
        return Err(error);
    }
    let root = std::path::absolute(root)?;
    let runtime = runtime_root(&root)?;
    require_workspaces(&root, &runtime, &action)?;
    let budget = upgrade::Budget::new();
    let admission = upgrade::SelectionMode::for_action(&action, image);
    let request_id = request_identity(&action).map(str::to_owned);
    let requires = exact_workspace_requirement(&action);
    let codex_hooks = matches!(&action, Action::AdHoc { input } if input.codex_hook_review);
    let mut envelope = envelope(request_id.clone(), Payload::Action(action), requires)?;
    let deliver = |request: &Request| {
        if before_send.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst)) {
            return Err(RuntimeError::Io(std::io::ErrorKind::Interrupted.into()));
        }
        client::open_cancellable(&runtime, request, &options(PROVIDER_ADMISSION), cancelled)
    };
    let (manager, opened) = if admission.before_execution() {
        RunSelection {
            root: &root,
            runtime: &runtime,
            budget,
            admission,
        }
        .deliver(&mut envelope, true, true, deliver)?
        .ok_or_else(|| start_failure(&root, "no manager passed release selection"))?
    } else {
        begin_compatible_execution(&root, &runtime, &budget, &mut envelope, deliver)?
    };
    let (reply, stream) = opened.map_err(|error| {
        let failure = bound_error(&error, &root, &runtime, &envelope.requires[0]);
        delivery_failure(&root, &error, failure, request_id.as_deref())
    })?;
    upgrade::offer(&runtime, Some(&manager), &reply, &envelope.requires[0]);
    let reply = product_reply(reply).map_err(|error| {
        if codex_hooks {
            codex_hook_refusal(error, &manager)
        } else {
            error
        }
    })?;
    Ok((reply, stream))
}

fn begin_compatible_execution(
    root: &Path,
    runtime: &Root,
    budget: &upgrade::Budget,
    envelope: &mut Request,
    deliver: impl Fn(&Request) -> std::result::Result<(Reply, UnixStream), RuntimeError>,
) -> Result<ManagerDelivery<(Reply, UnixStream)>> {
    let admission = upgrade::SelectionMode::Compatible;
    let requirements = || {
        let identity = match upgrade::ensure(root, runtime, budget.deadline(), admission)? {
            Some(identity) if identity.protocol == VERSION => identity,
            Some(older) => {
                hand_over(root, runtime, &older)?;
                launch_manager(root, runtime, budget, admission)?
            }
            None => launch_manager(root, runtime, budget, admission)?,
        };
        let mut requires = vec![state_requirement(root)?];
        if identity.capabilities.iter().any(|c| c == OWNER_HANDOVER) {
            requires.push(OWNER_HANDOVER.into());
        }
        Ok::<_, Error>((identity, requires))
    };
    let agent_kind = envelope
        .payload
        .pointer("/action/input/agent_kind")
        .cloned();
    // Selects a manager and fits the envelope's requirements to it.
    let select = |envelope: &mut Request| {
        let (manager, requires) = requirements()?;
        envelope.requires = requires;
        fit_agent_kind(envelope, &manager, agent_kind.as_ref());
        require_command_capability(envelope, &manager)?;
        Ok::<_, Error>(manager)
    };
    let mut manager = select(envelope)?;
    let mut opened = deliver(envelope);
    if matches!(
        &opened,
        Err(RuntimeError::Absent | RuntimeError::Starting | RuntimeError::Draining)
    ) {
        // A manager can leave after the identity reply. These refusals precede
        // admission, so selection can be repeated with the same request ID.
        manager = select(envelope)?;
        opened = deliver(envelope);
    }
    if refreshed(&opened, root, &mut envelope.requires[0]) {
        // Another manager now serves; these fields fit only its capabilities.
        if agent_kind.is_some() || command_capability(envelope).is_some() {
            manager = select(envelope)?;
        }
        opened = deliver(envelope);
    }
    Ok((manager, opened))
}

/// Sends an agent terminal's kind, `kind`, only to a manager that records it,
/// and then requires that capability. An earlier manager refuses unknown
/// request fields, so its terminal starts without the kind and `agent list`
/// does not show it.
fn fit_agent_kind(envelope: &mut Request, manager: &Identity, kind: Option<&Value>) {
    let Some(kind) = kind else { return };
    let Some(input) = envelope
        .payload
        .pointer_mut("/action/input")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    if manager
        .capabilities
        .iter()
        .any(|capability| capability == AGENT_TERMINAL_KIND)
    {
        input.insert("agent_kind".into(), kind.clone());
        envelope.requires.push(AGENT_TERMINAL_KIND.into());
    } else {
        input.remove("agent_kind");
    }
}

/// The capability a command needs from its manager, with what a manager without
/// it can't do.
fn command_capability(envelope: &Request) -> Option<(&'static str, &'static str)> {
    let input = envelope.payload.pointer("/action/input")?;
    if input.get("cwd").is_some() {
        Some((EXEC_CWD, "run a command in a chosen folder"))
    } else if input.pointer("/compose/steps/0/recreate").is_some() {
        Some((MEMBER_RECREATE, "recreate a Compose member"))
    } else {
        None
    }
}

/// Requires the capability a command needs. Leaving the option out instead
/// would do something the caller did not ask for, so an earlier manager
/// refuses before anything is sent.
fn require_command_capability(envelope: &mut Request, manager: &Identity) -> Result<()> {
    let Some((capability, missing)) = command_capability(envelope) else {
        return Ok(());
    };
    if !manager.capabilities.iter().any(|cap| cap == capability) {
        return Err(upgrade_refusal(
            manager,
            &format!(
                "this manager is from an earlier Hub that can't {missing}; run hub manager drain or let its work finish, then retry"
            ),
        ));
    }
    envelope.requires.push(capability.into());
    Ok(())
}

pub(crate) fn mutation(action: &Action) -> bool {
    !crate::workspaces::inspection::is_preview(action)
        && !matches!(
            action,
            Action::Ping
                | Action::List { .. }
                | Action::Collection { .. }
                | Action::SelectWorkspace { .. }
                | Action::WorkflowContext { .. }
                | Action::Status { .. }
                | Action::WorkspaceRuntime { .. }
                | Action::Operation { .. }
                | Action::OperationProgress { .. }
                | Action::CommandInputs { .. }
                | Action::TargetInputs { .. }
                | Action::Execution { .. }
                | Action::CheckReplacement { .. }
                | Action::ForgetExecution { confirm: None, .. }
                | Action::Read { .. }
                | Action::ReadTail { .. }
                | Action::Logs { .. }
                | Action::LogPage { .. }
                | Action::ComposeRead { .. }
                | Action::Urls { .. }
                | Action::WorkspaceUrls { .. }
                | Action::Recovery
                | Action::GatewayStatus
        )
}

fn validate_request_paths(root: &Path, action: &Action) -> Result<()> {
    if let Action::Create {
        project,
        destination,
        gate: true,
        ..
    } = action
    {
        // A Hub workspace root has no single Git repository; Hub checks its own sources.
        let resolved = prospective_root(root)?;
        let source = storage::binding(project)?;
        let destination = crate::checkout::gate::destination(&source.path, destination)?.path;
        for path in [&source.path, &destination] {
            if crate::workspaces::project::overlaps_state(&resolved, path) {
                return Err(Error::new(
                    "path_overlap",
                    "source and destination must be outside the project's .hub/local",
                ));
            }
        }
    } else if let Action::Create {
        project,
        destination,
        ..
    } = action
    {
        let resolved = prospective_root(root)?;
        let [source, common] = crate::checkout::git::source_boundaries(project)?;
        let (destination, _) = crate::checkout::git::destination(destination)?;
        for path in [&source.path, &common.path, &destination] {
            if crate::workspaces::project::overlaps_state(&resolved, path) {
                return Err(Error::new(
                    "path_overlap",
                    "source and destination must be outside the project's .hub/local",
                ));
            }
        }
    }
    if let Action::Attach {
        project, checkout, ..
    } = action
    {
        // Validate source boundaries before even initializing the private root.
        let resolved = prospective_root(root)?;
        for directory in [project, checkout] {
            let directory = storage::binding(directory)?;
            if crate::workspaces::project::overlaps_state(&resolved, &directory.path) {
                return Err(Error::new(
                    "path_overlap",
                    "project and checkout must be outside the project's .hub/local",
                ));
            }
        }
        let project = storage::binding(project)?.path;
        crate::workspaces::project::ensure_unlinked_elsewhere(
            &storage::binding(checkout)?.path,
            &project,
        )?;
    }

    Ok(())
}
