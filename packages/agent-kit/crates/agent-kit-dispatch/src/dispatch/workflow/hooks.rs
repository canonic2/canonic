//! Local admission for authenticated deliveries. The application owns the
//! transport, sender identity, raw header selection, policy and clock.
use super::{Definition, Result, Run, Store, Trigger, Value, conflict, identity, storage, valid};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Limits apply separately to each named hook of each workflow in a store.
#[derive(Clone, Copy)]
pub struct Hook {
    pub body_bytes: usize,
    pub per_minute: u16,
}

impl Hook {
    /// Opt into the documented T3 Code request size and frequency limits.
    pub const T3: Self = Self {
        body_bytes: 1024 * 1024,
        per_minute: 60,
    };

    /// Authenticate the delivery and select what the private run may keep.
    /// Return `None` from the callback to decline it. Check managed policy
    /// first and also bound the body at the transport before buffering.
    /// A repeated delivery must yield the same input. The original version
    /// and claims are retained. Use a stable route name, never a secret URL.
    ///
    /// # Errors
    /// Rejects invalid names, changed retries, reversed clocks, concurrent
    /// writers, invalid definitions and unreadable or foreign state.
    pub fn receive(
        self,
        store: &Store,
        definition: Definition,
        delivery: Delivery<'_>,
        now_ms: u64,
        authorize: impl FnOnce(&Delivery<'_>) -> Option<Value>,
    ) -> Result<Admission> {
        if self.per_minute == 0 {
            return Ok(Admission::Declined);
        }
        if delivery.body.len() > self.body_bytes {
            return Ok(Admission::TooLarge);
        }
        if !valid(delivery.hook) || !valid(delivery.id) || !definition.valid() {
            return Err(conflict());
        }
        let Some(input) = authorize(&delivery) else {
            return Ok(Admission::Declined);
        };
        let route = identity(&definition.name, delivery.hook);
        let key = format!("hook-{}", identity(&route, delivery.id));
        let path = store.root.join("hooks").join(route);
        let owner = storage::identity(&path);
        let _guard = storage::lock(&store.root, &owner)?;
        if store.read(&store.path(&definition.name, &key))?.is_none() {
            let saved = storage::read(&path)?;
            let mut window = Window::load(saved.as_deref(), owner)?;
            if let Some(retry_at_ms) = window.admit(&key, now_ms, self.per_minute)? {
                return Ok(Admission::Limited { retry_at_ms });
            }
            // A crash here can spend a place but cannot run an action.
            // The same delivery can recover that place on retry.
            let bytes = serde_json::to_string(&window).map_err(|_| conflict())?;
            storage::write(&path, &bytes, true, saved.as_deref())?;
        }
        let run = store.start_or_resume(definition, &key, Trigger::Webhook, input, now_ms)?;
        Ok(Admission::Accepted(Box::new(run)))
    }
}

/// The ID usually comes from a delivery header selected by the host.
#[derive(Clone, Copy)]
pub struct Delivery<'a> {
    pub hook: &'a str,
    pub id: &'a str,
    pub body: &'a [u8],
}

pub enum Admission {
    Declined,
    TooLarge,
    Limited {
        retry_at_ms: u64,
    },
    /// New or recovered. Check the run status and claim before execution.
    Accepted(Box<Run>),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    version: u8,
    owner: String,
    // Exclusive expiry and opaque run key, in order of admission.
    entries: Vec<(u64, String)>,
}

impl Window {
    fn load(bytes: Option<&str>, owner: String) -> Result<Self> {
        let Some(bytes) = bytes else {
            return Ok(Self {
                version: 1,
                owner,
                entries: Vec::new(),
            });
        };
        let window: Self = serde_json::from_str(bytes).map_err(|_| conflict())?;
        let mut keys = BTreeSet::new();
        if window.version != 1
            || window.owner != owner
            || window.entries.len() > usize::from(u16::MAX)
            || !window.entries.is_sorted_by_key(|e| e.0)
            || window.entries.iter().any(|(until, key)| {
                *until < 60_000
                    || key.strip_prefix("hook-").is_none_or(|id| {
                        id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                    || !keys.insert(key)
            })
        {
            return Err(conflict());
        }
        Ok(window)
    }

    fn admit(&mut self, key: &str, now_ms: u64, limit: u16) -> Result<Option<u64>> {
        let until = now_ms.checked_add(60_000).ok_or_else(conflict)?;
        if self.entries.last().is_some_and(|e| e.0 > until) {
            return Err(conflict());
        }
        self.entries.retain(|e| e.0 > now_ms);
        if self.entries.iter().any(|e| e.1 == key) {
            return Ok(None);
        }
        if let Some(index) = self.entries.len().checked_sub(usize::from(limit)) {
            return Ok(Some(self.entries[index].0));
        }
        self.entries.push((until, key.to_owned()));
        Ok(None)
    }
}
