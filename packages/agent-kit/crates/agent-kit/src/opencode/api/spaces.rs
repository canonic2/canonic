//! Synchronize client-selected `OpenCode` key spaces with explicit HTTP and
//! event transports. Scope a replica to one server, project and account.
use super::{Api, Error, Request, Response, events::Event};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MAX_REVISION: u64 = 9_007_199_254_740_991;

mod operations;
mod sync;
pub use operations::{Subscription, Transaction};
pub use sync::Sync;

/// Clear local state before a reviewed server-wide restore. Provide
/// every replica on this server and stop subscriptions and writes first.
/// Keep the replicas invalidated even if the subsequent server reset fails.
///
/// # Errors
/// Leaves the replicas unchanged if the host cannot invalidate saved state.
pub fn invalidate(
    replicas: &mut [Replica],
    invalidate_saved: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    invalidate_saved()?;
    for replica in replicas {
        replica.saved = None;
        replica.stream = None;
    }
    Ok(())
}

/// Rotate the server-wide revision epoch after restoring a backup. Quiesce
/// writers and subscriptions first. Pass all replicas on this server. The
/// application must also invalidate persisted and disconnected copies.
/// An ambiguous result leaves these replicas without a cursor. Keep writes
/// disabled until recovery is confirmed and start a fresh snapshot sync.
///
/// # Errors
/// Rejects an unavailable route, failed invalidation or unconfirmed reset.
#[cfg(feature = "relay")]
pub fn reset_after_restore(
    api: &Api<'_>,
    replicas: &mut [Replica],
    invalidate_saved: impl FnOnce() -> Result<(), Error>,
    send: impl FnOnce(Request) -> Result<Response, Error>,
) -> Result<(), Error> {
    let op = "experimental.space.reset";
    let request = super::checked::bind(api, op, "POST", &[], vec![], None)?;
    let contract = api.contract(op)?;
    contract.request(&request)?;
    invalidate(replicas, invalidate_saved)?;
    let response = send(request)?;
    contract.response(&response)?;
    if response.status != 204 || response.body.is_some() {
        return Err(Error::Response);
    }
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub space: String,
    pub epoch: String,
    pub revision: u64,
    pub cursor: String,
    pub entries: BTreeMap<String, String>,
}

/// A client-side view. The cursor advances only at the end of a sync.
/// Event-delivered changes can precede the next saved cursor.
#[derive(Clone)]
pub struct Replica {
    name: String,
    saved: Option<Checkpoint>,
    stream: Option<String>,
}

#[derive(PartialEq, Eq, Debug)]
pub enum Outcome {
    Applied,
    Unrelated,
    Resync,
}

#[derive(Deserialize)]
struct Entry {
    key: String,
    value: String,
}

#[derive(Deserialize)]
struct Page {
    space: String,
    epoch: String,
    revision: u64,
    entries: Vec<Entry>,
    cursor: String,
    next: Option<String>,
    #[serde(flatten)]
    content: Content,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Content {
    Delta { deleted: Vec<String> },
    Snapshot,
}

#[derive(Default)]
struct Progress {
    snapshot: Option<BTreeSet<String>>,
    next: Option<String>,
    used: BTreeSet<String>,
    finished: bool,
}

fn identifier(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn key(name: &str) -> bool {
    !name.is_empty() && name.encode_utf16().count() <= 1024
}

fn endpoint(api: &Api<'_>, action: &str, input: Value) -> Result<Request, Error> {
    let request = api.prepare(action, &[], Vec::new(), Some(input))?;
    if request.method != "POST" {
        return Err(Error::Catalog);
    }
    Ok(request)
}

impl Replica {
    /// # Errors
    /// Refuses invalid names and malformed host-held checkpoints.
    pub fn open(name: String, saved: Option<Checkpoint>) -> Result<Self, Error> {
        if !identifier(&name)
            || saved.as_ref().is_some_and(|s| {
                s.space != name || s.revision > MAX_REVISION || s.entries.keys().any(|k| !key(k))
            })
        {
            return Err(Error::Parameters);
        }
        Ok(Self {
            name,
            saved,
            stream: None,
        })
    }

    #[must_use]
    pub fn checkpoint(&self) -> Option<&Checkpoint> {
        self.saved.as_ref()
    }

    /// Match the active source before applying a revision. A gap invalidates
    /// the subscription. Reconcile with sync and subscribe again.
    ///
    /// # Errors
    /// Refuses malformed messages from the selected space.
    pub fn event(&mut self, stream: &str, event: &Event) -> Result<Outcome, Error> {
        let data = &event.raw()["data"];
        if self.stream.as_deref() != Some(stream) || data["space"] != self.name {
            return Ok(Outcome::Unrelated);
        }
        let update = match event.kind() {
            "experimental.space.resync" => {
                self.stream = None;
                return Ok(Outcome::Resync);
            }
            "experimental.space.updated" => true,
            "experimental.space.deleted" => false,
            _ => return Ok(Outcome::Unrelated),
        };
        // Do not accept subsequent events on a malformed stream.
        let binding = self.stream.take();
        let saved = self.saved.as_mut().ok_or(Error::Response)?;
        let revision = data["revision"]
            .as_u64()
            .filter(|n| *n <= MAX_REVISION)
            .ok_or(Error::Response)?;
        if revision <= saved.revision {
            self.stream = binding;
            return Ok(Outcome::Unrelated);
        }
        if revision != saved.revision + 1 {
            return Ok(Outcome::Resync);
        }
        let name = data["key"]
            .as_str()
            .filter(|s| key(s))
            .ok_or(Error::Response)?;
        if update {
            let value = data["value"].as_str().ok_or(Error::Response)?;
            saved.entries.insert(name.into(), value.into());
        } else {
            saved.entries.remove(name);
        }
        self.stream = binding;
        saved.revision = revision;
        Ok(Outcome::Applied)
    }
}

impl Progress {
    fn request(&mut self, replica: &Replica) -> Value {
        let mut result = json!({"space":replica.name});
        if let Some(cursor) = self
            .next
            .as_ref()
            .or_else(|| replica.saved.as_ref().map(|s| &s.cursor))
        {
            result["cursor"] = cursor.clone().into();
            self.used.insert(cursor.clone());
        }
        result
    }

    fn apply(&mut self, replica: &mut Replica, page: Page) -> Result<(), Error> {
        if page.space != replica.name
            || page.revision > MAX_REVISION
            || page.next.as_ref().is_some_and(|c| self.used.contains(c))
        {
            return Err(Error::Response);
        }
        if matches!(&page.content, Content::Delta { .. }) && replica.saved.is_none() {
            return Err(Error::Response);
        }
        let initial = replica.saved.get_or_insert_with(|| Checkpoint {
            space: replica.name.clone(),
            epoch: String::new(),
            revision: 0,
            cursor: String::new(),
            entries: BTreeMap::new(),
        });
        if page.epoch != initial.epoch {
            if matches!(&page.content, Content::Delta { .. }) {
                return Err(Error::Response);
            }
            self.snapshot = None;
        }
        match page.content {
            Content::Delta { deleted } => {
                self.finish_snapshot(initial);
                for name in deleted {
                    if !key(&name) {
                        return Err(Error::Response);
                    }
                    initial.entries.remove(&name);
                }
            }
            Content::Snapshot => {
                self.snapshot.get_or_insert_with(BTreeSet::new);
            }
        }
        for entry in page.entries {
            if !key(&entry.key) {
                return Err(Error::Response);
            }
            if let Some(seen) = &mut self.snapshot {
                seen.insert(entry.key.clone());
            }
            initial.entries.insert(entry.key, entry.value);
        }
        initial.revision = page.revision;
        initial.epoch = page.epoch;
        initial.cursor = page.cursor;
        self.next = page.next;
        if self.next.is_none() {
            self.finished = true;
            self.finish_snapshot(initial);
        }
        Ok(())
    }

    fn finish_snapshot(&mut self, saved: &mut Checkpoint) {
        if let Some(known) = self.snapshot.take() {
            saved.entries.retain(|k, _| known.contains(k));
        }
    }
}

fn check(replicas: &[Replica]) -> Result<(), Error> {
    let mut seen = BTreeSet::new();
    if !(1..=100).contains(&replicas.len()) || replicas.iter().any(|r| !seen.insert(&r.name)) {
        return Err(Error::Parameters);
    }
    Ok(())
}

/// Synchronize selected spaces, including any omitted when another space
/// exhausted the page limit. Snapshot pruning occurs only at the end of
/// that snapshot. Failed reads never replace earlier checkpoints.
///
/// # Errors
/// Rejects unbounded traversal, cursor cycles, malformed pages and
/// invalid epochs. Do not process new stream events until resubscribed.
pub fn sync(
    api: &Api<'_>,
    replicas: &mut [Replica],
    max_requests: usize,
    mut send: impl FnMut(Request) -> Result<Response, Error>,
) -> Result<(), Error> {
    let mut pending = Sync::begin(replicas, max_requests)?;
    loop {
        let request = endpoint(api, "experimental.space.sync", pending.input.take())?;
        let Some(next) = pending.accept(send(request)?.json()?)? else {
            return Ok(());
        };
        pending = next;
    }
}

/// Choose whether to attach to a connection or stop following its spaces.
#[derive(Clone, Copy)]
pub enum Follow {
    Subscribe,
    Unsubscribe,
}

impl Follow {
    /// Change the subscription for all listed spaces on this connection.
    /// Buffer incoming events until acknowledged.
    ///
    /// # Errors
    /// Refuses missing cursors, invalid stream IDs and unconfirmed changes.
    pub fn send(
        self,
        api: &Api<'_>,
        replicas: &mut [Replica],
        stream: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let mut plan = self.begin(replicas, stream)?;
        let (action, _) = plan.operation();
        let request = endpoint(api, action, plan.input.take())?;
        let response = send(request)?;
        if response.status != 204 || response.body.is_some() {
            return Err(Error::Response);
        }
        plan.confirm();
        Ok(())
    }
}

/// A null value deletes a key. Changes are applied in the supplied order.
#[derive(Serialize)]
pub struct Change<'a> {
    pub space: &'a str,
    pub key: &'a str,
    pub value: Option<&'a str>,
}

#[derive(Deserialize)]
pub struct Receipt {
    pub space: String,
    pub revision: u64,
    pub cursor: String,
}

/// Perform one transaction. A receipt alone cannot advance a local replica
/// because it may include interleaved changes from another writer.
///
/// # Errors
/// Rejects empty or excessive writes, invalid keys, and missing or mismatched
/// receipts. Never automatically retry a write without a response.
pub fn write(
    api: &Api<'_>,
    changes: &[Change<'_>],
    send: impl FnOnce(Request) -> Result<Response, Error>,
) -> Result<Vec<Receipt>, Error> {
    let mut write = Transaction::prepare(changes)?;
    let request = endpoint(api, "experimental.space.write", write.input.take())?;
    write.confirm(send(request)?.json()?)
}
