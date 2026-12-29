//! The manager process: Hub's request routing, controls and foreground owner
//! channels on the background runtime's lease, endpoints and lifetime driver.

use super::{Action, Engine, Error, Payload, Result, VERSION, mutation, runtime_root};
use crate::workspaces::closure::caller;
use crate::workspaces::engine::{ExecutionOwner, lock};
use crate::workspaces::manager::admission::{EMPTY_GRACE, Grace, Pin, runtime_error};
use crate::workspaces::manager::control;
use crate::workspaces::storage;
use canonic_supervisor_kit::{
    Error as RuntimeError,
    connection::{Connection, Handoff},
    core::{Admission, ControlRole},
    endpoint::Lease,
    protocol::{Control, Identity, ProductError, Request},
    server::{self, Context, Handler},
};
use serde_json::{Value, json};
use std::{
    os::unix::net::UnixStream,
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

#[cfg(debug_assertions)]
mod fixture_owner;

/// A helper that cannot take the lease shortly exits: another owner won.
/// The short wait absorbs a client's momentary lease probe.
const LEASE_WAIT: Duration = Duration::from_millis(500);

/// Hub's controls beyond the runtime's built-ins.
const EXTENSIONS: &[&str] = &[
    "details",
    "blocker_page",
    "blockers",
    "recovery_inspect",
    "operation",
    "stop_execution",
    "recover_generation",
    "handover_prepare",
    "handover_status",
];

struct Manager {
    engine: Arc<Engine>,
    state_capability: String,
}

fn refusal(error: &Error) -> ProductError {
    ProductError(json!(error))
}

fn decode(request: &Request, state_capability: &str) -> Result<Payload> {
    if !request
        .requires
        .iter()
        .any(|required| required == state_capability)
    {
        return Err(Error::new(
            "protocol_frame",
            "the request must bind the manager's project state",
        ));
    }
    serde_json::from_value(request.payload.clone())
        .map_err(|_| Error::new("protocol_frame", "invalid protocol object"))
}

/// A foreground execution and its stable ID; its admitting connection
/// becomes its owner channel.
fn foreground(action: &Action) -> Option<&str> {
    match action {
        Action::RunTargets {
            request_id,
            detach: false,
            ..
        } => Some(request_id),
        Action::AdHoc { input } => Some(&input.request_id),
        _ => None,
    }
}

/// Read-only requests observe: they neither renew the idle grace nor hold
/// the manager for work.
fn observes(payload: &Result<Payload>) -> bool {
    match payload {
        Ok(Payload::Action(action)) => !mutation(action),
        Ok(Payload::Caller(request)) => matches!(request.action, caller::Action::Context { .. }),
        Err(_) => false,
    }
}

fn public(result: Result<Value>) -> Result<Value> {
    result.map(|mut value| {
        crate::checkout::gate::public_view(&mut value);
        value
    })
}

impl Manager {
    /// Refuses before handling when the state this manager opened has left
    /// its endpoint's path. Clients find the endpoint by the path, and a copy
    /// put at the old path carries the same capability, so the capability
    /// alone does not show that a request concerns this manager's state.
    fn serving_here(&self) -> std::result::Result<(), ProductError> {
        let here = lock(&self.engine.store)
            .map_err(|error| refusal(&error))?
            .opened_here();
        if here {
            return Ok(());
        }
        let mut error = Error::new(
            "manager_identity_mismatch",
            "the manager at this location serves a project that was moved away from here, and its work continues there; retry after that manager exits, or stop its work from the moved project",
        );
        error.context.insert("request_sent".into(), json!(false));
        Err(refusal(&error))
    }
}

impl Handler for Manager {
    fn call(
        &self,
        request: &Request,
        context: &Context<'_>,
    ) -> std::result::Result<Value, ProductError> {
        self.serving_here()?;
        let payload = decode(request, &self.state_capability);
        let _admitted = if observes(&payload) {
            None
        } else {
            let admitted = self
                .engine
                .pins
                .admit(context.permit)
                .map_err(|error| refusal(&error))?;
            // Forget competes for the same exact cleanup claim. A
            // confirmation must have a chance to acquire it before starting
            // another automatic attempt on its own generations.
            if !matches!(
                &payload,
                Ok(Payload::Action(Action::ForgetExecution { .. }))
            ) {
                self.engine.settle_interrupted();
            }
            Some(admitted)
        };
        let result = match payload {
            Ok(Payload::Action(action)) if foreground(&action).is_some() => Err(Error::new(
                "invocation",
                "foreground executions need an owner connection",
            )),
            Ok(Payload::Action(action)) => {
                dispatch_with_caller(&self.engine, context.stream, action)
            }
            Ok(Payload::Caller(request)) => caller::handle(&self.engine, context.stream, request),
            Err(error) => Err(error),
        };
        self.engine.record_lifecycle();
        public(result).map_err(|error| refusal(&error))
    }

    fn observer(&self, request: &Request) -> bool {
        observes(&decode(request, &self.state_capability))
    }

    fn open(
        &self,
        request: &Request,
        context: &Context<'_>,
    ) -> std::result::Result<Handoff, ProductError> {
        self.serving_here()?;
        let action = match decode(request, &self.state_capability) {
            Ok(Payload::Action(action)) if foreground(&action).is_some() => action,
            _ => {
                return Err(refusal(&Error::new(
                    "invocation",
                    "foreground execution request required",
                )));
            }
        };
        // A retired launch input cannot register an owner or replay a receipt.
        if let Action::AdHoc { input } = &action {
            crate::features::agents::shield::refuse_launch_environment(&input.environment)
                .map_err(|error| refusal(&error))?;
        }
        let execution = foreground(&action)
            .expect("foreground execution")
            .to_owned();
        let _admitted = self
            .engine
            .pins
            .admit(context.permit)
            .map_err(|error| refusal(&error))?;
        let token = register_owner(
            &self.engine,
            context.stream,
            &execution,
            request.requires.iter().any(|c| c == super::OWNER_HANDOVER),
            matches!(&action, Action::AdHoc { input }
                if input.terminal.as_ref().is_some_and(|terminal| !terminal.pipe)),
        )
        .map_err(|error| refusal(&error))?;
        let mut prepared = Prepared {
            engine: Arc::clone(&self.engine),
            execution,
            token,
            reason: "admission_failed",
        };
        let reply = public(dispatch_with_caller(&self.engine, context.stream, action))
            .map_err(|error| refusal(&error))?;
        // A reply the client never receives releases the owner like a disconnect.
        prepared.reason = "client_disconnected";
        Ok(Handoff::new(reply, move |connection| {
            prepared.adopt(connection);
        }))
    }

    fn extensions(&self) -> &[&str] {
        EXTENSIONS
    }

    fn control_role(&self, request: &Control) -> ControlRole {
        match request.action.as_str() {
            "handover_prepare" => ControlRole::Work,
            "stop_execution" | "recover_generation" => ControlRole::Cleanup,
            _ => ControlRole::Inspection,
        }
    }

    fn control(
        &self,
        request: &Control,
        context: &Context<'_>,
    ) -> std::result::Result<Value, ProductError> {
        self.serving_here()?;
        let _admitted = match self.control_role(request) {
            ControlRole::Work => Some(
                self.engine
                    .pins
                    .admit(context.permit)
                    .map_err(|error| refusal(&error))?,
            ),
            ControlRole::Cleanup => {
                let admitted = self
                    .engine
                    .pins
                    .admit(context.permit)
                    .map_err(|error| refusal(&error))?;
                // Cleanup controls are mutating commands: they retry unsettled records too.
                self.engine.settle_interrupted();
                Some(admitted)
            }
            ControlRole::Inspection => None,
        };
        control_extension(&self.engine, request, context.stream).map_err(|error| refusal(&error))
    }

    fn blockers(&self) -> Value {
        self.engine.blockers().unwrap_or_else(
            |error| json!({"owned_work":true,"message":error.message,"blocking_executions":[]}),
        )
    }

    fn identity_details(&self) -> Value {
        // Validation can run while this manager is still admitting work. The
        // admission gate is the authority on whether a request needs to wait.
        let admission = self.engine.pins.admission().snapshot();
        json!({"handover_unsettled": admission.quiescing || admission.handover_fenced})
    }

    fn drain(&self) {
        // Runtime failure can also request local drain. Once the transfer is
        // fenced, only its committed owner or bounded resource-loss protocol
        // can clean those resources; the predecessor callback has no authority.
        if self.engine.pins.admission().snapshot().handover_fenced {
            return;
        }
        self.engine.stopping.store(true, Ordering::SeqCst);
        if let Err(error) = self.engine.gateway.close() {
            eprintln!("hub manager: closing the gateway: {error}");
        }
        // Owned executions stop through their workers, which hold the manager
        // until cleanup settles; this callback only records the stops.
        if self.engine.pins.pin(Pin::Drain).is_err() {
            return;
        }
        let engine = Arc::clone(&self.engine);
        std::thread::spawn(move || {
            for execution in engine.owned_executions() {
                if let Err(error) = engine.stop_execution(&execution, "user_stop")
                    && error.code != "execution_missing"
                {
                    eprintln!("hub manager: draining execution {execution}: {error}");
                }
            }
            // Blocked cleanup holds a draining manager open; retry it now
            // instead of waiting for the timed retry.
            engine.settle_interrupted();
            engine.pins.unpin(&Pin::Drain);
        });
    }
}

impl Engine {
    /// Unfinished executions this manager admitted.
    fn owned_executions(&self) -> Vec<String> {
        lock(&self.store).map_or_else(
            |_| Vec::new(),
            |store| {
                store
                    .state
                    .executions
                    .executions
                    .live()
                    .filter(|(_, execution)| {
                        execution.manager_id == self.manager_id && !execution.phase.terminal()
                    })
                    .map(|(id, _)| id.clone())
                    .collect()
            },
        )
    }
}

/// Serves a Hub control extension. Exact execution stops verify this peer.
fn control_extension(
    engine: &Arc<Engine>,
    request: &Control,
    stream: &UnixStream,
) -> Result<Value> {
    if request.action == "handover_status" {
        if !request.arguments.is_null() {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Selector {
                id: String,
            }
            let selector: Selector = serde_json::from_value(request.arguments.clone())
                .map_err(|_| Error::new("control_frame", "invalid handover selector"))?;
            return crate::workspaces::manager::handover::succession::lookup(engine, &selector.id);
        }
        return crate::workspaces::manager::handover::succession::status(engine, false);
    }
    if request.action == "handover_prepare" {
        let required = engine.state_binding.capability();
        if request.manager_id.as_deref() != Some(&engine.manager_id)
            || !request.requires.contains(&required)
            || !request
                .requires
                .iter()
                .any(|r| r == crate::workspaces::manager::handover::succession::CAPABILITY)
        {
            return Err(Error::new(
                "manager_identity_mismatch",
                "handover requires the exact incarnation and project capability",
            ));
        }
        let options: crate::workspaces::manager::handover::succession::Options =
            serde_json::from_value(request.arguments.clone())
                .map_err(|_| Error::new("control_frame", "invalid handover arguments"))?;
        if options.selection.is_some()
            && !request.requires.iter().any(|capability| {
                capability == crate::workspaces::manager::handover::succession::UPGRADE_CAPABILITY
            })
        {
            return Err(Error::new(
                "control_frame",
                "automatic handover requires its selection capability",
            ));
        }
        return crate::workspaces::manager::handover::succession::start(
            engine,
            &request.request_id,
            options,
        );
    }
    if request.action == "details" {
        return engine.control_identity();
    }
    let mut arguments = match &request.arguments {
        Value::Object(fields) => fields.clone(),
        Value::Null => serde_json::Map::new(),
        _ => return Err(Error::new("control_frame", "invalid control arguments")),
    };
    let caller = if request.action == "stop_execution" {
        let hints = arguments
            .remove("hints")
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| Error::new("caller_frame", "invalid caller hints"))?
            .unwrap_or_default();
        let allow_self_stop = arguments
            .remove("allow_self_stop")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        Some(caller::verified(stream, hints, allow_self_stop)?)
    } else {
        None
    };
    arguments.insert("command".into(), json!(request.action));
    let action: control::Action = serde_json::from_value(Value::Object(arguments))
        .map_err(|_| Error::new("control_frame", "invalid control request"))?;
    engine.control_guarded(
        &control::Request {
            control_version: control::VERSION,
            request_id: request.request_id.clone(),
            action,
        },
        caller.as_ref(),
    )
}

fn dispatch_with_caller(
    engine: &Arc<Engine>,
    stream: &UnixStream,
    action: Action,
) -> Result<Value> {
    match action {
        Action::Agent { name, input } => engine.agent_owned(&name, &input, &|| {
            use std::os::fd::AsRawFd;
            let mut byte = [0u8; 1];
            match nix::sys::socket::recv(
                stream.as_raw_fd(),
                &mut byte,
                nix::sys::socket::MsgFlags::MSG_PEEK | nix::sys::socket::MsgFlags::MSG_DONTWAIT,
            ) {
                Ok(0) => false,
                Ok(_) | Err(nix::errno::Errno::EAGAIN) => true,
                Err(_) => false,
            }
        }),
        // Reports use verified hosting. Deliveries require the terminal owner.
        Action::Planning {
            name,
            input,
            origin,
        } if name == "agent_report" => {
            let caller = caller::Caller::peer(stream, caller::Hints::default(), false)?;
            engine.agent_message(
                &input,
                origin,
                |state, workspace| caller.workspace_hosts(state, workspace),
                |workspace, execution| owns_delivery(engine, &caller, workspace, execution),
            )
        }
        Action::Planning {
            name,
            input,
            origin,
        } if !crate::features::task::api::read_only(&name)
            && input.changes.iter().any(|change| change.op == "note_add") =>
        {
            let caller = caller::Caller::peer(stream, caller::Hints::default(), false)?;
            engine.planning_from_hosts(&name, &input, origin, |state, workspace| {
                caller.workspace_hosts(state, workspace)
            })
        }
        Action::StopWorkspace {
            workspace,
            request_id,
        } => {
            let caller = caller::Caller::peer(stream, caller::Hints::default(), false)?;
            engine.stop_workspace_executions_guarded(&workspace, &request_id, Some(&caller), None)
        }
        Action::StopExecution { execution, reason } => {
            let reason = reason.as_deref().unwrap_or("user_stop");
            // `completed` ends an agent whose relayed turn has finished. The
            // last two say that its owner could not start or keep driving it.
            if !matches!(
                reason,
                "user_stop"
                    | "interrupt"
                    | "output_closed"
                    | "completed"
                    | "terminal_unopened"
                    | "relay_failed"
            ) {
                return Err(Error::new("invocation", "invalid execution stop reason"));
            }
            let caller = caller::Caller::peer(stream, caller::Hints::default(), false)?;
            engine.stop_execution_guarded(&execution, reason, Some(&caller))
        }
        other => engine.dispatch(other),
    }
}

fn owns_delivery(
    engine: &Engine,
    caller: &caller::Caller,
    workspace: &str,
    execution: &str,
) -> Result<bool> {
    let store = lock(&engine.store)?;
    let live = store
        .state
        .executions
        .executions
        .get(execution)
        .is_some_and(|record| {
            record.workspace_id == workspace && !record.detached && !record.phase.terminal()
        });
    if !live {
        return Ok(false);
    }
    let owners = lock(&engine.execution_owners)?;
    Ok(owners.get(execution).is_some_and(|owner| {
        owner.ready
            && caller.matches_process(owner.process.as_ref())
            && owner_channel_open(&owner.stream)
    }))
}

/// Peeking leaves any bytes for the owner watcher to handle.
fn owner_channel_open(stream: &UnixStream) -> bool {
    use nix::{
        errno::Errno,
        sys::socket::{MsgFlags, recv},
    };
    use std::os::fd::AsRawFd;
    let mut byte = [0];
    matches!(
        recv(
            stream.as_raw_fd(),
            &mut byte,
            MsgFlags::MSG_PEEK | MsgFlags::MSG_DONTWAIT,
        ),
        Err(Errno::EAGAIN | Errno::EINTR)
    )
}

/// Registers the admitting connection as `execution`'s owner before dispatch.
/// A retry of an admitted execution gets no owner: it can inspect the exact
/// result but cannot replace or revive the first owner.
fn register_owner(
    engine: &Arc<Engine>,
    stream: &UnixStream,
    execution: &str,
    handover: bool,
    terminal: bool,
) -> Result<Option<String>> {
    crate::workspaces::model::check_request_id(execution)?;
    let process = if terminal {
        caller::peer_process(stream).ok().flatten()
    } else {
        None
    };
    let store = lock(&engine.store)?;
    if store.state.executions.executions.contains_key(execution) {
        return Ok(None);
    }
    let mut owners = lock(&engine.execution_owners)?;
    if owners.contains_key(execution) {
        return Err(Error::new(
            "request_in_progress",
            "this execution request already has a foreground owner",
        ));
    }
    let token = crate::workspaces::model::id()?;
    let watched = stream.try_clone()?;
    let owned = stream.try_clone()?;
    engine.pins.pin(Pin::Owner(execution.into()))?;
    owners.insert(
        execution.into(),
        ExecutionOwner {
            token: token.clone(),
            stream: owned,
            process,
            connection: None,
            ready: false,
            handover,
        },
    );
    watch_admission(Arc::clone(engine), execution.into(), token.clone(), watched);
    Ok(Some(token))
}

/// Until its connection is adopted, a foreground client can only leave. EOF
/// during planning releases the owner, so the admission stops before any
/// service starts. Peeking leaves the connection's bytes to the runtime.
fn watch_admission(engine: Arc<Engine>, execution: String, token: String, stream: UnixStream) {
    use nix::{
        errno::Errno,
        poll::{PollFd, PollFlags, PollTimeout, poll},
        sys::socket::{MsgFlags, recv},
    };
    use std::os::fd::{AsFd, AsRawFd};
    std::thread::spawn(move || {
        loop {
            let admitting = lock(&engine.execution_owners).is_ok_and(|owners| {
                owners
                    .get(&execution)
                    .is_some_and(|owner| owner.token == token && !owner.ready)
            });
            if !admitting {
                return;
            }
            let mut descriptors = [PollFd::new(stream.as_fd(), PollFlags::POLLIN)];
            if !poll(&mut descriptors, PollTimeout::from(100u16)).is_ok_and(|ready| ready > 0) {
                continue;
            }
            let mut byte = [0u8; 1];
            match recv(
                stream.as_raw_fd(),
                &mut byte,
                MsgFlags::MSG_PEEK | MsgFlags::MSG_DONTWAIT,
            ) {
                Err(Errno::EAGAIN | Errno::EINTR) => {}
                // Unread bytes stay for the runtime; only EOF ends the wait.
                Ok(1..) => std::thread::sleep(Duration::from_millis(100)),
                Ok(0) | Err(_) => {
                    release_and_stop(&engine, &execution, &token, "client_disconnected");
                    return;
                }
            }
        }
    });
}

/// Removes `execution`'s owner if `token` still names it; true when released.
/// `close` ends the owner channel; a refused admission keeps it open so the
/// runtime can still deliver the refusal on that connection.
fn release_owner(engine: &Engine, execution: &str, token: &str, close: bool) -> bool {
    // Unpin under the owners lock: an owner registered after the removal pins
    // the execution again rather than reusing this hold.
    let owner = lock(&engine.execution_owners).ok().and_then(|mut owners| {
        let owner = owners
            .get(execution)
            .is_some_and(|owner| owner.token == token)
            .then(|| owners.remove(execution))
            .flatten();
        if owner.is_some() {
            engine.pins.unpin(&Pin::Owner(execution.into()));
        }
        owner
    });
    let Some(owner) = owner else {
        return false;
    };
    if close {
        owner.close();
    }
    true
}

fn release_and_stop(engine: &Engine, execution: &str, token: &str, reason: &str) {
    let Some(_pass) = engine.succession.enter() else {
        return;
    };
    if !release_owner(engine, execution, token, reason != "admission_failed") {
        return;
    }
    let abandoned = (reason == "client_disconnected")
        .then(|| running_agent_terminal(engine, execution))
        .flatten();
    match engine.stop_execution(execution, reason) {
        Ok(stopped) => {
            // Another stop can win the race and keep its own reason.
            if let Some((workspace, kind)) = abandoned
                && stopped["execution"]["reason"] == reason
            {
                report_abandoned(engine, &workspace, execution, &kind);
            }
        }
        Err(error) if error.code == "execution_missing" => {}
        Err(error) => eprintln!("hub manager: releasing foreground execution: {error}"),
    }
}

/// The workspace and agent kind of `execution` when it is an agent terminal
/// that nothing has stopped yet.
fn running_agent_terminal(engine: &Engine, execution: &str) -> Option<(String, String)> {
    use crate::{execution::graph::ExecutionPhase, features::agents::read};
    let store = lock(&engine.store).ok()?;
    let record = read::live_terminal(&store.state, execution).filter(|record| {
        !record.phase.terminal()
            && record.phase != ExecutionPhase::Stopping
            && !read::is_relayed_execution(&store.state, record)
    })?;
    Some((record.workspace_id.clone(), record.agent_kind.clone()?))
}

/// Leaves the reason in the task, where a later session looks: the session
/// that could have read the terminal is gone. An agent that already reported
/// `done` left nothing unfinished.
fn report_abandoned(engine: &Engine, workspace: &str, execution: &str, kind: &str) {
    use crate::features::{agents::messages, task};
    let record = || {
        let (root, state) = {
            let store = lock(&engine.store)?;
            (store.root.clone(), store.state.clone())
        };
        let document =
            task::storage::load(&root, &state, task::storage::selected(&state, workspace)?)?;
        if !messages::finished(&document, execution) {
            engine.planning_from(
                "agent_report",
                &messages::abandoned(workspace.to_owned(), execution, kind),
                crate::workspaces::model::Origin::current(),
            )?;
        }
        Ok::<_, crate::workspaces::Error>(())
    };
    if let Err(error) = record() {
        eprintln!("hub manager: recording why agent {execution} ended: {error}");
    }
}

/// An admitted foreground owner awaiting its connection. Dropped without
/// adoption, because admission failed or its reply was lost, it releases the
/// owner and stops the execution.
struct Prepared {
    engine: Arc<Engine>,
    execution: String,
    token: Option<String>,
    reason: &'static str,
}

impl Prepared {
    /// Keeps the delivered connection with its owner and watches it: EOF, an
    /// unusable channel or unsolicited data releases the execution. There is
    /// no heartbeat; silence never expires ownership.
    fn adopt(mut self, connection: Connection) {
        let Some(token) = self.token.take() else {
            return;
        };
        let reader = connection.stream().try_clone();
        let adopted = lock(&self.engine.execution_owners).is_ok_and(|mut owners| {
            match owners.get_mut(&self.execution) {
                Some(owner) if owner.token == token => {
                    owner.connection = Some(connection);
                    owner.ready = true;
                    true
                }
                // The execution finished first and closed its owner.
                _ => false,
            }
        });
        let reader = match reader {
            Ok(reader) if adopted => reader,
            _ => {
                release_and_stop(&self.engine, &self.execution, &token, "client_disconnected");
                return;
            }
        };
        watch_owner(
            Arc::clone(&self.engine),
            std::mem::take(&mut self.execution),
            token,
            reader,
        );
    }
}

/// Peek only: no watcher consumes bytes which a successor must observe. The
/// release itself enters the runtime gate, so fencing disarms every old watcher.
fn watch_owner(engine: Arc<Engine>, execution: String, token: String, stream: UnixStream) {
    use nix::{
        errno::Errno,
        poll::{PollFd, PollFlags, PollTimeout, poll},
    };
    use std::os::fd::AsFd;
    std::thread::spawn(move || {
        loop {
            if engine.succession.retired()
                || !lock(&engine.execution_owners).is_ok_and(|owners| {
                    owners
                        .get(&execution)
                        .is_some_and(|owner| owner.token == token)
                })
            {
                return;
            }
            let mut descriptors = [PollFd::new(stream.as_fd(), PollFlags::POLLIN)];
            match poll(&mut descriptors, PollTimeout::from(100u16)) {
                Ok(0) | Err(Errno::EINTR) => continue,
                _ => {}
            }
            if !owner_channel_open(&stream) {
                release_and_stop(&engine, &execution, &token, "client_disconnected");
                return;
            }
        }
    });
}

impl Engine {
    /// Check the socket before a batch admission mutates the store. The
    /// asynchronous owner watcher may not have removed a disconnected peer yet.
    pub(crate) fn batch_owner_open(&self, execution: &str) -> Result<bool> {
        Ok(lock(&self.execution_owners)?
            .get(execution)
            .is_some_and(|owner| owner_channel_open(&owner.stream)))
    }

    pub(crate) fn restore_foreground(
        self: &Arc<Self>,
        copies: Vec<(crate::workspaces::manager::handover::OwnerEntry, UnixStream)>,
    ) -> Result<()> {
        let mut watched = Vec::new();
        {
            let mut owners = lock(&self.execution_owners)?;
            if !owners.is_empty() {
                return Err(Error::new(
                    "handover_state",
                    "foreground owners have already been restored",
                ));
            }
            for (entry, stream) in copies {
                let reader = stream.try_clone()?;
                self.pins.pin(Pin::Owner(entry.execution.clone()))?;
                owners.insert(
                    entry.execution.clone(),
                    ExecutionOwner {
                        token: entry.token.clone(),
                        stream,
                        process: entry.process.clone(),
                        connection: None,
                        ready: true,
                        handover: true,
                    },
                );
                watched.push((entry, reader));
            }
        }
        for (entry, reader) in watched {
            watch_owner(Arc::clone(self), entry.execution, entry.token, reader);
        }
        Ok(())
    }

    pub(crate) fn retire_foreground(&self) -> Result<()> {
        if !self.succession.retired() {
            return Err(Error::new(
                "handover_state",
                "owner watchers are not fenced",
            ));
        }
        let owners = std::mem::take(&mut *lock(&self.execution_owners)?);
        for (execution, owner) in owners {
            // Drop references and runtime guards; shutdown would also close the
            // successor's copy and incorrectly cancel the surviving caller.
            drop(owner);
            self.pins.unpin(&Pin::Owner(execution));
        }
        Ok(())
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            release_and_stop(&self.engine, &self.execution, &token, self.reason);
        }
    }
}

fn options() -> server::Options {
    server::Options {
        workers: 8,
        capacity: 24,
        control_workers: 1,
        control_capacity: 9,
        // Every live owner can hold a runtime instance. Handshakes and
        // connections settling after their instance exits also need space.
        connection_capacity: 2 * crate::execution::graph::MAX_INSTANCES,
        ..server::Options::default()
    }
}

pub(super) fn serve(root: &Path) -> Result<()> {
    serve_with_grace(root, EMPTY_GRACE)
}

/// Acquires the project's lease, replays state under it and serves until the
/// exit policy, a retirement or a drain closes admission and all work settles.
/// A helper that loses the lease to another owner exits successfully.
fn serve_with_grace(root: &Path, grace: Duration) -> Result<()> {
    let root = storage::prepare(root)?;
    let runtime = runtime_root(&root)?;
    runtime.prepare().map_err(|error| runtime_error(&error))?;
    let mut bootstrap =
        crate::workspaces::manager::handover::succession::bootstrap(&root, &runtime)?;
    let deadline = std::time::Instant::now() + super::PROVIDER_ADMISSION;
    loop {
        let lease = {
            let _traced = crate::interface::trace::span("manager.lease");
            Lease::acquire(
                &runtime,
                bootstrap.as_ref().map_or(LEASE_WAIT, |boot| {
                    boot.deadline
                        .saturating_duration_since(std::time::Instant::now())
                }),
            )
        };
        let lease = match lease {
            Ok(lease) => Arc::new(lease),
            Err(RuntimeError::AlreadyRunning) => return Ok(()),
            Err(error) => return Err(runtime_error(&error)),
        };
        let identity = match &bootstrap {
            Some(boot) => boot.identity.clone(),
            None => identity()?,
        };
        #[cfg(target_os = "macos")]
        crate::execution::process::ownership::acquired(&lease, &runtime, "project_manager")?;
        let admission = Admission::new();
        let engine = if let Some(boot) = bootstrap.take() {
            crate::workspaces::manager::handover::checkpoint::wait(
                &root,
                &boot.attempt,
                "lease_acquired",
                boot.deadline,
            );
            crate::workspaces::manager::handover::succession::adopt(
                &root,
                &lease,
                boot,
                admission.clone(),
            )?
        } else {
            match Engine::open_manager(&root, &lease, identity.manager_id.clone(), admission) {
                Ok(engine) => Arc::new(engine),
                Err(error) if error.code == "handover_pending" => {
                    drop(lease);
                    if super::await_successor(error, &runtime, deadline)? {
                        return Ok(());
                    }
                    continue;
                }
                Err(error) => return Err(error),
            }
        };
        return serve_engine(lease, identity, &engine, grace);
    }
}

fn identity() -> Result<Identity> {
    // The state-binding capability is added after the engine opens its state.
    Identity::new(env!("CARGO_PKG_VERSION").into(), VERSION, Vec::new())
        .map_err(|error| runtime_error(&error))
}

fn serve_engine(
    lease: Arc<Lease>,
    mut identity: Identity,
    engine: &Arc<Engine>,
    grace: Duration,
) -> Result<()> {
    #[cfg(debug_assertions)]
    let fixture = fixture_owner::open()?;
    let state_capability = engine.state_binding.capability();
    identity.capabilities.push(state_capability.clone());
    identity.capabilities.push(super::OWNER_HANDOVER.into());
    identity.capabilities.push(super::EXACT_WORKSPACE.into());
    identity.capabilities.push(super::WORKSPACE_RUNTIME.into());
    identity
        .capabilities
        .push(super::COMPOSE_REPLACEMENT.into());
    identity.capabilities.push(super::SAVED_LOG_TAIL.into());
    identity.capabilities.push(super::PROCESS_RESTART.into());
    identity
        .capabilities
        .push(super::PROCESS_LIST_RUNNING.into());
    identity
        .capabilities
        .push(super::AGENT_TERMINAL_KIND.into());
    identity.capabilities.push(super::EXEC_CWD.into());
    identity.capabilities.push(super::MEMBER_RECREATE.into());
    identity.capabilities.push(super::REMOVAL_INVENTORY.into());
    identity
        .capabilities
        .push(super::CODEX_HOOK_APPROVAL.into());
    identity
        .capabilities
        .push(super::TASK_OPTIONAL_REVISION.into());
    identity
        .capabilities
        .push(super::WORKSPACE_LIST_OPTIONS.into());
    identity
        .capabilities
        .push(super::CHECKOUT_HOOK_APPROVAL.into());
    #[cfg(debug_assertions)]
    if fixture.is_some() && fixture_owner::legacy_process_list() {
        identity
            .capabilities
            .retain(|capability| capability != super::PROCESS_LIST_RUNNING);
    }
    #[cfg(target_os = "macos")]
    identity
        .capabilities
        .push(crate::workspaces::manager::handover::succession::CAPABILITY.into());
    #[cfg(target_os = "macos")]
    identity
        .capabilities
        .push(crate::workspaces::manager::handover::succession::UPGRADE_CAPABILITY.into());
    {
        let _traced = crate::interface::trace::span("manager.reconcile");
        engine.start_gateway()?;
        engine.resume_closures()?;
        // Bounded so a launching client still reaches the manager in time.
        engine.settle_interrupted_within(Duration::from_secs(3));
    }
    let observer = Arc::clone(engine);
    let state_root = lock(&engine.store)?.root.clone();
    let policy = Grace {
        period: grace,
        deadline: Arc::clone(&engine.idle_deadline),
        observe: move || observer.record_lifecycle(),
        state: state_root.clone(),
        opened: storage::identity(&state_root)?,
    };
    // Hold the lease through the final lifecycle write, so no successor can
    // take the profile while this incarnation still writes to it.
    let _held_lease = Arc::clone(&lease);
    let manager = Arc::new(Manager {
        engine: Arc::clone(engine),
        state_capability,
    });
    let serve = || {
        #[cfg(target_os = "macos")]
        let installation = crate::workspaces::manager::handover::installation::watch(engine);
        let outcome = server::serve(
            lease,
            identity,
            engine.pins.admission().clone(),
            Arc::clone(&manager),
            &policy,
            options(),
        );
        engine.stopping.store(true, Ordering::SeqCst);
        #[cfg(target_os = "macos")]
        if let Some(installation) = installation {
            installation.thread().unpark();
            let _ = installation.join();
        }
        if let Err(error) = engine.gateway.close() {
            eprintln!("hub manager: closing the gateway: {error}");
        }
        engine.record_lifecycle();
        outcome.map_err(|error| runtime_error(&error))
    };
    #[cfg(debug_assertions)]
    let serve = || fixture_owner::serve(fixture, &manager, serve);
    serve()
}

#[cfg(test)]
mod tests;
