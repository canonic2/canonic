//! The worker's side: inspect a slot, register a helper, rejoin it, control it.

use super::{
    Evidence, Failure, Mismatch, Outcome, Process, Processes, Report, Result, Target, platform,
    record::{self, Paths, Record, Stored},
    supported,
    wire::{self, Message, Role, Transcript},
};
use crate::{
    Error,
    endpoint::{self, Lease},
    net::Stream,
};
use std::time::{Duration, Instant};

/// How long an exiting helper may take between releasing its lock and leaving
/// the process table before the difference counts as a mismatch.
const SETTLE: Duration = Duration::from_millis(250);

/// What the record in a slot says about its helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// No registration.
    Absent,
    /// The registered helper is alive. Rejoin it.
    Eligible(Processes),
    /// The helper is gone without a confirmed end. Its application may still
    /// be running, and nothing can restore control of it.
    Stale(Processes),
    /// Another version of the library or helper wrote the record.
    Incompatible,
    /// The record cannot be used with this root and target.
    Invalid(Mismatch),
}

/// A slot's state when it was read. Inspection grants no control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inspection {
    pub state: State,
    /// Whether a helper still owns the slot, registered or not.
    pub helper_alive: bool,
}

impl Inspection {
    /// Whether a new helper can use the slot.
    #[must_use]
    pub fn vacant(&self) -> bool {
        self.state == State::Absent && !self.helper_alive
    }
}

/// One slot, used under the root's lease.
pub struct Registration<'a> {
    lease: &'a Lease,
    target: Target,
    paths: Paths,
}

impl<'a> Registration<'a> {
    /// Select a slot without reading or writing it.
    ///
    /// # Errors
    /// Returns `Unsupported` outside macOS and Linux, or `PathTooLong`.
    pub fn new(lease: &'a Lease, target: Target) -> Result<Self> {
        supported()?;
        let paths = Paths::new(&lease.root, &target)?;
        Ok(Self {
            lease,
            target,
            paths,
        })
    }

    /// Read the slot without changing it or contacting the helper.
    ///
    /// # Errors
    /// Returns lease, privacy, process-query or I/O errors.
    pub fn inspect(&self) -> Result<Inspection> {
        self.read(Instant::now() + SETTLE)
            .map(|(inspection, _)| inspection)
    }

    /// Read the slot, giving an exiting helper until `until` to finish.
    fn read(&self, until: Instant) -> Result<(Inspection, Option<Box<Record>>)> {
        self.lease.verify()?;
        let found = |state, helper_alive| Inspection {
            state,
            helper_alive,
        };
        loop {
            let locked = record::locked(&self.paths)?;
            let record = match record::read(&self.paths)? {
                Stored::Absent => return Ok((found(State::Absent, locked), None)),
                Stored::Incompatible => return Ok((found(State::Incompatible, locked), None)),
                Stored::Invalid => {
                    let state = State::Invalid(Mismatch::Record);
                    return Ok((found(state, locked), None));
                }
                Stored::Record(record) => record,
            };
            let alive = record.helper.alive()?;
            if locked != alive && Instant::now() < until {
                // An exiting helper releases its lock first. Look again.
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            let state = match record.mismatch(&self.lease.root.identity()?, &self.target) {
                Some(mismatch) => State::Invalid(mismatch),
                None if locked != alive => State::Invalid(Mismatch::Helper),
                None if alive => State::Eligible(record.processes()),
                None => State::Stale(record.processes()),
            };
            return Ok((found(state, locked || alive), Some(record)));
        }
    }

    /// Forget a registration whose helper is gone. Call this after deciding
    /// what to do about its application.
    ///
    /// # Errors
    /// Returns `Running` while the helper or the recorded application is still
    /// alive, or lease, privacy, process-query and I/O errors. A link or a
    /// file shared with other users is preserved.
    pub fn retire(&self) -> Result<()> {
        self.lease.verify()?;
        record::retire(&self.paths)
    }

    /// Connect to a helper this worker just started, wait for it to launch the
    /// application, and record both. The helper stays unarmed: it ends the
    /// application if the returned value is dropped or this process dies.
    ///
    /// `helper` must come from a native handle the caller still holds, such as
    /// an unreaped [`std::process::Child`].
    ///
    /// # Errors
    /// Returns `Occupied` when a record already exists, `Lost` when the helper
    /// exits, `Mismatch` when another process still answers at the deadline, or
    /// refusal, timeout, cancellation, lease and I/O failures. No failure
    /// changes an earlier record or leaves a partial one. A complete record
    /// can remain after `Lost`, if the application may still be running.
    pub fn publish(
        &self,
        helper: u32,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Pending<'a>> {
        let started = Instant::now();
        let (found, _) = self.read(deadline.min(started + SETTLE))?;
        if found.state != State::Absent {
            return Err(Failure::Occupied);
        }
        let helper = Process::observe(helper)?.ok_or(Failure::Lost)?;
        // A starting helper's socket is absent, then briefly not yet private.
        // Until then an earlier helper that is still cleaning up may answer.
        let starting = |failure: &Failure| {
            transient(failure)
                || matches!(
                    failure,
                    Failure::Kit(Error::PrivatePath) | Failure::Mismatch(Mismatch::Helper)
                )
        };
        let stream = retry(deadline, cancelled, starting, || {
            if !helper.alive()? {
                // Terminal: the caller's helper can no longer answer.
                return Ok(None);
            }
            self.connect(&helper, deadline).map(Some)
        })?
        .ok_or(Failure::Lost)?;
        let opening = Message::Launch {
            versions: vec![wire::VERSION],
            key: self.target.key().into(),
            policy: self.target.policy().into(),
        };
        wire::send(&stream, &opening, deadline)?;
        let Message::Accepted { version } = wire::await_message(&stream, deadline, cancelled)?
        else {
            return Err(Error::Envelope.into());
        };
        if version != wire::VERSION {
            return Err(Failure::Incompatible);
        }
        let Message::Launched { application } = wire::await_message(&stream, deadline, cancelled)?
        else {
            return Err(Error::Envelope.into());
        };
        if !application.alive()? {
            return Err(Failure::Mismatch(Mismatch::Application));
        }
        self.lease.verify()?;
        let record = Record {
            version: record::VERSION,
            key: self.target.key().into(),
            policy: self.target.policy().into(),
            launch: wire::random::<{ record::LAUNCH_BYTES }>()?,
            secret: wire::random::<{ record::SECRET_BYTES }>()?,
            root: self.lease.root.identity()?,
            helper,
            application,
        };
        record::publish(&self.paths, &record, &|| {
            if cancelled() {
                Err(Failure::Cancelled)
            } else if Instant::now() >= deadline {
                Err(Failure::Timeout)
            } else {
                Ok(())
            }
        })?;
        // A helper disconnects before it cleans up. If it is still connected
        // now, its own cleanup will find this record. If not, it may already
        // have looked, so clear up after it here.
        if platform::readable(&stream, Duration::ZERO)? {
            while record.helper.alive()? && Instant::now() < deadline {
                pause(Duration::from_millis(10), cancelled)?;
            }
            let _ = self.retire();
            return Err(Failure::Lost);
        }
        Ok(Pending {
            lease: self.lease,
            stream,
            record,
            started,
        })
    }

    /// Take control of the registered application from its original helper.
    ///
    /// `validate` decides whether the evidence describes the application this
    /// product expects. It runs before any authority changes hands, possibly
    /// more than once. The helper bounds it with [`super::Options::handshake`].
    ///
    /// Transient failures are retried until `deadline`. Taking control fences
    /// the previous controller, whose session can do nothing afterwards.
    ///
    /// # Errors
    /// Returns `Absent`, `Stale`, `Incompatible` or `Mismatch` for the record
    /// or the peer, `Rejected` from the validator, the helper's refusal, or
    /// timeout, cancellation, lease and I/O failures. The record always stays,
    /// and none of these failures stops the application.
    pub fn rejoin(
        &self,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
        mut validate: impl FnMut(&Evidence) -> bool,
    ) -> Result<Session> {
        let started = Instant::now();
        retry(deadline, cancelled, transient, || {
            let (found, record) = self.read(deadline.min(Instant::now() + SETTLE))?;
            let record = match (found.state, record) {
                (State::Eligible(_), Some(record)) => record,
                (State::Absent, _) => return Err(Failure::Absent),
                (State::Incompatible, _) => return Err(Failure::Incompatible),
                (State::Invalid(mismatch), _) => return Err(Failure::Mismatch(mismatch)),
                (State::Eligible(_) | State::Stale(_), _) => return Err(Failure::Stale),
            };
            self.join(&record, started, deadline, cancelled, &mut validate)
        })
    }

    /// Connect to the helper's socket and check that the kernel reports that
    /// exact process at the other end.
    fn connect(&self, helper: &Process, deadline: Instant) -> Result<Stream> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Failure::Timeout);
        }
        let stream = endpoint::connect_local(&self.paths.socket, remaining.min(wire::FRAME))?;
        let peer = Process::observe(endpoint::peer_pid(&stream)?)?.ok_or(Failure::Lost)?;
        if peer != *helper {
            return Err(Failure::Mismatch(Mismatch::Helper));
        }
        Ok(stream)
    }

    fn join(
        &self,
        record: &Record,
        started: Instant,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
        validate: &mut dyn FnMut(&Evidence) -> bool,
    ) -> Result<Session> {
        let stream = self.connect(&record.helper, deadline)?;
        let nonce = wire::random::<16>()?;
        let opening = Message::Join {
            versions: vec![wire::VERSION],
            key: self.target.key().into(),
            policy: self.target.policy().into(),
            launch: record.launch.clone(),
            nonce: nonce.clone(),
        };
        wire::send(&stream, &opening, deadline)?;
        let Message::Challenge {
            version,
            generation,
            nonce: helper_nonce,
            application,
            evidence,
            proof,
        } = wire::await_message(&stream, deadline, cancelled)?
        else {
            return Err(Error::Envelope.into());
        };
        if version != wire::VERSION {
            return Err(Failure::Incompatible);
        }
        let transcript = Transcript {
            target: &self.target,
            launch: &record.launch,
            generation,
            controller_nonce: &nonce,
            helper_nonce: &helper_nonce,
        };
        if !wire::is_hex(&helper_nonce, 32)
            || !transcript.verify(&record.secret, Role::Helper, &proof)?
        {
            return Err(Failure::Mismatch(Mismatch::Proof));
        }
        if application != record.application || !application.alive()? {
            return Err(Failure::Mismatch(Mismatch::Application));
        }
        let evidence = Evidence {
            processes: record.processes(),
            generation,
            detail: evidence,
        };
        if !validate(&evidence) {
            return Err(Failure::Rejected);
        }
        if cancelled() {
            return Err(Failure::Cancelled);
        }
        self.lease.verify()?;
        let proof = transcript.prove(&record.secret, Role::Controller)?;
        wire::send(&stream, &Message::Prove { proof }, deadline)?;
        let Message::Joined {
            generation: granted,
            window_ms,
        } = wire::await_message(&stream, deadline, cancelled)?
        else {
            return Err(Error::Envelope.into());
        };
        // Dropping the stream after a late failure returns the helper to its
        // window, so another verified join can follow.
        self.lease.verify()?;
        if granted != generation {
            return Err(Error::Envelope.into());
        }
        Ok(Session {
            stream: Some(stream),
            report: Report {
                outcome: Outcome::Rejoined,
                generation,
                elapsed: started.elapsed(),
            },
            processes: evidence.processes,
            window: Duration::from_millis(window_ms),
        })
    }
}

/// Failures that a later attempt within the same deadline can outlive.
fn transient(failure: &Failure) -> bool {
    matches!(
        failure,
        Failure::Lost | Failure::Timeout | Failure::Kit(Error::Io(_) | Error::Capacity)
    )
}

/// Repeat an attempt with growing pauses until the deadline, then report the
/// last failure.
fn retry<T>(
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
    again: impl Fn(&Failure) -> bool,
    mut attempt: impl FnMut() -> Result<T>,
) -> Result<T> {
    let mut delay = Duration::from_millis(10);
    loop {
        if cancelled() {
            return Err(Failure::Cancelled);
        }
        let failure = match attempt() {
            Err(failure) if again(&failure) => failure,
            result => return result,
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(failure);
        }
        pause(delay.min(remaining), cancelled)?;
        delay = (delay * 2).min(Duration::from_millis(500));
    }
}

/// Sleep for `delay` unless the caller cancels first.
fn pause(delay: Duration, cancelled: &dyn Fn() -> bool) -> Result<()> {
    let until = Instant::now() + delay;
    loop {
        if cancelled() {
            return Err(Failure::Cancelled);
        }
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(wire::SLICE));
    }
}

/// A recorded launch whose helper is not armed yet. Check the application,
/// then [`Pending::arm`] it. Dropping this makes the helper end the launch.
pub struct Pending<'a> {
    lease: &'a Lease,
    stream: Stream,
    record: Record,
    started: Instant,
}

impl Pending<'_> {
    #[must_use]
    pub fn processes(&self) -> Processes {
        self.record.processes()
    }

    /// Make the application outlive this worker. From here on, losing the
    /// connection opens the helper's recovery window.
    ///
    /// # Errors
    /// Returns lease, transport or refusal failures. After `Lost` or `Timeout`
    /// the helper may or may not be armed: inspect the slot again, and rejoin
    /// if it is still eligible.
    pub fn arm(self, deadline: Instant) -> Result<Session> {
        self.lease.verify()?;
        let processes = self.record.processes();
        let arm = Message::Arm {
            launch: self.record.launch,
            secret: self.record.secret,
        };
        wire::send(&self.stream, &arm, deadline)?;
        let Message::Armed {
            generation,
            window_ms,
        } = wire::await_message(&self.stream, deadline, &|| false)?
        else {
            return Err(Error::Envelope.into());
        };
        Ok(Session {
            stream: Some(self.stream),
            report: Report {
                outcome: Outcome::Registered,
                generation,
                elapsed: self.started.elapsed(),
            },
            processes,
            window: Duration::from_millis(window_ms),
        })
    }
}

/// Exclusive control of one retained application, for as long as the helper
/// accepts no newer controller. Dropping it opens the recovery window.
pub struct Session {
    stream: Option<Stream>,
    report: Report,
    processes: Processes,
    window: Duration,
}

impl Session {
    /// How this session began: `Registered` or `Rejoined`, with its generation.
    #[must_use]
    pub fn report(&self) -> Report {
        self.report
    }

    #[must_use]
    pub fn processes(&self) -> &Processes {
        &self.processes
    }

    /// How long the helper keeps the application once this session is lost.
    #[must_use]
    pub fn window(&self) -> Duration {
        self.window
    }

    /// Confirm that this session still controls a running application.
    ///
    /// # Errors
    /// Returns `Refused(Fenced)` after a newer controller took over,
    /// `Refused(Exited)` after the application ended, or `Lost`, `Timeout` and
    /// I/O failures. Every failure ends this session.
    pub fn check(&mut self, deadline: Instant) -> Result<()> {
        match self.exchange(&Message::Check {}, deadline)? {
            Message::Running {} => Ok(()),
            _ => Err(self.malformed()),
        }
    }

    /// Ask the helper to keep the application for a successor, and end this
    /// session. Losing the connection has the same effect without the reply.
    ///
    /// # Errors
    /// As [`Session::check`].
    pub fn handoff(mut self, deadline: Instant) -> Result<Report> {
        let started = Instant::now();
        match self.exchange(&Message::Handoff {}, deadline)? {
            Message::Retained { .. } => Ok(self.outcome(Outcome::Waiting, started)),
            _ => Err(self.malformed()),
        }
    }

    /// Stop the application through the helper's native handle.
    ///
    /// The report says `Stopped` only when the helper confirmed it. Otherwise
    /// it says `Unverified`: the application may still be running. After an
    /// unconfirmed reply the session stays usable, so the stop can be tried
    /// again. After a lost reply it has ended: rejoin to find out more.
    ///
    /// # Errors
    /// Returns `Lost` when this session had already ended, or the helper's
    /// refusal. Nothing was stopped in either case.
    pub fn stop(&mut self, deadline: Instant) -> Result<Report> {
        let started = Instant::now();
        if self.stream.is_none() {
            return Err(Failure::Lost);
        }
        // Leave time for the reply after the helper's own deadline.
        let remaining = deadline.saturating_duration_since(started);
        let budget = remaining.saturating_sub((remaining / 10).min(Duration::from_secs(1)));
        let request = Message::Stop {
            budget_ms: wire::millis(budget),
        };
        let outcome = match self.exchange(&request, deadline) {
            Ok(Message::Stopped {}) => {
                self.stream = None;
                Outcome::Stopped
            }
            Ok(Message::Unconfirmed {}) => Outcome::Unverified,
            Err(Failure::Refused(code)) => return Err(Failure::Refused(code)),
            Ok(_) | Err(_) => {
                self.stream = None;
                Outcome::Unverified
            }
        };
        Ok(self.outcome(outcome, started))
    }

    fn outcome(&self, outcome: Outcome, started: Instant) -> Report {
        Report {
            outcome,
            generation: self.report.generation,
            elapsed: started.elapsed(),
        }
    }

    fn malformed(&mut self) -> Failure {
        self.stream = None;
        Error::Envelope.into()
    }

    /// Exchange one request and reply. A failure closes the connection, since
    /// a late reply could otherwise answer the next request.
    fn exchange(&mut self, request: &Message, deadline: Instant) -> Result<Message> {
        let stream = self.stream.take().ok_or(Failure::Lost)?;
        // A helper that fenced this session closed its end, so the write can
        // fail while the refusal that explains it is still readable.
        let sent = wire::send(&stream, request, deadline);
        let reply = wire::await_message(&stream, deadline, &|| false);
        match (sent, reply) {
            (_, Err(refused @ Failure::Refused(_))) => Err(refused),
            (Err(failure), _) => Err(failure),
            (Ok(()), reply) => {
                let reply = reply?;
                self.stream = Some(stream);
                Ok(reply)
            }
        }
    }
}
