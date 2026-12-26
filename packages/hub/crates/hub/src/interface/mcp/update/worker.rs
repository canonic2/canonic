//! Inert native worker, authenticated owner loss, and bounded assignment pumps.
use super::{
    Arc, AtomicBool, BUDGET, Base, Bootstrap, Channel, Duration, FRAME, Identity, Instant, Lease,
    MANIFEST, Message, Mutex, Ordering, Outcome, POLL, Path, RESIDENT, Ready, Result, Root, Value,
    WIRE, catalog, catalog_digest, installation, process, receive, send, wire,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    sync::mpsc,
};

#[derive(Default)]
struct State {
    active: AtomicBool,
    fenced: AtomicBool,
    closing: AtomicBool,
    controls: Mutex<BTreeMap<u64, Arc<canonic_mcp_kit::Control>>>,
    seen: Mutex<(u64, BTreeSet<u64>)>,
    connections: std::sync::atomic::AtomicUsize,
    bytes: std::sync::atomic::AtomicUsize,
}

struct Bytes<'a>(&'a std::sync::atomic::AtomicUsize, usize);
impl Drop for Bytes<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::AcqRel);
    }
}
struct Retain<'a> {
    state: &'a State,
    sequence: u64,
    control: Arc<canonic_mcp_kit::Control>,
}
impl Drop for Retain<'_> {
    fn drop(&mut self) {
        self.control.cancel();
        self.state
            .controls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.sequence);
    }
}

impl State {
    fn close(&self) {
        self.active.store(false, Ordering::Release);
        self.closing.store(true, Ordering::Release);
        for control in self
            .controls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
        {
            control.cancel();
        }
    }
    fn admit(&self, sequence: u64, control: Arc<canonic_mcp_kit::Control>) -> Result<()> {
        let mut controls = self
            .controls
            .lock()
            .map_err(|_| anyhow::anyhow!("controls lock"))?;
        anyhow::ensure!(
            self.active.load(Ordering::Acquire) && !self.closing.load(Ordering::Acquire),
            "worker is inert or fenced"
        );
        anyhow::ensure!(controls.len() < 40, "worker capacity");
        let mut seen = self
            .seen
            .lock()
            .map_err(|_| anyhow::anyhow!("assignment lock"))?;
        anyhow::ensure!(
            sequence > seen.0 && !seen.1.contains(&sequence),
            "stale assignment"
        );
        seen.1.insert(sequence);
        while seen.1.len() > 128 {
            let first = *seen.1.first().expect("nonempty seen set");
            seen.1.remove(&first);
            seen.0 = first;
        }
        controls.insert(sequence, control);
        Ok(())
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Authenticate the inert process and retain its independent owner watcher through the bounded listener lifetime"
)]
pub(super) fn serve(path: &Path) -> Result<()> {
    #[cfg(windows)]
    let _containment = process::launch::contain_worker()?;
    let folder = process::endpoint::prepare_directory(
        path.parent()
            .ok_or_else(|| anyhow::anyhow!("bootstrap parent"))?,
    )?;
    let file = crate::workspaces::storage::options()
        .read(true)
        .open(path)?;
    anyhow::ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= MANIFEST as u64,
        "bootstrap size"
    );
    let mut bytes = Vec::new();
    file.take((MANIFEST + 1) as u64).read_to_end(&mut bytes)?;
    let boot: Bootstrap =
        wire::decode(&bytes, MANIFEST).map_err(|_| anyhow::anyhow!("bootstrap format"))?;
    anyhow::ensure!(
        boot.root.parent() == Some(folder.as_path())
            && boot.owner.parent() == Some(folder.as_path()),
        "foreign bootstrap paths"
    );
    installation::adopt(&boot.known);
    installation::verify(&boot.image, Instant::now() + BUDGET)?;
    if boot.manager != boot.image {
        installation::verify(&boot.manager, Instant::now() + BUDGET)?;
    }
    let _manager_image = installation::hold_image(&boot.manager)?;
    anyhow::ensure!(
        installation::current_executable()? == boot.image.image
            && boot.image.resident == RESIDENT
            && boot.image.build == env!("CARGO_PKG_VERSION"),
        "foreign executable build"
    );
    let root = Root::explicit(&boot.root)?;
    let lease = Lease::acquire(&root, Duration::ZERO)?;
    let endpoint = lease.bind(false)?;
    endpoint.listener().set_nonblocking(true)?;
    let owner_root = Root::explicit(&boot.owner)?;
    let owner = process::endpoint::connect(&owner_root, false, BUDGET)?;
    anyhow::ensure!(
        process::endpoint::peer_pid(&owner)? == boot.frontend_pid,
        "foreign frontend owner"
    );
    let identity = Identity {
        manager_id: boot.worker.clone(),
        build: env!("CARGO_PKG_VERSION").into(),
        protocol: WIRE,
        control_version: process::protocol::CONTROL_VERSION,
        capabilities: vec!["hub-command-worker".into()],
    };
    let mut owner_channel = Channel::new(owner.try_clone()?, FRAME)?;
    send(
        &mut owner_channel,
        &Ready {
            nonce: boot.nonce.clone(),
            identity,
            resident: RESIDENT.into(),
            catalog: catalog_digest()?,
            image: installation::current_executable()?,
        },
        Instant::now() + BUDGET,
    )?;
    anyhow::ensure!(
        matches!(
            receive::<Message>(&mut owner_channel, Instant::now() + BUDGET)?,
            Message::Acknowledge
        ),
        "owner acknowledgement"
    );
    drop(owner_channel);
    owner.set_nonblocking(false)?;
    crate::MCP_MANAGER_IMAGE
        .set((boot.manager.build.clone(), boot.manager.image.clone()))
        .map_err(|_| anyhow::anyhow!("worker manager policy already attached"))?;
    let owner_gate = process::core::Admission::new();
    owner_gate.ready();
    let owner_permit = owner_gate.enter(false)?;
    let mut owner_connection = process::owner::Connection::new(owner, owner_permit.hold()?)?;
    drop(owner_permit);
    let state = Arc::new(State::default());
    let watched = state.clone();
    #[cfg(debug_assertions)]
    let watched_owner = boot.frontend.clone();
    std::thread::Builder::new()
        .name("hub-worker-owner".into())
        .spawn(move || {
            // The authenticated silent channel is not inherited by project children.
            // EOF or corruption closes admission; only native EOF proves owner loss.
            loop {
                #[cfg(debug_assertions)]
                let query = if super::faults::take("owner_query", &watched_owner) {
                    Err(process::Error::Worker)
                } else {
                    owner_connection.wait(Duration::from_millis(200))
                };
                #[cfg(not(debug_assertions))]
                let query = owner_connection.wait(Duration::from_millis(200));
                match query {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(_) => {
                        // Query failure proves neither EOF nor handler loss.
                        // Preserve active work and admission; only positive EOF
                        // or the authenticated control path may close the worker.
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
            watched.close();
            let until = Instant::now() + BUDGET;
            while Instant::now() < until
                && !watched
                    .controls
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_empty()
            {
                std::thread::sleep(POLL);
            }
            // Terminate only this exact worker if cooperative cancellation did not
            // settle. Independent manager/guard ownership remains on its own channels.
            if !watched
                .controls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
            {
                std::process::exit(1);
            }
        })?;
    let selection = if boot.explicit {
        crate::features::agents::ProjectSelection::Explicit
    } else {
        crate::features::agents::ProjectSelection::Discovered
    };
    let mut options = super::super::options(&boot.startup, selection)?;
    options
        .session
        .modern
        .as_mut()
        .expect("Hub modern policy")
        .server
        .version
        .clone_from(&boot.frontend_version);
    let decoder = Arc::new(wire::Decoder::new(
        Arc::new(catalog::catalog()?),
        options.session,
    )?);
    let boot = Arc::new(boot);
    let mut idle = POLL;
    while !state.closing.load(Ordering::Acquire) {
        #[cfg(debug_assertions)]
        if state.active.load(Ordering::Acquire)
            && state.connections.load(Ordering::Acquire) == 0
            && super::faults::take("exit_idle", &boot.worker)
        {
            break;
        }
        match endpoint.listener().accept() {
            Ok((stream, _)) => {
                idle = POLL;
                if process::endpoint::peer_pid(&stream).ok() != Some(boot.frontend_pid) {
                    continue;
                }
                let count = state.connections.fetch_add(1, Ordering::AcqRel);
                if count >= 64 {
                    state.connections.fetch_sub(1, Ordering::AcqRel);
                    continue;
                }
                let boot = boot.clone();
                let state = state.clone();
                let decoder = decoder.clone();
                std::thread::Builder::new()
                    .name("hub-worker-channel".into())
                    .spawn(move || {
                        let _ = connection(stream, &boot, &state, &decoder);
                        state.connections.fetch_sub(1, Ordering::AcqRel);
                    })?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(idle);
                idle = (idle * 2).min(Duration::from_millis(100));
            }
            Err(error) => return Err(error.into()),
        }
    }
    state.close();
    let until = Instant::now() + BUDGET;
    while !state
        .controls
        .lock()
        .map_err(|_| anyhow::anyhow!("controls lock"))?
        .is_empty()
    {
        if Instant::now() >= until {
            std::process::exit(1);
        }
        std::thread::sleep(POLL);
    }
    Ok(())
}

fn connection(
    stream: process::net::Stream,
    boot: &Bootstrap,
    state: &State,
    decoder: &wire::Decoder,
) -> Result<()> {
    let mut channel = Channel::new(stream, FRAME)?;
    channel.set_receive_limit(4096)?;
    let until = Instant::now() + BUDGET;
    let auth: Message = receive(&mut channel, until)?;
    let Message::Authenticate {
        nonce,
        worker,
        bytes,
    } = auth
    else {
        anyhow::bail!("missing channel authentication");
    };
    anyhow::ensure!(
        nonce == boot.nonce && worker == boot.worker && bytes <= FRAME,
        "foreign channel authentication"
    );
    let retained_bytes = bytes.max(4096);
    if state
        .bytes
        .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            used.checked_add(retained_bytes)
                .filter(|n| *n <= 16 * 1024 * 1024)
        })
        .is_err()
    {
        send(&mut channel, &Message::Busy, until)?;
        return Ok(());
    }
    let _retained = Bytes(&state.bytes, retained_bytes);
    channel.set_receive_limit(retained_bytes)?;
    let checkpoint = Instant::now();
    send(&mut channel, &Message::Acknowledge, until)?;
    match receive(&mut channel, until)? {
        Message::Control(action) => {
            match action.as_str() {
                "prepare" => anyhow::ensure!(
                    !state.active.load(Ordering::Acquire) && !state.closing.load(Ordering::Acquire),
                    "candidate is not inert"
                ),
                "activate" => {
                    anyhow::ensure!(
                        !state.closing.load(Ordering::Acquire)
                            && !state.fenced.load(Ordering::Acquire),
                        "worker closed or irreversibly fenced"
                    );
                    state.active.store(true, Ordering::Release);
                }
                "fence" => {
                    let _controls = state
                        .controls
                        .lock()
                        .map_err(|_| anyhow::anyhow!("controls lock"))?;
                    state.fenced.store(true, Ordering::Release);
                    state.active.store(false, Ordering::Release);
                }
                _ => anyhow::bail!("unknown lifecycle control"),
            }
            send(&mut channel, &Message::Acknowledge, until)
        }
        Message::Execute {
            call,
            base,
            name,
            arguments,
        } => execute(
            channel, boot, state, decoder, checkpoint, &call, base, &name, &arguments,
        ),
        _ => anyhow::bail!("unexpected private command"),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "One private assignment carries its authenticated channel, original context and prepared command"
)]
fn execute(
    mut channel: Channel,
    boot: &Bootstrap,
    state: &State,
    decoder: &wire::Decoder,
    checkpoint: Instant,
    call: &wire::Call,
    base: Base,
    name: &str,
    arguments: &Value,
) -> Result<()> {
    call.check(&boot.frontend, &boot.worker)
        .map_err(|_| anyhow::anyhow!("foreign assignment"))?;
    let assignment = &call.assignment;
    let control = Arc::new(
        call.remaining_ms
            .map_or_else(canonic_mcp_kit::Control::without_deadline, |ms| {
                canonic_mcp_kit::Control::until(checkpoint + Duration::from_millis(ms))
            }),
    );
    state.admit(assignment.sequence, control.clone())?;
    let retained = Retain {
        state,
        sequence: assignment.sequence,
        control: control.clone(),
    };
    let (progress, updates) = mpsc::sync_channel(16);
    let (result, finished) = mpsc::sync_channel(1);
    let progress_assignment = assignment.clone();
    let sink: wire::ProgressSink = Arc::new(move |count, total, message| {
        if message.is_some_and(|message| message.len() > 4096) {
            return false;
        }
        progress
            .try_send(Message::Progress {
                assignment: progress_assignment.clone(),
                count,
                total,
                message: message.map(str::to_owned),
            })
            .is_ok()
    });
    let reject = |channel: &mut Channel| {
        send(
            channel,
            &Message::Rejected(assignment.clone()),
            Instant::now() + BUDGET,
        )
    };
    let Ok((_, context)) = call.restore(assignment, decoder, control.clone(), Some(sink)) else {
        return reject(&mut channel);
    };
    let documentation = matches!(name, "docs_list" | "docs_search" | "docs_read");
    let cli = if documentation {
        None
    } else {
        let Some(cli) = worker_cli(base, name, arguments) else {
            return reject(&mut channel);
        };
        Some(cli)
    };
    let output_assignment = assignment.clone();
    let tool_name = name.to_owned();
    let docs_arguments = documentation.then(|| arguments.clone());
    let Ok(job) = std::thread::Builder::new()
        .name("hub-worker-command".into())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                #[cfg(debug_assertions)]
                super::faults::hold(&tool_name, &context);
                if let Some(arguments) = docs_arguments {
                    let value = super::super::documentation::call(&tool_name, &arguments, &context);
                    Outcome::Tool(super::super::envelopes::result(value))
                } else {
                    command_outcome(
                        &cli.expect("non-documentation dispatch has a command"),
                        &context,
                    )
                }
            }));
            let reply = outcome
                .ok()
                .and_then(|outcome| wire::Reply::terminal(output_assignment, &outcome, FRAME).ok());
            let _ = result.send(reply);
        })
    else {
        return reject(&mut channel);
    };
    let exchange = forward_reply(
        &mut channel,
        state,
        &control,
        assignment,
        &finished,
        &updates,
        name,
    );
    control.cancel();
    // A channel error never detaches effect execution. Keep its resource slot
    // until the original command actually ends; owner loss has a separate bound.
    let joined = job.join();
    drop(retained);
    anyhow::ensure!(joined.is_ok(), "worker command panicked");
    #[cfg(debug_assertions)]
    if exchange.is_ok() && super::faults::take("observe_reply_close", name) {
        drop(channel);
        super::faults::mark("reply_closed", name);
    }
    exchange
}

fn worker_cli(base: Base, name: &str, arguments: &Value) -> Option<crate::interface::cli::Cli> {
    Some(crate::interface::cli::Cli {
        root: base.root,
        root_explicit: base.explicit,
        config: base.config,
        agent_config: base.agent_config,
        json: true,
        command: super::super::commands::command(name, arguments)?,
    })
}

fn forward_reply(
    channel: &mut Channel,
    state: &State,
    control: &canonic_mcp_kit::Control,
    assignment: &wire::Assignment,
    finished: &mpsc::Receiver<Option<wire::Reply>>,
    updates: &mpsc::Receiver<Message>,
    name: &str,
) -> Result<()> {
    #[cfg(not(debug_assertions))]
    let _ = name;
    let mut cleanup = control.deadline().map(|deadline| deadline + BUDGET);
    loop {
        if let Ok(reply) = finished.try_recv() {
            #[cfg(debug_assertions)]
            anyhow::ensure!(
                !super::faults::take("drop_reply", name),
                "fixture drops settled reply without replay"
            );
            // The handler has returned; queued progress is now stale.
            let reply = reply.ok_or_else(|| anyhow::anyhow!("command outcome is uncertain"))?;
            return send(channel, &Message::Reply(reply), Instant::now() + BUDGET);
        }
        let mut cancel = state.closing.load(Ordering::Acquire);
        if let Some(bytes) = channel.receive()? {
            match wire::decode::<Message>(&bytes, FRAME)
                .map_err(|_| anyhow::anyhow!("invalid control frame"))?
            {
                Message::Cancel(observed) if &observed == assignment => {
                    cancel = true;
                }
                _ => anyhow::bail!("foreign cancellation"),
            }
        }
        if cancel {
            control.cancel();
            let until = Instant::now() + BUDGET;
            cleanup = Some(cleanup.map_or(until, |deadline| deadline.min(until)));
        }
        anyhow::ensure!(
            cleanup.is_none_or(|deadline| Instant::now() < deadline),
            "command cleanup unresolved"
        );
        if let Ok(update) = updates.try_recv() {
            let until = Instant::now() + BUDGET;
            send(
                channel,
                &update,
                cleanup.map_or(until, |deadline| deadline.min(until)),
            )?;
        }
        std::thread::sleep(POLL);
    }
}

fn command_outcome(cli: &crate::interface::cli::Cli, context: &super::Context) -> Outcome {
    let value = if context.check().is_err() {
        super::super::envelopes::failure(2, "cancelled", "Request cancelled before execution")
    } else {
        super::super::command_result(cli, context, Instant::now())
    };
    Outcome::Tool(super::super::envelopes::result(value))
}

#[cfg(test)]
mod tests;
