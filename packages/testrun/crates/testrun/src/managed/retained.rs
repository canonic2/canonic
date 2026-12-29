//! Separate owners retain device actors, browser drivers, and program runtimes.
//! Only the named coordinator may dispatch against a retained session.
use super::{
    RELEASE,
    handover::{Authority, Coordinator, Installation, Process},
    host, wire,
};
use crate::error::{Error, Result};
use canonic_supervisor_kit::{
    Error as TransportError,
    client::{self, Options},
    core::{Admission, ControlRole, Explicit},
    endpoint::{self, Lease, Root},
    launch::Spawn,
    net::Stream,
    protocol::{Control, Identity, ProductError, Reply, Request},
    server::{self, Context, Handler},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

mod browser;
mod device;

pub(super) const PROTOCOL: u32 = 1;
const CAPABILITY: &str = "testrun_program_owner_v1";
const PROBE: Duration = Duration::from_secs(1);
const LOG: &str = "owner.log";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Owner {
    pub(super) generation: Uuid,
    pub(super) target: String,
    process: Process,
    instance: String,
    build: String,
}

#[derive(Clone)]
pub(super) struct Route {
    root: PathBuf,
    coordinator: Coordinator,
    owner: Owner,
}

impl Route {
    pub(super) async fn call(&self, name: &str, args: Value) -> Result<Value> {
        let route = self.clone();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || route.call_now(&name, args))
            .await
            .map_err(|_| unavailable())?
    }

    pub(super) fn call_now(&self, name: &str, args: Value) -> Result<Value> {
        self.owner.call(&self.root, &self.coordinator, name, args)
    }
}

pub(super) fn program_target(target: &str) -> bool {
    target
        .split_once(':')
        .is_some_and(|(kind, _)| matches!(kind, "command" | "terminal" | "mcp"))
}

fn endpoint(root: &Path, generation: Uuid) -> Result<Root> {
    host::root(&root.join("o").join(generation.simple().to_string()))
}

pub(super) fn supported(root: &Path) -> bool {
    endpoint(root, Uuid::nil()).is_ok()
}

fn reply(reply: Reply) -> Result<Value> {
    match reply.code {
        None => Ok(reply.data),
        Some(canonic_supervisor_kit::protocol::Code::Product) => Err(wire::error(&reply.data)),
        Some(_) => Err(unavailable()),
    }
}

fn unavailable() -> Error {
    Error::new(
        "OWNER_UNAVAILABLE",
        "The retained target owner cannot be verified; inspect the target status",
    )
}

fn stream_process(stream: &Stream) -> canonic_supervisor_kit::Result<Process> {
    Process::observe(endpoint::peer_pid(stream)?).ok_or(TransportError::Peer)
}

fn verify_peer(stream: &Stream, expected: &Process) -> canonic_supervisor_kit::Result<()> {
    if stream_process(stream)? != *expected {
        return Err(TransportError::Peer);
    }
    Ok(())
}

impl Owner {
    fn observe(route: &Root, generation: Uuid, target: String, process: Process) -> Result<Self> {
        let options = Options::default();
        let deadline = Instant::now() + options.readiness;
        let request = Control {
            control_version: 1,
            request_id: Uuid::new_v4().to_string(),
            action: "identity".into(),
            manager_id: None,
            requires: vec![CAPABILITY.into()],
            arguments: Value::Null,
        };
        let identity = loop {
            if Instant::now() >= deadline || !process.live() {
                return Err(unavailable());
            }
            match client::control_before_verified(route, &request, &options, deadline, |stream| {
                verify_peer(stream, &process)
            }) {
                Ok(response) => {
                    break serde_json::from_value::<Identity>(reply(response)?)
                        .map_err(|_| unavailable())?;
                }
                Err(
                    TransportError::Absent
                    | TransportError::Starting
                    | TransportError::Capacity
                    | TransportError::OutcomeUnknown(_),
                ) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(remaining.min(Duration::from_millis(20)));
                }
                Err(_) => return Err(unavailable()),
            }
        };
        identity
            .require(PROTOCOL, &[CAPABILITY.into()])
            .map_err(|_| unavailable())?;
        Ok(Self {
            generation,
            target,
            process,
            instance: identity.manager_id,
            build: identity.build,
        })
    }

    pub(super) fn verify(&self, root: &Path, deadline: Instant) -> Result<()> {
        if self.status(root, deadline)?["settled"] != true {
            return Err(unavailable());
        }
        Ok(())
    }

    pub(super) fn verify_identity(&self, root: &Path, deadline: Instant) -> Result<()> {
        self.status(root, deadline).map(|_| ())
    }

    fn status(&self, root: &Path, deadline: Instant) -> Result<Value> {
        let timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(PROBE);
        if timeout.is_zero() {
            return Err(unavailable());
        }
        let status = self.control(root, "retained_status", json!(null), timeout, deadline)?;
        if status["owner"] != json!(self) {
            return Err(unavailable());
        }
        Ok(status)
    }

    /// Send one owner control after checking the endpoint's peer process.
    fn control(
        &self,
        root: &Path,
        action: &str,
        arguments: Value,
        timeout: Duration,
        deadline: Instant,
    ) -> Result<Value> {
        let route = endpoint(root, self.generation)?;
        let response = client::control_before_verified(
            &route,
            &Control {
                control_version: 1,
                request_id: Uuid::new_v4().to_string(),
                action: action.into(),
                manager_id: Some(self.instance.clone()),
                requires: vec![CAPABILITY.into()],
                arguments,
            },
            &Options {
                io: timeout,
                ..Options::default()
            },
            deadline,
            |stream| verify_peer(stream, &self.process),
        )
        .map_err(|_| unavailable())?;
        reply(response)
    }

    fn call(
        &self,
        root: &Path,
        coordinator: &Coordinator,
        name: &str,
        args: Value,
    ) -> Result<Value> {
        let route = endpoint(root, self.generation)?;
        let request = Request {
            protocol: PROTOCOL,
            request_id: Uuid::new_v4().to_string(),
            requires: vec![CAPABILITY.into()],
            payload: json!({"owner":self.instance,"coordinator":coordinator.incarnation,"name":name,"args":args}),
        };
        let options = Options {
            frame_limit: wire::MAX_REQUEST_FRAME,
            ..Options::default()
        };
        // A product operation can have a longer budget than the transport
        // handshake. Keep the coordinator's work obligation until it settles.
        let inspection = matches!(name, "browser_snapshot" | "browser_has_operation");
        let result = client::submit_verified(&route, &request, &options, |stream| {
            verify_peer(stream, &self.process)
        })
        .and_then(|admitted| admitted.result_with_timeout(inspection.then_some(options.io)));
        match result {
            Ok(value) => reply(value),
            Err(TransportError::OutcomeUnknown(_)) => {
                let request_id = json!(request.request_id);
                Err(if self.exited() {
                    host::outcome_lost_to_exit(&request_id, &route.path().join(LOG))
                } else {
                    host::outcome_unknown(&request_id)
                })
            }
            Err(TransportError::Peer) => Err(unavailable()),
            Err(error) => Err(host::failure(&error)),
        }
    }

    /// Whether this owner's process is gone. Its connections close moments
    /// before it is, so a just-lost reply waits briefly for the exit.
    fn exited(&self) -> bool {
        let deadline = Instant::now() + Duration::from_millis(200);
        while self.process.live() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    fn maintain(&self, root: &Path, coordinator: &Coordinator, draining: bool) -> Result<Value> {
        let timeout = Duration::from_millis(200);
        self.control(
            root,
            "maintain",
            json!({"coordinator":coordinator.incarnation,"draining":draining}),
            timeout,
            Instant::now() + timeout,
        )
    }
}

pub(super) struct Resources {
    root: PathBuf,
    coordinator: Coordinator,
    image: Arc<Installation>,
    owners: Mutex<BTreeMap<String, Owner>>,
    connecting: Mutex<usize>,
    maintaining: Mutex<()>,
}

fn forget_owner(owners: &mut BTreeMap<String, Owner>, expected: &Owner) {
    // A cleanup pass may finish after this target has acquired a new owner.
    if owners.get(&expected.target) == Some(expected) {
        owners.remove(&expected.target);
    }
}

impl Resources {
    pub(super) fn new(
        root: &Path,
        coordinator: Coordinator,
        image: Arc<Installation>,
        owners: Vec<Owner>,
    ) -> Self {
        Self {
            root: root.to_owned(),
            coordinator,
            image,
            owners: Mutex::new(
                owners
                    .into_iter()
                    .map(|owner| (owner.target.clone(), owner))
                    .collect(),
            ),
            connecting: Mutex::new(0),
            maintaining: Mutex::new(()),
        }
    }

    fn owners(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Owner>> {
        self.owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn inventory(&self) -> Vec<Owner> {
        self.owners().values().cloned().collect()
    }

    pub(super) fn active(&self) -> bool {
        !self.owners().is_empty()
    }

    pub(super) fn device_running(&self, epoch: &str) -> bool {
        let Ok(generation) = Uuid::parse_str(epoch) else {
            return false;
        };
        self.owners().values().any(|owner| {
            owner.generation == generation && !program_target(&owner.target) && owner.process.live()
        })
    }

    /// The output of the process that owns this device epoch.
    pub(super) fn device_log(&self, epoch: &str) -> Option<PathBuf> {
        let route = endpoint(&self.root, Uuid::parse_str(epoch).ok()?).ok()?;
        Some(route.path().join(LOG))
    }

    pub(super) fn device_route(&self, connection: &super::Connection) -> Option<Route> {
        let generation = Uuid::parse_str(&connection.epoch).ok()?;
        self.route(&connection.target)
            .filter(|route| route.owner.generation == generation)
    }

    pub(super) fn route(&self, target: &str) -> Option<Route> {
        let owner = self.owners().get(target)?.clone();
        Some(Route {
            root: self.root.clone(),
            coordinator: self.coordinator.clone(),
            owner,
        })
    }

    pub(super) fn forget(&self, target: &str) {
        self.owners().remove(target);
    }

    pub(super) fn start_browser(&self, generation: Uuid, args: Value) -> Result<Value> {
        let target = crate::browser::runtime::target(generation);
        let owner = self.launch(generation, target, "managed-browser")?;
        owner.call(&self.root, &self.coordinator, "browser_start", args)
    }

    pub(super) fn start_device(&self, connection: &super::Connection) -> Result<()> {
        let generation = Uuid::parse_str(&connection.epoch).map_err(|_| unavailable())?;
        let owner = self.launch(generation, connection.target.clone(), "managed-device")?;
        owner.call(
            &self.root,
            &self.coordinator,
            "device_start",
            json!(connection),
        )?;
        Ok(())
    }

    pub(super) fn call(&self, name: &str, args: Value) -> Result<Value> {
        if name == "program_connect" {
            return self.connect(args);
        }
        let target = args["targetId"].as_str().unwrap_or_default();
        let owner = self.owners().get(target).cloned();
        let Some(owner) = owner else {
            return if name == "program_disconnect" {
                Ok(json!({"targetId":target,"state":"closed","closed":true}))
            } else {
                Err(super::service::not_connected(Some(target)))
            };
        };
        let result = owner.call(&self.root, &self.coordinator, name, args);
        if name == "program_disconnect"
            && result.as_ref().is_ok_and(|result| result["closed"] == true)
        {
            forget_owner(&mut self.owners(), &owner);
        }
        result
    }

    fn connect(&self, args: Value) -> Result<Value> {
        let kind = args["kind"]
            .as_str()
            .filter(|kind| matches!(*kind, "command" | "terminal" | "mcp"))
            .ok_or_else(|| Error::invalid("Unknown program kind"))?;
        let generation = Uuid::new_v4();
        let target = format!("{kind}:{generation}");
        let mut connecting = self
            .connecting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let connected = self
            .owners()
            .keys()
            .filter(|target| program_target(target))
            .count();
        if *connecting + connected >= crate::program::MAX_SESSIONS {
            return Err(Error::new(
                "TARGET_LIMIT",
                "Disconnect a program before connecting another",
            ));
        }
        *connecting += 1;
        drop(connecting);
        let result = self
            .launch(generation, target.clone(), "managed-program")
            .and_then(|owner| owner.call(&self.root, &self.coordinator, "program_connect", args));
        *self
            .connecting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) -= 1;
        result.map_err(|mut error| {
            let mut details = error.details.take().unwrap_or_else(|| json!({}));
            if let Some(details) = details.as_object_mut() {
                details.insert("targetId".into(), json!(target));
            }
            error.details = Some(details);
            error
        })
    }

    fn launch(&self, generation: Uuid, target: String, command: &str) -> Result<Owner> {
        let route = endpoint(&self.root, generation)?;
        route.prepare().map_err(|error| host::failure(&error))?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(route.path().join(LOG))
            .map_err(|_| unavailable())?;
        let spawn = Spawn {
            args: vec![
                command.into(),
                "--root".into(),
                self.root.clone().into_os_string(),
                "--generation".into(),
                generation.to_string().into(),
                "--target-id".into(),
                target.clone().into(),
            ],
            environment: std::env::vars_os()
                .filter(|(name, _)| name != "TESTRUN_DATA_ROOT")
                .chain(std::iter::once((
                    "TESTRUN_DATA_ROOT".into(),
                    self.root.clone().into_os_string(),
                )))
                .collect(),
            log,
            directory: route.path().to_owned(),
        };
        self.image.revalidate()?;
        let mut child = spawn
            .start_detached_from(&self.image.executable)
            .map_err(|error| host::failure(&error))?;
        // Retain the unreaped child while binding its PID, birth and identity
        // reply to the same control connection. A ready listener alone is not
        // proof that this launch produced it.
        let observed = (|| {
            let process = Process::observe(child.id()).ok_or_else(unavailable)?;
            let owner = Owner::observe(&route, generation, target.clone(), process)?;
            self.image.revalidate()?;
            if owner.build != self.coordinator.build {
                return Err(unavailable());
            }
            Ok(owner)
        })();
        if observed.is_err() {
            let _ = child.kill();
        }
        std::thread::spawn(move || child.wait());
        let owner = observed?;
        // Keep the exact owner when dispatch might have happened. Its status
        // can settle the outcome without reissuing connect.
        self.owners().insert(target, owner.clone());
        Ok(owner)
    }

    pub(super) fn maintain(&self, draining: bool) {
        let _maintenance = if draining {
            self.maintaining
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        } else {
            let Ok(maintenance) = self.maintaining.try_lock() else {
                return;
            };
            maintenance
        };
        if !draining
            && *self
                .connecting
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                != 0
        {
            return;
        }
        for owner in self.inventory() {
            if !owner.process.live()
                || (program_target(&owner.target)
                    && owner
                        .maintain(&self.root, &self.coordinator, draining)
                        .is_ok_and(|result| result["closed"] == true))
            {
                forget_owner(&mut self.owners(), &owner);
            }
        }
    }

    pub(super) fn terminate(&self) {
        for owner in self.inventory() {
            let _ = owner.maintain(&self.root, &self.coordinator, true);
        }
    }
}

struct Worker {
    root: PathBuf,
    owner: Owner,
    authority: Mutex<Coordinator>,
    gate: Admission,
    started: AtomicBool,
    resource: Resource,
    runtime: tokio::runtime::Handle,
}

enum Resource {
    Program(crate::program::Owners),
    Device(device::Device),
    Browser(browser::Browser),
}

impl Resource {
    fn active(&self) -> bool {
        match self {
            Self::Program(owner) => owner.active(),
            Self::Device(owner) => owner.active(),
            Self::Browser(owner) => owner.active(),
        }
    }

    fn settled(&self) -> bool {
        match self {
            // An exited program can still have a connected transcript. The
            // worker gate separately proves there is no active request.
            Self::Program(owner) => owner.active(),
            Self::Device(owner) => owner.settled(),
            Self::Browser(owner) => owner.settled(),
        }
    }

    async fn close(&self) {
        match self {
            Self::Program(owner) => owner.close_all().await,
            Self::Device(owner) => owner.close().await,
            Self::Browser(owner) => owner.close().await,
        }
    }
}

impl Worker {
    fn authorize(
        &self,
        instance: &Value,
        incarnation: &Value,
        context: &Context<'_>,
    ) -> Result<()> {
        let record = Authority::read(&self.root)?.ok_or_else(unavailable)?;
        let mut current = self
            .authority
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if record.pending().is_some()
            || instance != &self.owner.instance
            || incarnation != &record.coordinator.incarnation
        {
            return Err(unavailable());
        }
        verify_peer(context.stream, &record.coordinator.process).map_err(|_| unavailable())?;
        if *current != record.coordinator && !transfer_to(&record, &self.owner) {
            return Err(unavailable());
        }
        // The control socket is owned by the coordinator's kernel lease.
        let manager =
            endpoint::connect(&host::root(&self.root)?, true, PROBE).map_err(|_| unavailable())?;
        verify_peer(&manager, &record.coordinator.process).map_err(|_| unavailable())?;
        *current = record.coordinator;
        Ok(())
    }

    fn dispatch(&self, request: &Request, context: &Context<'_>) -> Result<Value> {
        self.authorize(
            &request.payload["owner"],
            &request.payload["coordinator"],
            context,
        )?;
        let args = request.payload["args"].clone();
        self.runtime.block_on(async {
            let name = request.payload["name"].as_str().unwrap_or_default();
            let program = match &self.resource {
                Resource::Device(device) => {
                    let result = device.call(&self.root, &self.owner, name, args).await;
                    if name == "device_start" && result.is_ok() {
                        self.started.store(true, Ordering::Release);
                    }
                    return result;
                }
                Resource::Browser(browser) => {
                    let result = browser.call(&self.root, &self.owner, name, args).await;
                    if name == "browser_start" && result.is_ok() {
                        self.started.store(true, Ordering::Release);
                    }
                    return result;
                }
                Resource::Program(program) => program,
            };
            match name {
                "program_connect" => {
                    if self.owner.target.split_once(':').map(|(kind, _)| kind)
                        != args["kind"].as_str()
                        || self.started.swap(true, Ordering::AcqRel)
                    {
                        return Err(unavailable());
                    }
                    program.connect_owned(args, self.owner.generation).await
                }
                name if crate::program::handles(name) && args["targetId"] == self.owner.target => {
                    let result = program.call(name, args).await;
                    if !program.active() {
                        let _ = self.gate.drain();
                    }
                    result
                }
                _ => Err(unavailable()),
            }
        })
    }
}

impl Handler for Worker {
    fn lifecycle_controls(&self) -> bool {
        false
    }

    fn call(
        &self,
        request: &Request,
        context: &Context<'_>,
    ) -> std::result::Result<Value, ProductError> {
        self.dispatch(request, context)
            .map_err(|error| ProductError(json!(error)))
    }

    fn extensions(&self) -> &[&str] {
        &["retained_status", "maintain"]
    }

    fn control_role(&self, request: &Control) -> ControlRole {
        if request.action == "maintain" {
            ControlRole::Cleanup
        } else {
            ControlRole::Inspection
        }
    }

    fn control(
        &self,
        request: &Control,
        context: &Context<'_>,
    ) -> std::result::Result<Value, ProductError> {
        if request.action == "retained_status" {
            return Ok(
                json!({"owner":self.owner,"settled":self.gate.snapshot().work == 0 && self.resource.settled()}),
            );
        }
        self.authorize(
            &json!(request.manager_id),
            &request.arguments["coordinator"],
            context,
        )
        .map_err(|error| ProductError(json!(error)))?;
        let draining = request.arguments["draining"] == true;
        if let Resource::Program(program) = &self.resource {
            self.runtime.block_on(program.close_idle(draining));
        } else if draining {
            self.runtime.block_on(self.resource.close());
        }
        let closed = !self.resource.active()
            && (draining || self.started.load(Ordering::Acquire) && self.gate.snapshot().work == 1);
        if closed {
            let _ = self.gate.drain();
        }
        Ok(json!({"closed":closed}))
    }
}

pub(crate) async fn serve(root: &Path, generation: Uuid, target: String) -> Result<Value> {
    let _image = Installation::current()?.ok_or_else(unavailable)?;
    let route = endpoint(root, generation)?;
    let lease = Lease::acquire(&route, Duration::ZERO).map_err(|error| host::failure(&error))?;
    let identity = Identity::new(RELEASE.into(), PROTOCOL, vec![CAPABILITY.into()])
        .map_err(|error| host::failure(&error))?;
    let authority = Authority::read(root)?
        .filter(|record| record.pending().is_none())
        .ok_or_else(unavailable)?;
    let gate = Admission::new();
    let resource = if program_target(&target) {
        Resource::Program(crate::program::Owners::default())
    } else if target.starts_with(crate::browser::runtime::TARGET_PREFIX) {
        Resource::Browser(browser::Browser::new(generation))
    } else {
        Resource::Device(device::Device::new())
    };
    let worker = Arc::new(Worker {
        root: root.to_owned(),
        owner: Owner {
            generation,
            target,
            process: Process::current()?,
            instance: identity.manager_id.clone(),
            build: RELEASE.into(),
        },
        authority: Mutex::new(authority.coordinator),
        gate: gate.clone(),
        started: AtomicBool::new(false),
        resource,
        runtime: tokio::runtime::Handle::current(),
    });
    let service = worker.clone();
    let serving = tokio::task::spawn_blocking(move || {
        server::serve_with_request_limit(
            lease,
            identity,
            gate,
            service,
            &Explicit,
            server::Options {
                workers: 8,
                capacity: 16,
                frame_limit: wire::MAX_REPLY_FRAME,
                ..server::Options::default()
            },
            wire::MAX_REQUEST_FRAME,
        )
    });
    tokio::pin!(serving);
    tokio::select! {
        result = &mut serving => { result.map_err(|_| unavailable())?.map_err(|error| host::failure(&error))?; }
        () = watch(&worker) => {
            let _ = worker.gate.drain();
            serving.await.map_err(|_| unavailable())?.map_err(|error| host::failure(&error))?;
        }
    }
    worker.resource.close().await;
    Ok(json!({"closed":true}))
}

async fn watch(worker: &Worker) {
    let mut lost = None;
    let opened = Instant::now();
    loop {
        {
            let mut current = worker
                .authority
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let authority = Authority::read(&worker.root).ok().flatten();
            let live = authority.is_some_and(|record| {
                if transfer_to(&record, &worker.owner)
                    && let Some(transfer) = record.transfer.as_ref()
                {
                    *current = transfer.successor.clone();
                    return true;
                }
                record.pending().is_none()
                    && record.coordinator == *current
                    && current.process.live()
            });
            if live {
                lost = None;
            } else if lost.get_or_insert_with(Instant::now).elapsed() >= super::handover::BUDGET {
                return;
            }
        }
        if (worker.started.load(Ordering::Acquire) || opened.elapsed() >= super::handover::BUDGET)
            && !worker.resource.active()
            && worker.gate.snapshot().work == 0
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn transfer_to(record: &Authority, owner: &Owner) -> bool {
    record
        .transfer
        .as_ref()
        .is_some_and(|transfer| transfer.owners.contains(owner) && transfer.eligible())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, process::Command};

    #[test]
    fn startup_refuses_an_unrelated_listener_before_sending_identity_probe() {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let root = host::root(&directory.path().join("owner")).unwrap();
        let lease = Lease::acquire(&root, Duration::ZERO).unwrap();
        let unrelated = lease.bind(true).unwrap();
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let observed = Process::observe(child.id())
            .map(|process| Owner::observe(&root, Uuid::new_v4(), "android:Acme".into(), process));
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(observed.unwrap().unwrap_err().code, "OWNER_UNAVAILABLE");
        let (mut connection, _) = unrelated.listener().accept().unwrap();
        connection.set_nonblocking(false).unwrap();
        assert_eq!(connection.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn cleanup_preserves_the_replacement_for_the_same_device() {
        let old = Owner {
            generation: Uuid::new_v4(),
            target: "android:Acme".into(),
            process: Process::current().unwrap(),
            instance: "old".into(),
            build: RELEASE.into(),
        };
        let replacement = Owner {
            generation: Uuid::new_v4(),
            instance: "new".into(),
            ..old.clone()
        };
        let mut owners = BTreeMap::from([(old.target.clone(), replacement.clone())]);
        forget_owner(&mut owners, &old);
        assert_eq!(owners.get(&old.target), Some(&replacement));
        forget_owner(&mut owners, &replacement);
        assert!(owners.is_empty());
    }
}
