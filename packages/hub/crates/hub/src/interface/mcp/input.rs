//! Bounded, connection-owned modern input rounds.

use canonic_mcp_kit::{InputRequiredResult, RequestContext, RpcError, stdio::PendingInput};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    sync::{Arc, Mutex},
};

pub(super) const CAPACITY: usize = 32;
pub(super) const BYTE_LIMIT: usize = 128 * 1024 * 1024;

struct Entry<T> {
    value: T,
    bytes: usize,
}

struct Pending<T> {
    closed: bool,
    entries: BTreeMap<String, Entry<T>>,
}

pub(super) struct Store<T>(Arc<Mutex<Pending<T>>>);

impl<T> Default for Store<T> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Pending {
            closed: false,
            entries: BTreeMap::new(),
        })))
    }
}

/// The tool call and client a pending round answers; a retry must repeat them.
pub(super) struct Call {
    tool: String,
    pub(super) arguments: Value,
    client: Option<Value>,
}

impl Call {
    pub(super) fn new(context: &RequestContext, tool: &str, arguments: &Value) -> Self {
        Self {
            tool: tool.into(),
            arguments: arguments.clone(),
            client: context.client_info.clone(),
        }
    }

    pub(super) fn matches(&self, context: &RequestContext, tool: &str, arguments: &Value) -> bool {
        context.method == "tools/call"
            && self.tool == tool
            && self.arguments == *arguments
            && self.client == context.client_info
    }
}

/// Serialized bytes of `value`, or more than [`BYTE_LIMIT`] when it exceeds it.
pub(super) fn measure(value: &impl serde::Serialize) -> usize {
    canonic_mcp_kit::json::measure(value, BYTE_LIMIT, &|| Ok(())).unwrap_or(BYTE_LIMIT + 1)
}

pub(super) fn state(prefix: &str) -> Result<String, RpcError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| RpcError::new(-32603, "Cannot create input state"))?;
    let mut state = prefix.to_owned();
    for byte in bytes {
        write!(state, "{byte:02x}").expect("write String");
    }
    Ok(state)
}

impl<T: Send + 'static> Store<T> {
    pub(super) fn offer(
        &self,
        key: String,
        value: T,
        bytes: usize,
        interim: InputRequiredResult,
    ) -> Option<PendingInput> {
        let mut pending = self.0.lock().ok()?;
        if pending.closed || pending.entries.len() >= CAPACITY || pending.entries.contains_key(&key)
        {
            return None;
        }
        let retained: usize = pending.entries.values().map(|entry| entry.bytes).sum();
        if bytes > BYTE_LIMIT - retained {
            return None;
        }
        pending.entries.insert(key.clone(), Entry { value, bytes });
        Some(PendingInput::new(interim, self.withdraw(key)))
    }

    pub(super) fn withdraw(&self, key: String) -> impl FnOnce() + Send + 'static {
        let store = Arc::downgrade(&self.0);
        move || {
            if let Some(store) = store.upgrade() {
                let entry = store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .entries
                    .remove(&key);
                drop(entry);
            }
        }
    }

    /// Validate the originating call and answer before atomically taking the round.
    pub(super) fn answer<R>(
        &self,
        key: &str,
        validate: impl FnOnce(&T) -> Result<R, RpcError>,
    ) -> Result<Option<(T, R)>, RpcError> {
        let mut pending = self
            .0
            .lock()
            .map_err(|_| RpcError::new(-32603, "Pending input unavailable"))?;
        let Some(entry) = pending.entries.get(key) else {
            return Ok(None);
        };
        let answer = validate(&entry.value)?;
        let entry = pending.entries.remove(key).expect("validated entry");
        Ok(Some((entry.value, answer)))
    }

    pub(super) fn disconnect(&self) {
        let entries = {
            let mut pending = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.closed = true;
            std::mem::take(&mut pending.entries)
        };
        drop(entries);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canonic_mcp_kit::{
        Catalog, ModernOptions, ServerInfo, Session, SessionOptions, Tool, modern,
    };
    use serde_json::json;

    #[test]
    fn retained_bytes_are_released_on_answer_or_undelivered_reply() {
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
        let context = session.request_context(&json!(1)).unwrap();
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
}
