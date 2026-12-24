//! Host-side terminal arbitration and bounded byte replay. Use one owner per
//! PTY. The host authenticates attachments and approves any takeover first.
use super::{Error, Role};
use std::{
    collections::{BTreeMap, VecDeque},
    num::NonZeroUsize,
    sync::Arc,
};

/// Per-socket identity. A reconnect with the same name gets a fresh lease.
pub struct Lease {
    name: String,
    generation: Arc<()>,
}

/// A client may have fallen behind the retained range. A gap requires a
/// screen resync before applying any subsequent byte stream.
pub enum Replay {
    Gap { oldest: u64, end: u64 },
    Bytes { data: Vec<u8>, next: u64 },
}

pub struct Console {
    limit: NonZeroUsize,
    output: VecDeque<u8>,
    end: u64,
    peers: BTreeMap<String, Arc<()>>,
    controller: Option<Arc<()>>,
    exited: bool,
}

impl Console {
    /// Start with an empty buffer at the absolute offset after a checkpoint.
    #[must_use]
    pub fn new(limit: NonZeroUsize, offset: u64) -> Self {
        Self {
            limit,
            output: VecDeque::new(),
            end: offset,
            peers: BTreeMap::new(),
            controller: None,
            exited: false,
        }
    }

    /// Register a new peer. Takeover demotes the previous controller without
    /// disconnecting its output. Disconnect a peer before reusing its name.
    ///
    /// # Errors
    /// Rejects duplicate IDs, competing writers and new writers after exit.
    pub fn attach(&mut self, name: &str, role: Role) -> Result<Lease, Error> {
        if name.trim().is_empty() || self.peers.contains_key(name) {
            return Err(Error::Parameters);
        }
        let generation = Arc::new(());
        if let Role::Controller { takeover } = role {
            if self.exited || (!takeover && self.controller.is_some()) {
                return Err(Error::Parameters);
            }
            self.controller = Some(Arc::clone(&generation));
        }
        self.peers.insert(name.into(), Arc::clone(&generation));
        Ok(Lease {
            name: name.into(),
            generation,
        })
    }

    fn current(&self, lease: &Lease) -> bool {
        self.peers
            .get(&lease.name)
            .is_some_and(|token| Arc::ptr_eq(token, &lease.generation))
    }

    fn owns(&self, lease: &Lease) -> bool {
        self.controller
            .as_ref()
            .is_some_and(|token| Arc::ptr_eq(token, &lease.generation))
    }

    /// Dispatch one raw write, resize or interrupt only for the active owner.
    /// Supply the final operation here so the check and action are serialized.
    ///
    /// # Errors
    /// Refuses observers, superseded attachments and closed processes.
    pub fn control<T>(
        &mut self,
        lease: &Lease,
        action: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        if !self.owns(lease) {
            return Err(Error::Parameters);
        }
        action()
    }

    /// Discard an attachment without granting control to anyone else.
    pub fn detach(&mut self, lease: &Lease) {
        if self.current(lease) {
            self.peers.remove(&lease.name);
            if self.owns(lease) {
                self.controller = None;
            }
        }
    }

    /// Mark exit after draining output. Retained bytes remain observable.
    pub fn finish(&mut self) {
        self.exited = true;
        self.controller = None;
    }

    /// Append one contiguous chunk from the process. Discard the oldest
    /// bytes when the configured retention limit is reached.
    ///
    /// # Errors
    /// Rejects output after exit, missing or replayed chunks and overflow.
    pub fn append(&mut self, offset: u64, bytes: &[u8]) -> Result<u64, Error> {
        if self.exited || offset != self.end {
            return Err(Error::Parameters);
        }
        let next = offset
            .checked_add(u64::try_from(bytes.len()).map_err(|_| Error::Parameters)?)
            .ok_or(Error::Parameters)?;
        let retained = &bytes[bytes.len().saturating_sub(self.limit.get())..];
        let discard = self
            .output
            .len()
            .saturating_sub(self.limit.get() - retained.len());
        self.output.drain(..discard);
        self.output.extend(retained);
        self.end = next;
        Ok(next)
    }

    /// Read one retained page for a current observer or controller.
    ///
    /// # Errors
    /// Refuses unrelated sockets and positions beyond the current end.
    pub fn replay(&self, lease: &Lease, cursor: u64, limit: NonZeroUsize) -> Result<Replay, Error> {
        if !self.current(lease) || cursor > self.end {
            return Err(Error::Parameters);
        }
        let oldest = self.end - u64::try_from(self.output.len()).map_err(|_| Error::Parameters)?;
        if cursor < oldest {
            return Ok(Replay::Gap {
                oldest,
                end: self.end,
            });
        }
        let start = usize::try_from(cursor - oldest).map_err(|_| Error::Parameters)?;
        let data: Vec<u8> = self
            .output
            .iter()
            .skip(start)
            .take(limit.get())
            .copied()
            .collect();
        let next = cursor + u64::try_from(data.len()).map_err(|_| Error::Parameters)?;
        Ok(Replay::Bytes { data, next })
    }
}
