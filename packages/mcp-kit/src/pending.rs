//! Bounded, connection-owned state for modern input rounds.
//!
//! A modern client answers a question by repeating its call with the
//! `requestState` the server returned. [`Store`] keeps the server's side of each
//! open question under an unguessable key from [`state`]. A question stays
//! answerable until it is answered, its reply is abandoned before delivery or
//! the connection ends; age never revokes it. The echoed state only selects
//! retained work: [`Call::matches`] checks that the retry repeats the original
//! tool, arguments and client before the work is taken.

use crate::{InputRequiredResult, RequestContext, RpcError, stdio::PendingInput};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    sync::{Arc, Mutex, PoisonError},
};

/// The default number of open questions one connection keeps.
pub const CAPACITY: usize = 32;
/// The most retained bytes one connection keeps across its open questions.
pub const BYTE_LIMIT: usize = 128 * 1024 * 1024;

struct Entry<T> {
    value: T,
    bytes: usize,
}

struct Pending<T> {
    closed: bool,
    entries: BTreeMap<String, Entry<T>>,
}

/// Open questions of one connection, keyed by their `requestState`.
pub struct Store<T> {
    pending: Arc<Mutex<Pending<T>>>,
    capacity: usize,
}

impl<T> Default for Store<T> {
    fn default() -> Self {
        Self::with_capacity(CAPACITY)
    }
}

/// The tool call and client a pending question answers; a retry must repeat them.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// The tool's name.
    pub tool: String,
    /// The call's arguments.
    pub arguments: Value,
    client: Option<Value>,
}

impl Call {
    /// Binds a question to this call and its client's self-reported identity.
    #[must_use]
    pub fn new(context: &RequestContext, tool: &str, arguments: &Value) -> Self {
        Self {
            tool: tool.into(),
            arguments: arguments.clone(),
            client: context.client_info.clone(),
        }
    }

    /// Whether a retry repeats the original tool call from the same client.
    #[must_use]
    pub fn matches(&self, context: &RequestContext, tool: &str, arguments: &Value) -> bool {
        context.method == "tools/call"
            && self.tool == tool
            && self.arguments == *arguments
            && self.client == context.client_info
    }
}

/// Serialized bytes of `value`, or more than [`BYTE_LIMIT`] when it exceeds it.
#[must_use]
pub fn measure(value: &impl serde::Serialize) -> usize {
    crate::json::measure(value, BYTE_LIMIT, &|| Ok(())).unwrap_or(BYTE_LIMIT + 1)
}

/// A new unguessable `requestState`: `prefix` and 64 hexadecimal digits.
///
/// # Errors
/// Returns an internal error when the system cannot supply random bytes.
pub fn state(prefix: &str) -> Result<String, RpcError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| RpcError::new(crate::rpc::INTERNAL_ERROR, "Cannot create input state"))?;
    let mut state = prefix.to_owned();
    for byte in bytes {
        write!(state, "{byte:02x}").expect("write String");
    }
    Ok(state)
}

impl<T> Store<T> {
    /// A store that keeps at most `capacity` open questions.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            pending: Arc::new(Mutex::new(Pending {
                closed: false,
                entries: BTreeMap::new(),
            })),
            capacity,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Pending<T>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: Send + 'static> Store<T> {
    /// Keeps `value` under `key` and returns the interim reply that asks the question.
    ///
    /// Dropping the reply before the driver delivers it withdraws the question.
    /// Returns `None` when the connection closed, the store is full, `key` is
    /// taken or `bytes` would pass [`BYTE_LIMIT`].
    pub fn offer(
        &self,
        key: String,
        value: T,
        bytes: usize,
        interim: InputRequiredResult,
    ) -> Option<PendingInput> {
        self.keep(key.clone(), value, bytes)
            .then(|| PendingInput::new(interim, self.withdraw(key)))
    }

    /// Keeps `value` under `key` for a question whose reply another part of
    /// the server delivers. Returns false under the same conditions as [`Self::offer`].
    pub fn keep(&self, key: String, value: T, bytes: usize) -> bool {
        let mut pending = self.lock();
        if pending.closed
            || pending.entries.len() >= self.capacity
            || pending.entries.contains_key(&key)
        {
            return false;
        }
        let retained: usize = pending.entries.values().map(|entry| entry.bytes).sum();
        if bytes > BYTE_LIMIT.saturating_sub(retained) {
            return false;
        }
        pending.entries.insert(key, Entry { value, bytes });
        true
    }

    /// A callback that removes the question under `key`, if it is still open.
    pub fn withdraw(&self, key: String) -> impl FnOnce() + Send + 'static {
        let store = Arc::downgrade(&self.pending);
        move || {
            if let Some(store) = store.upgrade() {
                let entry = store
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .entries
                    .remove(&key);
                drop(entry);
            }
        }
    }

    /// Validates the retained question before atomically taking it.
    ///
    /// Returns `Ok(None)` for an unknown or already answered key. A `validate`
    /// error leaves the question open.
    ///
    /// # Errors
    /// Returns the error `validate` returns.
    pub fn answer<R>(
        &self,
        key: &str,
        validate: impl FnOnce(&T) -> Result<R, RpcError>,
    ) -> Result<Option<(T, R)>, RpcError> {
        let mut pending = self.lock();
        let Some(entry) = pending.entries.get(key) else {
            return Ok(None);
        };
        let answer = validate(&entry.value)?;
        let entry = pending.entries.remove(key);
        drop(pending);
        Ok(entry.map(|entry| (entry.value, answer)))
    }

    /// Takes the question under `key` without validating a retry.
    #[must_use]
    pub fn take(&self, key: &str) -> Option<T> {
        let entry = self.lock().entries.remove(key);
        entry.map(|entry| entry.value)
    }

    /// Reads the question under `key`, if it is open.
    pub fn inspect<R>(&self, key: &str, read: impl FnOnce(&T) -> R) -> Option<R> {
        self.lock().entries.get(key).map(|entry| read(&entry.value))
    }

    /// Keeps only the questions `keep` accepts; it can update each one it keeps.
    pub fn retain(&self, mut keep: impl FnMut(&mut T) -> bool) {
        let mut removed = Vec::new();
        {
            let mut pending = self.lock();
            let entries = std::mem::take(&mut pending.entries);
            for (key, mut entry) in entries {
                if keep(&mut entry.value) {
                    pending.entries.insert(key, entry);
                } else {
                    removed.push(entry);
                }
            }
        }
        // Removed questions drop after the lock, so their values may take it again.
        drop(removed);
    }

    /// The number of open questions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    /// Whether no question is open.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Ends the connection: drops every open question and refuses new ones.
    pub fn disconnect(&self) {
        let entries = {
            let mut pending = self.lock();
            pending.closed = true;
            std::mem::take(&mut pending.entries)
        };
        drop(entries);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Catalog, ModernOptions, ServerInfo, Session, SessionOptions, Tool, modern};
    use serde_json::json;

    fn context() -> Arc<RequestContext> {
        let mut session = Session::new(
            Arc::new(
                Catalog::new(vec![Tool::new("acme", "Review", json!({"type":"object"}))]).unwrap(),
            ),
            SessionOptions {
                modern: Some(ModernOptions::new(ServerInfo::new("acme", "1"))),
                ..SessionOptions::default()
            },
        );
        session.receive_value(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":"acme","_meta":{modern::VERSION_KEY:modern::PROTOCOL_VERSION,
                modern::CAPABILITIES_KEY:{"elicitation":{}}}
            }}),
        );
        session.request_context(&json!(1)).unwrap()
    }

    #[test]
    fn retained_bytes_are_released_on_answer_or_undelivered_reply() {
        let context = context();
        let store = Store::default();
        let offer = |key: &str, bytes| {
            store.offer(
                key.into(),
                (),
                bytes,
                context.confirmation("Continue?", key).unwrap(),
            )
        };
        offer("delivered", BYTE_LIMIT).unwrap().mark_delivered();
        assert!(offer("full", 1).is_none());
        assert!(store.answer("delivered", |()| Ok(())).unwrap().is_some());
        drop(offer("abandoned", BYTE_LIMIT).unwrap());
        assert!(offer("new", BYTE_LIMIT).is_some());
    }

    #[test]
    fn capacity_retain_and_disconnect_bound_open_questions() {
        let context = context();
        let store = Store::with_capacity(2);
        let offer = |key: &str, value| {
            store
                .offer(
                    key.into(),
                    value,
                    1,
                    context.confirmation("Continue?", key).unwrap(),
                )
                .map(PendingInput::mark_delivered)
        };
        assert!(offer("a", 1).is_some());
        assert!(offer("b", 2).is_some());
        assert!(offer("c", 3).is_none());
        store.retain(|value| *value == 2);
        assert_eq!(store.inspect("b", |value| *value), Some(2));
        assert!(store.inspect("a", |_| ()).is_none());
        assert_eq!(store.take("b"), Some(2));
        assert!(store.is_empty());
        store.disconnect();
        assert!(offer("d", 4).is_none());
    }

    #[test]
    fn state_is_prefixed_and_unguessable() {
        let first = state("approval-").unwrap();
        assert!(first.starts_with("approval-"));
        assert_eq!(first.len(), "approval-".len() + 64);
        assert_ne!(first, state("approval-").unwrap());
    }
}
