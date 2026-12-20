//! Connection-owned snapshots outlive source scopes; leases outlive removal.
//! The newest inputs stay: a full store releases its oldest ones.
use super::*;
use std::collections::VecDeque;
const MAX_INPUTS: usize = 512;
const MAX_BYTES: usize = 32 * 1048576;
/// Evicted identities remembered to explain a later read.
const MAX_EVICTED: usize = 4096;

struct Entry {
    context: Reference,
    snapshot: Arc<Snapshot>,
    unavailable: Option<&'static str>,
}
#[derive(Default)]
pub struct Store {
    connection: Option<Uuid>,
    items: BTreeMap<Uuid, Entry>,
    /// Retained identities, oldest first.
    order: VecDeque<Uuid>,
    evicted: VecDeque<Uuid>,
    evictions: u64,
    bytes: usize,
    refusals: u64,
    enabled: BTreeMap<Reference, bool>,
}
impl Store {
    pub fn start(&mut self, connection: Uuid, context: Reference) -> Result<(), Error> {
        // An explicit opt-out survives subscription restarts. New diagnostic
        // owners retain Request inputs before subscription events can arrive.
        let enabled = self.enabled.get(&context).copied().unwrap_or(true);
        self.set(connection, context, enabled)
    }
    pub fn enabled(&self, context: Reference) -> bool {
        self.enabled.get(&context).copied().unwrap_or(false)
    }
    pub fn set(
        &mut self,
        connection: Uuid,
        context: Reference,
        enabled: bool,
    ) -> Result<(), Error> {
        if context.connection_id != connection
            || self.connection.is_some_and(|owner| owner != connection)
        {
            return Err("HTTP_REQUEST_INPUT_SCOPE".into());
        }
        if !self.enabled.contains_key(&context) && self.enabled.len() >= MAX_INPUTS {
            return Err("HTTP_REQUEST_INPUT_CAPACITY".into());
        }
        self.connection = Some(connection);
        self.enabled.insert(context, enabled);
        Ok(())
    }
    pub fn close_context(&mut self, context: Reference) {
        self.enabled.remove(&context);
    }
    pub fn insert(
        &mut self,
        connection: Uuid,
        context: Reference,
        id: Uuid,
        snapshot: Snapshot,
    ) -> Result<bool, Error> {
        if context.connection_id != connection
            || self.connection.is_some_and(|owner| owner != connection)
        {
            return Err("HTTP_REQUEST_INPUT_SCOPE".into());
        }
        if let Some(known) = self.items.get(&id) {
            if known.context != context {
                return Err("HTTP_REQUEST_INPUT_SCOPE".into());
            }
            // Later response/finish observations cannot rewrite the initializer.
            return Ok(false);
        }
        let bytes = snapshot.bytes();
        if bytes > MAX_BYTES {
            self.refusals = self.refusals.saturating_add(1);
            return Err("HTTP_REQUEST_INPUT_BOUNDS".into());
        }
        while self.items.len() >= MAX_INPUTS || self.bytes + bytes > MAX_BYTES {
            self.evict_oldest();
        }
        self.connection = Some(connection);
        self.bytes += bytes;
        self.order.push_back(id);
        self.items.insert(
            id,
            Entry {
                context,
                snapshot: Arc::new(snapshot),
                unavailable: None,
            },
        );
        Ok(true)
    }
    fn evict_oldest(&mut self) {
        let id = self.order.pop_front().expect("Full input store");
        let entry = self.items.remove(&id).expect("Ordered input");
        self.bytes -= entry.snapshot.bytes();
        self.evictions = self.evictions.saturating_add(1);
        if self.evicted.len() == MAX_EVICTED {
            self.evicted.pop_front();
        }
        self.evicted.push_back(id);
    }
    pub fn get(&self, connection: Uuid, id: Uuid) -> Result<Arc<Snapshot>, Error> {
        if self.connection != Some(connection) {
            return Err("HTTP_REQUEST_INPUT_UNKNOWN".into());
        }
        match self.items.get(&id) {
            Some(Entry {
                unavailable: Some(code),
                ..
            }) => Err((*code).into()),
            Some(entry) => Ok(entry.snapshot.clone()),
            None if self.evicted.contains(&id) => Err("HTTP_REQUEST_INPUT_EVICTED".into()),
            None => Err("HTTP_REQUEST_INPUT_UNKNOWN".into()),
        }
    }
    /// Corrects a recorded request whose input was available when it was sent
    /// but has been released since.
    pub fn refresh(&self, connection: Uuid, request: &mut Value) {
        if request["requestInputAvailable"] != true {
            return;
        }
        let Some(id) = request["requestId"].as_str().and_then(|id| id.parse().ok()) else {
            return;
        };
        if let Err(error) = self.get(connection, id) {
            request["requestInputAvailable"] = json!(false);
            request["requestInputUnavailable"] = json!(error.code);
        }
    }
    pub fn update(
        &mut self,
        connection: Uuid,
        id: Uuid,
        changes: &crate::browser::routing::Overrides,
    ) -> Result<bool, Error> {
        if self.connection.is_some_and(|owner| owner != connection) {
            return Err("HTTP_REQUEST_INPUT_SCOPE".into());
        }
        let Some(entry) = self.items.get_mut(&id) else {
            return Ok(false);
        };
        if let Some(code) = entry.unavailable {
            return Err(code.into());
        }
        let snapshot = match entry.snapshot.routed(changes) {
            Ok(snapshot) => snapshot,
            Err(error) if error.code == "HTTP_REQUEST_INPUT_BOUNDS" => {
                entry.unavailable = Some("HTTP_REQUEST_INPUT_BOUNDS");
                self.refusals = self.refusals.saturating_add(1);
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        self.bytes = self.bytes - entry.snapshot.bytes() + snapshot.bytes();
        entry.snapshot = Arc::new(snapshot);
        // An updated input is in use, so it counts as the newest one.
        self.order.retain(|known| *known != id);
        self.order.push_back(id);
        while self.bytes > MAX_BYTES {
            self.evict_oldest();
        }
        Ok(true)
    }
    pub fn remove(&mut self, connection: Uuid, id: Uuid) -> Result<bool, Error> {
        if self.connection.is_some_and(|owner| owner != connection) {
            return Err("HTTP_REQUEST_INPUT_SCOPE".into());
        }
        let Some(entry) = self.items.remove(&id) else {
            return Ok(false);
        };
        self.order.retain(|known| *known != id);
        self.bytes -= entry.snapshot.bytes();
        Ok(true)
    }
    pub fn clear(&mut self) {
        self.items.clear();
        self.order.clear();
        self.evicted.clear();
        self.bytes = 0;
        self.enabled.clear();
    }
    /// Inputs released to make room for newer ones.
    pub fn evictions(&self) -> u64 {
        self.evictions
    }
    pub fn summary(&self) -> Value {
        json!({"retainedInputs":self.items.len(),"retainedBytes":self.bytes,"evictedInputs":self.evictions,"capacityRefusals":self.refusals,"maxInputs":MAX_INPUTS,"maxBytes":MAX_BYTES,"privacy":"private-request-initializer-data"})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn context(connection: Uuid) -> Reference {
        Reference {
            connection_id: connection,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
        }
    }
    fn source(body: &[u8]) -> Snapshot {
        Snapshot::pinned(&json!({"url":"https://example.com/Acme-private?secret=one","method":"POST","headers":[],"postData":STANDARD.encode(body)})).unwrap()
    }
    fn body(source: &Snapshot) -> Vec<u8> {
        source
            .fetch(serde_json::from_value(json!({})).unwrap())
            .unwrap()
            .body
            .unwrap()
            .bytes()
            .unwrap()
    }
    #[test]
    fn http_request_input_default_start_preserves_explicit_choices_and_connection_ownership() {
        let owner = Uuid::new_v4();
        let first = context(owner);
        let second = context(owner);
        let mut store = Store::default();
        store.set(owner, first, false).unwrap();
        store.start(owner, first).unwrap();
        assert!(!store.enabled(first));
        store.start(owner, second).unwrap();
        assert!(store.enabled(second));
        store.start(owner, first).unwrap();
        assert!(!store.enabled(first));
        store.set(owner, first, true).unwrap();
        store.start(owner, first).unwrap();
        assert!(store.enabled(first));
        assert_eq!(
            store.start(Uuid::new_v4(), first).unwrap_err().code,
            "HTTP_REQUEST_INPUT_SCOPE"
        );
        assert!(store.enabled(first));
        assert!(store.enabled(second));
    }
    #[test]
    fn http_request_input_default_context_retirement_resets_choice_without_losing_old_sources() {
        let owner = Uuid::new_v4();
        let original = context(owner);
        let next = Reference {
            generation: Uuid::new_v4(),
            ..original
        };
        let id = Uuid::new_v4();
        let mut store = Store::default();
        store.start(owner, original).unwrap();
        store
            .insert(owner, original, id, source(&[0, 255, 128]))
            .unwrap();
        store.set(owner, original, false).unwrap();
        store.close_context(original);
        store.start(owner, next).unwrap();
        assert!(store.enabled(next));
        assert!(!store.enabled(original));
        assert_eq!(body(&store.get(owner, id).unwrap()), [0, 255, 128]);
        store.clear();
        assert!(!store.enabled(next));
        assert!(store.get(owner, id).is_err());
    }
    #[test]
    fn http_request_input_default_start_capacity_failure_preserves_existing_opt_out() {
        let owner = Uuid::new_v4();
        let opted_out = context(owner);
        let mut store = Store::default();
        store.set(owner, opted_out, false).unwrap();
        for _ in 1..MAX_INPUTS {
            store.start(owner, context(owner)).unwrap();
        }
        assert_eq!(
            store.start(owner, context(owner)).unwrap_err().code,
            "HTTP_REQUEST_INPUT_CAPACITY"
        );
        store.start(owner, opted_out).unwrap();
        assert!(!store.enabled(opted_out));
        assert_eq!(store.enabled.len(), MAX_INPUTS);
    }
    #[test]
    fn http_request_input_route_updates_preserve_cumulative_intent_and_earlier_leases() {
        let connection = Uuid::new_v4();
        let context = context(connection);
        let id = Uuid::new_v4();
        let mut store = Store::default();
        store
            .insert(connection, context, id, source(&[1, 2, 3]))
            .unwrap();
        let initial = store.get(connection, id).unwrap();
        let first = serde_json::from_value(
            json!({"url":"https://example.com/changed","method":"PUT","bodyBase64":"AP+A"}),
        )
        .unwrap();
        assert!(store.update(connection, id, &first).unwrap());
        let middle = store.get(connection, id).unwrap();
        let next=serde_json::from_value(json!({"headers":[{"name":"X-Acme","value":"first"},{"name":"x-acme","value":"last"},{"name":"Cookie","value":"AcmeLayer=private"},{"name":"__proto__","value":"Acme literal"}]})).unwrap();
        store.update(connection, id, &next).unwrap();
        let current = store
            .get(connection, id)
            .unwrap()
            .fetch(Default::default())
            .unwrap();
        assert_eq!(current.url, "https://example.com/changed");
        assert_eq!(current.method, "PUT");
        assert_eq!(
            current
                .headers
                .iter()
                .map(|h| (h.name.as_str(), h.value.as_str()))
                .collect::<Vec<_>>(),
            [("x-acme", "first, last"), ("cookie", "AcmeLayer=private")]
        );
        assert_eq!(body(&initial), [1, 2, 3]);
        assert_eq!(body(&middle), [0, 255, 128]);
        let empty = serde_json::from_value(json!({"headers":[],"bodyBase64":""})).unwrap();
        store.update(connection, id, &empty).unwrap();
        assert!(body(&store.get(connection, id).unwrap()).is_empty());
        assert_eq!(body(&middle), [0, 255, 128]);
        assert!(store.update(Uuid::new_v4(), id, &first).is_err());
        store.remove(connection, id).unwrap();
        assert!(!store.update(connection, id, &first).unwrap());
    }
    #[test]
    fn http_request_input_route_update_keeps_the_updated_input_and_evicts_the_oldest_other() {
        let connection = Uuid::new_v4();
        let context = context(connection);
        let id = Uuid::new_v4();
        let mut store = Store::default();
        store.insert(connection, context, id, source(&[])).unwrap();
        let old = store.get(connection, id).unwrap();
        let large = source(&vec![0; MAX_BODY]);
        let oldest_other = Uuid::new_v4();
        store
            .insert(connection, context, oldest_other, large.clone())
            .unwrap();
        while store.bytes + large.bytes() <= MAX_BYTES {
            store
                .insert(connection, context, Uuid::new_v4(), large.clone())
                .unwrap();
        }
        let rest = MAX_BYTES - store.bytes - source(&[]).bytes();
        assert!(rest <= MAX_BODY);
        store
            .insert(connection, context, Uuid::new_v4(), source(&vec![0; rest]))
            .unwrap();
        assert_eq!(store.bytes, MAX_BYTES);
        let changes =
            serde_json::from_value(json!({"bodyBase64":STANDARD.encode(vec![1;65536])})).unwrap();
        assert!(store.update(connection, id, &changes).unwrap());
        assert_eq!(body(&store.get(connection, id).unwrap()).len(), 65536);
        assert!(body(&old).is_empty());
        assert_eq!(
            store.get(connection, oldest_other).unwrap_err().code,
            "HTTP_REQUEST_INPUT_EVICTED"
        );
        assert_eq!(store.summary()["evictedInputs"], 1);
        assert!(store.bytes <= MAX_BYTES);
        let before = store.bytes;
        store.remove(connection, id).unwrap();
        assert!(store.bytes < before);
    }
    #[test]
    fn http_request_input_route_bounds_invalidate_future_reads_without_serving_stale_data() {
        let connection = Uuid::new_v4();
        let context = context(connection);
        let id = Uuid::new_v4();
        let mut store = Store::default();
        store.insert(connection, context, id, source(&[1])).unwrap();
        let lease = store.get(connection, id).unwrap();
        let before = store.bytes;
        let changes = serde_json::from_value(
            json!({"url":format!("https://example.com/{}","A".repeat(4096))}),
        )
        .unwrap();
        assert_eq!(
            store.update(connection, id, &changes).unwrap_err().code,
            "HTTP_REQUEST_INPUT_BOUNDS"
        );
        assert_eq!(
            store.get(connection, id).unwrap_err().code,
            "HTTP_REQUEST_INPUT_BOUNDS"
        );
        assert_eq!(body(&lease), [1]);
        assert_eq!(store.bytes, before);
        store.remove(connection, id).unwrap();
        assert_eq!(store.bytes, 0);
    }
    #[test]
    fn http_request_input_store_context_close_disables_capture_without_invalidating_owned_inputs() {
        let connection = Uuid::new_v4();
        let context = context(connection);
        let id = Uuid::new_v4();
        let mut store = Store::default();
        assert!(!store.enabled(context));
        store.set(connection, context, true).unwrap();
        store
            .insert(connection, context, id, source(&[0, 255]))
            .unwrap();
        store.close_context(context);
        assert!(!store.enabled(context));
        assert_eq!(body(&store.get(connection, id).unwrap()), [0, 255]);
        store.set(connection, context, false).unwrap();
        assert!(!store.enabled(context));
        assert!(store.get(connection, id).is_ok());
        assert!(store.set(Uuid::new_v4(), context, true).is_err());
        store.clear();
        assert!(store.get(connection, id).is_err());
    }
    #[test]
    fn http_request_input_store_leases_preserve_bytes_after_explicit_removal_and_clear() {
        let connection = Uuid::new_v4();
        let context = context(connection);
        let id = Uuid::new_v4();
        let mut store = Store::default();
        assert!(
            store
                .insert(connection, context, id, source(&[0, 255, 128]))
                .unwrap()
        );
        let lease = store.get(connection, id).unwrap();
        assert!(store.remove(connection, id).unwrap());
        assert!(!store.remove(connection, id).unwrap());
        assert_eq!(
            store.get(connection, id).unwrap_err().code,
            "HTTP_REQUEST_INPUT_UNKNOWN"
        );
        store.clear();
        assert_eq!(body(&lease), [0, 255, 128]);
        assert_eq!(store.summary()["retainedBytes"], 0);
        assert!(!store.summary().to_string().contains("secret"));
    }
    #[test]
    fn http_request_input_store_rejects_foreign_owners_and_preserves_first_initializer() {
        let connection = Uuid::new_v4();
        let context = context(connection);
        let id = Uuid::new_v4();
        let mut store = Store::default();
        store.insert(connection, context, id, source(&[1])).unwrap();
        assert!(!store.insert(connection, context, id, source(&[2])).unwrap());
        assert_eq!(body(&store.get(connection, id).unwrap()), [1]);
        let foreign = Uuid::new_v4();
        assert!(
            store
                .insert(foreign, context, Uuid::new_v4(), source(&[3]))
                .is_err()
        );
        assert!(store.get(foreign, id).is_err());
        assert!(store.remove(foreign, id).is_err());
        let other = Reference {
            id: Uuid::new_v4(),
            ..context
        };
        assert!(store.insert(connection, other, id, source(&[3])).is_err());
        assert_eq!(body(&store.get(connection, id).unwrap()), [1]);
    }
    #[test]
    fn http_request_input_store_keeps_the_newest_inputs_and_explains_evicted_ones() {
        let connection = Uuid::new_v4();
        let context = context(connection);
        let mut store = Store::default();
        let snapshot = source(&[]);
        let first = Uuid::new_v4();
        store
            .insert(connection, context, first, snapshot.clone())
            .unwrap();
        let mut recorded = json!({"requestId":first,"requestInputAvailable":true});
        store.refresh(connection, &mut recorded);
        assert_eq!(recorded["requestInputAvailable"], true);
        for _ in 1..MAX_INPUTS {
            store
                .insert(connection, context, Uuid::new_v4(), snapshot.clone())
                .unwrap();
        }
        let newest = Uuid::new_v4();
        store
            .insert(connection, context, newest, source(&[7]))
            .unwrap();
        assert_eq!(body(&store.get(connection, newest).unwrap()), [7]);
        assert_eq!(
            store.get(connection, first).unwrap_err().code,
            "HTTP_REQUEST_INPUT_EVICTED"
        );
        assert_eq!(store.summary()["retainedInputs"], MAX_INPUTS);
        assert_eq!(store.summary()["evictedInputs"], 1);
        store.refresh(connection, &mut recorded);
        assert_eq!(recorded["requestInputAvailable"], false);
        assert_eq!(
            recorded["requestInputUnavailable"],
            "HTTP_REQUEST_INPUT_EVICTED"
        );
    }
    #[test]
    fn http_request_input_store_evicts_by_bytes_and_stays_bounded() {
        let connection = Uuid::new_v4();
        let context = context(connection);
        let mut store = Store::default();
        let large = source(&vec![0; MAX_BODY]);
        let mut newest = Uuid::new_v4();
        for _ in 0..40 {
            newest = Uuid::new_v4();
            store
                .insert(connection, context, newest, large.clone())
                .unwrap();
            assert!(store.bytes <= MAX_BYTES);
        }
        assert!(store.get(connection, newest).is_ok());
        assert_eq!(store.items.len(), store.order.len());
        assert_eq!(store.items.len(), MAX_BYTES / large.bytes());
        assert_eq!(store.evictions as usize + store.items.len(), 40);
    }
}
