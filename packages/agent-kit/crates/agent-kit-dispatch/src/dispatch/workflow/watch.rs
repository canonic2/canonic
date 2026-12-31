//! Track events from host-defined sources across authorized polls.
//! The host owns source access, pagination, filtering and the clock.
use super::{Definition, Result, Run, Store, Trigger, Value, conflict, identity, storage, valid};
use serde::{Deserialize, Serialize};

/// An authorized observation. Keep the source identity and opening
/// instant stable when titles, labels and other mutable fields change.
pub struct Opened<'a> {
    pub id: &'a str,
    pub opened_ms: u64,
    pub input: Value,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Registration {
    version: u8,
    owner: String,
    since_ms: u64,
}

/// One host-selected source under a single private workflow store.
/// Re-registering the same scope keeps its original activation time.
pub struct Watch<'a> {
    store: &'a Store,
    workflow: String,
    route: String,
    source: String,
    registration: Registration,
}

impl<'a> Watch<'a> {
    /// Register before the first authorized poll. Scope must identify the
    /// account and watch within the tenant. Never use credentials.
    /// Choose a new scope to start a separate observation period.
    ///
    /// # Errors
    /// Rejects invalid identifiers, clock regressions and unreadable,
    /// changed or foreign registrations.
    pub fn register(
        store: &'a Store,
        workflow: &str,
        source: &str,
        scope: &str,
        now_ms: u64,
    ) -> Result<Self> {
        if !valid(source) || !valid(scope) || !valid(workflow) {
            return Err(conflict());
        }
        let route = identity(&identity(source, workflow), scope);
        let path = store.root.join("watches").join(&route);
        let owner = storage::identity(&path);
        let _guard = storage::lock(&store.root, &owner)?;
        let registration = if let Some(saved) = storage::read(&path)? {
            let prior: Registration = serde_json::from_str(&saved).map_err(|_| conflict())?;
            if prior.version != 1 || prior.owner != owner || prior.since_ms > now_ms {
                return Err(conflict());
            }
            prior
        } else {
            let record = Registration {
                version: 1,
                owner,
                since_ms: now_ms,
            };
            let bytes = serde_json::to_string(&record).map_err(|_| conflict())?;
            storage::write(&path, &bytes, true, None)?;
            record
        };
        Ok(Self {
            store,
            workflow: workflow.into(),
            route,
            source: source.to_owned(),
            registration,
        })
    }

    #[must_use]
    pub fn since_ms(&self) -> u64 {
        self.registration.since_ms
    }

    /// Ignore preexisting items. Deduplicate by source and item, never by
    /// the highest timestamp on a page. A repeated delivery must use the
    /// same selected input. Recheck the claim returned.
    ///
    /// # Errors
    /// Rejects a different workflow, future events, stale registrations,
    /// inconsistent retries, invalid IDs and storage failures.
    pub fn deliver(
        &self,
        definition: Definition,
        item: Opened<'_>,
        now_ms: u64,
    ) -> Result<Option<Run>> {
        if definition.name != self.workflow
            || !valid(item.id)
            || item.opened_ms > now_ms
            || now_ms < self.since_ms()
        {
            return Err(conflict());
        }
        let path = self.store.root.join("watches").join(&self.route);
        let _guard = storage::lock(&self.store.root, &self.registration.owner)?;
        let record = storage::read(&path)?.ok_or_else(conflict)?;
        let saved: Registration = serde_json::from_str(&record).map_err(|_| conflict())?;
        if saved != self.registration {
            return Err(conflict());
        }
        if item.opened_ms <= self.since_ms() {
            return Ok(None);
        }
        let trigger = Trigger::Event {
            source: self.source.clone(),
        };
        let key = format!("watch-{}", identity(&self.route, item.id));
        self.store
            .start_or_resume(definition, &key, trigger, item.input, now_ms)
            .map(Some)
    }
}
