//! Bounded, serialized work for applications that can perform one operation at a time.
use super::{Application, Controller, Failure, Result, Session};
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Condvar, Mutex, mpsc},
    time::Instant,
};

struct Completion<T> {
    result: Mutex<Option<Result<Arc<T>>>>,
    changed: Condvar,
}

/// A caller may stop waiting without cancelling other consumers of this result.
pub struct Ticket<T>(Arc<Completion<T>>);

impl<T> Ticket<T> {
    /// Wait without replaying work on timeout.
    /// # Errors
    /// Returns the operation's error or the caller's timeout.
    /// # Panics
    /// Panics if a thread poisoned this ticket's result lock.
    pub fn wait(&self, deadline: Instant) -> Result<Arc<T>> {
        let result = self.0.result.lock().expect("ticket");
        let (result, _) = self
            .0
            .changed
            .wait_timeout_while(
                result,
                deadline.saturating_duration_since(Instant::now()),
                |value| value.is_none(),
            )
            .expect("ticket wait");
        result.clone().unwrap_or(Err(Failure::Timeout))
    }
}

type Job = Box<dyn FnOnce() + Send>;
type Pending<K, T> = Arc<Mutex<BTreeMap<K, Arc<Completion<T>>>>>;

/// Equal keys share one in-flight operation, including its execution deadline.
/// Include authorization scope and all request inputs in the key. Use unique
/// keys for effects. Dropping the queue closes admission and drains accepted jobs.
pub struct Queue<C: Controller, K, T> {
    app: Arc<Application<C>>,
    pending: Pending<K, T>,
    capacity: usize,
    sender: mpsc::Sender<Job>,
}

impl<C, K, T> Queue<C, K, T>
where
    C: Controller,
    K: Ord + Clone + Send + 'static,
    T: Send + Sync + 'static,
{
    /// Capacity includes running work.
    /// # Errors
    /// Refuses invalid limits and thread creation failures.
    pub fn new(app: Arc<Application<C>>, capacity: usize) -> Result<Self> {
        if !(1..=65_536).contains(&capacity) {
            return Err(Failure::Invalid);
        }
        let (sender, receiver) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("application-queue".into())
            .spawn(move || {
                for job in receiver {
                    job();
                }
            })?;
        Ok(Self {
            app,
            pending: Arc::default(),
            capacity,
            sender,
        })
    }

    /// Run once against the healthy generation selected at dispatch. The
    /// operation must honor its deadline. A lost reply is never retried.
    /// # Errors
    /// Returns Capacity when a distinct operation cannot be admitted.
    /// # Panics
    /// Panics if the pending work lock is poisoned, for example by a key
    /// whose comparison or clone implementation panics.
    pub fn submit(
        &self,
        key: K,
        deadline: Instant,
        operation: impl FnOnce(&Session<C::Connection>, Instant) -> Result<T> + Send + 'static,
    ) -> Result<Ticket<T>> {
        let mut pending = self.pending.lock().expect("pending jobs");
        if let Some(existing) = pending.get(&key) {
            return Ok(Ticket(existing.clone()));
        }
        if pending.len() == self.capacity {
            return Err(Failure::Capacity);
        }
        let completion = Arc::new(Completion {
            result: Mutex::new(None),
            changed: Condvar::new(),
        });
        let ticket = Ticket(completion.clone());
        let table = self.pending.clone();
        let app = self.app.clone();
        let job_key = key.clone();
        let job = move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let session = app.ensure_running(deadline)?;
                if Instant::now() >= deadline {
                    return Err(Failure::Timeout);
                }
                operation(&session, deadline).map(Arc::new)
            }))
            .unwrap_or(Err(Failure::Controller));
            let mut entries = table.lock().expect("pending jobs");
            *completion.result.lock().expect("ticket") = Some(outcome);
            entries.remove(&job_key);
            completion.changed.notify_all();
        };
        // The worker takes this same lock before completing the ticket.
        self.sender
            .send(Box::new(job))
            .map_err(|_| Failure::Capacity)?;
        pending.insert(key, ticket.0.clone());
        Ok(ticket)
    }
}
