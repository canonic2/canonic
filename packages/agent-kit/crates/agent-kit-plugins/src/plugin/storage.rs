//! Optional plugin JSON storage. The application supplies an initial
//! snapshot and a private, atomic single-key writer for one trust domain.
use super::{Error, Value, json};
use std::{
    collections::BTreeMap,
    future::Future,
    num::NonZeroUsize,
    ops::Bound::{Excluded, Included, Unbounded},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
};

/// Resource limits shared by all handles to one plugin's store.
#[derive(Clone, Copy)]
pub struct Quota {
    /// Total JSON bytes for encoded keys and values.
    pub bytes: NonZeroUsize,
    /// Maximum entries in one response, also used when the limit is omitted.
    pub page: NonZeroUsize,
}

type Commit = dyn Fn(String, Option<Value>) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send>>
    + Send
    + Sync;

#[derive(Default)]
struct State {
    entries: BTreeMap<String, (usize, Value)>,
    bytes: usize,
    pending: bool,
}

/// Share clones only between approved instances of this plugin in the
/// same account. Use separate backing namespaces for different scopes.
#[derive(Clone)]
pub struct Store {
    pub(super) id: Arc<str>,
    quota: Quota,
    state: Arc<Mutex<State>>,
    commit: Arc<Commit>,
}

fn size(key: &str, value: &Value) -> Result<usize, Error> {
    let k = serde_json::to_vec(key).map_err(|_| Error::Request)?;
    let v = serde_json::to_vec(value).map_err(|_| Error::Request)?;
    k.len().checked_add(v.len()).ok_or(Error::Limit)
}

impl Store {
    /// Supply the current rows and a writer for the same private namespace.
    /// Commit succeeds only after durable publication. On a known failure
    /// leave the previous row intact. None removes the key. A JSON null
    /// is a stored value. Dropping a pending write leaves the store busy.
    /// Reconcile the backing state and construct a fresh store in that case.
    ///
    /// # Errors
    /// Rejects missing identities, duplicate keys and oversized state.
    pub fn open<F, Fut>(
        id: &str,
        quota: Quota,
        rows: impl IntoIterator<Item = (String, Value)>,
        commit: F,
    ) -> Result<Self, Error>
    where
        F: Fn(String, Option<Value>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), Error>> + Send + 'static,
    {
        if id.trim().is_empty() {
            return Err(Error::Configuration);
        }
        let mut state = State::default();
        for (key, value) in rows {
            let len = size(&key, &value)?;
            state.bytes = state
                .bytes
                .checked_add(len)
                .filter(|n| *n <= quota.bytes.get())
                .ok_or(Error::Limit)?;
            if state.entries.insert(key, (len, value)).is_some() {
                return Err(Error::Configuration);
            }
        }
        Ok(Self {
            id: id.into(),
            quota,
            state: Arc::new(Mutex::new(state)),
            commit: Arc::new(move |key, value| Box::pin(commit(key, value))),
        })
    }

    fn ready(&self) -> Result<MutexGuard<'_, State>, Error> {
        let state = self.state.lock().map_err(|_| Error::Process)?;
        if state.pending {
            return Err(Error::Request);
        }
        Ok(state)
    }

    /// # Errors
    /// Refuses reads while publication is pending or uncertain.
    pub fn get(&self, key: &str) -> Result<Option<Value>, Error> {
        Ok(self
            .ready()?
            .entries
            .get(key)
            .map(|(_, value)| value.clone()))
    }

    /// Publish one change. Only that key contributes new encoding work.
    ///
    /// # Errors
    /// Rejects busy stores, oversized updates and failed writes. The
    /// backing store must not change when its writer returns an error.
    pub async fn write(&self, key: String, value: Option<Value>) -> Result<(), Error> {
        let len = value
            .as_ref()
            .map(|v| size(&key, v))
            .transpose()?
            .unwrap_or_default();
        let next = {
            let mut state = self.ready()?;
            let old = state.entries.get(&key).map_or(0, |(len, _)| *len);
            if old == 0 && value.is_none() {
                return Ok(());
            }
            let next = (state.bytes - old)
                .checked_add(len)
                .filter(|n| *n <= self.quota.bytes.get())
                .ok_or(Error::Limit)?;
            state.pending = true;
            next
        };
        let outcome = (self.commit)(key.clone(), value.clone()).await;
        let mut state = self.state.lock().map_err(|_| Error::Process)?;
        state.pending = false;
        outcome?;
        if let Some(value) = value {
            state.entries.insert(key, (len, value));
        } else {
            state.entries.remove(&key);
        }
        state.bytes = next;
        Ok(())
    }

    /// Return ordered matching keys, starting strictly after the cursor.
    /// Resume using the final returned key only if more rows exist.
    ///
    /// # Errors
    /// Rejects busy stores, foreign cursors and limits above the host cap.
    pub fn scan(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: Option<NonZeroUsize>,
    ) -> Result<Value, Error> {
        let limit = limit.unwrap_or(self.quota.page);
        if limit > self.quota.page || after.is_some_and(|s| !s.starts_with(prefix)) {
            return Err(Error::Request);
        }
        let state = self.ready()?;
        let start = after.map_or(Included(prefix), Excluded);
        let mut rows = state
            .entries
            .range::<str, _>((start, Unbounded))
            .take_while(|(key, _)| key.starts_with(prefix));
        let mut page = Vec::new();
        let mut last = None;
        for (key, (_, value)) in rows.by_ref().take(limit.get()) {
            page.push(json!({"key":key,"value":value}));
            last = Some(key);
        }
        let mut reply = Value::Object(serde_json::Map::new());
        reply["entries"] = Value::Array(page);
        if rows.next().is_some() {
            reply["next"] = json!(last);
        }
        Ok(reply)
    }
}

impl Store {
    pub(super) async fn invoke(
        &self,
        action: &str,
        mut args: Vec<Value>,
    ) -> Result<Option<Value>, Error> {
        match (action, args.as_mut_slice()) {
            ("storage.get", [Value::String(key)]) => self.get(key),
            ("storage.remove", [Value::String(key)]) => {
                self.write(std::mem::take(key), None).await?;
                Ok(None)
            }
            ("storage.set", [Value::String(key), value]) => {
                self.write(std::mem::take(key), Some(value.take())).await?;
                Ok(None)
            }
            ("storage.scan", [Value::Object(options)]) => {
                let prefix = options
                    .get("prefix")
                    .and_then(Value::as_str)
                    .ok_or(Error::Request)?;
                let after = options
                    .get("after")
                    .map(|v| v.as_str().ok_or(Error::Request))
                    .transpose()?;
                let limit = options
                    .get("limit")
                    .map(|v| {
                        v.as_u64()
                            .and_then(|n| usize::try_from(n).ok())
                            .and_then(NonZeroUsize::new)
                            .ok_or(Error::Request)
                    })
                    .transpose()?;
                self.scan(prefix, after, limit).map(Some)
            }
            _ => Err(Error::Request),
        }
    }
}
