//! Stable Shield MCP authority with a replaceable inspection worker.
pub(super) mod installation;
mod startup;
mod worker;
#[cfg(test)]
pub(crate) use installation::install_fixture;
pub(crate) use startup::explain as explain_startup;
#[cfg(all(test, unix))]
pub(crate) use worker::test_update_exchange;

use crate::{mcp, review};
use canonic_mcp_kit::{
    Catalog, RpcError, ToolCall,
    stdio::{self, Outcome, Request},
    worker::{
        self as mcp_worker, Contract, Implementation,
        installation::{hold_image, verify},
        wire,
    },
};
use canonic_supervisor_kit::{
    self as process,
    endpoint::{self, Lease, Root},
    frame::Channel,
    protocol::Identity,
    worker::{Transition, Worker},
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
// Test-enabled builds must never be selected as workers of a shipped frontend.
const RESIDENT: &str = if shield_policy::TEST_SUPPORT || shield_trace::TEST_SUPPORT {
    env!("SHIELD_MCP_TEST_RESIDENT")
} else {
    env!("SHIELD_MCP_RESIDENT")
};
const WIRE: u32 = wire::VERSION;
const FRAME: usize = 8 * 1024 * 1024;
const MANIFEST: usize = 512 * 1024;
const BUDGET: Duration = Duration::from_secs(5);
const RETRY_DELAY: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(5);
const CAPABILITY: &str = "shield-inspection-worker-v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bootstrap {
    frontend: String,
    worker: String,
    project: String,
    project_id: String,
    config: Option<PathBuf>,
    agent: Option<String>,
    declared_agent: Option<String>,
    reviewed_forms: bool,
    session_id: Option<String>,
    tool_use_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", deny_unknown_fields)]
enum Message {
    Start(Bootstrap),
    Ready {
        build: String,
        resident: String,
        wire: u32,
        catalog: String,
    },
    Prepare,
    Activate,
    Fence,
    Ack,
    Execute {
        call: Box<wire::Call>,
        project: Option<String>,
    },
    Cancel(wire::Assignment),
    Progress {
        assignment: wire::Assignment,
        count: f64,
        total: Option<f64>,
        message: Option<String>,
    },
    UpdateProgress {
        assignment: wire::Assignment,
        stage: review::progress::Stage,
    },
    Reply(wire::Reply),
    UpdatePlan {
        assignment: wire::Assignment,
        plan: std::result::Result<Box<review::mcp::PackUpdatePlan>, serde_json::Value>,
    },
    UpdatePlanTooLarge(wire::Assignment),
}

fn eligible(request: &Request) -> bool {
    // Connection-owned views, policy mutations, task lifetimes and every host
    // interaction remain with the same resident Server. A caller cannot opt in.
    matches!(request, Request::Tool(call) if matches!(
        call.name.as_str(),
        "docs_list" | "docs_search" | "docs_read" | "pack_show"
            | "registry_list" | "history_list" | "history_show"
            | "suggestion_list"
    ))
}

fn catalog_agent(review: &review::Context) -> Option<&str> {
    (!review.confirmed_mcp_forms)
        .then_some(review.agent.as_deref())
        .flatten()
}

fn catalog_digest(catalog: &Catalog) -> Result<String> {
    Ok(blake3::hash(&wire::encode(&catalog.tools(), MANIFEST)?)
        .to_hex()
        .to_string())
}

fn rpc(message: &str) -> RpcError {
    RpcError::new(-32603, message)
}

fn wire_error(error: RpcError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.message)
}

fn send(channel: &mut Channel, value: &Message, until: Instant) -> Result<()> {
    Ok(wire::send(channel, value, FRAME, until)?)
}

fn receive(channel: &mut Channel) -> Result<Option<Message>> {
    channel
        .receive()?
        .map(|bytes| wire::decode(&bytes, FRAME).map_err(|error| wire_error(error).into()))
        .transpose()
}

/// Sends one assignment on the resident side of a worker channel and waits for
/// its terminal message, forwarding progress and cancellation.
fn exchange(
    channel: &mut Channel,
    call: wire::Call,
    review: Option<&review::Context>,
    context: &stdio::Context,
) -> Result<Message> {
    let assignment = call.assignment.clone();
    send(
        channel,
        &Message::Execute {
            call: Box::new(call),
            project: review.map(|review| review.project_id.clone()),
        },
        Instant::now() + BUDGET,
    )?;
    let mut cleanup = None;
    loop {
        match receive(channel)? {
            Some(Message::Reply(reply)) => {
                reply.check(&assignment).map_err(wire_error)?;
                return Ok(Message::Reply(reply));
            }
            Some(Message::UpdatePlan {
                assignment: observed,
                plan,
            }) if observed == assignment => {
                return Ok(Message::UpdatePlan {
                    assignment: observed,
                    plan,
                });
            }
            Some(Message::UpdatePlanTooLarge(observed)) if observed == assignment => {
                return Ok(Message::UpdatePlanTooLarge(observed));
            }
            Some(Message::Progress {
                assignment: observed,
                count,
                total,
                message,
            }) if observed == assignment => {
                context.progress(count, total, message.as_deref());
            }
            Some(Message::UpdateProgress {
                assignment: observed,
                stage,
            }) if observed == assignment => {
                review.ok_or("foreign worker reply")?.progress.stage(stage);
            }
            Some(_) => return Err("foreign worker reply".into()),
            None => thread::sleep(POLL),
        }
        if cleanup.is_some_and(|until| Instant::now() >= until) {
            return Err("worker operation did not settle".into());
        }
        if cleanup.is_none() && context.check().is_err() {
            let until = Instant::now() + BUDGET;
            send(channel, &Message::Cancel(assignment.clone()), until)?;
            cleanup = Some(until);
        }
    }
}

pub(super) fn worker_main(path: &Path, parent: u32) -> Result<()> {
    worker::run(path, parent)
}

pub(crate) fn installation_problem() -> Option<&'static str> {
    installation::checked_receipt(&installation::anchor().ok()?).err()
}

/// The command this server was started from. Resolve it at startup: a later
/// installation can replace the running file.
pub(crate) fn installed_command() -> Option<PathBuf> {
    installation::anchor().ok()
}

/// The version now installed at `command`, when it is newer than this server
/// and only a new connection can load it. A version with the same resident
/// contract replaces the worker in place instead.
pub(crate) fn needs_reconnect(command: &Path) -> Option<String> {
    let image = installation::newer(command, env!("CARGO_PKG_VERSION")).ok()??;
    (!loads_in_place(&image)).then_some(image.build)
}

/// The version now installed at `command`, when it is newer than this server.
/// Session grants stay in this server even when a worker can replace it, so
/// they disagree with hooks after any upgrade.
pub(crate) fn newer_installed(command: &Path) -> Option<String> {
    let image = installation::newer(command, env!("CARGO_PKG_VERSION")).ok()??;
    Some(image.build)
}

/// Whether this server can load `image` as its worker without a reconnect.
fn loads_in_place(image: &canonic_mcp_kit::worker::installation::Image) -> bool {
    image.resident == RESIDENT && image.wire == WIRE
}

struct Generation {
    identity: Identity,
    engine: semver::Version,
    frontend: String,
    resident: Weak<mcp::Server>,
    project_id: String,
    contract: Contract,
    channel: Mutex<Option<Channel>>,
    child: Mutex<Child>,
    sequence: AtomicU64,
    _directory: tempfile::TempDir,
    _image: std::fs::File,
}

struct Launch {
    frontend: Identity,
    server: Arc<mcp::Server>,
    contract: Contract,
    catalog: String,
    config: Option<PathBuf>,
}

const MISMATCH: &str = "the installed worker does not match the running Shield server";

/// A new private folder with a held manager root inside it.
fn private_lease(prefix: &str, name: &str) -> Result<(tempfile::TempDir, Root, Lease)> {
    let directory = tempfile::Builder::new().prefix(prefix).tempdir()?;
    let root = Root::explicit(directory.path().join(name))?;
    let lease = Lease::acquire(&root, Duration::ZERO)?;
    Ok((directory, root, lease))
}

impl Launch {
    fn generation(
        &self,
        image: &canonic_mcp_kit::worker::installation::Image,
        until: Instant,
    ) -> Result<Arc<Generation>> {
        let unverified = "the installed worker image could not be verified";
        let image_lease = hold_image(image).map_err(startup::during(unverified))?;
        verify(image, until).map_err(startup::during(unverified))?;
        if !loads_in_place(image) {
            return Err(startup::during(MISMATCH)("resident contract changed"));
        }
        let no_socket = "the worker's private folder or socket could not be created";
        let (directory, root, lease) =
            private_lease("sm-", "w").map_err(startup::during(no_socket))?;
        let endpoint = lease.bind(false).map_err(startup::during(no_socket))?;
        endpoint
            .listener()
            .set_nonblocking(true)
            .map_err(startup::during(no_socket))?;
        let identity = Identity::new(image.build.clone(), WIRE, vec![CAPABILITY.into()])?;
        let engine = semver::Version::parse(&image.build)?;
        let review = self.server.review();
        let child = Command::new(&image.image)
            .args(["mcp", "serve", "--implementation-worker"])
            .arg(root.path())
            .arg("--implementation-parent")
            .arg(std::process::id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(startup::during("the worker process could not be started"))?;
        let pid = child.id();
        let generation = Arc::new(Generation {
            identity,
            engine,
            frontend: self.frontend.manager_id.clone(),
            resident: Arc::downgrade(&self.server),
            project_id: review.project_id.clone(),
            contract: self.contract.clone(),
            channel: Mutex::new(None),
            child: Mutex::new(child),
            sequence: AtomicU64::new(0),
            _directory: directory,
            _image: image_lease,
        });
        let stream = loop {
            if generation.exited()? {
                return Err(startup::during(
                    "the worker process exited before it was ready",
                )("worker did not become ready"));
            }
            if Instant::now() >= until {
                return Err(startup::during("the worker did not become ready in time")(
                    "worker did not become ready",
                ));
            }
            match endpoint.listener().accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL),
                Err(error) => return Err(startup::during(no_socket)(error)),
            }
        };
        let handshake = "the worker did not complete its startup handshake";
        if endpoint::peer_pid(&stream).map_err(startup::during(handshake))? != pid {
            return Err(startup::during(handshake)(
                "worker peer differs from owned child",
            ));
        }
        let mut channel = Channel::new(stream, FRAME)?;
        let boot = Bootstrap {
            frontend: self.frontend.manager_id.clone(),
            worker: generation.identity.manager_id.clone(),
            project: review.project_root.clone(),
            project_id: review.project_id.clone(),
            config: self.config.clone(),
            agent: review.agent.clone(),
            declared_agent: review.declared_agent.clone(),
            reviewed_forms: review.confirmed_mcp_forms,
            session_id: review.session_id.clone(),
            tool_use_id: review.tool_use_id.clone(),
        };
        send(&mut channel, &Message::Start(boot), until).map_err(startup::during(handshake))?;
        match wire::receive(&mut channel, FRAME, until).map_err(startup::during(handshake))? {
            Message::Ready {
                build,
                resident,
                wire,
                catalog,
            } if build == image.build
                && resident == RESIDENT
                && wire == WIRE
                && catalog == self.catalog => {}
            _ => {
                return Err(startup::during(MISMATCH)(
                    "worker readiness contract differs",
                ));
            }
        }
        verify(image, until).map_err(startup::during(unverified))?;
        *generation
            .channel
            .lock()
            .map_err(|_| "worker channel lock")? = Some(channel);
        Ok(generation)
    }
}

impl Generation {
    fn control(&self, command: &Message, until: Instant) -> Result<()> {
        let mut slot = self.channel.lock().map_err(|_| "worker channel lock")?;
        let channel = slot.as_mut().ok_or("worker channel closed")?;
        send(channel, command, until)?;
        if !matches!(wire::receive(channel, FRAME, until)?, Message::Ack) {
            return Err("worker lifecycle acknowledgement differs".into());
        }
        Ok(())
    }

    fn exchange(
        &self,
        call: wire::Call,
        review: Option<&review::Context>,
        context: &stdio::Context,
    ) -> Result<Message> {
        let mut slot = self.channel.lock().map_err(|_| "worker channel lock")?;
        let channel = slot.as_mut().ok_or("worker channel closed")?;
        exchange(channel, call, review, context)
    }

    fn reap(&self, until: Instant) -> process::Result<()> {
        self.channel
            .lock()
            .map_err(|_| process::Error::Worker)?
            .take();
        let mut child = self.child.lock().map_err(|_| process::Error::Worker)?;
        if child.try_wait()?.is_none() {
            if let Err(error) = child.kill()
                && child.try_wait()?.is_none()
            {
                return Err(error.into());
            }
            while child.try_wait()?.is_none() {
                if Instant::now() >= until {
                    return Err(process::Error::Worker);
                }
                thread::sleep(POLL);
            }
        }
        Ok(())
    }

    fn assignment(
        &self,
        request: &Request,
        context: &stdio::Context,
    ) -> std::result::Result<wire::Call, RpcError> {
        let sequence = self
            .sequence
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let assignment = wire::Assignment {
            frontend: self.frontend.clone(),
            worker: self.identity.manager_id.clone(),
            sequence,
        };
        wire::Call::new(assignment, request, context)
    }
}

/// Connection-owned because restarting a failed generation must not send the
/// operator's next attempt back through the same broken capture path.
#[derive(Default)]
pub(crate) struct PackUpdateWorker(AtomicBool);

impl PackUpdateWorker {
    pub(crate) fn degraded(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    fn capture(
        &self,
        review: &review::Context,
        reference: Option<&str>,
        context: &stdio::Context,
        exchange: impl FnOnce(Request) -> Result<Option<Message>>,
        reap: impl FnOnce() -> bool,
    ) -> std::result::Result<review::mcp::PackUpdatePlan, serde_json::Value> {
        let check = || {
            context
                .check()
                .map_err(|_| review::mcp::question_error(review, &review::Error::Cancelled))
        };
        let resident = || {
            check()?;
            review::mcp::capture_pack_update(review, reference)
        };
        if self.degraded() {
            return resident();
        }
        check()?;
        let request = Request::Tool(ToolCall {
            name: "pack_update".into(),
            arguments: reference.map_or_else(
                || serde_json::json!({}),
                |reference| serde_json::json!({"reference": reference}),
            ),
            progress_token: None,
        });
        let reason = match exchange(request) {
            Ok(Some(Message::UpdatePlan { plan, .. })) => {
                check()?;
                if plan.is_ok() {
                    crate::diagnostics::trace::count("pack.update.worker_plan", 1);
                }
                return plan.map(|plan| *plan);
            }
            Ok(None | Some(Message::UpdatePlanTooLarge(_))) => {
                // No assignment was sent, or the worker completed acquisition
                // without publishing a review and reported that the plan
                // could not fit the wire. Use the resident's existing bounds.
                return resident();
            }
            Ok(Some(_)) => "Shield received an unexpected pack update worker reply.",
            Err(_) => "Shield lost the pack update worker exchange before receiving a valid plan.",
        };
        let settled = reap();
        check()?;
        if settled {
            self.0.store(true, Ordering::Release);
        }
        Err(review::mcp::pack_update_worker_unavailable(review, reason))
    }
}

impl Drop for Generation {
    fn drop(&mut self) {
        let _ = self.reap(Instant::now() + BUDGET);
    }
}

impl Worker for Generation {
    fn identity(&self) -> &Identity {
        &self.identity
    }
    fn exited(&self) -> process::Result<bool> {
        Ok(self
            .child
            .lock()
            .map_err(|_| process::Error::Worker)?
            .try_wait()?
            .is_some())
    }
    fn prepare(&self, transition: &Transition<'_>) -> process::Result<()> {
        self.control(&Message::Prepare, transition.deadline)
            .map_err(|_| process::Error::Incompatible)
    }
    fn fence(&self, transition: &Transition<'_>) -> process::Result<()> {
        if self.exited()? {
            return Ok(());
        }
        self.control(&Message::Fence, transition.deadline)
            .map_err(|_| process::Error::Worker)
    }
    fn activate(&self, transition: &Transition<'_>) -> process::Result<()> {
        self.control(&Message::Activate, transition.deadline)
            .map_err(|_| process::Error::Worker)
    }
    fn retire(&self, transition: &Transition<'_>) -> process::Result<()> {
        self.reap(transition.deadline)
    }
    fn stop(&self, until: Instant) -> process::Result<()> {
        self.reap(until)
    }
}

impl Implementation for Generation {
    fn contract(&self) -> &Contract {
        &self.contract
    }

    fn call(
        &self,
        request: Request,
        context: &stdio::Context,
    ) -> std::result::Result<Outcome, mcp_worker::Failure> {
        let Some(resident) = self.resident.upgrade() else {
            return Ok(Outcome::Method(Err(rpc("Shield MCP connection closed"))));
        };
        if self.exited().is_ok_and(|exited| exited) {
            // A pending human form can pin an exited generation. The resident
            // still has its authenticated engine contract and can serve calls.
            let _engine = crate::policy::engine::enter(Some(self.engine.clone()));
            return Ok(resident.call_with_update(request, context, None));
        }
        if !eligible(&request) || self.project_id != resident.review().project_id {
            let _engine = crate::policy::engine::enter(Some(self.engine.clone()));
            let uncertain = std::cell::Cell::new(false);
            let outcome = resident.call_with_update(
                request,
                context,
                Some(&|review, reference| {
                    resident.pack_update_worker.capture(
                        review,
                        reference,
                        context,
                        |request| {
                            self.assignment(&request, context)
                                .ok()
                                .map(|call| self.exchange(call, Some(review), context))
                                .transpose()
                        },
                        || {
                            let settled = self.reap(Instant::now() + BUDGET).is_ok();
                            uncertain.set(!settled);
                            settled
                        },
                    )
                }),
            );
            return if uncertain.get() {
                Err(mcp_worker::Failure::Uncertain(rpc(
                    "Shield could not verify pack update worker cleanup. Run shield doctor and reconnect the Shield MCP session before retrying.",
                )))
            } else {
                Ok(outcome)
            };
        }
        let Ok(call) = self.assignment(&request, context) else {
            return Ok(Outcome::Method(Err(rpc(
                "Shield inspection request could not be dispatched",
            ))));
        };
        let assignment = call.assignment.clone();
        let outcome = self.exchange(call, None, context).and_then(|reply| {
            let Message::Reply(reply) = reply else {
                return Err("unexpected worker inspection result".into());
            };
            Ok(reply.outcome(&assignment, context).map_err(wire_error)?)
        });
        outcome.or_else(|_| {
            let error = rpc(
                "Shield inspection worker disconnected; reconnect the Shield MCP session if the worker does not recover",
            );
            if self.reap(Instant::now() + BUDGET).is_ok() {
                // Exact reaping settles the inspection. Resident approval
                // continuations must remain callable while they pin this
                // generation and defer even a same-build restart.
                Ok(Outcome::Method(Err(error)))
            } else {
                Err(mcp_worker::Failure::Uncertain(error))
            }
        })
    }
}

pub(crate) struct Runtime {
    pub(crate) frontend: Arc<mcp_worker::Frontend>,
    stop: Arc<AtomicBool>,
    observer: Option<JoinHandle<()>>,
    _directory: tempfile::TempDir,
}

impl Runtime {
    pub(crate) fn start(
        server: &Arc<mcp::Server>,
        catalog: &Catalog,
        options: &stdio::Options,
    ) -> Result<Option<Self>> {
        let anchor = installation::anchor()?;
        let Some(image) = installation::checked_receipt(&anchor).inspect_err(|detail| {
            let _ = server
                .worker_startup_issue
                .set(review::McpWorkerIssue::Installation(detail));
        })?
        else {
            return Ok(None);
        };
        let (directory, _, lease) = private_lease("sf-", "f").map_err(startup::during(
            "the server's private folder could not be created",
        ))?;
        let review = server.review();
        let project = Path::new(&review.project_root);
        let args = crate::layout::launch_args(project)?;
        let launch = Launch {
            frontend: Identity::new(
                env!("CARGO_PKG_VERSION").into(),
                WIRE,
                vec!["shield-mcp-frontend".into()],
            )?,
            server: server.clone(),
            contract: Contract::new(
                catalog,
                options,
                serde_json::json!({"resident": RESIDENT}),
                MANIFEST,
            )?,
            catalog: catalog_digest(catalog)?,
            config: args.get(1).map(PathBuf::from),
        };
        // Receipt validation and native readiness each have their own budget.
        let active = launch.generation(&image, Instant::now() + BUDGET)?;
        active
            .control(&Message::Activate, Instant::now() + BUDGET)
            .map_err(startup::during("the worker did not activate"))?;
        let frontend = mcp_worker::Frontend::new(
            lease,
            launch.frontend.clone(),
            active.clone(),
            mcp_worker::SupervisorOptions {
                preparation: BUDGET,
                activation: BUDGET,
                cleanup: BUDGET,
                capacity: options.lanes.iter().map(|lane| lane.capacity).sum(),
                history: 16,
                history_bytes: 256 * 1024,
            },
            48 * 1024 * 1024,
            128,
        )?;
        let stop = Arc::new(AtomicBool::new(false));
        let controller = frontend.clone();
        let closing = stop.clone();
        let diagnostics = mcp_worker::Diagnostics::stderr("shield")?;
        let observer = thread::Builder::new()
            .name("shield-mcp-update".into())
            .spawn(move || {
                observe(
                    &controller,
                    &launch,
                    &anchor,
                    image,
                    active,
                    &closing,
                    &diagnostics,
                );
            })?;
        Ok(Some(Self {
            frontend,
            stop,
            observer: Some(observer),
            _directory: directory,
        }))
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.frontend.close();
        if let Some(observer) = self.observer.take() {
            observer.thread().unpark();
            let _ = observer.join();
        }
        let _ = self.frontend.shutdown();
    }
}

fn observe(
    frontend: &mcp_worker::Frontend,
    launch: &Launch,
    anchor: &Path,
    mut installed: canonic_mcp_kit::worker::installation::Image,
    mut active: Arc<Generation>,
    stop: &AtomicBool,
    diagnostics: &mcp_worker::Diagnostics,
) {
    let mut sequence = 0_u64;
    let mut refused = None;
    let mut retry = None;
    let mut last_error = None;
    while !stop.load(Ordering::Acquire) {
        let result = (|| -> Result<()> {
            let status = frontend.status()?;
            if status.closing
                || status.work != 0
                || status.held != 0
                || !matches!(
                    status.phase,
                    mcp_worker::Phase::Serving
                        | mcp_worker::Phase::Replaced
                        | mcp_worker::Phase::Deferred
                )
            {
                return Ok(());
            }
            let restart = active.exited()?;
            // A bad or incomplete offer cannot prevent restarting the last
            // admitted image, whose lease we still hold.
            let candidate = if restart {
                None
            } else {
                installation::newer(anchor, &installed.build)?
            };
            let image = match candidate {
                Some(image) if refused.as_ref() != Some(&image) => image,
                _ if restart => installed.clone(),
                _ => return Ok(()),
            };
            if retry
                .as_ref()
                .is_some_and(|(last_image, until)| last_image == &image && Instant::now() < *until)
            {
                return Ok(());
            }
            if !loads_in_place(&image) {
                retry = Some((image.clone(), Instant::now() + RETRY_DELAY));
                let _lease = hold_image(&image)?;
                verify(&image, Instant::now() + BUDGET)?;
                diagnostics.report(format!("Shield {} changed the resident MCP contract. Reconnect the Shield MCP session to load it.", image.build));
                refused = Some(image);
                return Ok(());
            }
            sequence = sequence
                .checked_add(1)
                .ok_or("worker update sequence exhausted")?;
            let request = mcp_worker::Request {
                frontend: launch.frontend.manager_id.clone(),
                sequence,
                selection: mcp_worker::Selection {
                    key: image.digest.clone(),
                    build: image.build.clone(),
                    protocol: WIRE,
                    requires: vec![CAPABILITY.into()],
                },
            };
            let mut successor = None;
            let mut launch_error = None;
            match frontend.replace(
                &request,
                |until| match launch.generation(&image, until) {
                    Ok(worker) => {
                        successor = Some(worker.clone());
                        Ok(worker)
                    }
                    Err(error) => {
                        launch_error = Some(error);
                        Err(process::Error::Incompatible)
                    }
                },
                |_| Ok(()),
            ) {
                Ok(outcome) if outcome.phase == mcp_worker::Phase::Replaced => {
                    active = successor.ok_or("updated Shield worker is missing")?;
                    installed = image;
                    refused = None;
                    retry = None;
                    diagnostics.report(format!(
                        "Shield MCP inspection worker is running Shield {}",
                        installed.build
                    ));
                }
                Ok(_) | Err(mcp_worker::Error::Process(process::Error::HandoverBusy)) => {}
                Err(error) => {
                    retry = Some((image, Instant::now() + RETRY_DELAY));
                    return Err(launch_error.unwrap_or_else(|| error.into()));
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            let message = format!("Shield MCP worker update unavailable: {error}");
            if last_error.as_ref() != Some(&message) {
                diagnostics.report(message.clone());
                last_error = Some(message);
            }
        }
        thread::park_timeout(Duration::from_secs(1));
    }
}
