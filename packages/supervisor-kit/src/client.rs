//! Non-launching inspection, explicit connect-or-start and one-shot requests.

use crate::{
    Error, Result,
    endpoint::{self, Root},
    frame,
    launch::{Launched, Launcher},
    net::Stream,
    protocol::{Code, Control, Identity, Reply, Request},
    version::Version,
};
use std::{
    net::Shutdown,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

/// Longest pause between readiness probes during a wait's first second.
const STARTUP_POLL: Duration = Duration::from_millis(10);
/// How long a readiness wait keeps probing at [`STARTUP_POLL`].
const STARTUP_WINDOW: Duration = Duration::from_secs(1);
/// Longest pause between probes otherwise.
const MAX_POLL: Duration = Duration::from_millis(100);

/// Readiness and per-frame deadlines; polling uses capped exponential backoff.
pub struct Options {
    /// Overall probe budget, shared by connection, writes and both reply frames.
    pub readiness: Duration,
    /// Per-frame read/write budget, capped by remaining readiness time for probes.
    pub io: Duration,
    pub frame_limit: usize,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            readiness: Duration::from_secs(15),
            io: Duration::from_secs(3),
            frame_limit: frame::DEFAULT_LIMIT,
        }
    }
}

/// Result of an explicit upgrade probe. Busy managers are never killed or drained implicitly.
#[derive(Debug)]
pub enum Upgrade {
    /// Admission was atomically closed on the targeted empty incarnation.
    Retired,
    /// Live obligations prevented replacement. Compatible work may continue.
    Busy {
        identity: Identity,
        compatible: bool,
        blockers: serde_json::Value,
    },
}

/// Ask an older manager to retire after the product decides an upgrade is wanted.
/// The retirement request targets the observed incarnation; a busy compatible
/// manager remains usable, and an incompatible one keeps its control surface.
///
/// # Errors
/// Returns `StaleManager` if the observed incarnation was replaced before the
/// retirement request, or non-launching control, transport and malformed-reply
/// errors. A stale refusal leaves the replacement untouched.
pub fn upgrade(
    root: &Root,
    protocol: u32,
    requires: &[String],
    options: &Options,
) -> Result<Upgrade> {
    let identity = connect(root, None, options)?;
    let reply = control(
        root,
        &Control {
            control_version: 1,
            request_id: "upgrade-retire".into(),
            action: "retire_if_empty".into(),
            requires: vec![],
            manager_id: Some(identity.manager_id.clone()),
            arguments: serde_json::Value::Null,
        },
        options,
    )?;
    if reply.code == Some(Code::StaleManager) {
        return Err(Error::StaleManager);
    }
    match reply
        .data
        .get("retired")
        .and_then(serde_json::Value::as_bool)
    {
        Some(true) => Ok(Upgrade::Retired),
        Some(false) => Ok(Upgrade::Busy {
            compatible: identity.require(protocol, requires).is_ok(),
            identity,
            blockers: reply.data["blockers"].clone(),
        }),
        None => Err(Error::Envelope),
    }
}

/// Connect or explicitly start. This sends no application request.
/// Each readiness wait activates its launcher at most once; a child that has
/// not acquired its lease yet is still starting, not evidence for another launch.
///
/// # Errors
/// Returns `Absent` without a launcher, `Starting` at the deadline, `Exited`
/// when the process it launched failed before readiness, `Draining`
/// during inspection, or
/// identity/transport errors or launch failure. Successful readiness requires
/// a control identity reply, not merely an existing socket pathname.
pub fn connect(
    root: &Root,
    launcher: Option<&dyn Launcher>,
    options: &Options,
) -> Result<Identity> {
    connect_until(root, launcher, options, Instant::now() + options.readiness)
}

/// Connect or explicitly start and retain the successful identity observation.
///
/// # Errors
/// Returns the same startup and transport errors as [`connect`].
pub fn connect_observed(
    root: &Root,
    launcher: Option<&dyn Launcher>,
    options: &Options,
) -> Result<crate::protocol::IdentityObservation> {
    observe_until(root, launcher, options, Instant::now() + options.readiness)
}

/// Connect using a release version, retiring an older manager without killing work.
/// An empty older manager exits immediately and the supplied launcher starts a
/// replacement after lease release. A busy one keeps serving and remembers to
/// retire once its work and holds settle. Check the returned identity's ordinary
/// protocol and capabilities before sending product work.
///
/// This explicitly permits startup and retirement. Read-only inspection uses
/// [`connect`] without a launcher instead.
///
/// # Errors
/// Returns `InvalidVersion` for unorderable release labels, connection/control
/// failures, `Exited` when a launched replacement failed before readiness, or
/// `Starting` at the shared readiness deadline. A launcher that
/// starts another older manager returns `Incompatible`, without restart churn.
pub fn connect_versioned(
    root: &Root,
    launcher: &dyn Launcher,
    build: &str,
    options: &Options,
) -> Result<Identity> {
    let candidate = Version::parse(build)?;
    let deadline = Instant::now() + options.readiness;
    let mut retirement_target = None;
    let mut delay = Duration::from_millis(2);
    loop {
        let result = connect_until(root, Some(launcher), options, deadline);
        let identity = match result {
            Err(Error::Draining) => {
                pause_replacement(&mut delay, deadline)?;
                continue;
            }
            Err(Error::OutcomeUnknown(id)) if id == "readiness" => {
                pause_replacement(&mut delay, deadline)?;
                continue;
            }
            other => other?,
        };
        if !candidate.is_newer_than(&Version::parse(&identity.build)?) {
            return Ok(identity);
        }
        if retirement_target
            .as_ref()
            .is_some_and(|target| target != &identity.manager_id)
        {
            return Err(Error::Incompatible);
        }
        retirement_target = Some(identity.manager_id.clone());
        let reply = control_before(
            root,
            &version_retirement_request(&identity, build),
            options,
            deadline,
        );
        let reply = match reply {
            Err(Error::Absent | Error::Starting | Error::Draining | Error::Capacity) => {
                pause_replacement(&mut delay, deadline)?;
                continue;
            }
            // The next identity probe decides whether the refusal is lasting.
            Err(error) if socket_closing(&error) => {
                pause_replacement(&mut delay, deadline)?;
                continue;
            }
            Err(Error::OutcomeUnknown(id)) if id == "version-retire" => {
                // Version retirement is idempotent and incarnation-checked.
                // Reobserve identity before retrying; product work is never sent.
                pause_replacement(&mut delay, deadline)?;
                continue;
            }
            other => other?,
        };
        if reply.code == Some(Code::StaleManager) {
            pause_replacement(&mut delay, deadline)?;
            continue;
        }
        match reply
            .data
            .get("retired")
            .and_then(serde_json::Value::as_bool)
        {
            Some(false) => return Ok(identity),
            Some(true) => {}
            None => return Err(Error::Envelope),
        }
        pause_replacement(&mut delay, deadline)?;
    }
}

fn version_retirement_request(identity: &Identity, build: &str) -> Control {
    let supported = identity
        .capabilities
        .iter()
        .any(|c| c == crate::protocol::VERSION_RETIREMENT);
    Control {
        control_version: 1,
        request_id: "version-retire".into(),
        action: if supported {
            "retire_if_older"
        } else {
            "retire_if_empty"
        }
        .into(),
        requires: if supported {
            vec![crate::protocol::VERSION_RETIREMENT.into()]
        } else {
            vec![]
        },
        manager_id: Some(identity.manager_id.clone()),
        arguments: if supported {
            serde_json::json!({"version":build})
        } else {
            serde_json::Value::Null
        },
    }
}

fn pause_replacement(delay: &mut Duration, deadline: Instant) -> Result<()> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(Error::Starting);
    }
    std::thread::sleep((*delay).min(remaining));
    *delay = (*delay * 2).min(MAX_POLL);
    Ok(())
}

/// Whether a connection was refused as Windows refuses it while an owner
/// deletes its socket. The refusal precedes any request, so retrying is safe.
pub(crate) fn socket_closing(error: &Error) -> bool {
    #[cfg(windows)]
    {
        matches!(error, Error::Io(error) if crate::windows::deletion_pending(error))
    }
    #[cfg(unix)]
    {
        let _ = error;
        false
    }
}

pub(crate) fn connect_until(
    root: &Root,
    launcher: Option<&dyn Launcher>,
    options: &Options,
    deadline: Instant,
) -> Result<Identity> {
    observe_until(root, launcher, options, deadline).map(|observed| observed.identity)
}

fn observe_until(
    root: &Root,
    launcher: Option<&dyn Launcher>,
    options: &Options,
    deadline: Instant,
) -> Result<crate::protocol::IdentityObservation> {
    observe_cancellable(root, launcher, options, deadline, &|| false)
}

pub(crate) fn observe_cancellable(
    root: &Root,
    launcher: Option<&dyn Launcher>,
    options: &Options,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<crate::protocol::IdentityObservation> {
    let started = Instant::now();
    let mut delay = Duration::from_millis(2);
    let mut child: Option<Launched> = None;
    let mut refused_unheld = false;
    loop {
        let refused_before = std::mem::take(&mut refused_unheld);
        if cancelled() || Instant::now() >= deadline {
            return Err(Error::Starting);
        }
        let result = control_before(
            root,
            &Control {
                control_version: 1,
                request_id: "readiness".into(),
                action: "identity".into(),
                requires: vec![],
                manager_id: None,
                arguments: serde_json::Value::Null,
            },
            options,
            deadline,
        );
        if cancelled() || Instant::now() >= deadline {
            return Err(Error::Starting);
        }
        match result {
            Ok(reply) => {
                if matches!(
                    reply.data["lifecycle"].as_str(),
                    Some("draining" | "exiting")
                ) {
                    if launcher.is_none() {
                        return Err(Error::Draining);
                    }
                    pause_replacement(&mut delay, deadline)?;
                    continue;
                }
                return serde_json::from_value(reply.data).map_err(|_| Error::Envelope);
            }
            Err(Error::Absent | Error::Starting) => {
                let Some(launcher) = launcher else {
                    return result.map(|_| unreachable!());
                };
                if cancelled() || Instant::now() >= deadline {
                    return Err(Error::Starting);
                }
                // Wait for any existing holder to finish before activating.
                // After activation, an unheld lease may mean the child is still
                // starting; once the child has failed, it means nothing is.
                // A child that lost the lease to another holder may exit
                // unsuccessfully too, so a held lease keeps the wait going.
                match &mut child {
                    None if !root.leased()? => child = Some(launcher.launch()?),
                    Some(started) if started.exited() && !root.leased()? => {
                        if let Some(status) = started.failure() {
                            return Err(Error::Exited(status));
                        }
                    }
                    _ => {}
                }
                std::thread::sleep(delay.min(deadline.saturating_duration_since(Instant::now())));
                // A manager usually becomes ready within its first second, so
                // probe often enough there that readiness is seen promptly.
                let cap = if started.elapsed() < STARTUP_WINDOW {
                    STARTUP_POLL
                } else {
                    MAX_POLL
                };
                delay = (delay * 2).min(cap);
            }
            Err(Error::Capacity) if Instant::now() < deadline => {
                std::thread::sleep(delay.min(deadline.saturating_duration_since(Instant::now())));
                delay = (delay * 2).min(MAX_POLL);
            }
            Err(Error::Draining) if launcher.is_some() => {
                pause_replacement(&mut delay, deadline)?;
            }
            Err(Error::OutcomeUnknown(id)) if launcher.is_some() && id == "readiness" => {
                pause_replacement(&mut delay, deadline)?;
            }
            // An owner unpublishes its socket before releasing its lease. It
            // can release between this probe and the lease check, so only a
            // second consecutive refusal without a holder is lasting.
            Err(error) if launcher.is_some() && socket_closing(&error) => {
                if !root.leased()? {
                    if refused_before {
                        return Err(error);
                    }
                    refused_unheld = true;
                }
                pause_replacement(&mut delay, deadline)?;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Issue a control without ever starting a manager.
///
/// # Errors
/// Returns absence, startup, transport, malformed-envelope or control refusal errors.
pub fn control(root: &Root, request: &Control, options: &Options) -> Result<Reply> {
    control_until(root, request, options, None, |_| Ok(()))
}

/// Issue a control with one deadline shared by connection and all frames.
/// The per-frame limits still apply.
///
/// # Errors
/// Returns the same errors as [`control`], including a timeout if the deadline
/// expires before the exchange completes.
pub fn control_before(
    root: &Root,
    request: &Control,
    options: &Options,
    deadline: Instant,
) -> Result<Reply> {
    control_before_verified(root, request, options, deadline, |_| Ok(()))
}

/// Issue a deadline-bound control after authenticating the connected stream.
/// `verify` runs before any request frame is sent. It can bind the kernel peer
/// identity to a process the product already observed.
/// # Errors
/// Returns the same errors as [`control_before`] or the verifier's refusal.
pub fn control_before_verified(
    root: &Root,
    request: &Control,
    options: &Options,
    deadline: Instant,
    verify: impl FnOnce(&Stream) -> Result<()>,
) -> Result<Reply> {
    control_until(root, request, options, Some(deadline), verify)
}

fn control_until(
    root: &Root,
    request: &Control,
    options: &Options,
    deadline: Option<Instant>,
    verify: impl FnOnce(&Stream) -> Result<()>,
) -> Result<Reply> {
    let timeout = if let Some(until) = deadline {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::Starting);
        }
        options.io.min(remaining)
    } else {
        options.io
    };
    let mut stream = endpoint::connect_for_exchange(root, true, timeout)?;
    verify(&stream)?;
    exchange(&mut stream, request, &request.request_id, options, deadline)
}

/// Send one product request exactly once, preserving its stable ID on ambiguity.
///
/// # Errors
/// Returns definite refusal codes or `OutcomeUnknown` after any partial send or
/// lost acknowledgement/result. Failure to receive admission alone is NOT proof
/// that the server never ran the request: its acknowledgement may have been lost.
pub fn call(root: &Root, request: &Request, options: &Options) -> Result<Reply> {
    call_until(root, request, options, None)
}

/// Complete a handoff handshake and return its reply plus a checked open stream.
/// The stream is blocking with handshake timeouts cleared. Product code owns
/// subsequent framing, deadlines and closure; this function never replays work.
/// No product bytes are read beyond the two handshake frames.
///
/// # Errors
/// Returns connection, capability, capacity and transport errors, `OutcomeUnknown`
/// on an ambiguous handshake, or `HandoffRefused` with the manager's error reply.
pub fn open(root: &Root, request: &Request, options: &Options) -> Result<(Reply, Stream)> {
    open_cancellable(root, request, options, None)
}

/// Open a handoff, closing the underlying connection if the caller cancels.
/// The manager observes the closure while it is preparing the handoff.
///
/// # Errors
/// Returns the same errors as [`open`]. Cancellation after transmission may
/// produce `OutcomeUnknown`.
pub fn open_cancellable(
    root: &Root,
    request: &Request,
    options: &Options,
    cancelled: Option<&(dyn Fn() -> bool + Sync)>,
) -> Result<(Reply, Stream)> {
    let mut request = request.clone();
    if !request
        .requires
        .iter()
        .any(|c| c == crate::protocol::CONNECTION_HANDOFF)
    {
        request
            .requires
            .push(crate::protocol::CONNECTION_HANDOFF.into());
    }
    let id = request.request_id.clone();
    let mut stream = endpoint::connect_for_exchange(root, false, options.io)?;
    let request = crate::protocol::ConnectionRequest {
        connection: request,
    };
    let reply = if let Some(cancelled) = cancelled {
        let owner = stream.try_clone()?;
        std::thread::scope(|scope| {
            let (done, pending) = std::sync::mpsc::channel::<()>();
            std::thread::Builder::new().spawn_scoped(scope, move || {
                loop {
                    if cancelled() {
                        let _ = owner.shutdown(Shutdown::Both);
                        return;
                    }
                    if pending.recv_timeout(Duration::from_millis(25))
                        != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                    {
                        return;
                    }
                }
            })?;
            let result = exchange(&mut stream, &request, &id, options, None);
            drop(done);
            result
        })?
    } else {
        exchange(&mut stream, &request, &id, options, None)?
    };
    if reply.code.is_some() || reply.accepted.is_some() {
        return Err(Error::HandoffRefused(Box::new(reply)));
    }
    crate::connection::clear_deadlines(&stream)?;
    Ok((reply, stream))
}

/// Send one product request and return once the manager acknowledged it,
/// without waiting for its result. The caller may wait for the result on one
/// thread and abandon the request from another, for example when its own
/// caller is cancelled: abandoning closes the connection, which the manager
/// observes as the client's departure. The result wait may use a separate
/// timeout. This never replays work.
///
/// # Errors
/// As [`call`] before the acknowledgement: definite refusal codes, or
/// `OutcomeUnknown` after a partial send or a lost acknowledgement.
pub fn submit(root: &Root, request: &Request, options: &Options) -> Result<Admitted> {
    submit_verified(root, request, options, |_| Ok(()))
}

/// Submit work only after `verify` authenticates the same stream that will
/// carry the request. No product bytes are sent if verification refuses.
/// # Errors
/// Returns the same errors as [`submit`] or the verifier's refusal.
pub fn submit_verified(
    root: &Root,
    request: &Request,
    options: &Options,
    verify: impl FnOnce(&Stream) -> Result<()>,
) -> Result<Admitted> {
    let mut stream = endpoint::connect_for_exchange(root, false, options.io)?;
    verify(&stream)?;
    let ack = acknowledge(&mut stream, request, &request.request_id, options, None)?;
    if ack.accepted == Some(false) {
        // Typed refusals keep their errors; any other complete refusal is
        // returned whole, as `call` returns it in its reply.
        return Err(Error::Refused(Box::new(refusal(ack)?)));
    }
    Ok(Admitted {
        stream: Arc::new(stream),
        ack,
        id: request.request_id.clone(),
        io: options.io,
        frame_limit: options.frame_limit,
    })
}

/// An acknowledged one-shot request whose result is still outstanding.
pub struct Admitted {
    stream: Arc<Stream>,
    ack: Reply,
    id: String,
    io: Duration,
    frame_limit: usize,
}

/// Closes an [`Admitted`] request's connection from another thread.
/// Holding this handle does not keep a completed request's connection open.
pub struct Abandon(Weak<Stream>);

impl Abandon {
    /// Close the connection in both directions. A pending [`Admitted::result`]
    /// returns `OutcomeUnknown`; the manager observes the client's departure.
    /// Abandoning does not cancel work the manager already dispatched.
    pub fn abandon(&self) {
        if let Some(stream) = self.0.upgrade() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

impl Admitted {
    /// The manager's acknowledgement, including its incarnation.
    #[must_use]
    pub fn acknowledgement(&self) -> &Reply {
        &self.ack
    }

    /// A handle that abandons this request when the caller no longer wants it.
    ///
    /// # Errors
    /// Creating the handle is infallible. The result type preserves the public API.
    pub fn abandon_handle(&self) -> Result<Abandon> {
        Ok(Abandon(Arc::downgrade(&self.stream)))
    }

    /// Wait for the result within the options' per-frame budget.
    ///
    /// # Errors
    /// Returns `OutcomeUnknown` when the result is lost, late or abandoned,
    /// or `Envelope` for a result that does not match the acknowledgement.
    pub fn result(self) -> Result<Reply> {
        let timeout = self.io;
        self.result_with_timeout(Some(timeout))
    }

    /// Wait for the acknowledged result using a separate per-frame timeout.
    /// With no timeout, wait for a result or connection closure. Keep an
    /// [abandon handle](Self::abandon_handle) when the owner can cancel the wait.
    ///
    /// # Errors
    /// Returns `OutcomeUnknown` for a lost, late or abandoned result,
    /// or `Envelope` for a result that does not match the acknowledgement.
    pub fn result_with_timeout(self, timeout: Option<Duration>) -> Result<Reply> {
        let reply = if let Some(io) = timeout {
            let options = Options {
                io,
                frame_limit: self.frame_limit,
                ..Options::default()
            };
            read_reply(&self.stream, &self.id, &options, None)?
        } else {
            crate::connection::clear_deadlines(&self.stream)
                .map_err(|_| Error::OutcomeUnknown(self.id.clone()))?;
            let mut stream = self.stream.as_ref();
            decode_reply(&mut stream, &self.id, self.frame_limit)?
        };
        validate_result(reply, &self.ack, &self.id)
    }
}

pub(crate) fn call_until(
    root: &Root,
    request: &Request,
    options: &Options,
    deadline: Option<Instant>,
) -> Result<Reply> {
    let remaining = deadline.map_or(options.io, |until| {
        options
            .io
            .min(until.saturating_duration_since(Instant::now()))
    });
    if remaining.is_zero() {
        return Err(Error::Starting);
    }
    let mut stream = endpoint::connect_for_exchange(root, false, remaining)?;
    exchange(&mut stream, request, &request.request_id, options, deadline)
}

fn exchange(
    stream: &mut Stream,
    request: &impl serde::Serialize,
    id: &str,
    options: &Options,
    deadline: Option<Instant>,
) -> Result<Reply> {
    let ack = acknowledge(stream, request, id, options, deadline)?;
    if ack.accepted == Some(false) {
        return refusal(ack);
    }
    finish(stream, &ack, id, options, deadline)
}

fn read_reply(
    stream: &Stream,
    id: &str,
    options: &Options,
    deadline: Option<Instant>,
) -> Result<Reply> {
    let mut input = FrameDeadline {
        stream,
        until: frame_until(options.io, deadline),
    };
    decode_reply(&mut input, id, options.frame_limit)
}

fn decode_reply(input: &mut impl std::io::Read, id: &str, frame_limit: usize) -> Result<Reply> {
    let reply: Reply =
        frame::read_json(input, frame_limit).map_err(|_| Error::OutcomeUnknown(id.into()))?;
    if reply.control_version != 1 || (!reply.request_id.is_empty() && reply.request_id != id) {
        return Err(Error::Envelope);
    }
    Ok(reply)
}

/// Send `request` and read its first frame: an acknowledgement, or a complete
/// refusal returned with `accepted: Some(false)`.
fn acknowledge(
    stream: &mut Stream,
    request: &impl serde::Serialize,
    id: &str,
    options: &Options,
    deadline: Option<Instant>,
) -> Result<Reply> {
    // Validate size before sending anything, so local size errors are definite.
    let bytes = frame::encode_json(request, options.frame_limit)?;
    if bytes.len() > options.frame_limit {
        return Err(Error::FrameTooLarge);
    }
    let sent = frame::write(
        &mut FrameDeadline {
            stream,
            until: frame_until(options.io, deadline),
        },
        &bytes,
        options.frame_limit,
    );
    let ack = read_reply(stream, id, options, deadline)?;
    if ack.accepted == Some(false) {
        return Ok(ack);
    }
    if sent.is_err() {
        return Err(Error::OutcomeUnknown(id.into()));
    }
    if ack.accepted != Some(true) {
        return Err(Error::Envelope);
    }
    Ok(ack)
}

/// Read the result that follows `ack` on the same connection.
fn finish(
    stream: &mut Stream,
    ack: &Reply,
    id: &str,
    options: &Options,
    deadline: Option<Instant>,
) -> Result<Reply> {
    validate_result(read_reply(stream, id, options, deadline)?, ack, id)
}

fn validate_result(reply: Reply, ack: &Reply, id: &str) -> Result<Reply> {
    if reply.manager_id != ack.manager_id || reply.request_id != id || reply.accepted.is_some() {
        return Err(Error::Envelope);
    }
    Ok(reply)
}

fn frame_until(io: Duration, deadline: Option<Instant>) -> Instant {
    let until = Instant::now() + io;
    deadline.map_or(until, |deadline| until.min(deadline))
}

struct FrameDeadline<'a> {
    stream: &'a Stream,
    until: Instant,
}

impl std::io::Read for FrameDeadline<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let remaining = self.until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        match self.stream.set_read_timeout(Some(remaining)) {
            Ok(()) => {}
            Err(error) if crate::connection::peer_closed_timeout(&error) => {
                // Darwin can reject timeout changes after peer exit while a
                // complete reply is buffered. Nonblocking reads preserve that
                // reply without letting an incomplete frame exceed its deadline.
                self.stream.set_nonblocking(true)?;
            }
            Err(error) => return Err(error),
        }
        self.stream.read(buffer)
    }
}

impl std::io::Write for FrameDeadline<'_> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let remaining = self.until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_write_timeout(Some(remaining))?;
        self.stream.write(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn refusal(reply: Reply) -> Result<Reply> {
    match reply.code {
        Some(Code::Draining) => Err(Error::Draining),
        Some(Code::Starting) => Err(Error::Starting),
        Some(Code::Incompatible) => Err(Error::Incompatible),
        Some(Code::Capacity) => Err(Error::Capacity),
        Some(Code::InvalidVersion) => Err(Error::InvalidVersion),
        _ => Ok(reply),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_deadline_preserves_buffered_reply_after_peer_exit() {
        let (stream, mut peer) = Stream::pair().unwrap();
        frame::write_json(&mut peer, &"acme", frame::DEFAULT_LIMIT).unwrap();
        drop(peer);
        let mut input = FrameDeadline {
            stream: &stream,
            until: Instant::now() + Duration::from_secs(1),
        };
        let reply: String = frame::read_json(&mut input, frame::DEFAULT_LIMIT).unwrap();
        assert_eq!(reply, "acme");
    }

    #[test]
    fn admitted_result_can_override_the_submission_timeout() {
        let (stream, mut peer) = Stream::pair().unwrap();
        let ack = Reply {
            control_version: 1,
            manager_id: "acme-manager".into(),
            request_id: "acme-request".into(),
            accepted: Some(true),
            code: None,
            data: serde_json::Value::Null,
        };
        let reply = Reply {
            accepted: None,
            data: serde_json::json!("done"),
            ..ack.clone()
        };
        frame::write_json(&mut peer, &reply, frame::DEFAULT_LIMIT).unwrap();
        let admitted = Admitted {
            stream: Arc::new(stream),
            ack,
            id: "acme-request".into(),
            io: Duration::ZERO,
            frame_limit: frame::DEFAULT_LIMIT,
        };
        assert_eq!(
            admitted.result_with_timeout(None).unwrap().data,
            serde_json::json!("done")
        );
    }
}
