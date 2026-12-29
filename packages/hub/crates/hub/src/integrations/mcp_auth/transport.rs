//! One retained HTTP/TLS owner, with epoch-bound control and a native owner channel.
#[cfg(test)]
mod tests;

use super::{
    access::{Access, Peer},
    home::{Home, Overrides},
    http,
    passthrough::Passthrough,
    private_state,
};
use anyhow::{Context, Result, ensure};
use canonic_supervisor_kit::{
    client,
    connection::Handoff,
    core::{Admission, ControlRole, Explicit, Quiescence},
    endpoint::{Lease, Root},
    net,
    protocol::{Control, Identity, ProductError, Request},
    server::{self, Handler},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::Read,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

pub(super) const CAP: &str = "hub-auth-transport-v1";
pub(super) const WINDOW: Duration = Duration::from_secs(35);
pub(super) fn fingerprint() -> &'static str {
    env!("HUB_AUTH_TRANSPORT_FINGERPRINT")
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub(super) identity: Identity,
    pub(super) nonce: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Destination {
    pub(super) owner: String,
    pub(super) nonce: String,
}
impl Destination {
    fn peer(&self, home: &Home) -> Result<Peer> {
        Ok(Peer {
            root: super::manager::root(home, false)?,
            owner: self.owner.clone(),
            nonce: self.nonce.clone(),
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bootstrap {
    receipt: Receipt,
    destination: Destination,
    port: u16,
    fingerprint: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Status,
    Prepare {
        attempt: String,
        successor: String,
        remaining_ms: u64,
    },
    Fence {
        attempt: String,
    },
    Abort {
        attempt: String,
    },
    Adopt {
        attempt: String,
        destination: Destination,
    },
    PauseIdle,
    Resume,
    Stop,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    owner: String,
    nonce: String,
    operation: Operation,
}

struct Owner(net::Stream);
impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}

#[derive(Clone)]
pub(super) struct Client {
    home: Home,
    pub(super) receipt: Receipt,
    pub(super) owner: String,
    channel: Arc<Owner>,
}
fn root(home: &Home) -> Result<Root> {
    Ok(Root::explicit(home.run().join("t"))?)
}
fn options() -> client::Options {
    client::Options {
        io: Duration::from_secs(2),
        readiness: Duration::from_secs(5),
        ..client::Options::default()
    }
}

/// A helper can inspect the retained listener while a live, named activation
/// holds exclusion. This does not attach, adopt, start or renew anything.
/// If the record is unreadable, the helper can still attach normally or
/// attempt cold startup.
pub(super) fn committed_port(
    home: &Home,
    until: Instant,
    workspace: bool,
    catalog: bool,
) -> Result<Option<u16>> {
    let Ok(Some(record)) = super::handover::read(home) else {
        return Ok(None);
    };
    if record.phase != super::handover::Phase::Committed
        || super::record::now() > record.expires
        || !(super::manager::root(home, false)?.leased()?
            || Root::explicit(home.run().join("c"))?.leased()?)
    {
        return Ok(None);
    }
    for owner in [&record.source, &record.successor.manager_id] {
        let io =
            Duration::from_millis(200).min(until.saturating_duration_since(Instant::now()) / 8);
        if io.is_zero() {
            return Ok(None);
        }
        let request = Control {
            control_version: 1,
            request_id: id()?,
            requires: vec![CAP.into()],
            manager_id: Some(record.transport.identity.manager_id.clone()),
            action: "auth_transport".into(),
            arguments: serde_json::to_value(Envelope {
                owner: owner.clone(),
                nonce: record.transport.nonce.clone(),
                operation: Operation::Status,
            })?,
        };
        if let Ok(reply) =
            client::control(&root(home)?, &request, &client::Options { io, ..options() })
            && reply.code.is_none()
            && reply.manager_id == record.transport.identity.manager_id
            && reply.data["owner"] == *owner
        {
            if workspace {
                super::commands::require_workspace_support(&reply.data, catalog)?;
            }
            return Ok(reply.data["port"]
                .as_u64()
                .and_then(|port| u16::try_from(port).ok()));
        }
    }
    Ok(None)
}
fn id() -> Result<String> {
    super::sessions::grants_token()
        .map(|t| t.to_string())
        .map_err(|_| anyhow::anyhow!("No auth transport identity"))
}

fn command(home: &Home, receipt: &Receipt, owner: &str, operation: Operation) -> Result<Value> {
    command_with_options(home, receipt, owner, operation, &options())
}

fn command_with_options(
    home: &Home,
    receipt: &Receipt,
    owner: &str,
    operation: Operation,
    options: &client::Options,
) -> Result<Value> {
    let request = Control {
        control_version: 1,
        request_id: id()?,
        requires: vec![CAP.into()],
        manager_id: Some(receipt.identity.manager_id.clone()),
        action: "auth_transport".into(),
        arguments: serde_json::to_value(Envelope {
            owner: owner.into(),
            nonce: receipt.nonce.clone(),
            operation,
        })?,
    };
    let reply = client::control(&root(home)?, &request, options)?;
    ensure!(
        reply.code.is_none() && reply.manager_id == receipt.identity.manager_id,
        "Auth transport refused this authority epoch"
    );
    Ok(reply.data)
}

impl Client {
    pub(super) fn launch(
        home: &Home,
        overrides: &Overrides,
        destination: &Destination,
        port: u16,
    ) -> Result<Self> {
        let resource = root(home)?;
        resource.prepare()?;
        // Ordinary crash recovery holds the manager and credential-writer leases
        // before settling a previous transport. Planned activation uses adopt.
        if let Ok(identity) = client::connect(&resource, None, &options()) {
            let _ = client::control(
                &resource,
                &Control {
                    control_version: 1,
                    request_id: id()?,
                    requires: vec![],
                    manager_id: Some(identity.manager_id),
                    action: "drain".into(),
                    arguments: Value::Null,
                },
                &options(),
            );
            let until = Instant::now() + Duration::from_secs(5);
            while resource.leased()? {
                ensure!(
                    Instant::now() < until,
                    "Previous auth transport has not settled"
                );
                thread::sleep(Duration::from_millis(20));
            }
        }
        let receipt = Receipt {
            identity: Identity::new(
                env!("CARGO_PKG_VERSION").into(),
                1,
                vec![CAP.into(), format!("auth-network-{}", fingerprint())],
            )?,
            nonce: id()?,
        };
        let bootstrap = Bootstrap {
            receipt: receipt.clone(),
            destination: destination.clone(),
            port,
            fingerprint: fingerprint().into(),
        };
        let path = resource.path().join("bootstrap.json");
        private_state::write(home, &path, &bootstrap)?;
        let mut launch = super::launch::spawn(home, overrides)?;
        launch.args = vec![
            "mcp".into(),
            "auth".into(),
            "manager".into(),
            "transport".into(),
            "--bootstrap".into(),
            path.into_os_string(),
        ];
        let child = launch.start_reaped()?;
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if client::connect(&resource, None, &options()).is_ok() {
                break;
            }
            ensure!(
                !child.is_finished(),
                "Auth transport exited before readiness"
            );
            ensure!(
                Instant::now() < until,
                "Auth transport did not become ready"
            );
            thread::sleep(Duration::from_millis(20));
        }
        Self::attach(home, receipt, &destination.owner)
    }

    pub(super) fn attach(home: &Home, receipt: Receipt, owner: &str) -> Result<Self> {
        let request = Request {
            protocol: 1,
            request_id: id()?,
            requires: vec![CAP.into()],
            payload: json!({"owner":owner,"nonce":receipt.nonce}),
        };
        let (reply, channel) = client::open(&root(home)?, &request, &options())?;
        ensure!(
            reply.manager_id == receipt.identity.manager_id && reply.code.is_none(),
            "Auth transport refused owner attachment"
        );
        Ok(Self {
            home: home.clone(),
            receipt,
            owner: owner.into(),
            channel: Arc::new(Owner(channel)),
        })
    }

    fn call(&self, operation: Operation) -> Result<Value> {
        command(&self.home, &self.receipt, &self.owner, operation)
    }
    fn call_before(&self, operation: Operation, until: Instant) -> Result<Value> {
        // Connection, request and both reply frames share the remaining budget.
        let io = options()
            .io
            .min(until.saturating_duration_since(Instant::now()) / 4);
        ensure!(!io.is_zero(), "Auth transport preparation deadline expired");
        let result = command_with_options(
            &self.home,
            &self.receipt,
            &self.owner,
            operation,
            &client::Options { io, ..options() },
        );
        ensure!(
            Instant::now() < until,
            "Auth transport preparation deadline expired"
        );
        result
    }
    pub(super) fn status(&self) -> Result<Value> {
        self.call(Operation::Status)
    }
    pub(super) fn watch_loss(
        &self,
        gate: Admission,
        presence: Arc<super::presence::Presence>,
        sessions: Arc<super::sessions::Sessions>,
    ) -> Result<()> {
        let channel = self.channel.0.try_clone()?;
        channel.set_read_timeout(Some(Duration::from_secs(1)))?;
        let home = self.home.clone();
        let receipt = self.receipt.clone();
        let owner = self.owner.clone();
        thread::Builder::new()
            .name("hub-auth-transport-loss".into())
            .spawn(move || {
                loop {
                    let snapshot = gate.snapshot();
                    if snapshot.handover_fenced
                        || matches!(
                            snapshot.state,
                            canonic_supervisor_kit::core::State::Draining
                                | canonic_supervisor_kit::core::State::Exiting
                        )
                    {
                        presence.pause();
                        return;
                    }
                    match (&mut &channel).read(&mut [0]) {
                        Err(error)
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::WouldBlock
                                    | std::io::ErrorKind::TimedOut
                                    | std::io::ErrorKind::Interrupted
                            ) =>
                        {
                            let generation = presence.generation();
                            if let Ok(status) = command(&home, &receipt, &owner, Operation::Status)
                            {
                                presence.observe(
                                    generation,
                                    status["active"].as_u64() != Some(0)
                                        || status["pending_logins"].as_u64() != Some(0)
                                        || status["workspace_clients"] == true,
                                );
                            }
                        }
                        _ => {
                            presence.pause();
                            if !gate.snapshot().handover_fenced {
                                // Changing admission alone cannot retire stored-session
                                // residence; no explicit drain callback runs on EOF.
                                sessions.stop();
                                let _ = gate.drain();
                            }
                            return;
                        }
                    }
                }
            })?;
        Ok(())
    }
    pub(super) fn detach(&self) {
        let _ = self.channel.0.shutdown(std::net::Shutdown::Both);
    }
    pub(super) fn prepare(&self, attempt: &str, successor: &str, until: Instant) -> Result<()> {
        let result = self.call_before(
            Operation::Prepare {
                attempt: attempt.into(),
                successor: successor.into(),
                remaining_ms: until
                    .saturating_duration_since(Instant::now())
                    .min(WINDOW)
                    .as_millis()
                    .try_into()?,
            },
            until,
        );
        loop {
            let status = self.call_before(Operation::Status, until)?;
            if status["attempt"] != attempt
                || status["successor"] != successor
                || status["fenced"] != false
            {
                return Err(result.err().unwrap_or_else(|| {
                    anyhow::anyhow!("Transport preparation needs reconciliation")
                }));
            }
            if status["credentials_ready"] == true {
                return Ok(());
            }
            ensure!(
                Instant::now() < until,
                "Credential dispatch has not settled"
            );
            thread::sleep(
                Duration::from_millis(10).min(until.saturating_duration_since(Instant::now())),
            );
        }
    }
    pub(super) fn abort(&self, attempt: &str) -> Result<()> {
        self.call(Operation::Abort {
            attempt: attempt.into(),
        })
        .map(|_| ())
    }
    pub(super) fn fence(&self, attempt: &str) -> Result<()> {
        if self
            .call(Operation::Fence {
                attempt: attempt.into(),
            })
            .is_ok()
        {
            return Ok(());
        }
        let status = self.status()?;
        ensure!(
            status["attempt"] == attempt && status["fenced"] == true,
            "Transport fencing needs reconciliation"
        );
        Ok(())
    }
    pub(super) fn pause_idle(&self) -> Result<bool> {
        Ok(self.call(Operation::PauseIdle)?["idle"] == true)
    }
    pub(super) fn resume(&self) -> Result<()> {
        self.call(Operation::Resume).map(|_| ())
    }
    pub(super) fn stop(&self) -> Result<()> {
        self.call(Operation::Stop).map(|_| ())
    }
    pub(super) fn adopt(
        home: &Home,
        receipt: Receipt,
        predecessor: &str,
        attempt: &str,
        destination: &Destination,
    ) -> Result<Self> {
        let request = Control {
            control_version: 1,
            request_id: id()?,
            requires: vec![CAP.into()],
            manager_id: Some(receipt.identity.manager_id.clone()),
            action: "auth_transport".into(),
            arguments: serde_json::to_value(Envelope {
                owner: predecessor.into(),
                nonce: receipt.nonce.clone(),
                operation: Operation::Adopt {
                    attempt: attempt.into(),
                    destination: destination.clone(),
                },
            })?,
        };
        let result = client::control(&root(home)?, &request, &options());
        // Adopt is never repeated after an uncertain acknowledgement. Status is
        // authenticated by the same private root and exact transport identity.
        if !result.is_ok_and(|r| r.code.is_none() && r.manager_id == receipt.identity.manager_id) {
            let status = Control {
                control_version: 1,
                request_id: id()?,
                requires: vec![CAP.into()],
                manager_id: Some(receipt.identity.manager_id.clone()),
                action: "auth_transport".into(),
                arguments: serde_json::to_value(Envelope {
                    owner: destination.owner.clone(),
                    nonce: receipt.nonce.clone(),
                    operation: Operation::Status,
                })?,
            };
            let reply = client::control(&root(home)?, &status, &options())?;
            ensure!(
                reply.code.is_none()
                    && reply.manager_id == receipt.identity.manager_id
                    && reply.data["owner"] == destination.owner,
                "Auth transport adoption needs reconciliation"
            );
        }
        Self::attach(home, receipt, &destination.owner)
    }
}

struct Preparation {
    attempt: String,
    successor: String,
    until: Instant,
    fenced: bool,
    _authorization: Quiescence,
    credentials: Quiescence,
}
struct State {
    home: Home,
    receipt: Receipt,
    access: Arc<Access>,
    passthrough: Arc<Passthrough>,
    gate: Admission,
    network: Admission,
    inner: Mutex<Inner>,
    links: Mutex<Vec<net::Stream>>,
    pause: Mutex<Option<Quiescence>>,
}
struct Inner {
    owner: String,
    connected: Option<String>,
    preparation: Option<Preparation>,
    attach_until: Instant,
}
impl State {
    fn stop(&self) {
        self.passthrough.stop();
        let _ = self.network.drain();
        let _ = self.gate.drain();
        if let Ok(mut links) = self.links.lock() {
            for link in links.drain(..) {
                let _ = link.shutdown(std::net::Shutdown::Both);
            }
        }
    }
    fn watch(self: Arc<Self>) {
        loop {
            if matches!(
                self.gate.snapshot().state,
                canonic_supervisor_kit::core::State::Draining
                    | canonic_supervisor_kit::core::State::Exiting
            ) {
                return;
            }
            let lost = self.inner.lock().map_or(true, |mut inner| {
                if inner
                    .preparation
                    .as_ref()
                    .is_some_and(|p| !p.fenced && Instant::now() >= p.until)
                {
                    inner.preparation = None;
                }
                inner
                    .preparation
                    .as_ref()
                    .is_some_and(|p| p.fenced && Instant::now() >= p.until)
                    || inner.connected.as_ref() != Some(&inner.owner)
                        && Instant::now() >= inner.attach_until
            });
            if lost {
                self.stop();
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    fn lost(&self, owner: &str) {
        let Ok(mut inner) = self.inner.lock() else {
            self.stop();
            return;
        };
        if inner.connected.as_deref() == Some(owner) {
            inner.connected = None;
        }
        if inner.owner != owner {
            return;
        }
        let until = inner
            .preparation
            .as_ref()
            .filter(|p| p.fenced)
            .map(|p| p.until);
        inner.attach_until = until.unwrap_or_else(Instant::now);
    }
    #[expect(
        clippy::too_many_lines,
        reason = "The epoch checks and transport preparation/adoption transitions form one locked state machine"
    )]
    fn command(&self, envelope: Envelope) -> Result<Value> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("Auth transport authority lock failed"))?;
        ensure!(
            envelope.nonce == self.receipt.nonce,
            "Invalid transport control authority"
        );
        if let Operation::Adopt {
            ref attempt,
            ref destination,
        } = envelope.operation
        {
            let p = inner
                .preparation
                .as_ref()
                .context("Transport has no prepared successor")?;
            ensure!(
                inner.owner == envelope.owner
                    && p.fenced
                    && p.attempt == *attempt
                    && p.successor == destination.owner
                    && p.credentials.ready()
                    && Instant::now() < p.until
                    && super::handover::committed(
                        &self.home,
                        attempt,
                        &envelope.owner,
                        destination,
                        &self.receipt
                    )?,
                "Transport successor has no committed authority"
            );
            let until = p.until;
            self.access
                .switch(destination.peer(&self.home)?)
                .map_err(anyhow::Error::msg)?;
            inner.owner.clone_from(&destination.owner);
            inner.connected = None;
            inner.attach_until = until;
            inner.preparation = None;
            if let Ok(mut links) = self.links.lock() {
                for link in links.drain(..) {
                    let _ = link.shutdown(std::net::Shutdown::Both);
                }
            }
            return Ok(json!({"adopted":true}));
        }
        ensure!(inner.owner == envelope.owner, "Stale transport controller");
        match envelope.operation {
            Operation::Status => {
                #[cfg(target_os = "macos")]
                let workspace_clients = self.passthrough.has_workspace_clients();
                #[cfg(not(target_os = "macos"))]
                let workspace_clients = false;
                Ok(
                    json!({"owner":inner.owner,"port":self.passthrough.listening_port(),"workspace_mcp":cfg!(target_os = "macos"),"workspace_mcp_catalog":cfg!(target_os = "macos"),"workspace_clients":workspace_clients,"active":self.network.snapshot().held,"pending_logins":self.passthrough.pending_logins(),"fingerprint":fingerprint(),"attempt":inner.preparation.as_ref().map(|p|&p.attempt),"successor":inner.preparation.as_ref().map(|p|&p.successor),"fenced":inner.preparation.as_ref().is_some_and(|p|p.fenced),"credentials_ready":inner.preparation.as_ref().is_some_and(|p|p.credentials.ready())}),
                )
            }
            Operation::Prepare {
                attempt,
                successor,
                remaining_ms,
            } => {
                ensure!(
                    remaining_ms > 0 && Duration::from_millis(remaining_ms) <= WINDOW,
                    "Invalid auth preparation budget"
                );
                ensure!(
                    self.passthrough.pending_logins() == 0,
                    "Pending consent must finish before auth handover"
                );
                if let Some(p) = &inner.preparation {
                    ensure!(
                        p.attempt == attempt
                            && p.successor == successor
                            && Instant::now() < p.until,
                        "Another transport preparation is active"
                    );
                } else {
                    let authorization = self.passthrough.prepare_authorization()?;
                    let credentials = self.access.prepare().map_err(anyhow::Error::msg)?;
                    inner.preparation = Some(Preparation {
                        attempt,
                        successor,
                        until: Instant::now() + Duration::from_millis(remaining_ms),
                        fenced: false,
                        _authorization: authorization,
                        credentials,
                    });
                }
                Ok(json!({"prepared":true}))
            }
            Operation::Fence { attempt } => {
                let preparation = inner
                    .preparation
                    .as_mut()
                    .context("Unknown transport preparation")?;
                ensure!(
                    preparation.attempt == attempt
                        && preparation.credentials.ready()
                        && Instant::now() < preparation.until,
                    "Expired or foreign transport preparation"
                );
                if !preparation.fenced {
                    preparation.fenced = true;
                    preparation.until = Instant::now() + WINDOW;
                }
                Ok(json!({"fenced":true}))
            }
            Operation::Abort { attempt } => {
                ensure!(
                    inner
                        .preparation
                        .as_ref()
                        .is_some_and(|p| p.attempt == attempt && !p.fenced),
                    "Unknown or fenced transport preparation"
                );
                inner.preparation = None;
                Ok(json!({"aborted":true}))
            }
            Operation::PauseIdle => {
                ensure!(
                    inner.preparation.is_none(),
                    "Transport is preparing a successor"
                );
                let q = self.network.quiesce()?;
                #[cfg(target_os = "macos")]
                let idle = q.ready() && !self.passthrough.has_workspace_clients();
                #[cfg(not(target_os = "macos"))]
                let idle = q.ready();
                if idle {
                    *self
                        .pause
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Transport pause lock failed"))? = Some(q);
                }
                Ok(json!({"idle":idle}))
            }
            Operation::Resume => {
                self.pause
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Transport pause lock failed"))?
                    .take();
                Ok(Value::Null)
            }
            Operation::Stop => {
                ensure!(
                    !inner.preparation.as_ref().is_some_and(|p| p.fenced),
                    "Fenced transport controller cannot stop transferred resources"
                );
                drop(inner);
                self.stop();
                Ok(Value::Null)
            }
            Operation::Adopt { .. } => unreachable!("handled above"),
        }
    }
}
struct Service(Arc<State>);
struct Attachment {
    state: Arc<State>,
    owner: String,
}
impl Drop for Attachment {
    fn drop(&mut self) {
        self.state.lost(&self.owner);
    }
}
impl Handler for Service {
    fn call(&self, _: &Request, _: &server::Context<'_>) -> Result<Value, ProductError> {
        Err(ProductError(
            json!({"error":"Transport accepts owner channels only"}),
        ))
    }
    fn extensions(&self) -> &[&str] {
        &["auth_transport"]
    }
    fn control_role(&self, r: &Control) -> ControlRole {
        if r.arguments
            .get("operation")
            .and_then(|o| o.get("op"))
            .and_then(Value::as_str)
            == Some("status")
        {
            ControlRole::Inspection
        } else {
            ControlRole::Work
        }
    }
    fn control(&self, r: &Control, _: &server::Context<'_>) -> Result<Value, ProductError> {
        if r.manager_id.as_deref() != Some(self.0.receipt.identity.manager_id.as_str()) {
            return Err(ProductError(
                json!({"error":"Stale auth transport incarnation"}),
            ));
        }
        let e = serde_json::from_value(r.arguments.clone())
            .map_err(|_| ProductError(json!({"error":"Invalid transport control"})))?;
        self.0
            .command(e)
            .map_err(|error| ProductError(json!({"error":error.to_string()})))
    }
    fn open(&self, r: &Request, _: &server::Context<'_>) -> Result<Handoff, ProductError> {
        let owner = r.payload["owner"].as_str().unwrap_or("").to_owned();
        let valid = self.0.inner.lock().is_ok_and(|mut inner| {
            if inner.owner != owner
                || inner.connected.is_some()
                || r.payload["nonce"] != self.0.receipt.nonce
            {
                return false;
            }
            inner.connected = Some(owner.clone());
            true
        });
        if !valid {
            return Err(ProductError(json!({"error":"Invalid transport owner"})));
        }
        let state = Arc::clone(&self.0);
        // Dropping an unacknowledged handoff releases the reservation too.
        let attachment = Attachment {
            state: Arc::clone(&state),
            owner: owner.clone(),
        };
        Ok(Handoff::new(json!({"attached":true}), move |connection| {
            let task = Arc::clone(&state);
            let result = thread::Builder::new()
                .name("hub-auth-transport-owner".into())
                .spawn(move || {
                    let _attachment = attachment;
                    if let Ok(inner) = task.inner.lock()
                        && inner.owner != owner
                    {
                        return;
                    }
                    if let Ok(link) = connection.stream().try_clone()
                        && let Ok(mut links) = task.links.lock()
                    {
                        links.clear();
                        links.push(link);
                    }
                    let _ = (&mut connection.stream()).read(&mut [0]);
                });
            if result.is_err() {
                state.stop();
            }
        }))
    }
    fn drain(&self) {
        self.0.stop();
    }
}

pub(super) fn serve(path: &Path) -> Result<()> {
    let home = Home::locate(&Overrides::from_environment())?;
    let resource = root(&home)?;
    ensure!(
        path == resource.path().join("bootstrap.json"),
        "Unexpected auth transport bootstrap"
    );
    let lease = Lease::acquire(&resource, Duration::ZERO)?;
    let bootstrap: Bootstrap = private_state::read(&home, path)?;
    ensure!(
        bootstrap.fingerprint == fingerprint()
            && bootstrap.receipt.identity.build == env!("CARGO_PKG_VERSION"),
        "Auth transport image is incompatible"
    );
    std::fs::remove_file(path)?;
    let gate = Admission::new();
    let network = Admission::new();
    network.ready();
    let access = Access::remote(bootstrap.destination.peer(&home)?, network.clone());
    let passthrough = Passthrough::start_access(
        bootstrap.port,
        Arc::clone(&access),
        Arc::new(http::Client::new()?),
        network.clone(),
        Some(home.clone()),
    )?;
    let state = Arc::new(State {
        home,
        receipt: bootstrap.receipt.clone(),
        access,
        passthrough,
        gate: gate.clone(),
        network,
        inner: Mutex::new(Inner {
            owner: bootstrap.destination.owner,
            connected: None,
            preparation: None,
            attach_until: Instant::now() + Duration::from_secs(5),
        }),
        links: Mutex::new(vec![]),
        pause: Mutex::new(None),
    });
    let watch = Arc::clone(&state);
    thread::Builder::new()
        .name("hub-auth-transport-watch".into())
        .spawn(move || watch.watch())?;
    let result = server::serve(
        lease,
        bootstrap.receipt.identity,
        gate,
        Arc::new(Service(Arc::clone(&state))),
        &Explicit,
        server::Options {
            connection_capacity: 2,
            ..server::Options::default()
        },
    );
    state.stop();
    result.context("Serve auth transport")
}
