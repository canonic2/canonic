//! Optional background tasks outside the protocol core. Keep a single
//! [`Store`] across connections. Supply a trusted owner on every operation.
//! An admitted [`Job`] reserves one execution slot until settled or dropped.
//! The application decides which effects to perform and when to stop.
//!
//! By default records survive only as long as this process. Enable
//! `durable-tasks` on Unix to reopen a private task directory. No closure,
//! driver context, connection or grant is persisted or replayed.

#[cfg(all(unix, feature = "durable-tasks"))]
mod directory;
mod execution;
mod record;
#[cfg(test)]
mod tests;

use crate::{
    Catalog, RequestContext, RpcError, elicitation, page, rpc,
    task::{
        self, InputHistory, Metadata, Snapshot, State, TaskError, TaskId, TaskOptions, TaskRequest,
        Timestamp,
    },
};
pub use execution::Job;
use record::Record;
use std::{
    collections::BTreeMap,
    ops::Bound::{Excluded, Unbounded},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Reserved bytes per retained job, including answers, history and failure space.
pub const RECORD_BYTES: usize = 2 * task::MAX_SNAPSHOT_BYTES;

/// The checked answers consumed by a single continuation.
pub type Answers = BTreeMap<String, elicitation::Response>;

/// One shared runtime. Clones use the same quotas, producers and task records.
#[derive(Clone)]
pub struct Store(Arc<Inner>);

struct Inner {
    policy: TaskOptions,
    catalog: Arc<Catalog>,
    // Serialize storage transactions without holding the read index during
    // filesystem I/O. Application effects always run outside both locks.
    writer: Mutex<()>,
    index: Mutex<Index>,
    #[cfg(all(unix, feature = "durable-tasks"))]
    directory: Option<directory::Directory>,
}

#[derive(Default)]
struct Index {
    records: BTreeMap<String, Arc<Record>>,
    running: BTreeMap<String, Arc<AtomicBool>>,
    unavailable: bool,
}

fn fault() -> RpcError {
    RpcError::new(
        rpc::INTERNAL_ERROR,
        "Task storage unavailable or inconsistent",
    )
}

fn capacity() -> RpcError {
    RpcError::new(-32000, "Task capacity is full")
}

fn now() -> Result<Timestamp, RpcError> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| fault())?
        .as_millis();
    Timestamp::from_unix_millis(u64::try_from(millis).map_err(|_| fault())?).map_err(|_| fault())
}

fn opaque_id() -> Result<TaskId, RpcError> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| fault())?;
    TaskId::new(format!("{:032x}", u128::from_be_bytes(bytes))).map_err(|_| fault())
}

impl Store {
    /// Starts an empty store. Use the same catalog and task policy as the session.
    ///
    /// # Errors
    /// Refuses invalid limits or insufficient space for one record.
    pub fn memory(policy: TaskOptions, catalog: Arc<Catalog>) -> Result<Self, TaskError> {
        policy.admit(1, RECORD_BYTES, 1)?;
        Ok(Self(Arc::new(Inner {
            policy,
            catalog,
            writer: Mutex::default(),
            index: Mutex::default(),
            #[cfg(all(unix, feature = "durable-tasks"))]
            directory: None,
        })))
    }

    fn writer(&self) -> Result<MutexGuard<'_, ()>, RpcError> {
        self.0.writer.lock().map_err(|_| fault())
    }

    fn index(&self) -> Result<MutexGuard<'_, Index>, RpcError> {
        let index = self.0.index.lock().map_err(|_| fault())?;
        if index.unavailable {
            return Err(fault());
        }
        Ok(index)
    }

    fn owned(&self, owner: &str, id: &TaskId) -> Result<Arc<Record>, RpcError> {
        self.index()?
            .records
            .get(id.as_str())
            .filter(|r| r.owner == owner)
            .cloned()
            .ok_or_else(task::not_found)
    }

    fn record(&self, owner: &str, id: &TaskId, clock: &Timestamp) -> Result<Arc<Record>, RpcError> {
        let record = self.owned(owner, id)?;
        record.live(clock)?;
        Ok(record)
    }

    /// Reserves a record and execution slot before dispatch. Return the job's
    /// initial snapshot with `TaskResult::Created` after handing off execution.
    /// The owner is a stable, application-authorized key of 1 to 256 bytes.
    /// Retention starts now and pauses during human input.
    ///
    /// # Errors
    /// Refuses an ineligible call, producer or policy mismatch, invalid owner
    /// or TTL, a full store, or failed storage. No work has been dispatched.
    pub fn create(
        &self,
        owner: &str,
        context: &RequestContext,
        ttl_ms: u64,
    ) -> Result<Job, RpcError> {
        self.create_with_data(owner, context, ttl_ms, serde_json::Value::Null)
    }

    /// Creates a job with a private application reference or other bounded
    /// resume data. Never include credentials or a grant. Keep authorization
    /// current when resuming an operation.
    ///
    /// # Errors
    /// Also refuses data over 64 KiB or more than 32 levels deep.
    pub fn create_with_data(
        &self,
        owner: &str,
        context: &RequestContext,
        ttl_ms: u64,
        data: serde_json::Value,
    ) -> Result<Job, RpcError> {
        context.require_tasks()?;
        crate::modern::bounded(&data, task::MAX_INPUT_BYTES, 32).map_err(|_| fault())?;
        let producer = context.producer.as_deref().ok_or_else(fault)?;
        let schema = self.0.catalog.result_schema(producer).ok_or_else(fault)?;
        if !context.task_eligible()
            || context.task_options() != Some(&self.0.policy)
            || context.result_schema() != Some(&schema)
            || !record::valid_owner(owner)
        {
            return Err(fault());
        }
        let contract = self.0.catalog.fingerprint(producer).ok_or_else(fault)?;
        let _transaction = self.writer()?;
        let clock = now()?;
        self.reclaim(&clock)?;
        let id = opaque_id()?;
        self.reserve(&id, true)?;
        let metadata = Metadata::new(id, clock, ttl_ms).map_err(|_| fault())?;
        let record = Record {
            data,
            owner: owner.into(),
            producer: producer.into(),
            contract,
            snapshot: Snapshot::new(metadata, State::Working).map_err(|_| fault())?,
            history: InputHistory::default(),
            accepted: None,
            elapsed: Duration::ZERO,
            cancelled: false,
            modes: record::Modes::from_context(context),
        };
        self.begin(record)
    }

    fn reserve(&self, id: &TaskId, creating: bool) -> Result<(), RpcError> {
        let index = self.index()?;
        if index.records.contains_key(id.as_str()) == creating
            || index.running.contains_key(id.as_str())
        {
            return Err(fault());
        }
        let total = index.records.len() + usize::from(creating);
        self.0
            .policy
            .admit(
                total,
                total.checked_mul(RECORD_BYTES).ok_or_else(capacity)?,
                index.running.len() + 1,
            )
            .map_err(|_| capacity())
    }

    fn begin(&self, record: Record) -> Result<Job, RpcError> {
        let id = record.snapshot.metadata().id().as_str().to_owned();
        let stop = Arc::new(AtomicBool::new(false));
        let initial = self.save(record)?;
        self.index()?.running.insert(id, Arc::clone(&stop));
        Ok(Job::new(self.clone(), initial, stop))
    }

    /// Reads one live, owner-matched snapshot. The protocol encoder also
    /// checks host capabilities before delivering a pending question.
    ///
    /// # Errors
    /// Unknown, expired and inaccessible tasks have the same refusal.
    pub fn get(&self, owner: &str, id: &TaskId) -> Result<Snapshot, RpcError> {
        // Capture the immutable version before the wall clock. Otherwise a
        // concurrent publication can be misread as a clock regression.
        let record = self.owned(owner, id)?;
        record.live(&now()?)?;
        Ok(record.snapshot.clone())
    }

    /// Atomically consumes all current answers and reserves one continuation.
    /// Ignore unknown and consumed keys. Submit all outstanding keys together.
    /// An accepted answer never grants application authority.
    ///
    /// # Errors
    /// Refuses invalid, partial or unauthorized answers and exhausted capacity
    /// without consuming the pending input. Reconcile uncertain storage errors.
    pub fn accept(
        &self,
        owner: &str,
        request: &TaskRequest,
        context: &RequestContext,
    ) -> Result<Option<(Job, Answers)>, RpcError> {
        let TaskRequest::Update { responses, .. } = request else {
            return Err(fault());
        };
        let _transaction = self.writer()?;
        let clock = now()?;
        let old = self.record(owner, request.id(), &clock)?;
        let answers = old.snapshot.input_answers(request, context, &clock)?;
        if answers.is_empty() {
            return Ok(None);
        }
        if answers.len() != old.snapshot.pending_keys().count() {
            return Err(RpcError::new(
                rpc::INVALID_PARAMS,
                "Answer all pending questions in one update",
            ));
        }
        self.reserve(request.id(), false)?;
        let mut next = old.successor(State::Working, &clock)?;
        next.accepted = Some(serde_json::Value::Object(
            answers
                .keys()
                .map(|key| (key.clone(), responses.values()[key].clone()))
                .collect(),
        ));
        Ok(Some((self.begin(next)?, answers)))
    }

    /// Persists cooperative stop intent. A parked job settles immediately.
    /// A running job still owns its slot until it exits. No rollback is implied.
    ///
    /// # Errors
    /// Returns the same access errors as [`Self::get`] or a storage failure.
    pub fn cancel(&self, owner: &str, id: &TaskId) -> Result<(), RpcError> {
        let _transaction = self.writer()?;
        let clock = now()?;
        let old = self.record(owner, id, &clock)?;
        if old.cancelled || old.snapshot.terminal() {
            return Ok(());
        }
        let running = self.index()?.running.get(id.as_str()).cloned();
        let mut next = if running.is_some() {
            (*old).clone()
        } else {
            old.successor(State::Cancelled, &clock)?
        };
        next.cancelled = true;
        self.save(next)?;
        if let Some(stop) = running {
            stop.store(true, Ordering::Release);
        }
        Ok(())
    }

    /// Pages owner-matched IDs and statuses for application recovery, including
    /// when capacity is full. Does not publish a new protocol method.
    ///
    /// # Errors
    /// Refuses invalid cursors, page limits and storage or clock failures.
    pub fn list(&self, owner: &str, request: &page::Request) -> Result<page::Page, RpcError> {
        if !record::valid_owner(owner) {
            return Err(fault());
        }
        let binding = page::Scope::new("jobs", page::digest(owner.as_bytes()));
        let paging = |error: page::Error| RpcError::new(rpc::INVALID_PARAMS, error.to_string());
        let after = request
            .cursor
            .as_deref()
            .map(|cursor| {
                let page::Position::Keyset(key) = binding.decode(cursor).map_err(paging)? else {
                    return Err(paging(page::Error::InvalidCursor));
                };
                String::from_utf8(key).map_err(|_| paging(page::Error::InvalidCursor))
            })
            .transpose()?
            .unwrap_or_default();
        let mut output = page::Builder::new(
            &binding,
            request.limit,
            page::Limits::STANDARD,
            task::MAX_SNAPSHOT_BYTES,
            "tasks/get",
        )
        .map_err(paging)?;
        let index = self.index()?;
        let clock = now()?;
        for (id, record) in index.records.range((Excluded(after), Unbounded)) {
            if record.owner != owner {
                continue;
            }
            match record.snapshot.ensure_live(&clock) {
                Ok(()) => {}
                Err(TaskError::Expired) => continue,
                Err(_) => return Err(fault()),
            }
            let item = serde_json::json!({"taskId":id,"status":record.snapshot.status(),"tool":record.producer});
            if !output
                .push(item, &page::Position::Keyset(id.as_bytes().to_vec()))
                .map_err(paging)?
            {
                break;
            }
        }
        Ok(output.finish(false))
    }

    // Called under the transaction guard. Any uncertain disk commit stops
    // admission and reads until the owner has reconciled the directory.
    fn save(&self, record: Record) -> Result<Arc<Record>, RpcError> {
        let id = record.snapshot.metadata().id().as_str().to_owned();
        #[cfg(all(unix, feature = "durable-tasks"))]
        if let Some(directory) = &self.0.directory {
            let encoded = crate::json::encode(&record, RECORD_BYTES).map_err(|_| fault())?;
            self.written(&directory.write(&id, &encoded))?;
            return self.insert(id, record);
        }
        crate::json::measure(&record, RECORD_BYTES, &|| Ok(())).map_err(|_| fault())?;
        self.insert(id, record)
    }

    fn insert(&self, id: String, record: Record) -> Result<Arc<Record>, RpcError> {
        let record = Arc::new(record);
        self.index()?.records.insert(id, Arc::clone(&record));
        Ok(record)
    }

    #[cfg(all(unix, feature = "durable-tasks"))]
    fn written(&self, result: &std::io::Result<()>) -> Result<(), RpcError> {
        if result.is_err() {
            self.index()?.stop();
            return Err(fault());
        }
        Ok(())
    }

    fn reclaim(&self, clock: &Timestamp) -> Result<(), RpcError> {
        let expired: Vec<_> = {
            let index = self.index()?;
            index
                .records
                .iter()
                .filter(|(id, record)| {
                    !index.running.contains_key(*id)
                        && record.snapshot.ensure_live(clock) == Err(TaskError::Expired)
                })
                .map(|(id, _)| id.clone())
                .collect()
        };
        #[cfg(all(unix, feature = "durable-tasks"))]
        if let Some(directory) = &self.0.directory
            && !expired.is_empty()
        {
            self.written(&directory.remove(&expired))?;
        }
        for id in expired {
            self.index()?.records.remove(&id);
        }
        Ok(())
    }
}

impl Index {
    fn stop(&mut self) {
        self.unavailable = true;
        for signal in self.running.values() {
            signal.store(true, Ordering::Release);
        }
    }
}
