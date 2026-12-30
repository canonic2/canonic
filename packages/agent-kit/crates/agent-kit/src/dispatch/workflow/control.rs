//! Transfer a workflow request to a server-owned worker before waiting
//! for its reply. Closing a connection drops only that reply.
use super::{Result, Run, Signal, Status, Store};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};

/// Supply the actor from the authenticated connection. A receipt and
/// command are private to one server and tenant.
pub enum Command {
    Answer {
        name: String,
        by: String,
        choice: String,
        reason: Option<String>,
    },
    Resume,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Full,
    Closed,
}

/// Compact acknowledgement. Host errors and run contents stay on the worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    /// Reload before deciding whether any change is safe.
    Failed,
    /// The receipt was persisted, but the host could not finish the
    /// follow-up. Reconcile work under this revision without resubmitting.
    Reconcile(u64),
    Applied(u64),
}

#[derive(Clone)]
pub struct Client(SyncSender<Job>);

/// Create a bounded handoff for a trusted service. Keep the receiver
/// under server supervision. Zero capacity requires a waiting worker.
#[must_use]
pub fn channel(capacity: usize) -> (Client, Receiver<Job>) {
    let (send, receive) = mpsc::sync_channel(capacity);
    (Client(send), receive)
}

impl Client {
    /// Submit an authenticated operation on a specific private run.
    /// Success transfers ownership to the server. It does not establish
    /// persistence. If the worker exits before acknowledgement, reload.
    ///
    /// # Errors
    /// Reports backpressure or shutdown without admitting the operation.
    pub fn submit(
        &self,
        run: Run,
        command: Command,
    ) -> std::result::Result<Receiver<Reply>, Admission> {
        let (reply, receipt) = mpsc::channel();
        self.0
            .try_send(Job {
                run,
                command,
                reply,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => Admission::Full,
                TrySendError::Disconnected(_) => Admission::Closed,
            })?;
        Ok(receipt)
    }
}

/// Owned by the server. No client connection is required to finish it.
pub struct Job {
    run: Run,
    command: Command,
    reply: Sender<Reply>,
}

impl Job {
    /// Recheck access, apply the exact stored transition and hand its
    /// new receipt to the scheduler or cancellation handler. No file lock
    /// spans a callback. The host owns scheduling and child relationships.
    /// A successful return is the receipt before any later host changes.
    ///
    /// # Errors
    /// Propagates host refusal, invalid transitions, I/O and follow-up
    /// failures even when the original observer has disappeared.
    pub fn process(
        self,
        store: &Store,
        now_ms: u64,
        authorize: impl FnOnce(&Run, &Command) -> Result<()>,
        follow: impl FnOnce(&Run) -> Result<()>,
    ) -> Result<Run> {
        let Self {
            run,
            command,
            reply,
        } = self;
        let change = authorize(&run, &command).and_then(|()| match command {
            Command::Answer {
                name,
                by,
                choice,
                reason,
            } => store.signal(&run, &name, Signal::Answer { by, choice, reason }, now_ms),
            Command::Resume => store.control(&run, Status::Ready),
            Command::Cancel => store.control(&run, Status::Cancelled),
        });
        let saved = change.inspect_err(|_| {
            let _ = reply.send(Reply::Failed);
        })?;
        let revision = saved.revision();
        follow(&saved).inspect_err(|_| {
            let _ = reply.send(Reply::Reconcile(revision));
        })?;
        let _ = reply.send(Reply::Applied(revision));
        Ok(saved)
    }
}
