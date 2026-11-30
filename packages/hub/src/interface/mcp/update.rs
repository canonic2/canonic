//! Stable resident authority with an authenticated, replaceable command worker.
#[cfg(debug_assertions)]
mod faults;
mod installation;
#[cfg(unix)]
pub(crate) use installation::{HANDOVER_IMAGE_OUTSIDE_INSTALLATION, verify_handover_image};
#[cfg(test)]
mod tests;
mod worker;

use super::{Server, catalog};
use canonic_mcp_kit::{
    RpcError, ToolResult,
    stdio::{Context, Handler, Outcome, Request},
    worker::{self as mcp, Contract, Diagnostics, Implementation, wire},
};
use canonic_process_kit::{
    self as process,
    endpoint::{Lease, Root},
    frame::Channel,
    protocol::Identity,
    version::Version,
    worker::{Transition, Worker},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, ExitCode, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

type Result<T> = anyhow::Result<T>;
const RESIDENT: &str = env!("HUB_MCP_RESIDENT");
const WIRE: u32 = wire::VERSION;
const FRAME: usize = 8 * 1024 * 1024;
const MANIFEST: usize = 256 * 1024;
const BUDGET: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(5);

#[derive(Debug, thiserror::Error)]
#[error("Hub {0} changed the resident MCP contract; reconnect the Hub MCP session")]
struct ReconnectRequired(String);

/// The retained connection's last verified incompatible installation.
#[derive(Default)]
pub(super) struct InstalledUpdate(Mutex<Option<String>>);

impl InstalledUpdate {
    fn record(&self, candidate: Option<&ReconnectRequired>) {
        if let Ok(mut version) = self.0.lock() {
            *version = candidate.map(|candidate| candidate.0.clone());
        }
    }

    fn candidate(&self, anchor: &Path, running: &str) -> Result<Option<installation::Image>> {
        match installation::read(anchor)? {
            Some(image)
                if Version::parse(&image.build)?.is_newer_than(&Version::parse(running)?) =>
            {
                Ok(Some(image))
            }
            _ => {
                self.record(None);
                Ok(None)
            }
        }
    }

    pub(super) fn recover(&self, mut result: ToolResult) -> ToolResult {
        let Some(envelope) = result.structured_content.as_mut() else {
            return result;
        };
        if envelope["error"]["code"] != "state_version"
            || envelope["error"]["context"]["reason"] != "newer_format"
        {
            return result;
        }
        let context = &mut envelope["error"]["context"];
        let recovery = if let Some(build) = self.0.lock().ok().and_then(|build| build.clone()) {
            context["installed_version"] = json!(build);
            format!("Hub {build} is installed. Reconnect the Hub MCP session to load it.")
        } else {
            "Reconnect the Hub MCP session with a Hub build that can read this state format. If needed, install that build first.".into()
        };
        context["message"] = json!(format!(
            "This Hub MCP session reads state format {}; the project uses format {}. {recovery}",
            context["supported_version"], context["observed_version"]
        ));
        context["recovery"] = json!(recovery);
        context["recovery_action"] = json!("reconnect_mcp");
        super::envelopes::result(std::mem::take(envelope))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bootstrap {
    nonce: String,
    frontend: String,
    frontend_pid: u32,
    worker: String,
    root: PathBuf,
    owner: PathBuf,
    startup: String,
    explicit: bool,
    frontend_version: String,
    image: installation::Image,
    manager: installation::Image,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ready {
    nonce: String,
    identity: Identity,
    resident: String,
    catalog: String,
    image: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Base {
    root: PathBuf,
    explicit: bool,
    config: Option<PathBuf>,
    agent_config: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", deny_unknown_fields)]
enum Message {
    Authenticate {
        nonce: String,
        worker: String,
        bytes: usize,
    },
    Execute {
        call: Box<wire::Call>,
        base: Base,
        name: String,
        arguments: Value,
    },
    Cancel(wire::Assignment),
    Progress {
        assignment: wire::Assignment,
        count: f64,
        total: Option<f64>,
        message: Option<String>,
    },
    Rejected(wire::Assignment),
    Reply(wire::Reply),
    Control(String),
    Acknowledge,
    Busy,
}

fn rpc() -> RpcError {
    RpcError::new(
        -32603,
        "Hub worker exchange failed; effects may have occurred. Inspect status through the CLI, then reconnect the MCP host before retrying",
    )
}
fn not_dispatched() -> RpcError {
    RpcError::new(
        -32603,
        "Hub worker request was not dispatched; inspect the request or reconnect before retrying",
    )
}
fn catalog_digest() -> Result<String> {
    let bytes = wire::encode(&catalog::catalog()?.tools(), MANIFEST)?;
    Ok(crate::interface::hash::digest(&bytes))
}
fn send(channel: &mut Channel, value: &impl Serialize, until: Instant) -> Result<()> {
    Ok(wire::send(channel, value, FRAME, until)?)
}
fn receive<T: serde::de::DeserializeOwned>(channel: &mut Channel, until: Instant) -> Result<T> {
    Ok(wire::receive(channel, FRAME, until)?)
}

/// A retained native handle, private owner channel and installation image lease.
/// A worker that exits while idle can be relaunched from the same pinned image.
pub(super) struct Native {
    identity: Identity,
    image: installation::Image,
    nonce: String,
    frontend: String,
    root: Root,
    child: Mutex<Option<Child>>,
    owner: Mutex<Option<canonic_process_kit::net::Stream>>,
    sequence: AtomicU64,
    uncertain: AtomicBool,
    _image_lease: std::fs::File,
    _directory: tempfile::TempDir,
}

impl Native {
    pub(super) fn manager_image(&self) -> crate::workspaces::ManagerImage<'_> {
        (&self.image.build, &self.image.image)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "One authenticated launch retains and reconciles its exact native child on every readiness failure"
    )]
    fn launch(
        image: installation::Image,
        manager: &installation::Image,
        frontend: &Identity,
        server: &Server,
        until: Instant,
    ) -> Result<Arc<Self>> {
        let image_lease = installation::hold_image(&image)?;
        installation::verify(&image, until)?;
        if image.resident != RESIDENT {
            return Err(ReconnectRequired(image.build.clone()).into());
        }
        let directory = tempfile::Builder::new().prefix("hm-").tempdir()?;
        let session = process::endpoint::prepare_directory(directory.path().join("s"))?;
        let owner_root = Root::explicit(session.join("f"))?;
        let lease = Lease::acquire(&owner_root, Duration::ZERO)?;
        let endpoint = lease.bind(false)?;
        endpoint.listener().set_nonblocking(true)?;
        let root = Root::explicit(session.join("w"))?;
        let identity = Identity::new(image.build.clone(), WIRE, vec!["hub-command-worker".into()])?;
        let nonce = crate::workspaces::model::id()?;
        let boot = Bootstrap {
            nonce: nonce.clone(),
            frontend: frontend.manager_id.clone(),
            frontend_pid: std::process::id(),
            worker: identity.manager_id.clone(),
            root: root.path().into(),
            owner: owner_root.path().into(),
            startup: server.startup.clone(),
            explicit: server.selection == crate::features::agents::ProjectSelection::Explicit,
            frontend_version: env!("CARGO_PKG_VERSION").into(),
            image: image.clone(),
            manager: manager.clone(),
        };
        let bootstrap = session.join("bootstrap.json");
        let mut file = crate::workspaces::storage::options()
            .write(true)
            .create_new(true)
            .open(&bootstrap)?;
        file.write_all(&wire::encode(&boot, MANIFEST)?)?;
        crate::workspaces::storage::sync(&file)?;
        let child = Command::new(&image.image)
            .arg("__mcp-worker")
            .arg(&bootstrap)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;
        let native = Arc::new(Self {
            identity,
            image,
            nonce,
            frontend: frontend.manager_id.clone(),
            root,
            child: Mutex::new(Some(child)),
            owner: Mutex::new(None),
            sequence: AtomicU64::new(0),
            uncertain: AtomicBool::new(false),
            _image_lease: image_lease,
            _directory: directory,
        });
        let result = (|| {
            let (stream, _) = loop {
                anyhow::ensure!(
                    Instant::now() < until && !native.exited()?,
                    "worker did not become ready"
                );
                match endpoint.listener().accept() {
                    Ok(value) => break value,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(POLL);
                    }
                    Err(error) => return Err(error.into()),
                }
            };
            anyhow::ensure!(
                process::endpoint::peer_pid(&stream)? == native.pid()?,
                "worker peer differs from owned child"
            );
            let mut channel = Channel::new(stream.try_clone()?, FRAME)?;
            let ready: Ready = receive(&mut channel, until)?;
            anyhow::ensure!(
                ready.nonce == native.nonce
                    && ready.identity.manager_id == native.identity.manager_id
                    && ready.identity.build == native.image.build
                    && ready.identity.protocol == WIRE
                    && ready.identity.control_version == native.identity.control_version
                    && ready.identity.capabilities == native.identity.capabilities
                    && ready.resident == RESIDENT
                    && ready.catalog == catalog_digest()?
                    && ready.image == native.image.image,
                "worker readiness contract mismatch"
            );
            send(&mut channel, &Message::Acknowledge, until)?;
            drop(channel);
            stream.set_nonblocking(false)?;
            *native
                .owner
                .lock()
                .map_err(|_| anyhow::anyhow!("owner lock"))? = Some(stream);
            installation::verify(&native.image, until)?;
            Ok(())
        })();
        if let Err(error) = result {
            let cleanup = native.stop(Instant::now() + BUDGET);
            return match cleanup {
                Ok(()) => Err(error),
                Err(cleanup) => Err(error.context(format!("worker cleanup unresolved: {cleanup}"))),
            };
        }
        Ok(native)
    }

    fn pid(&self) -> Result<u32> {
        self.child
            .lock()
            .map_err(|_| anyhow::anyhow!("child lock"))?
            .as_ref()
            .map(Child::id)
            .ok_or_else(|| anyhow::anyhow!("worker exited"))
    }
    fn exited(&self) -> Result<bool> {
        match self
            .child
            .lock()
            .map_err(|_| anyhow::anyhow!("child lock"))?
            .as_mut()
        {
            Some(child) => Ok(child.try_wait()?.is_some()),
            None => Ok(true),
        }
    }
    fn connect(&self, until: Instant, bytes: usize) -> Result<Option<Channel>> {
        anyhow::ensure!(!self.exited()?, "worker exited");
        let stream = process::endpoint::connect(
            &self.root,
            false,
            until.saturating_duration_since(Instant::now()),
        )?;
        anyhow::ensure!(
            process::endpoint::peer_pid(&stream)? == self.pid()?,
            "foreign worker endpoint"
        );
        let mut channel = Channel::new(stream, FRAME)?;
        send(
            &mut channel,
            &Message::Authenticate {
                nonce: self.nonce.clone(),
                worker: self.identity.manager_id.clone(),
                bytes,
            },
            until,
        )?;
        let answer: Message = receive(&mut channel, until)?;
        match answer {
            Message::Acknowledge => Ok(Some(channel)),
            Message::Busy => Ok(None),
            _ => anyhow::bail!("worker authentication refused"),
        }
    }
    fn control(&self, action: &str, until: Instant) -> Result<()> {
        let mut channel = self
            .connect(until, 0)?
            .ok_or_else(|| anyhow::anyhow!("worker control capacity"))?;
        send(&mut channel, &Message::Control(action.into()), until)?;
        anyhow::ensure!(
            matches!(
                receive::<Message>(&mut channel, until)?,
                Message::Acknowledge
            ),
            "worker control refused"
        );
        Ok(())
    }
    fn activate(&self, until: Instant) -> Result<()> {
        self.control("activate", until)?;
        self.observe("serving", self.pid()?);
        Ok(())
    }
    fn observe(&self, event: &str, pid: u32) {
        #[cfg(debug_assertions)]
        if let Some(user) = std::env::var_os("HUB_TEST_USER_DIR") {
            // Fixture-only evidence; no payloads, tokens or production polling.
            let record = (|| -> Result<()> {
                let folder =
                    process::endpoint::prepare_directory(PathBuf::from(user).join("mcp-events"))?;
                let bytes = wire::encode(
                    &json!({"event":event,"pid":pid,"worker":self.identity.manager_id,
                    "frontend":self.frontend,"build":self.identity.build,"root":self.root.path()}),
                    4096,
                )?;
                crate::integrations::mcp_project::publish(
                    &folder,
                    Path::new(&format!("{}-{event}.json", self.identity.manager_id)),
                    &bytes,
                    true,
                )?;
                Ok(())
            })();
            let _ = record;
        }
        #[cfg(not(debug_assertions))]
        let _ = (event, pid);
    }
    pub(super) fn execute(
        &self,
        cli: &crate::interface::cli::Cli,
        name: &str,
        arguments: &Value,
        public: &canonic_mcp_kit::tool::ToolCall,
        context: &Context,
    ) -> std::result::Result<Value, RpcError> {
        let write_deadline = || {
            let until = Instant::now() + BUDGET;
            context
                .control()
                .deadline()
                .map_or(until, |deadline| deadline.min(until))
        };
        let prepare = || -> Result<_> {
            context.check()?;
            let sequence = self
                .sequence
                .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
                .map_err(|_| anyhow::anyhow!("assignment sequence exhausted"))?
                + 1;
            let source = Request::Tool(canonic_mcp_kit::tool::ToolCall {
                progress_token: context.progress_reporter().map(|_| json!(sequence)),
                ..public.clone()
            });
            let assignment = wire::Assignment {
                frontend: self.frontend.clone(),
                worker: self.identity.manager_id.clone(),
                sequence,
            };
            let call = wire::Call::new(assignment.clone(), &source, context)
                .map_err(|_| anyhow::anyhow!("cannot capture request context"))?;
            let mut prepared = Message::Execute {
                call: Box::new(call),
                base: Base {
                    root: cli.root.clone(),
                    explicit: cli.root_explicit,
                    config: cli.config.clone(),
                    agent_config: cli.agent_config.clone(),
                },
                name: name.into(),
                arguments: arguments.clone(),
            };
            #[cfg(debug_assertions)]
            if let Message::Execute { call, name, .. } = &mut prepared {
                if faults::take("invalid_context", name) {
                    call.metadata["apps"] = json!("invalid fixture metadata");
                } else if faults::take("unmapped_command", name) {
                    *name = "fixture_unmapped_command".into();
                }
            }
            let bytes = canonic_mcp_kit::json::measure(&prepared, FRAME, &|| Ok(()))?;
            let Some(channel) = self.connect(write_deadline(), bytes)? else {
                return Ok(None);
            };
            context.check()?;
            if let Message::Execute { call, .. } = &mut prepared {
                // Measure the remaining budget after the worker acknowledges the connection.
                call.remaining_ms = call
                    .remaining_ms
                    .map(|_| u64::try_from(context.remaining().as_millis()).unwrap_or(u64::MAX));
                anyhow::ensure!(
                    call.remaining_ms != Some(0),
                    "request deadline before worker dispatch"
                );
            }
            #[cfg(debug_assertions)]
            anyhow::ensure!(
                !faults::take("dispatch", &self.identity.manager_id),
                "fixture refuses before execution send"
            );
            Ok(Some((channel, assignment, prepared)))
        };
        let Some((mut channel, assignment, prepared)) = prepare().map_err(|_| not_dispatched())?
        else {
            return Ok(super::envelopes::failure(
                2,
                "worker_capacity",
                "Implementation input capacity is full; nothing was dispatched. Retry after active calls settle",
            ));
        };
        match send(&mut channel, &prepared, write_deadline())
            .and_then(|()| Self::await_reply(channel, &assignment, context, name))
        {
            Ok(Some(value)) => Ok(value),
            Ok(None) => Err(not_dispatched()),
            Err(_) => {
                self.uncertain.store(true, Ordering::Release);
                if let Ok(pid) = self.pid() {
                    self.observe("uncertain", pid);
                }
                Err(rpc())
            }
        }
    }

    /// A missing value is an authenticated rejection before execution.
    fn await_reply(
        mut channel: Channel,
        assignment: &wire::Assignment,
        context: &Context,
        name: &str,
    ) -> Result<Option<Value>> {
        #[cfg(not(debug_assertions))]
        let _ = name;
        #[cfg(debug_assertions)]
        let hold_reply = faults::take("hold_reply_read", name);
        #[cfg(debug_assertions)]
        if hold_reply {
            while context.check().is_ok() {
                std::thread::sleep(POLL);
            }
        }
        let mut cancelled = false;
        let mut cleanup = context
            .control()
            .deadline()
            .map(|deadline| deadline + BUDGET);
        loop {
            let received = channel.receive()?;
            let idle = received.is_none();
            if let Some(bytes) = received {
                match wire::decode::<Message>(&bytes, FRAME)
                    .map_err(|_| anyhow::anyhow!("invalid worker response"))?
                {
                    Message::Reply(reply) => {
                        let outcome = reply
                            .outcome(assignment, context)
                            .map_err(|_| anyhow::anyhow!("invalid terminal outcome"))?;
                        if let Outcome::Tool(result) = outcome {
                            #[cfg(debug_assertions)]
                            if hold_reply {
                                faults::mark("reply_received", name);
                            }
                            return result
                                .structured_content
                                .map(Some)
                                .ok_or_else(|| anyhow::anyhow!("missing command envelope"));
                        }
                        anyhow::bail!("unexpected worker terminal result");
                    }
                    Message::Rejected(observed) if &observed == assignment => return Ok(None),
                    Message::Progress {
                        assignment: observed,
                        count,
                        total,
                        message,
                    } if &observed == assignment => {
                        context.progress(count, total, message.as_deref());
                    }
                    _ => anyhow::bail!("foreign worker response"),
                }
            }
            anyhow::ensure!(
                cleanup.is_none_or(|deadline| Instant::now() < deadline),
                "execution settlement is unknown"
            );
            if !cancelled && context.check().is_err() {
                cancelled = true;
                let until = Instant::now() + BUDGET;
                cleanup = Some(until);
                // A closed write side can still have a buffered terminal reply.
                let _ = send(&mut channel, &Message::Cancel(assignment.clone()), until);
            } else if idle {
                std::thread::sleep(POLL);
            }
        }
    }
    fn stop(&self, until: Instant) -> Result<()> {
        #[cfg(debug_assertions)]
        anyhow::ensure!(
            !faults::take("cleanup", &self.identity.manager_id),
            "fixture cleanup failure retains exact handle"
        );
        self.owner
            .lock()
            .map_err(|_| anyhow::anyhow!("owner lock"))?
            .take();
        let mut child = self
            .child
            .lock()
            .map_err(|_| anyhow::anyhow!("child lock"))?;
        if let Some(process) = child.as_mut() {
            let pid = process.id();
            if process.try_wait()?.is_none() {
                process.kill()?;
            }
            loop {
                if process.try_wait()?.is_some() {
                    break;
                }
                anyhow::ensure!(Instant::now() < until, "worker cleanup is unresolved");
                std::thread::sleep(POLL);
            }
            child.take();
            self.observe("stopped", pid);
        }
        Ok(())
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        // Supervised callers report failures while retaining exact handles.
        // The final fallback must not block shutdown on an unread stderr pipe.
        let _ = self.stop(Instant::now() + BUDGET);
    }
}

struct Generation {
    native: Arc<Native>,
    server: Server,
    contract: Contract,
}
impl Worker for Generation {
    fn identity(&self) -> &Identity {
        &self.native.identity
    }
    fn exited(&self) -> process::Result<bool> {
        self.native.exited().map_err(|_| process::Error::Worker)
    }
    fn prepare(&self, transition: &Transition<'_>) -> process::Result<()> {
        #[cfg(debug_assertions)]
        if faults::take("prepare", &self.native.frontend) {
            return Err(process::Error::Incompatible);
        }
        self.native
            .control("prepare", transition.deadline)
            .map_err(|_| process::Error::Incompatible)
    }
    fn fence(&self, transition: &Transition<'_>) -> process::Result<()> {
        if self.exited()? {
            return Ok(());
        }
        self.native
            .control("fence", transition.deadline)
            .map_err(|_| process::Error::Worker)
    }
    fn retire(&self, transition: &Transition<'_>) -> process::Result<()> {
        self.native
            .stop(transition.deadline)
            .map_err(|_| process::Error::Worker)
    }
    fn activate(&self, transition: &Transition<'_>) -> process::Result<()> {
        self.native
            .activate(transition.deadline)
            .map_err(|_| process::Error::Worker)
    }
    fn stop(&self, until: Instant) -> process::Result<()> {
        self.native.stop(until).map_err(|_| process::Error::Worker)
    }
}
impl Implementation for Generation {
    fn contract(&self) -> &Contract {
        &self.contract
    }
    fn call(
        &self,
        request: Request,
        context: &Context,
    ) -> std::result::Result<Outcome, mcp::Failure> {
        if self.native.uncertain.load(Ordering::Acquire) {
            return Err(mcp::Failure::Uncertain(rpc()));
        }
        match self.native.exited() {
            Ok(false) => {}
            Ok(true) => return Err(mcp::Failure::Settled(not_dispatched())),
            Err(_) => return Ok(Outcome::Method(Err(not_dispatched()))),
        }
        let outcome = self.server.call(request, context);
        if matches!(&outcome, Outcome::Method(Err(error)) if *error == rpc()) {
            return Err(mcp::Failure::Uncertain(rpc()));
        }
        Ok(outcome)
    }
}

pub(crate) fn worker_main(path: &Path) -> ExitCode {
    match worker::serve(path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hub worker: {error}");
            ExitCode::FAILURE
        }
    }
}
pub(crate) fn publish_installation(path: &Path) -> ExitCode {
    match installation::publish(path) {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hub installation: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn hold_installation_image() -> Result<Option<std::fs::File>> {
    installation::hold_current()
}

/// The frontend admits as many requests as the scheduler's lanes can hold,
/// so adding or resizing a lane can't make attachment refuse the server.
fn supervisor_options(options: &canonic_mcp_kit::stdio::Options) -> Result<mcp::SupervisorOptions> {
    let capacity = options
        .lanes
        .iter()
        .try_fold(0usize, |sum, lane| sum.checked_add(lane.capacity))
        .ok_or_else(|| anyhow::anyhow!("MCP lane capacity overflows"))?;
    Ok(mcp::SupervisorOptions {
        preparation: BUDGET,
        activation: BUDGET,
        cleanup: BUDGET,
        capacity,
        history: 16,
        history_bytes: 1024 * 1024,
    })
}

pub(super) struct Runtime {
    pub(super) frontend: Arc<mcp::Frontend>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    _directory: tempfile::TempDir,
    _manager_image: std::fs::File,
    diagnostics: Diagnostics,
}

impl Runtime {
    #[expect(
        clippy::too_many_lines,
        reason = "Attach the one connection domain and its owned update observer together"
    )]
    pub(super) fn start(
        server: Arc<Server>,
        catalog: &canonic_mcp_kit::Catalog,
        options: &canonic_mcp_kit::stdio::Options,
    ) -> Result<Option<Self>> {
        let anchor = installation::current_executable()?;
        let Some(image) = installation::read(&anchor)? else {
            return Ok(None);
        };
        anyhow::ensure!(
            image.build == env!("CARGO_PKG_VERSION")
                && image.digest == installation::digest(&anchor, Instant::now() + BUDGET)?,
            "installation receipt differs from this executable"
        );
        let supervisor_options = supervisor_options(options)?;
        let directory = tempfile::Builder::new().prefix("hd-").tempdir()?;
        let root = Root::explicit(directory.path().join("domain"))?;
        let lease = Lease::acquire(&root, Duration::ZERO)?;
        let identity = Identity::new(
            env!("CARGO_PKG_VERSION").into(),
            WIRE,
            vec!["hub-mcp-frontend".into()],
        )?;
        let contract = Contract::new(
            catalog,
            options,
            json!({"resident":RESIDENT,"authority":"frontend-v1",
            "frontend_build":env!("CARGO_PKG_VERSION"),"private_wire":WIRE}),
            MANIFEST,
        )?;
        let manager_image = installation::hold_image(&image)?;
        let manager = image.clone();
        let active = Native::launch(image, &manager, &identity, &server, Instant::now() + BUDGET)?;
        let manager_selection = (manager.build.clone(), manager.image.clone());
        active.activate(Instant::now() + BUDGET)?;
        let active_generation = generation(&server, active.clone(), contract.clone());
        let frontend = mcp::Frontend::new(
            lease,
            identity.clone(),
            active_generation,
            supervisor_options,
            16 * 1024 * 1024,
            128,
        )?;
        let stop = Arc::new(AtomicBool::new(false));
        let diagnostics = Diagnostics::stderr("hub")?;
        let reporter = diagnostics.clone();
        let installed_update = server.installed_update.clone();
        let closed = stop.clone();
        let controller = frontend.clone();
        let thread = std::thread::Builder::new()
            .name("hub-mcp-update".into())
            .spawn(move || {
                let mut active = active;
                let mut sequence = 0_u64;
                let mut failed = None::<(String, bool)>;
                let mut restart_failed = false;
                let mut last_error = None::<String>;
                while !closed.load(Ordering::Acquire) {
                    let attempt = (|| -> Result<()> {
                        let status = controller.status()?;
                        if status.closing
                            || !matches!(
                                status.phase,
                                mcp::Phase::Serving | mcp::Phase::Replaced | mcp::Phase::Deferred
                            )
                        {
                            return Ok(());
                        }
                        let Some(current) = status.active else {
                            return Ok(());
                        };
                        let idle = status.work == 0 && status.held == 0;
                        let restart = idle
                            && !restart_failed
                            && current.manager_id == active.identity.manager_id
                            && !active.uncertain.load(Ordering::Acquire)
                            && active.exited()?;
                        #[cfg(debug_assertions)]
                        if restart && faults::held("restart", &current.manager_id) {
                            return Ok(());
                        }
                        let image = if restart {
                            active.image.clone()
                        } else {
                            let Some(image) =
                                installed_update.candidate(&anchor, &current.build)?
                            else {
                                failed = None;
                                return Ok(());
                            };
                            image
                        };
                        let key = crate::interface::hash::digest(&wire::encode(
                            &image,
                            installation::RECEIPT_BYTES,
                        )?);
                        if !restart
                            && failed
                                .as_ref()
                                .is_some_and(|(old, deferred)| old == &key && (!deferred || !idle))
                        {
                            return Ok(());
                        }
                        if !restart {
                            installed_update.record(None);
                        }
                        sequence = sequence
                            .checked_add(1)
                            .ok_or_else(|| anyhow::anyhow!("update sequence exhausted"))?;
                        let request = mcp::Request {
                            frontend: identity.manager_id.clone(),
                            sequence,
                            selection: mcp::Selection {
                                key: key.clone(),
                                build: image.build.clone(),
                                protocol: WIRE,
                                requires: vec!["hub-command-worker".into()],
                            },
                        };
                        let mut successor = None;
                        let mut launch_error = None;
                        let result = controller.replace(
                            &request,
                            |until| {
                                Native::launch(image, &manager, &identity, &server, until)
                                    .map(|native| {
                                        successor = Some(native.clone());
                                        generation(&server, native, contract.clone())
                                    })
                                    .map_err(|error| {
                                        launch_error = Some(error);
                                        process::Error::Incompatible
                                    })
                            },
                            |_| {
                                #[cfg(debug_assertions)]
                                if faults::take("commit", &identity.manager_id) {
                                    return Err(process::Error::Worker);
                                }
                                Ok(())
                            },
                        );
                        #[cfg(debug_assertions)]
                        if let Ok(status) = controller.status() {
                            faults::mark("phase", &format!("{:?}", status.phase));
                        }
                        let deferred = matches!(
                            result,
                            Err(mcp::Error::Process(process::Error::HandoverBusy))
                        );
                        if !restart {
                            failed = Some((key, deferred));
                            installed_update.record(
                                launch_error.as_ref().and_then(|error| error.downcast_ref()),
                            );
                        }
                        match result {
                            Ok(_) => {
                                active = successor.expect("replacement launched its successor");
                                restart_failed = false;
                                reporter.report(if restart {
                                    "MCP implementation worker restarted".into()
                                } else {
                                    "MCP implementation worker updated".into()
                                });
                            }
                            Err(error) => {
                                restart_failed |= restart && !deferred;
                                let detail = launch_error
                                    .map_or_else(|| error.to_string(), |cause| cause.to_string());
                                reporter.report(format!(
                                    "MCP worker update deferred or refused: {detail}"
                                ));
                            }
                        }
                        Ok(())
                    })();
                    match attempt {
                        Err(error) => {
                            let message = format!("MCP installation update unavailable: {error}");
                            if last_error.as_ref() != Some(&message) {
                                reporter.report(message.clone());
                                last_error = Some(message);
                            }
                        }
                        Ok(()) => last_error = None,
                    }
                    std::thread::park_timeout(Duration::from_secs(1));
                }
            })?;
        let runtime = Self {
            frontend,
            stop,
            thread: Some(thread),
            _directory: directory,
            _manager_image: manager_image,
            diagnostics,
        };
        // Publish global manager selection only after every fallible startup
        // step. On failure the owned Runtime drops and the original server can
        // safely keep serving without a dangling immutable-image selection.
        crate::MCP_MANAGER_IMAGE
            .set(manager_selection)
            .map_err(|_| anyhow::anyhow!("MCP manager policy already attached"))?;
        Ok(Some(runtime))
    }
}

fn generation(server: &Server, native: Arc<Native>, contract: Contract) -> Arc<dyn Implementation> {
    let mut resident = server.clone();
    resident.worker = Some(native.clone());
    Arc::new(Generation {
        native,
        server: resident,
        contract,
    })
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
        if let Err(error) = self.frontend.shutdown() {
            self.diagnostics
                .report(format!("MCP worker cleanup unresolved: {error}"));
        }
    }
}
