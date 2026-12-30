//! The helper's side: keep one application and serve one controller at a time.

use super::{
    EVIDENCE_LIMIT, Failure, Outcome, Process, Report, Result, Target, platform,
    record::{self, Lock, Paths},
    supported,
    wire::{self, Code, FRAME, Message, Role, Transcript},
};
use crate::{
    Error,
    endpoint::{self, Identity, Root, RootIdentity},
    frame,
    net::{Listener, Stream},
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Bounds on each phase of a helper's life. All must be positive and no longer
/// than one day. They use the monotonic clock, which stops while the machine
/// sleeps on macOS and Linux.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Waiting for an earlier helper's lock and the first worker's connection.
    pub startup: Duration,
    /// From launching the application to being armed.
    pub arming: Duration,
    /// How long a lost controller's application waits for a successor.
    pub window: Duration,
    /// From a successor's challenge to its proof, including the successor's
    /// own validation.
    pub handshake: Duration,
    /// How often to check that the application is still running.
    pub check: Duration,
    /// Budget for ending an unarmed or expired launch.
    pub cleanup: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            startup: Duration::from_secs(30),
            arming: Duration::from_secs(30),
            window: Duration::from_mins(15),
            handshake: Duration::from_secs(10),
            check: Duration::from_secs(1),
            cleanup: Duration::from_secs(10),
        }
    }
}

const LONGEST: Duration = Duration::from_hours(24);
const FIRST_GENERATION: u64 = 1;

impl Options {
    fn valid(&self) -> bool {
        [
            self.startup,
            self.arming,
            self.window,
            self.handshake,
            self.check,
            self.cleanup,
        ]
        .iter()
        .all(|duration| !duration.is_zero() && *duration <= LONGEST)
    }
}

/// Why the helper asks the product to stop its application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The current controller requested it.
    Requested,
    /// No successor arrived within the window.
    Expired,
    /// The worker that started the launch never armed it.
    Aborted,
}

/// The product's hold on its application, through the original native handle.
/// Never implement these methods by looking up a process ID.
pub trait Custody {
    /// Whether the application behind the handle is still running.
    fn running(&mut self) -> bool;

    /// Fresh evidence for the successor's validator, of at most
    /// [`EVIDENCE_LIMIT`] encoded bytes. It must not contain credentials.
    fn evidence(&mut self) -> Value {
        Value::Null
    }

    /// Stop the application by `deadline`. Return true only once it has
    /// certainly exited.
    fn stop(&mut self, reason: Reason, deadline: Instant) -> bool;
}

/// Who controls the application.
enum Control {
    Held(Stream),
    Waiting(Instant),
}

/// The secret half of an armed launch.
struct Launch {
    id: String,
    secret: String,
}

/// What a controller's message leaves behind.
enum Next {
    Keep,
    Release,
    Stopped,
}

/// The slot's listener. Dropping it removes the socket it published.
struct Socket {
    path: PathBuf,
    identity: Identity,
    listener: Listener,
}

impl Socket {
    fn bind(path: &Path) -> Result<Self> {
        let (listener, identity) = endpoint::bind_socket(path)?;
        Ok(Self {
            path: path.into(),
            identity,
            listener,
        })
    }

    /// Accept one caller, already checked to be this user.
    fn accept(&self) -> Option<Stream> {
        let Ok((stream, _)) = self.listener.accept() else {
            // Out of descriptors, for example. The caller stays pending, so
            // the next wait would return at once.
            std::thread::sleep(Duration::from_millis(20));
            return None;
        };
        endpoint::check_peer(&stream).ok()?;
        stream.set_nonblocking(false).ok()?;
        Some(stream)
    }

    /// Admit the first worker before the application exists.
    fn greet(&self, target: &Target, deadline: Instant) -> Option<Stream> {
        let stream = self.accept()?;
        let refused = match wire::receive_opening(&stream, deadline).ok()? {
            Ok(Message::Launch { key, policy, .. }) => other_target(target, &key, &policy),
            Ok(Message::Join { .. }) => Some(Code::Launch),
            Ok(_) => Some(Code::Invalid),
            Err(code) => Some(code),
        };
        if let Some(code) = refused {
            wire::refuse(&stream, code);
            return None;
        }
        let accepted = Message::Accepted {
            version: wire::VERSION,
        };
        wire::send(&stream, &accepted, deadline).ok()?;
        Some(stream)
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = endpoint::unlink_socket(&self.path, self.identity);
    }
}

fn other_target(target: &Target, key: &str, policy: &str) -> Option<Code> {
    if key != target.key() {
        Some(Code::Key)
    } else if policy != target.policy() {
        Some(Code::Policy)
    } else {
        None
    }
}

/// A helper that owns its slot and has a worker connected, but no application
/// yet. Launch the application, then call [`Helper::run`]. Dropping this value
/// frees the slot.
pub struct Helper {
    worker: Stream,
    slot: Slot,
}

/// Everything a helper holds for its whole life.
struct Slot {
    target: Target,
    options: Options,
    process: Process,
    root: Root,
    identity: RootIdentity,
    paths: Paths,
    // Declared before the lock, so the socket goes while the slot is locked.
    socket: Socket,
    lock: Lock,
}

impl Helper {
    /// Take the slot, publish its socket and wait for the worker that started
    /// this process. The worker has already prepared the root.
    ///
    /// Everything on disk is created here, before an application exists. A
    /// later rejoin needs no new file, so it still works on a full disk.
    ///
    /// # Errors
    /// Returns `Options` for invalid bounds, `Running` when another helper
    /// keeps the slot, `Timeout` when no worker connects, `Unsupported`
    /// outside macOS and Linux, or privacy and I/O errors.
    pub fn start(root: &Root, target: Target, options: Options) -> Result<Self> {
        supported()?;
        if !options.valid() {
            return Err(Failure::Options);
        }
        let deadline = Instant::now() + options.startup;
        let process = Process::observe(std::process::id())?.ok_or(Failure::Lost)?;
        let identity = root.identity()?;
        let paths = Paths::new(root, &target)?;
        let lock = Lock::acquire(&paths, deadline)?;
        let socket = Socket::bind(&paths.socket)?;
        let worker = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Failure::Timeout);
            }
            if platform::wait(&socket.listener, None, remaining)?.0
                && let Some(worker) = socket.greet(&target, deadline)
            {
                break worker;
            }
        };
        Ok(Self {
            worker,
            slot: Slot {
                target,
                options,
                process,
                root: root.clone(),
                identity,
                paths,
                socket,
                lock,
            },
        })
    }

    /// Keep the application until it ends, a controller stops it, or the
    /// recovery window expires. Call this straight after launching the
    /// application, while `custody` holds its native handle.
    ///
    /// `observe` receives every report, including the returned one. After
    /// `Unverified` the application may still be running and its record stays
    /// in place as evidence.
    ///
    /// # Errors
    /// Returns an error only when the application's identity cannot be read.
    /// It has then been asked to stop with [`Reason::Aborted`].
    pub fn run(
        self,
        application: u32,
        custody: &mut dyn Custody,
        observe: &mut dyn FnMut(Report),
    ) -> Result<Report> {
        let Self { worker, slot } = self;
        let mut log = Log {
            observe,
            since: Instant::now(),
        };
        let application = match Process::observe(application) {
            Ok(Some(application)) => application,
            Ok(None) => return Ok(slot.abort(custody, &mut log)),
            Err(failure) => {
                slot.abort(custody, &mut log);
                return Err(failure);
            }
        };
        Ok(match slot.arm(worker, &application, custody) {
            Some((worker, launch)) => slot.serve(worker, &launch, &application, custody, &mut log),
            None => slot.abort(custody, &mut log),
        })
    }
}

impl Slot {
    fn window_ms(&self) -> u64 {
        wire::millis(self.options.window)
    }

    /// Announce the application and wait to be armed. `None` means that the
    /// worker died, gave up or took too long, or that the application exited.
    fn arm(
        &self,
        worker: Stream,
        application: &Process,
        custody: &mut dyn Custody,
    ) -> Option<(Stream, Launch)> {
        let deadline = Instant::now() + self.options.arming;
        let launched = Message::Launched {
            application: application.clone(),
        };
        wire::send(&worker, &launched, deadline).ok()?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || !custody.running() {
                return None;
            }
            if platform::readable(&worker, remaining.min(self.options.check)).ok()? {
                break;
            }
        }
        let Message::Arm { launch, secret } = wire::receive(&worker, deadline).ok()? else {
            wire::refuse(&worker, Code::Invalid);
            return None;
        };
        if !wire::is_hex(&launch, 2 * record::LAUNCH_BYTES)
            || !wire::is_hex(&secret, 2 * record::SECRET_BYTES)
        {
            wire::refuse(&worker, Code::Invalid);
            return None;
        }
        // Armed from here on: a lost reply reads as a lost controller.
        let armed = Message::Armed {
            generation: FIRST_GENERATION,
            window_ms: self.window_ms(),
        };
        let _ = wire::send(&worker, &armed, Instant::now() + FRAME);
        Some((worker, Launch { id: launch, secret }))
    }

    fn abort(&self, custody: &mut dyn Custody, log: &mut Log<'_>) -> Report {
        self.cleanup(0, Reason::Aborted, Outcome::Aborted, custody, log)
    }

    /// End a launch nobody controls, and report whether that was confirmed.
    fn cleanup(
        &self,
        generation: u64,
        reason: Reason,
        confirmed: Outcome,
        custody: &mut dyn Custody,
        log: &mut Log<'_>,
    ) -> Report {
        if custody.stop(reason, Instant::now() + self.options.cleanup) {
            self.forget();
            log.report(confirmed, generation)
        } else {
            log.report(Outcome::Unverified, generation)
        }
    }

    /// Remove this launch's record after a confirmed end. If that fails, the
    /// record reads as stale, which asks for a decision but starts nothing.
    fn forget(&self) {
        let _ = record::retire_own(&self.paths, &self.process);
    }

    fn serve(
        &self,
        worker: Stream,
        launch: &Launch,
        application: &Process,
        custody: &mut dyn Custody,
        log: &mut Log<'_>,
    ) -> Report {
        let mut generation = FIRST_GENERATION;
        let mut control = Control::Held(worker);
        log.report(Outcome::Registered, generation);
        loop {
            if !custody.running() {
                self.forget();
                if let Control::Held(controller) = &control {
                    wire::refuse(controller, Code::Exited);
                }
                return log.report(Outcome::Exited, generation);
            }
            let (controller, timeout) = match &control {
                Control::Held(controller) => (Some(controller), self.options.check),
                Control::Waiting(until) => {
                    let remaining = until.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        let expired = Reason::Expired;
                        return self.cleanup(generation, expired, Outcome::TimedOut, custody, log);
                    }
                    (None, remaining.min(self.options.check))
                }
            };
            // A failed wait must not end a retained application, nor spin.
            let (caller, message) = platform::wait(&self.socket.listener, controller, timeout)
                .unwrap_or_else(|_| {
                    std::thread::sleep(timeout);
                    (false, false)
                });
            if message && let Some(controller) = controller {
                match self.operate(controller, custody) {
                    Next::Keep => {}
                    Next::Release => {
                        control = Control::Waiting(Instant::now() + self.options.window);
                        log.report(Outcome::Waiting, generation);
                    }
                    Next::Stopped => return log.report(Outcome::Stopped, generation),
                }
            }
            if caller {
                // A caller without proof never extends a running window.
                let until = match &control {
                    Control::Held(_) => Instant::now() + self.options.handshake + FRAME,
                    Control::Waiting(until) => *until,
                };
                let next = generation + 1;
                if let Some(successor) = self.admit(next, launch, application, custody, until) {
                    // Disconnect the old controller before granting the new one.
                    if let Control::Held(previous) = control {
                        wire::refuse(&previous, Code::Fenced);
                    }
                    generation = next;
                    let joined = Message::Joined {
                        generation,
                        window_ms: self.window_ms(),
                    };
                    // If this fails, the next read finds the connection closed.
                    let _ = wire::send(&successor, &joined, Instant::now() + FRAME);
                    control = Control::Held(successor);
                    log.report(Outcome::Rejoined, generation);
                }
            }
        }
    }

    /// Perform one request from the current controller.
    fn operate(&self, controller: &Stream, custody: &mut dyn Custody) -> Next {
        let Ok(request) = wire::receive(controller, Instant::now() + FRAME) else {
            return Next::Release;
        };
        let reply = match request {
            Message::Check {} => Message::Running {},
            Message::Handoff {} => {
                let retained = Message::Retained {
                    window_ms: self.window_ms(),
                };
                let _ = wire::send(controller, &retained, Instant::now() + FRAME);
                return Next::Release;
            }
            Message::Stop { budget_ms } => {
                let budget = Duration::from_millis(budget_ms).min(LONGEST);
                if custody.stop(Reason::Requested, Instant::now() + budget) {
                    // Forget first, so a confirmed stop never reads as stale.
                    self.forget();
                    let _ = wire::send(controller, &Message::Stopped {}, Instant::now() + FRAME);
                    return Next::Stopped;
                }
                Message::Unconfirmed {}
            }
            _ => {
                wire::refuse(controller, Code::Invalid);
                return Next::Release;
            }
        };
        match wire::send(controller, &reply, Instant::now() + FRAME) {
            Ok(()) => Next::Keep,
            Err(_) => Next::Release,
        }
    }

    /// Return a caller that proved it holds this launch's registration.
    fn admit(
        &self,
        generation: u64,
        launch: &Launch,
        application: &Process,
        custody: &mut dyn Custody,
        until: Instant,
    ) -> Option<Stream> {
        let stream = self.socket.accept()?;
        let refused = match self.challenge(&stream, generation, launch, application, custody, until)
        {
            Ok(None) => return Some(stream),
            Ok(Some(code)) => code,
            Err(_) => return None,
        };
        wire::refuse(&stream, refused);
        None
    }

    fn challenge(
        &self,
        stream: &Stream,
        generation: u64,
        launch: &Launch,
        application: &Process,
        custody: &mut dyn Custody,
        until: Instant,
    ) -> Result<Option<Code>> {
        let (key, policy, id, controller_nonce) = match wire::receive_opening(stream, until)? {
            Ok(Message::Join {
                key,
                policy,
                launch,
                nonce,
                ..
            }) => (key, policy, launch, nonce),
            Ok(Message::Launch { .. }) => return Ok(Some(Code::Busy)),
            Ok(_) => return Ok(Some(Code::Invalid)),
            Err(code) => return Ok(Some(code)),
        };
        if let Some(code) = other_target(&self.target, &key, &policy) {
            return Ok(Some(code));
        }
        if id != launch.id {
            return Ok(Some(Code::Launch));
        }
        if !wire::is_hex(&controller_nonce, 32) {
            return Ok(Some(Code::Invalid));
        }
        if !self.in_place() {
            return Ok(Some(Code::Root));
        }
        let evidence = custody.evidence();
        if frame::encode_json(&evidence, EVIDENCE_LIMIT).is_err() {
            return Ok(Some(Code::Evidence));
        }
        let helper_nonce = wire::random::<16>()?;
        let transcript = Transcript {
            target: &self.target,
            launch: &launch.id,
            generation,
            controller_nonce: &controller_nonce,
            helper_nonce: &helper_nonce,
        };
        let challenge = Message::Challenge {
            version: wire::VERSION,
            generation,
            nonce: helper_nonce.clone(),
            application: application.clone(),
            evidence,
            proof: transcript.prove(&launch.secret, Role::Helper)?,
        };
        wire::send(stream, &challenge, until)?;
        let until = until.min(Instant::now() + self.options.handshake);
        let Message::Prove { proof } = wire::await_message(stream, until, &|| false)? else {
            return Err(Error::Envelope.into());
        };
        if !transcript.verify(&launch.secret, Role::Controller, &proof)? {
            return Ok(Some(Code::Proof));
        }
        // The successor's validation took time. Check the root once more.
        Ok((!self.in_place()).then_some(Code::Root))
    }

    /// Whether a worker leases the original root and the slot still names this
    /// helper's lock. A copied or replaced root must not gain control.
    fn in_place(&self) -> bool {
        self.root
            .identity()
            .is_ok_and(|identity| identity == self.identity)
            && self.root.leased().unwrap_or(false)
            && self.lock.current(&self.paths)
    }
}

/// Reports with the time since the previous one.
struct Log<'a> {
    observe: &'a mut dyn FnMut(Report),
    since: Instant,
}

impl Log<'_> {
    fn report(&mut self, outcome: Outcome, generation: u64) -> Report {
        let now = Instant::now();
        let report = Report {
            outcome,
            generation,
            elapsed: now.saturating_duration_since(self.since),
        };
        self.since = now;
        (self.observe)(report);
        report
    }
}
