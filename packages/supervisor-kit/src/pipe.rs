//! An owner-only named pipe beside a manager's ordinary socket, for clients
//! whose runtime cannot open `AF_UNIX` sockets on Windows, such as Node.js.
//!
//! Every pipe connection is copied, byte for byte, to a connection of its own
//! on the manager's ordinary socket, so framing, admission, limits and
//! handoffs are the socket's and no handler knows which way a client came.

use crate::{
    Error, Result,
    endpoint::{self, Root},
    net::Stream,
    protocol,
    windows::pipe::{Event, Instance},
};
use std::{
    io::{ErrorKind, Read, Write},
    mem,
    net::Shutdown,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle},
    time::Duration,
};

/// The capability a manager that serves a [`Pipe`] adds to its identity.
pub const CAPABILITY: &str = "connection-pipe-v1";

/// How long one client's connection to the manager's socket may take.
const CONNECT: Duration = Duration::from_secs(3);
/// The pause before another try when the system refuses a pipe instance.
const RETRY: Duration = Duration::from_millis(100);
/// How long dropping the pipe waits for the last bytes to reach clients, and
/// then for the cancelled connections to end.
const FINISH: Duration = Duration::from_secs(1);
/// The longest a copy waits on the manager's socket before it looks for a stop.
const POLL: Duration = Duration::from_millis(100);
const CHUNK: usize = 64 * 1024;

/// Where clients of the manager incarnation `manager_id` connect. The
/// incarnation is random, so nobody can claim the name ahead of its manager.
///
/// # Errors
/// Returns `Options` for an ID no manager can have.
pub fn address(manager_id: &str) -> Result<PathBuf> {
    if !protocol::valid_id(manager_id) {
        return Err(Error::Options);
    }
    // This address is part of the existing client protocol across crate renames.
    Ok(format!(r"\\.\pipe\canonic-process-kit-{manager_id}").into())
}

/// A manager's open named pipe. Open it before serving, so that every client
/// that can read the manager's identity can connect, and drop it afterwards.
/// Dropping it ends its connections.
pub struct Pipe {
    shared: Arc<Shared>,
    accepting: Option<JoinHandle<()>>,
}

struct Shared {
    root: Root,
    name: Vec<u16>,
    capacity: usize,
    live: Mutex<usize>,
    settled: Condvar,
    /// No more clients are accepted.
    stopping: Event,
    /// Connections that are still open end now.
    cancelled: Event,
}

/// One connection's place, released when its threads have ended.
struct Slot(Arc<Shared>);

impl Drop for Slot {
    fn drop(&mut self) {
        *self.0.live() -= 1;
        self.0.settled.notify_all();
    }
}

impl Pipe {
    /// Open the pipe at [`address`] for the manager that serves `root` as
    /// `manager_id`. At most `capacity` connections are open at once; a client
    /// beyond that is disconnected. Choose at least the server's ordinary and
    /// connection capacities together, so the server's own refusals reach it.
    ///
    /// # Errors
    /// Returns `Options` for an invalid ID or a zero capacity, and system
    /// errors, including a name that something else already holds.
    pub fn open(root: &Root, manager_id: &str, capacity: usize) -> Result<Self> {
        if capacity == 0 {
            return Err(Error::Options);
        }
        let name: Vec<u16> = address(manager_id)?
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let first = Instance::new(&name, true)?;
        let shared = Arc::new(Shared {
            root: root.clone(),
            name,
            capacity,
            live: Mutex::new(0),
            settled: Condvar::new(),
            stopping: Event::new()?,
            cancelled: Event::new()?,
        });
        let accepting = {
            let shared = Arc::clone(&shared);
            thread::Builder::new().spawn(move || accept(&shared, first))?
        };
        Ok(Self {
            shared,
            accepting: Some(accepting),
        })
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.shared.stopping.set();
        if let Some(accepting) = self.accepting.take() {
            let _ = accepting.join();
        }
        // The server has usually closed its side by now, and what it wrote
        // last is still on its way. A client that stopped reading is cut off.
        if !self.shared.settle() {
            self.shared.cancelled.set();
            self.shared.settle();
        }
    }
}

impl Shared {
    fn live(&self) -> MutexGuard<'_, usize> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether every connection ends within [`FINISH`].
    fn settle(&self) -> bool {
        let (live, _) = self
            .settled
            .wait_timeout_while(self.live(), FINISH, |live| *live > 0)
            .unwrap_or_else(PoisonError::into_inner);
        *live == 0
    }

    fn reserve(self: &Arc<Self>) -> Option<Slot> {
        let mut live = self.live();
        if *live == self.capacity {
            return None;
        }
        *live += 1;
        Some(Slot(Arc::clone(self)))
    }

    /// Another instance of the pipe, or `None` once it stops accepting.
    fn listen(&self) -> Option<Instance> {
        loop {
            if let Ok(instance) = Instance::new(&self.name, false) {
                return Some(instance);
            }
            if self.stopping.wait(RETRY) {
                return None;
            }
        }
    }
}

/// Accept clients until the pipe stops. The next instance always exists before
/// the current one is given away, so the name is never free while this runs.
fn accept(shared: &Arc<Shared>, mut listening: Instance) {
    loop {
        let connected = listening.connect(&shared.stopping);
        if shared.stopping.wait(Duration::ZERO) {
            return;
        }
        let Some(next) = shared.listen() else { return };
        let instance = mem::replace(&mut listening, next);
        match connected {
            Ok(true) => {
                if let Some(slot) = shared.reserve() {
                    // Without a thread the connection closes here instead.
                    let _ = thread::Builder::new().spawn(move || copy(&slot.0, &instance));
                }
            }
            Ok(false) => {}
            Err(_) => {
                shared.stopping.wait(RETRY);
            }
        }
    }
}

/// Copy one client's bytes both ways until either side leaves. A named pipe
/// cannot close one direction, so the end of one direction ends both. Closing
/// the instance leaves the bytes already written for the client to read.
fn copy(shared: &Shared, instance: &Instance) {
    if !instance.client_is_user().unwrap_or(false) {
        return;
    }
    let Ok(stream) = endpoint::connect_for_exchange(&shared.root, false, CONNECT) else {
        return;
    };
    // Non-blocking, so that a socket that neither side drains still lets each
    // thread see a stop within `POLL`.
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let Ok(ended) = Event::new() else { return };
    let stops = [&ended, &shared.cancelled];
    thread::scope(|scope| {
        let requests = thread::Builder::new().spawn_scoped(scope, || {
            let _ = to_manager(instance, &stream, &stops);
            ended.set();
        });
        if requests.is_ok() {
            let _ = to_client(&stream, instance, &stops);
        }
        ended.set();
    });
    let _ = stream.shutdown(Shutdown::Both);
}

/// Whether one of `stops` is set.
fn stopped(stops: &[&Event]) -> bool {
    stops.iter().any(|stop| stop.wait(Duration::ZERO))
}

/// Wait until the socket is ready, or fail once a stop is set.
fn ready(stream: &Stream, write: bool, stops: &[&Event]) -> std::io::Result<()> {
    if stopped(stops) {
        return Err(ErrorKind::Interrupted.into());
    }
    crate::windows::wait_ready(stream, write, POLL).map(drop)
}

/// Ends with the error that reports the client's departure or a stop.
fn to_manager(instance: &Instance, mut stream: &Stream, stops: &[&Event]) -> std::io::Result<()> {
    let done = Event::new()?;
    let mut buffer = vec![0; CHUNK];
    // A stop also ends a copy whose bytes never stop flowing.
    while !stopped(stops) {
        let length = instance.read(&mut buffer, &done, stops)?;
        let mut rest = &buffer[..length];
        while !rest.is_empty() {
            match stream.write(rest) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(written) => rest = &rest[written..],
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    ready(stream, true, stops)?;
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
    Err(ErrorKind::Interrupted.into())
}

fn to_client(mut stream: &Stream, instance: &Instance, stops: &[&Event]) -> std::io::Result<()> {
    let done = Event::new()?;
    let mut buffer = vec![0; CHUNK];
    while !stopped(stops) {
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) => instance.write_all(&buffer[..length], &done, stops)?,
            Err(error) if error.kind() == ErrorKind::WouldBlock => ready(stream, false, stops)?,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Err(ErrorKind::Interrupted.into())
}
