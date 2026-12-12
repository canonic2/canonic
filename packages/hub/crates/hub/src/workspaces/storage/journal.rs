//! Checksummed registry deltas. From format 16 each delta's digest covers its
//! predecessor and its own changes, and only the opening checkpoint carries a
//! digest of a complete registry, so appending and replaying cost what the
//! changes cost. Formats 8 through 15 checksum every reconstructed registry;
//! their replay validates each state since the opening checkpoint.

use super::{
    Deserialize, Entry, Error, Registry, Result, Serialize, VERSION, decode, encode, validate_after,
};
#[cfg(test)]
#[cfg(unix)]
use crate::workspaces::model::Records;
use serde_json::Value;
use std::collections::BTreeMap;

/// The first format whose deltas are checksummed by their changes.
pub(super) const DELTA_CHAIN: u32 = 16;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    version: u32,
    root_id: String,
    previous: String,
    sequence: u64,
    digest: String,
    /// The digest of the complete registry a format 16 checkpoint holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state_digest: Option<String>,
    changes: Vec<Change>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Set { path: Vec<String>, value: Value },
    Remove { path: Vec<String> },
}

fn value<T: Serialize>(state: &T) -> Result<Value> {
    serde_json::to_value(state)
        .map_err(|_| Error::new("state_encoding", "registry cannot be encoded"))
}

#[cfg(test)]
#[cfg(unix)]
fn encode_delta(entry: &Entry, changes: Vec<Change>) -> Result<Vec<u8>> {
    encode(&Delta {
        version: entry.version,
        root_id: entry.root_id.clone(),
        previous: entry.previous.clone(),
        sequence: entry.state.sequence,
        digest: entry.digest.clone(),
        state_digest: None,
        changes,
    })
}

/// The digest of a format 16 delta: its predecessor and its own changes.
fn chain_digest(root: &str, previous: &str, sequence: u64, changes: &[Change]) -> Result<String> {
    Ok(crate::interface::hash::digest(&encode(&(
        DELTA_CHAIN,
        root,
        previous,
        sequence,
        changes,
    ))?))
}

/// The digest a format 16 checkpoint records: the complete registry it holds,
/// bound to its root, predecessor and its own chain digest.
fn state_digest(root: &str, previous: &str, digest: &str, state: &Registry) -> Result<String> {
    Ok(crate::interface::hash::digest(&encode(&(
        DELTA_CHAIN,
        root,
        previous,
        digest,
        state,
    ))?))
}

#[cfg(unix)]
pub(super) fn checkpoint(entry: &Entry) -> Result<Vec<u8>> {
    checkpoint_version(
        entry.version,
        &entry.root_id,
        &entry.previous,
        &entry.digest,
        &entry.state,
    )
}

/// A complete checkpoint of a committed entry. It keeps the entry's own
/// predecessor digest, so a compacted journal continues the same chain, and
/// records the digest of the registry it holds.
pub(super) fn checkpoint_of(
    root: &str,
    previous: &str,
    digest: &str,
    state: &Registry,
) -> Result<Vec<u8>> {
    checkpoint_version(VERSION, root, previous, digest, state)
}

/// A checkpoint in format `version`; only format 16 and later record the
/// registry's own digest, since earlier entries' digests already cover it.
fn checkpoint_version(
    version: u32,
    root: &str,
    previous: &str,
    digest: &str,
    state: &Registry,
) -> Result<Vec<u8>> {
    encode(&Delta {
        version,
        root_id: root.to_owned(),
        previous: previous.to_owned(),
        sequence: state.sequence,
        digest: digest.to_owned(),
        state_digest: (version >= DELTA_CHAIN)
            .then(|| state_digest(root, previous, digest, state))
            .transpose()?,
        changes: vec![Change::Set {
            path: Vec::new(),
            value: value(state)?,
        }],
    })
}

/// The changes of one commit, built record by record from what it touched.
#[derive(Default)]
pub(super) struct Changes(Vec<Change>);

/// Both complete sides of a keyed family, before and after a commit.
pub(super) type Sides<'a, T> = Option<(&'a BTreeMap<String, T>, &'a BTreeMap<String, T>)>;

impl Changes {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// A top-level field compared whole; `omit` is its serialization skip.
    pub(super) fn field<T: Serialize + PartialEq>(
        &mut self,
        path: &[&str],
        before: &T,
        after: &T,
        omit: fn(&T) -> bool,
    ) -> Result<()> {
        changed(path, before, after, omit, &mut self.0)
    }

    /// Touched records of one keyed family: `(key, before, after)`. A family
    /// that an empty map omits and that becomes or stops being empty is
    /// replaced whole from `whole`, which then holds both complete maps.
    pub(super) fn records<'a, T: Serialize + PartialEq + 'a, const JSON: bool>(
        &mut self,
        parent: &[&str],
        touched: impl IntoIterator<Item = (&'a str, Option<&'a T>, Option<&'a T>)>,
        whole: Sides<'_, T>,
        shared: impl Fn(&T, &T) -> bool,
    ) -> Result<()> {
        if let Some((before, after)) = whole {
            return changed(parent, before, after, BTreeMap::is_empty, &mut self.0);
        }
        let mut sets = Vec::new();
        for (key, before, after) in touched {
            if before.is_some() && after.is_none() {
                self.0.push(Change::Remove {
                    path: record_path(parent, key),
                });
            } else {
                sets.push((key, before, after));
            }
        }
        for (key, before, after) in sets {
            changed_record::<T, JSON>(parent, key, before, after, &shared, &mut self.0)?;
        }
        Ok(())
    }

    /// Replays these changes onto `previous` and requires `state` exactly;
    /// replay decodes into the typed registry, whose maps sort their keys,
    /// while object order inside free-form JSON must still match.
    #[cfg(debug_assertions)]
    pub(super) fn check(&self, previous: &Registry, state: &Registry) -> Result<()> {
        let mut replayed = value(previous)?;
        for change in &self.0 {
            apply(&mut replayed, change.clone())?;
        }
        debug_assert_eq!(
            encode(&decode_state(&replayed)?)?,
            encode(state)?,
            "a registry delta does not reproduce its committed state"
        );
        Ok(())
    }

    /// The journal line committing these changes at `sequence`, and its digest.
    pub(super) fn line(
        self,
        root: &str,
        previous_digest: &str,
        sequence: u64,
    ) -> Result<(String, Vec<u8>)> {
        crate::interface::trace::count("state.commit.changes", self.0.len() as u64);
        let digest = chain_digest(root, previous_digest, sequence, &self.0)?;
        let line = encode(&Delta {
            version: VERSION,
            root_id: root.to_owned(),
            previous: previous_digest.to_owned(),
            sequence,
            digest: digest.clone(),
            state_digest: None,
            changes: self.0,
        })?;
        Ok((digest, line))
    }
}

fn record_path(parent: &[&str], key: &str) -> Vec<String> {
    let mut path = owned(parent);
    path.push(key.to_owned());
    path
}

/// One record's change: removal, a new record, or the parts of a changed one.
fn changed_record<T: Serialize + PartialEq, const JSON: bool>(
    parent: &[&str],
    key: &str,
    before: Option<&T>,
    after: Option<&T>,
    shared: &impl Fn(&T, &T) -> bool,
    changes: &mut Vec<Change>,
) -> Result<()> {
    match (before, after) {
        (Some(_), None) => changes.push(Change::Remove {
            path: record_path(parent, key),
        }),
        (None, Some(after)) => changes.push(Change::Set {
            path: record_path(parent, key),
            value: value(after)?,
        }),
        (Some(before), Some(after)) => {
            if !(shared(before, after)
                || before == after && (!JSON || encode(before)? == encode(after)?))
            {
                diff(
                    &value(before)?,
                    &value(after)?,
                    &mut record_path(parent, key),
                    changes,
                );
            }
        }
        (None, None) => {}
    }
    Ok(())
}

/// A delta in `entry`'s own format carrying its digest, as formats before 16
/// were written; tests build historical journals with it.
#[cfg(test)]
#[cfg(unix)]
pub(super) fn delta(previous: &Registry, entry: &Entry) -> Result<Vec<u8>> {
    encode_delta(entry, changes(previous, &entry.state)?)
}

/// Every change between two complete registries, for tests that build
/// journals; commits build theirs from the records they touched.
#[cfg(test)]
#[cfg(unix)]
fn changes(previous: &Registry, state: &Registry) -> Result<Vec<Change>> {
    let mut changes = Vec::new();
    // Exhaustive destructuring keeps new registry fields in the delta contract.
    // Compare typed fields first: unchanged frozen plans need no JSON tree.
    let Registry {
        version,
        sequence,
        handover,
        root_registration_suppressed,
        projects,
        workspaces,
        operations,
        requests,
        planning,
        runs,
        executions,
        node_plans,
        controls,
        stop_sets,
        stop_finished,
        stop_acknowledgements,
        execution_hosts,
        closures,
        history,
        gateway_port,
    } = state;
    macro_rules! field {
        ($name:ident, $omit:expr) => {
            changed(
                &[stringify!($name)],
                &previous.$name,
                $name,
                $omit,
                &mut changes,
            )?;
        };
    }
    macro_rules! map {
        ($name:ident, $omit_empty:expr) => {
            map!($name, $omit_empty, false);
        };
        ($name:ident, $omit_empty:expr, $json:expr) => {
            map!($name, $omit_empty, $json, |_, _| false);
        };
        ($name:ident, $omit_empty:expr, $json:expr, $shared:expr) => {
            changed_map::<_, $json>(
                &[stringify!($name)],
                &previous.$name,
                $name,
                $omit_empty,
                &mut changes,
                $shared,
            )?;
        };
    }
    field!(version, |_| false);
    field!(sequence, |_| false);
    field!(handover, Option::is_none);
    field!(root_registration_suppressed, |value: &bool| !value);
    map!(projects, false);
    // These record families embed free-form JSON, whose typed equality ignores
    // object order. Byte comparisons keep that order in the checksum contract.
    map!(workspaces, false, true);
    map!(operations, false, true);
    map!(requests, false);
    map!(planning, true, true);
    map!(runs, true);
    changed_book(&previous.executions, executions, &mut changes)?;
    map!(node_plans, true, true, std::sync::Arc::ptr_eq);
    map!(controls, true, true);
    map!(stop_sets, true);
    map!(stop_finished, true);
    field!(stop_acknowledgements, std::collections::BTreeSet::is_empty);
    map!(execution_hosts, true);
    map!(closures, true, true);
    map!(history, true);
    field!(gateway_port, Option::is_none);
    Ok(changes)
}

/// Compare records before constructing JSON trees. Typed-only families use
/// typed equality; JSON-bearing families also compare their encoded bytes.
/// Preserve field omission semantics and emit only changed records.
#[cfg(test)]
#[cfg(unix)]
fn changed_map<T: Serialize + PartialEq, const JSON: bool>(
    parent: &[&str],
    before: &Records<T>,
    after: &Records<T>,
    omit_empty: bool,
    changes: &mut Vec<Change>,
    shared: impl Fn(&T, &T) -> bool,
) -> Result<()> {
    if !JSON && before == after {
        return Ok(());
    }
    if omit_empty && (before.is_empty() || after.is_empty()) {
        return changed(parent, before, after, Records::is_empty, changes);
    }
    for key in before.keys().filter(|key| !after.contains_key(*key)) {
        changes.push(Change::Remove {
            path: record_path(parent, key),
        });
    }
    for (key, after) in after {
        changed_record::<T, JSON>(parent, key, before.get(key), Some(after), &shared, changes)?;
    }
    Ok(())
}

/// Diff the execution book per record: retained executions and instances are
/// never encoded unless they changed. A book that appears or disappears keeps
/// the whole-field encoding, since the registry omits an empty book.
#[cfg(test)]
#[cfg(unix)]
fn changed_book(
    before: &crate::execution::graph::Book,
    after: &crate::execution::graph::Book,
    changes: &mut Vec<Change>,
) -> Result<()> {
    if before == after {
        return Ok(());
    }
    if before.is_empty() || after.is_empty() {
        return changed(
            &["executions"],
            before,
            after,
            crate::execution::graph::Book::is_empty,
            changes,
        );
    }
    // Exhaustive destructuring keeps new book fields in the delta contract.
    let crate::execution::graph::Book {
        executions,
        instances,
        draining_workspaces,
    } = after;
    changed_map::<_, false>(
        &["executions", "executions"],
        &before.executions,
        executions,
        false,
        changes,
        |_, _| false,
    )?;
    changed_map::<_, false>(
        &["executions", "instances"],
        &before.instances,
        instances,
        false,
        changes,
        |_, _| false,
    )?;
    changed(
        &["executions", "draining_workspaces"],
        &before.draining_workspaces,
        draining_workspaces,
        |_| false,
        changes,
    )
}

fn owned(path: &[&str]) -> Vec<String> {
    path.iter().map(|segment| (*segment).to_owned()).collect()
}

fn changed<T: Serialize + PartialEq>(
    path: &[&str],
    before: &T,
    after: &T,
    omit: fn(&T) -> bool,
    changes: &mut Vec<Change>,
) -> Result<()> {
    if before == after && encode(before)? == encode(after)? {
        return Ok(());
    }
    let mut path = owned(path);
    match (omit(before), omit(after)) {
        (false, false) => diff(&value(before)?, &value(after)?, &mut path, changes),
        (true, false) => changes.push(Change::Set {
            path,
            value: value(after)?,
        }),
        (false, true) => changes.push(Change::Remove { path }),
        (true, true) => {}
    }
    Ok(())
}

fn diff(before: &Value, after: &Value, path: &mut Vec<String>, changes: &mut Vec<Change>) {
    if let (Value::Object(before), Value::Object(after)) = (before, after) {
        // Keep the existing Remove wire semantics: preserve_order's remove
        // swaps in the last key. Predict that order rather than changing how
        // valid historical journals replay. New keys append afterward.
        let mut replayed_keys: Vec<_> = before.keys().collect();
        let mut removed = before
            .keys()
            .filter(|key| !after.contains_key(*key))
            .peekable();
        if removed.peek().is_some() {
            let mut positions: std::collections::HashMap<_, _> = replayed_keys
                .iter()
                .enumerate()
                .map(|(index, key)| (*key, index))
                .collect();
            for key in removed {
                let index = positions.remove(key).expect("key still present");
                replayed_keys.swap_remove(index);
                if let Some(moved) = replayed_keys.get(index) {
                    *positions.get_mut(moved).expect("moved key present") = index;
                }
            }
        }
        replayed_keys.extend(after.keys().filter(|key| !before.contains_key(*key)));
        if !replayed_keys.into_iter().eq(after.keys()) {
            changes.push(Change::Set {
                path: path.clone(),
                value: Value::Object(after.clone()),
            });
            return;
        }
        for key in before.keys().filter(|key| !after.contains_key(*key)) {
            path.push(key.clone());
            changes.push(Change::Remove { path: path.clone() });
            path.pop();
        }
        for (key, after) in after {
            path.push(key.clone());
            if let Some(before) = before.get(key) {
                diff(before, after, path, changes);
            } else {
                changes.push(Change::Set {
                    path: path.clone(),
                    value: after.clone(),
                });
            }
            path.pop();
        }
    } else if !ordered_equal(before, after) {
        changes.push(Change::Set {
            path: path.clone(),
            value: after.clone(),
        });
    }
}

/// JSON equality including object-key order, also inside array elements.
fn ordered_equal(before: &Value, after: &Value) -> bool {
    match (before, after) {
        (Value::Object(before), Value::Object(after)) => {
            before.len() == after.len()
                && before
                    .iter()
                    .zip(after)
                    .all(|((key, before), (other, after))| {
                        key == other && ordered_equal(before, after)
                    })
        }
        (Value::Array(before), Value::Array(after)) => {
            before.len() == after.len()
                && before
                    .iter()
                    .zip(after)
                    .all(|(before, after)| ordered_equal(before, after))
        }
        _ => before == after,
    }
}

fn apply(state: &mut Value, change: Change) -> Result<()> {
    let (path, value) = match change {
        Change::Set { path, value } => (path, Some(value)),
        Change::Remove { path } => (path, None),
    };
    if path.len() > 64 {
        return Err(Error::new(
            "corrupt_journal",
            "delta nesting exceeds its bound",
        ));
    }
    if path.is_empty() {
        *state =
            value.ok_or_else(|| Error::new("corrupt_journal", "cannot remove registry root"))?;
        return Ok(());
    }
    let mut parent = state;
    for key in &path[..path.len() - 1] {
        parent = parent
            .get_mut(key)
            .ok_or_else(|| Error::new("corrupt_journal", "delta parent is absent"))?;
    }
    let parent = parent
        .as_object_mut()
        .ok_or_else(|| Error::new("corrupt_journal", "delta parent is not a mapping"))?;
    let key = path.last().expect("nonempty path");
    match value {
        Some(value) => {
            parent.insert(key.clone(), value);
        }
        None if parent.remove(key).is_some() => {}
        None => return Err(Error::new("corrupt_journal", "removed delta key is absent")),
    }
    Ok(())
}

#[cfg(test)]
#[cfg(unix)]
pub(super) fn replay(root: &str, snapshot: &Entry, bytes: &[u8]) -> Result<Entry> {
    replay_version(root, &encode(snapshot)?, bytes, snapshot.version)
}

pub(super) struct Replay {
    pub(super) entry: Entry,
    /// Bytes of the journal's opening checkpoint.
    #[cfg_attr(
        not(unix),
        expect(
            dead_code,
            reason = "only the Unix writer compacts against the checkpoint"
        )
    )]
    pub(super) checkpoint_bytes: usize,
}

/// Replays the current format for the writer.
/// What replay needs of a format 16 snapshot: which journal entry it saved.
/// Its registry is never read: the journal's own checkpoint and deltas,
/// verified by their digests, are the state, so opening skips decoding it.
#[derive(Deserialize)]
struct Mark {
    version: u32,
    root_id: String,
    previous: String,
    digest: String,
    state: MarkState,
}

#[derive(Deserialize)]
struct MarkState {
    sequence: u64,
}

/// Replays the current format against the snapshot file's bytes.
#[cfg(unix)]
pub(super) fn replay_for_write(root: &str, snapshot: &[u8], bytes: &[u8]) -> Result<Replay> {
    let mark = {
        let _traced = crate::interface::trace::span("journal.snapshot_mark");
        decode(snapshot)?
    };
    replay_chain(root, &mark, bytes, VERSION)
}

/// Replays a journal written at state `version`. Formats before 16 recover
/// historical encodings in memory only; the writer converts them to the
/// current format in a new record set rather than rewriting them.
pub(super) fn replay_version(
    root: &str,
    snapshot: &[u8],
    bytes: &[u8],
    version: u32,
) -> Result<Entry> {
    if version >= DELTA_CHAIN {
        return Ok(replay_chain(root, &decode(snapshot)?, bytes, version)?.entry);
    }
    replay_records(root, &decode(snapshot)?, bytes, version)
}

fn decode_state(state: &Value) -> Result<Registry> {
    Registry::deserialize(state).map_err(|_| {
        Error::new(
            "corrupt_state",
            "invalid or unsupported private record; preserve files for inspection",
        )
    })
}

/// Replays a format 16 journal: one verified checkpoint, then deltas applied
/// to its JSON tree after checking each delta's chain digest. The registry is
/// decoded and validated once, at the end, and at the snapshot's own entry
/// when that is not the last. Its cost is one checkpoint plus the deltas.
fn corrupt(message: &'static str) -> Error {
    Error::new("corrupt_journal", message)
}

/// Verifies a format 16 opening checkpoint and returns its tree and registry.
/// The checkpoint's registry tree, once its digest and sequence match. The
/// digest is checked on the tree as parsed: with ordered objects it encodes
/// to the exact bytes the writer hashed, so the registry is decoded into its
/// typed form only once, after every delta is applied.
fn open_checkpoint(
    root: &str,
    (previous, digest, sequence): (&str, &str, u64),
    expected: Option<String>,
    changes: Vec<Change>,
) -> Result<Value> {
    let complete = || corrupt("journal must begin with a complete checkpoint");
    let expected = expected.ok_or_else(complete)?;
    let Ok([Change::Set { path, value }]) = <[Change; 1]>::try_from(changes) else {
        return Err(complete());
    };
    if !path.is_empty() {
        return Err(complete());
    }
    let _traced = crate::interface::trace::span("journal.state_digest");
    let hashed =
        crate::interface::hash::digest(&encode(&(DELTA_CHAIN, root, previous, digest, &value))?);
    if hashed != expected || value.get("sequence").and_then(Value::as_u64) != Some(sequence) {
        return Err(corrupt("checkpoint checksum differs"));
    }
    Ok(value)
}

fn replay_chain(root: &str, snapshot: &Mark, bytes: &[u8], version: u32) -> Result<Replay> {
    let _traced = crate::interface::trace::span("journal.replay");
    count_entries(bytes);
    if !bytes.ends_with(b"\n") {
        return Err(corrupt(
            "journal has an incomplete tail; preserve it for inspection",
        ));
    }
    let mut state = Value::Null;
    // Digest, predecessor and sequence of the last replayed entry.
    let mut last: Option<(String, String, u64)> = None;
    let mut snapshot_seen = false;
    let mut checkpoint_bytes = 0;
    for line in bytes
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|line| line.len() > 1)
    {
        let Delta {
            version: line_version,
            root_id,
            previous: recorded,
            sequence,
            digest,
            state_digest: expected,
            changes,
        } = {
            let _traced = crate::interface::trace::span("journal.parse");
            decode(&line[..line.len() - 1])?
        };
        if line_version != version || root_id != root {
            return Err(corrupt("delta chain, version or sequence differs"));
        }
        let previous = match last.take() {
            None => {
                state = open_checkpoint(root, (&recorded, &digest, sequence), expected, changes)?;
                checkpoint_bytes = line.len();
                recorded
            }
            Some((last_digest, _, last_sequence)) => {
                if recorded != last_digest
                    || last_sequence.checked_add(1) != Some(sequence)
                    || expected.is_some()
                    || chain_digest(root, &last_digest, sequence, &changes)? != digest
                {
                    return Err(corrupt("delta chain, version or sequence differs"));
                }
                for change in changes {
                    apply(&mut state, change)?;
                }
                last_digest
            }
        };
        // The snapshot saved this entry: the entry's digest covers its
        // predecessor and changes, so matching it identifies the entry.
        if sequence == snapshot.state.sequence {
            snapshot_seen = snapshot.version == version
                && snapshot.root_id == root_id
                && snapshot.previous == previous
                && snapshot.digest == digest;
        }
        last = Some((digest, previous, sequence));
    }
    let (digest, previous, sequence) = last.ok_or_else(|| corrupt("journal is empty"))?;
    if !snapshot_seen {
        return Err(Error::new(
            "corrupt_state",
            "snapshot is not a committed journal entry",
        ));
    }
    let reconstructed = {
        let _traced = crate::interface::trace::span("journal.decode_state");
        decode_state(&state)?
    };
    if reconstructed.version != version || reconstructed.sequence != sequence {
        return Err(corrupt("reconstructed registry checksum differs"));
    }
    {
        let _traced = crate::interface::trace::span("registry.validate");
        validate_after(&reconstructed, None)?;
    }
    crate::interface::trace::count("journal.registry_bytes", checkpoint_bytes as u64);
    crate::interface::trace::count("journal.bytes", bytes.len() as u64);
    Ok(Replay {
        entry: Entry {
            version,
            root_id: root.into(),
            previous,
            state: reconstructed,
            digest,
        },
        checkpoint_bytes,
    })
}

/// Counts journal lines for `HUB_TRACE`, only while tracing is on.
fn count_entries(bytes: &[u8]) {
    if crate::interface::trace::enabled() {
        crate::interface::trace::count(
            "journal.entries",
            memchr::memchr_iter(b'\n', bytes).count() as u64,
        );
    }
}

fn replay_records(root: &str, snapshot: &Entry, bytes: &[u8], version: u32) -> Result<Entry> {
    let _traced = crate::interface::trace::span("journal.replay");
    count_entries(bytes);
    if !bytes.ends_with(b"\n") {
        return Err(Error::new(
            "corrupt_journal",
            "journal has an incomplete tail; preserve it for inspection",
        ));
    }
    let mut last: Option<Entry> = None;
    let mut state = Value::Null;
    let mut snapshot_seen = false;
    let mut snapshot_json = None;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let raw = &line[..line.len() - 1];
        if raw.is_empty() {
            continue;
        }
        let delta: Delta = decode(raw)?;
        verify_delta(&delta, root, version, last.as_ref())?;
        // The opening checkpoint names its own predecessor: empty for a new
        // profile, the last compacted entry's digest after compaction.
        let previous = last
            .as_ref()
            .map_or_else(|| delta.previous.clone(), |entry| entry.digest.clone());
        let previous = previous.as_str();
        for change in delta.changes {
            apply(&mut state, change)?;
        }
        let reconstructed = reconstruct(
            &mut state,
            snapshot,
            &mut snapshot_json,
            version,
            root,
            previous,
            &delta.digest,
        )?;
        if reconstructed.version != version || reconstructed.sequence != delta.sequence {
            return Err(Error::new(
                "corrupt_journal",
                "reconstructed registry checksum differs",
            ));
        }
        {
            let _traced = crate::interface::trace::span("registry.validate");
            validate_after(&reconstructed, last.as_ref().map(|entry| &entry.state))?;
        }
        let entry = Entry {
            version,
            root_id: root.into(),
            previous: previous.into(),
            state: reconstructed,
            digest: delta.digest,
        };
        // Sequence numbers are unique in the verified chain. Only its matching
        // entry can equal the snapshot; do not serialize it for every delta.
        if entry.state.sequence == snapshot.state.sequence {
            snapshot_seen = encode(snapshot)? == encode(&entry)?;
        }
        last = Some(entry);
    }
    if !snapshot_seen {
        return Err(Error::new(
            "corrupt_state",
            "snapshot is not a committed journal entry",
        ));
    }
    last.ok_or_else(|| Error::new("corrupt_journal", "journal is empty"))
}

fn verify_delta(delta: &Delta, root: &str, version: u32, last: Option<&Entry>) -> Result<()> {
    if delta.version != version
        || delta.root_id != root
        || last.is_some_and(|entry| {
            delta.previous != entry.digest
                || entry.state.sequence.checked_add(1) != Some(delta.sequence)
        })
    {
        return Err(Error::new(
            "corrupt_journal",
            "delta chain, version or sequence differs",
        ));
    }
    if last.is_none()
        && !matches!(delta.changes.as_slice(), [Change::Set { path, .. }] if path.is_empty())
    {
        return Err(Error::new(
            "corrupt_journal",
            "journal must begin with a complete checkpoint",
        ));
    }
    Ok(())
}

fn reconstruct(
    state: &mut Value,
    snapshot: &Entry,
    snapshot_json: &mut Option<Value>,
    version: u32,
    root: &str,
    previous: &str,
    expected: &str,
) -> Result<Registry> {
    let decode = decode_state;
    let verified = |state: &Registry| {
        Ok::<_, Error>(super::digest_version(version, root, previous, state)? == expected)
    };
    let mut reconstructed = decode(state)?;
    if verified(&reconstructed)? {
        return Ok(reconstructed);
    }
    let original = state.clone();
    // Older deltas could lose object ordering while preserving every value.
    // The snapshot supplies ordering only, never replacement values. Each
    // original checksum and snapshot membership still have to verify.
    let witness = match snapshot_json {
        Some(witness) => witness,
        None => snapshot_json.insert(value(&snapshot.state)?),
    };
    restore_order(state, witness);
    reconstructed = decode(state)?;
    if verified(&reconstructed)? {
        return Ok(reconstructed);
    }
    // One entry may need snapshot order for one opaque object and sorted
    // Gate-report keys for another. Keep both corrections when they verify.
    sort_gate_reports(&mut reconstructed);
    if verified(&reconstructed)? {
        *state = value(&reconstructed)?;
        return Ok(reconstructed);
    }
    // Historical Gate public reports were encoded with sorted object keys.
    // Try that representation even when later cleanup removed the snapshot's
    // receipt. Values never change, and the original digest must still match.
    *state = original;
    reconstructed = decode(state)?;
    sort_gate_reports(&mut reconstructed);
    if verified(&reconstructed)? {
        *state = value(&reconstructed)?;
        return Ok(reconstructed);
    }
    Err(Error::new(
        "corrupt_journal",
        "reconstructed registry checksum differs",
    ))
}

fn sort_gate_reports(state: &mut Registry) {
    state.workspaces.for_each_mut(|workspace| {
        if let Some(receipt) = &mut workspace.gate_receipt {
            receipt.report.sort_all_objects();
        }
    });
}

/// Copy ordering only where the witness has the exact same object keys.
/// Array positions are not stable record identities, so do not borrow their
/// ordering from a later snapshot.
fn restore_order(state: &mut Value, witness: &Value) {
    let (Value::Object(state), Value::Object(witness)) = (state, witness) else {
        return;
    };
    for (key, value) in state.iter_mut() {
        if let Some(witness) = witness.get(key) {
            restore_order(value, witness);
        }
    }
    if state.len() == witness.len() && state.keys().all(|key| witness.contains_key(key)) {
        let mut reordered = serde_json::Map::with_capacity(state.len());
        for key in witness.keys() {
            reordered.insert(key.clone(), state.shift_remove(key).expect("same keys"));
        }
        *state = reordered;
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::super::digest_version;
    use super::*;
    use crate::workspaces::model::{Binding, Identity};
    use std::path::PathBuf;

    /// The last format whose digests cover each complete registry; its
    /// recovery of historical encodings is exercised through entries in it.
    const LEGACY: u32 = DELTA_CHAIN - 1;

    fn entry(root: &str, previous: &str, mut state: Registry) -> Entry {
        state.version = LEGACY;
        Entry {
            version: LEGACY,
            root_id: root.into(),
            previous: previous.into(),
            digest: digest_version(LEGACY, root, previous, &state).unwrap(),
            state,
        }
    }

    fn registered_state() -> (Registry, String) {
        use crate::workspaces::{engine::Engine, model::id, storage::Store};
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&checkout).unwrap();
        let root = temp.path().join("state");
        let engine = Engine::open(&root).unwrap();
        let operation = engine
            .reserve("acme".into(), &project, &checkout, &id().unwrap())
            .unwrap()
            .0;
        drop(engine);
        (Store::snapshot(&root).unwrap(), operation.id)
    }

    #[test]
    fn delta_chain_replay_rejects_tampering_and_accepts_a_compacting_snapshot() {
        use super::super::{Store, portability};
        use crate::workspaces::project;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        let mut store = Store::open(&root).unwrap();
        for port in 4317..4321 {
            let mut state = store.state.clone();
            state.gateway_port = Some(port);
            store.commit(state).unwrap();
        }
        let snapshot = std::fs::read(&store.registry_path).unwrap();
        let journal = std::fs::read(&store.journal_path).unwrap();
        let replayed = replay_for_write(&store.root_id, &snapshot, &journal).unwrap();
        assert_eq!(replayed.entry.digest, store.digest);
        assert_eq!(replayed.entry.state.gateway_port, Some(4320));
        let refused = |bytes: &[u8]| {
            replay_for_write(&store.root_id, &snapshot, bytes)
                .err()
                .unwrap()
                .code
        };
        let text = String::from_utf8(journal.clone()).unwrap();
        assert_eq!(
            refused(text.replace("4319", "4329").as_bytes()),
            "corrupt_journal"
        );
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        assert_eq!(
            refused(&[lines[0], lines[2]].concat().into_bytes()),
            "corrupt_journal"
        );
        let mut checkpoint: Value = serde_json::from_str(lines[0]).unwrap();
        checkpoint["changes"][0]["value"]["root_registration_suppressed"] = true.into();
        let mut tampered = encode(&checkpoint).unwrap();
        tampered.push(b'\n');
        tampered.extend(lines[1..].concat().into_bytes());
        assert_eq!(refused(&tampered), "corrupt_journal");
        // Compaction saves the snapshot of the last entry before replacing
        // the journal; that snapshot is accepted with the old journal.
        let last = Entry {
            version: VERSION,
            root_id: store.root_id.clone(),
            previous: store.previous.clone(),
            digest: store.digest.clone(),
            state: portability::stored(project::root_of(&store.root), store.state.clone()),
        };
        let ahead = replay_for_write(&store.root_id, &encode(&last).unwrap(), &journal).unwrap();
        assert_eq!(ahead.entry.digest, store.digest);
        let mut forged = last;
        forged.digest = "different".into();
        assert_eq!(
            replay_for_write(&store.root_id, &encode(&forged).unwrap(), &journal)
                .err()
                .unwrap()
                .code,
            "corrupt_state"
        );
    }

    #[test]
    fn commits_on_a_large_registry_append_only_their_changes_across_restart() {
        use super::super::{Store, previous_segment};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        let mut store = Store::open(&root).unwrap();
        let (mut state, operation) = registered_state();
        let large = 11 * 1024 * 1024;
        state
            .operations
            .get_mut(&operation)
            .unwrap()
            .failure_context
            .insert("report".into(), Value::String("x".repeat(large)));
        store.commit(state).unwrap();
        // The large delta outgrew its small checkpoint, so the commit that
        // appended it compacts the journal into one new checkpoint.
        assert!(previous_segment(&store.journal_path).exists());
        let journal = std::fs::read(&store.journal_path).unwrap();
        assert_eq!(memchr::memchr_iter(b'\n', &journal).count(), 1);
        let mut state = store.state.clone();
        state.gateway_port = Some(4317);
        store.commit(state).unwrap();
        let journal = std::fs::read(&store.journal_path).unwrap();
        assert_eq!(memchr::memchr_iter(b'\n', &journal).count(), 2);
        let snapshot = std::fs::read(&store.registry_path).unwrap();
        drop(store);

        // Small commits after a restart append their changes only and leave
        // the large snapshot and checkpoint untouched.
        let mut store = Store::open(&root).unwrap();
        for port in 4318..4326 {
            let before = std::fs::metadata(&store.journal_path).unwrap().len();
            let mut state = store.state.clone();
            state.gateway_port = Some(port);
            store.commit(state).unwrap();
            let appended = std::fs::metadata(&store.journal_path).unwrap().len() - before;
            assert!(appended < 1024, "commit appended {appended} bytes");
        }
        assert_eq!(std::fs::read(&store.registry_path).unwrap(), snapshot);
        let journal = std::fs::read(&store.journal_path).unwrap();
        assert_eq!(memchr::memchr_iter(b'\n', &journal).count(), 10);
        drop(store);
        assert_eq!(Store::snapshot(&root).unwrap().gateway_port, Some(4325));
    }

    #[test]
    fn registry_deltas_preserve_order_only_changes_in_objects_and_arrays() {
        let (state, operation) = registered_state();
        for array in [false, true] {
            for other_change in [false, true] {
                let mut state = state.clone();
                let wrap = |object| {
                    if array {
                        Value::Array(vec![object])
                    } else {
                        object
                    }
                };
                state
                    .operations
                    .get_mut(&operation)
                    .unwrap()
                    .failure_context
                    .insert("report".into(), wrap(serde_json::json!({"a":1,"b":2})));
                let first = entry("root", "", state);
                let mut state = first.state.clone();
                state.sequence += 1;
                let record = state.operations.get_mut(&operation).unwrap();
                record
                    .failure_context
                    .insert("report".into(), wrap(serde_json::json!({"b":2,"a":1})));
                if other_change {
                    record.message = Some("changed".into());
                }
                let next = entry("root", &first.digest, state);
                let mut bytes = checkpoint(&first).unwrap();
                bytes.push(b'\n');
                bytes.extend(delta(&first.state, &next).unwrap());
                bytes.push(b'\n');
                // The previous snapshot cannot rescue the new ordering.
                assert_eq!(replay("root", &first, &bytes).unwrap().digest, next.digest);
            }
        }
    }

    #[test]
    fn scalar_delta_comparison_preserves_order_only_json_changes() {
        for (before, after) in [
            (
                serde_json::json!({"a":1,"b":2}),
                serde_json::json!({"b":2,"a":1}),
            ),
            (
                serde_json::json!([{"a":1,"b":2}]),
                serde_json::json!([{"b":2,"a":1}]),
            ),
        ] {
            let mut changes = Vec::new();
            changed(&["report"], &before, &after, |_| false, &mut changes).unwrap();
            let mut reconstructed = serde_json::json!({"report":before});
            for change in changes {
                apply(&mut reconstructed, change).unwrap();
            }
            assert_eq!(
                encode(&reconstructed["report"]).unwrap(),
                encode(&after).unwrap()
            );
        }
    }

    #[test]
    fn earlier_typed_map_keys_replace_only_the_affected_nested_subtree() {
        let (mut state, operation) = registered_state();
        state
            .operations
            .get_mut(&operation)
            .unwrap()
            .failure_context
            .insert(
                "report".into(),
                serde_json::json!({"payload":"x".repeat(8192)}),
            );
        let first = entry("root", "", state);
        let mut state = first.state.clone();
        state.sequence += 1;
        state
            .operations
            .get_mut(&operation)
            .unwrap()
            .failure_context
            .insert("added".into(), Value::Bool(true));
        let next = entry("root", &first.digest, state);
        let encoded = delta(&first.state, &next).unwrap();
        let decoded: Delta = decode(&encoded).unwrap();
        let paths: Vec<_> = decoded
            .changes
            .iter()
            .map(|change| match change {
                Change::Set { path, .. } | Change::Remove { path } => path.clone(),
            })
            .collect();
        assert_eq!(
            paths,
            vec![
                vec!["sequence".to_owned()],
                vec!["operations".into(), operation, "failure_context".into()],
            ]
        );
        // The unchanged sibling is repeated, but not the entire registry or
        // even the enclosing operation. Keep that accepted cost explicit.
        assert!((8192..10_000).contains(&encoded.len()));
        let mut bytes = checkpoint(&first).unwrap();
        bytes.push(b'\n');
        bytes.extend(encoded);
        bytes.push(b'\n');
        assert_eq!(replay("root", &first, &bytes).unwrap().digest, next.digest);
    }

    #[test]
    fn deltas_preserve_object_order_when_keys_are_inserted_or_reordered() {
        for (before, after) in [
            (
                serde_json::json!({"branch":"feature", "source":"/acme"}),
                serde_json::json!({"branch":"feature", "removed":true, "source":"/acme"}),
            ),
            (
                serde_json::json!({"outer":{"a":1,"b":2}}),
                serde_json::json!({"outer":{"b":2,"a":1}}),
            ),
            (
                serde_json::json!({"a":0,"b":1,"c":2}),
                serde_json::json!({"b":1,"c":2}),
            ),
            (
                serde_json::json!({"a":0,"b":1,"c":2}),
                serde_json::json!({"c":2,"b":1}),
            ),
        ] {
            let mut changes = Vec::new();
            diff(&before, &after, &mut Vec::new(), &mut changes);
            let mut reconstructed = before;
            for change in changes {
                apply(&mut reconstructed, change).unwrap();
            }
            assert_eq!(encode(&reconstructed).unwrap(), encode(&after).unwrap());
        }
    }

    #[test]
    fn historical_remove_records_keep_their_original_object_order() {
        let change: Change = decode(br#"{"action":"remove","path":["report","a"]}"#).unwrap();
        let mut state = serde_json::json!({"report":{"a":0,"b":1,"c":2}});
        apply(&mut state, change).unwrap();
        assert_eq!(encode(&state).unwrap(), br#"{"report":{"c":2,"b":1}}"#);
    }

    fn legacy_order_loss() -> (Entry, Entry, Vec<u8>, String) {
        let (mut state, operation) = registered_state();
        state
            .operations
            .get_mut(&operation)
            .unwrap()
            .failure_context
            .insert(
                "report".into(),
                serde_json::json!({"branch":"feature","source":"/acme"}),
            );
        let first = entry("root", "", state);
        let mut state = first.state.clone();
        state.sequence += 1;
        state
            .operations
            .get_mut(&operation)
            .unwrap()
            .failure_context
            .insert(
                "report".into(),
                serde_json::json!({"branch":"feature","removed":true,"source":"/acme"}),
            );
        let next = entry("root", &first.digest, state);
        // The old recursive writer appended the new key instead of retaining
        // the order covered by the original commit's digest.
        let legacy = vec![
            Change::Set {
                path: vec!["sequence".into()],
                value: serde_json::json!(next.state.sequence),
            },
            Change::Set {
                path: vec![
                    "operations".into(),
                    operation.clone(),
                    "failure_context".into(),
                    "report".into(),
                    "removed".into(),
                ],
                value: Value::Bool(true),
            },
        ];
        let mut bytes = checkpoint(&first).unwrap();
        bytes.push(b'\n');
        bytes.extend(encode_delta(&next, legacy).unwrap());
        bytes.push(b'\n');
        (first, next, bytes, operation)
    }

    #[test]
    fn legacy_inspection_recovers_large_opaque_order_and_refuses_damage() {
        let (mut first, mut next, _, operation) = legacy_order_loss();
        for entry in [&mut first, &mut next] {
            entry
                .state
                .operations
                .get_mut(&operation)
                .unwrap()
                .failure_context
                .get_mut("report")
                .unwrap()["payload"] = Value::String("x".repeat(8192));
        }
        let first = entry("root", "", first.state);
        let next = entry("root", &first.digest, next.state);
        let mut original = checkpoint(&first).unwrap();
        original.push(b'\n');
        original.extend(
            encode_delta(
                &next,
                vec![
                    Change::Set {
                        path: vec!["sequence".into()],
                        value: serde_json::json!(next.state.sequence),
                    },
                    Change::Set {
                        path: vec![
                            "operations".into(),
                            operation,
                            "failure_context".into(),
                            "report".into(),
                            "removed".into(),
                        ],
                        value: Value::Bool(true),
                    },
                ],
            )
            .unwrap(),
        );
        original.push(b'\n');
        assert_eq!(
            encode(&replay_version("root", &encode(&next).unwrap(), &original, LEGACY).unwrap())
                .unwrap(),
            encode(&next).unwrap()
        );
        let damaged = String::from_utf8(original)
            .unwrap()
            .replace("\"value\":true", "\"value\":false");
        assert_eq!(
            replay("root", &next, damaged.as_bytes()).unwrap_err().code,
            "corrupt_journal"
        );
    }

    /// Marks the selected record pair as format [`LEGACY`], as the build that
    /// wrote it did.
    fn mark_legacy(root: &std::path::Path) {
        let marker = root.join("format.json");
        let mut format: Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
        format["version"] = LEGACY.into();
        super::super::atomic(&marker, &encode(&format).unwrap()).unwrap();
    }

    struct LegacyStore {
        _directory: tempfile::TempDir,
        root: PathBuf,
        workspace: String,
        journal_path: PathBuf,
        registry_path: PathBuf,
        legacy: Vec<u8>,
    }

    fn legacy_store() -> LegacyStore {
        use crate::workspaces::{
            engine::Engine,
            model::id,
            storage::{self, Store},
        };
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        let project = temp.path().join("project");
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&checkout).unwrap();
        let engine = Engine::open(&root).unwrap();
        let operation = engine
            .reserve("acme".into(), &project, &checkout, &id().unwrap())
            .unwrap()
            .0;
        engine
            .work(&operation.id, &operation.generation_id, false)
            .unwrap();
        drop(engine);
        let store = Store::open(&root).unwrap();
        // Records are journaled in their stored form, siblings as `../name`.
        let mut first = super::super::portability::stored(&store.root, store.state.clone());
        first
            .operations
            .get_mut(&operation.id)
            .unwrap()
            .failure_context
            .insert(
                "report".into(),
                serde_json::json!({"branch":"feature","source":"/acme"}),
            );
        let first = entry(&store.root_id, "", first);
        let mut next = first.state.clone();
        next.sequence += 1;
        next.operations
            .get_mut(&operation.id)
            .unwrap()
            .failure_context
            .insert(
                "report".into(),
                serde_json::json!({"branch":"feature","removed":true,"source":"/acme"}),
            );
        let next = entry(&store.root_id, &first.digest, next);
        let mut legacy = checkpoint(&first).unwrap();
        legacy.push(b'\n');
        legacy.extend(
            encode_delta(
                &next,
                vec![
                    Change::Set {
                        path: vec!["sequence".into()],
                        value: serde_json::json!(next.state.sequence),
                    },
                    Change::Set {
                        path: vec![
                            "operations".into(),
                            operation.id.clone(),
                            "failure_context".into(),
                            "report".into(),
                            "removed".into(),
                        ],
                        value: Value::Bool(true),
                    },
                ],
            )
            .unwrap(),
        );
        legacy.push(b'\n');
        storage::atomic(&store.registry_path, &encode(&next).unwrap()).unwrap();
        storage::atomic(&store.journal_path, &legacy).unwrap();
        let journal_path = store.journal_path.clone();
        let registry_path = store.registry_path.clone();
        drop(store);
        mark_legacy(&root);
        LegacyStore {
            _directory: temp,
            root,
            workspace: operation.workspace_id,
            journal_path,
            registry_path,
            legacy,
        }
    }

    #[test]
    fn a_recovered_legacy_journal_converts_and_survives_remove_forget_restart_and_compaction() {
        use crate::workspaces::{
            engine::Engine,
            model::id,
            storage::{self, Store},
        };
        use std::{
            sync::Arc,
            time::{Duration, Instant},
        };
        let LegacyStore {
            _directory,
            root,
            workspace,
            journal_path,
            registry_path,
            legacy,
        } = legacy_store();
        let snapshot_bytes = std::fs::read(&registry_path).unwrap();
        Store::snapshot(&root).unwrap();
        assert_eq!(std::fs::read(&journal_path).unwrap(), legacy);
        let engine = Arc::new(Engine::open(&root).unwrap());
        // The writer converts the recovered state into a new record set and
        // leaves the original pair as it was.
        let format = storage::format_at(&root).unwrap();
        assert_eq!(format.version, VERSION);
        assert_ne!(
            storage::state_path(&root, format.files().unwrap().1).unwrap(),
            journal_path
        );
        assert_eq!(std::fs::read(&journal_path).unwrap(), legacy);
        assert_eq!(std::fs::read(&registry_path).unwrap(), snapshot_bytes);
        let removed = engine
            .remove_workspace(&workspace, false, false, None, &id().unwrap())
            .unwrap();
        let removal = removed["operation"]["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let result = engine
                .dispatch(crate::workspaces::model::Action::Operation {
                    operation: removal.into(),
                })
                .unwrap();
            if result["operation"]["phase"] == "succeeded" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "removal did not finish: {result}"
            );
            std::thread::yield_now();
        }
        Store::snapshot(&root).unwrap();
        assert_eq!(
            engine.forget_workspace(&workspace).unwrap()["forgotten"],
            true
        );
        while Arc::strong_count(&engine) > 1 {
            assert!(Instant::now() < deadline, "cleanup worker did not stop");
            std::thread::yield_now();
        }
        drop(engine);
        assert!(
            !Store::snapshot(&root)
                .unwrap()
                .workspaces
                .contains_key(&workspace)
        );
        let mut reopened = Store::open(&root).unwrap();
        let mut state = reopened.state.clone();
        state.gateway_port = Some(4317);
        reopened.commit(state).unwrap();
        reopened.compact();
        drop(reopened);
        assert_eq!(Store::snapshot(&root).unwrap().gateway_port, Some(4317));
        drop(Store::open(&root).unwrap());
    }

    #[test]
    fn legacy_conversion_stages_a_writable_record_set_and_preserves_source() {
        use crate::workspaces::storage;
        use crate::workspaces::storage::Store;
        let fixture = legacy_store();
        let snapshot = std::fs::read(&fixture.registry_path).unwrap();
        let root = storage::prepare(&fixture.root).unwrap();
        let mut store = Store::open(&root).unwrap();
        assert_eq!(store.entries, 1);
        assert_ne!(store.journal_path, fixture.journal_path);
        assert_eq!(
            std::fs::read(&fixture.journal_path).unwrap(),
            fixture.legacy
        );
        assert!(!storage::previous_segment(&fixture.journal_path).exists());
        assert_eq!(std::fs::read(&fixture.registry_path).unwrap(), snapshot);
        let mut state = store.state.clone();
        state.gateway_port = Some(4317);
        store.commit(state).unwrap();
        drop(store);
        assert_eq!(Store::snapshot(&root).unwrap().gateway_port, Some(4317));
        drop(Store::open(&root).unwrap());
        // Repeated conversion alternates bounded slots, including an
        // interrupted first owner publication in the inactive slot.
        for attempt in 0..3 {
            let format = storage::format_at(&root).unwrap();
            let (registry, journal) = format.files().unwrap();
            storage::atomic(&storage::state_path(&root, registry).unwrap(), &snapshot).unwrap();
            storage::atomic(
                &storage::state_path(&root, journal).unwrap(),
                &fixture.legacy,
            )
            .unwrap();
            mark_legacy(&root);
            if attempt == 0 {
                let second = crate::interface::hash::digest(
                    format!("{}:automatic-checkpoint:1", format.root_id).as_bytes(),
                )[..32]
                    .to_owned();
                let folder = root.join("state-sets").join(second);
                storage::directory(&folder).unwrap();
                storage::atomic(&folder.join("owner.json"), b"partial owner").unwrap();
                std::fs::rename(
                    folder.join("owner.json"),
                    folder.join("owner.00000000000000000000000000000001.pending"),
                )
                .unwrap();
            }
            let store = Store::open(&root).unwrap();
            assert_eq!(store.state.version, VERSION);
            drop(store);
        }
        assert_eq!(
            std::fs::read_dir(root.join("state-sets")).unwrap().count(),
            2
        );
    }

    #[test]
    fn legacy_object_order_loss_recovers_only_with_all_original_checksums() {
        let (first, next, mut bytes, _) = legacy_order_loss();
        let mut current = checkpoint(&first).unwrap();
        current.push(b'\n');
        current.extend(delta(&first.state, &next).unwrap());
        current.push(b'\n');
        // New deltas need no later ordering witness after a crash.
        assert_eq!(
            replay("root", &first, &current).unwrap().digest,
            next.digest
        );
        let recovered = replay("root", &next, &bytes).unwrap();
        assert_eq!(encode(&recovered).unwrap(), encode(&next).unwrap());
        let mut latest = recovered.state.clone();
        latest.sequence += 1;
        latest.gateway_port = Some(4317);
        let latest = entry("root", &next.digest, latest);
        bytes.extend(delta(&next.state, &latest).unwrap());
        bytes.push(b'\n');
        assert_eq!(
            replay("root", &latest, &bytes).unwrap().digest,
            latest.digest
        );
        // A valid later snapshot never supplies missing or altered values.
        let damaged = String::from_utf8(bytes.clone())
            .unwrap()
            .replace("\"value\":true", "\"value\":false");
        assert_eq!(
            replay("root", &latest, damaged.as_bytes())
                .unwrap_err()
                .code,
            "corrupt_journal"
        );
        // No ordering witness: preserve the journal instead of guessing.
        assert_eq!(
            replay("root", &first, &bytes).unwrap_err().code,
            "corrupt_journal"
        );
        let mut forged = latest;
        forged.digest = "different".into();
        assert_eq!(
            replay("root", &forged, &bytes).unwrap_err().code,
            "corrupt_state"
        );
    }

    #[test]
    fn legacy_order_recovery_refuses_changed_snapshot_key_sets() {
        let (_, latest, bytes, operation) = legacy_order_loss();
        for remove in [false, true] {
            let mut changed = latest.state.clone();
            changed.sequence += 1;
            let report = changed
                .operations
                .get_mut(&operation)
                .unwrap()
                .failure_context
                .get_mut("report")
                .unwrap();
            if remove {
                report.as_object_mut().unwrap().shift_remove("source");
            } else {
                report["later"] = Value::Bool(true);
            }
            let changed = entry("root", &latest.digest, changed);
            let mut advanced = bytes.clone();
            advanced.extend(delta(&latest.state, &changed).unwrap());
            advanced.push(b'\n');
            assert_eq!(
                replay("root", &changed, &advanced).unwrap_err().code,
                "corrupt_journal"
            );
        }
    }

    fn gate_state(mut state: Registry, operation: &str, report: &Value) -> Registry {
        let operation = state.operations.get_mut(operation).unwrap();
        operation.failure_context.clear();
        let arguments = operation.arguments.as_mut().unwrap();
        let source = arguments.project.clone();
        let location = arguments.checkout.clone();
        arguments.git = None;
        arguments.gate = Some(crate::checkout::gate::Intent {
            source: source.clone(),
            destination: location.path.clone(),
            parent: None,
            branch: Some("feature".into()),
            executable: PathBuf::from("/acme/gate"),
            version: "gate 0.21.1".into(),
            repo_from: BTreeMap::new(),
            plan: None,
        });
        let workspace = state.workspaces.get_mut(&operation.workspace_id).unwrap();
        workspace.provider = "gate".into();
        workspace.gate_receipt = Some(serde_json::from_value(serde_json::json!({
            "location":location,"source":source.path,"branch":"feature","repositories":["public"],"report":report,
        })).unwrap());
        state
    }

    fn combined_order_fixture(snapshot_needed: bool) -> (Entry, Vec<u8>) {
        let (state, operation) = registered_state();
        let workspace = state.operations[&operation].workspace_id.clone();
        let before = serde_json::json!({"branch":"feature","source":"/acme"});
        let after = serde_json::json!({"branch":"feature","removed":true,"source":"/acme"});
        let mut state = gate_state(state, &operation, &before);
        state
            .operations
            .get_mut(&operation)
            .unwrap()
            .failure_context
            .insert("report".into(), before);
        let first = entry("root", "", state);
        let mut state = first.state.clone();
        state.sequence += 1;
        let mut context = after.clone();
        if !snapshot_needed {
            // This older context already has the legacy delta's order; only
            // the later snapshot changes it. Snapshot order would be wrong.
            context = state.operations[&operation].failure_context["report"].clone();
            context["removed"] = Value::Bool(true);
        }
        state
            .operations
            .get_mut(&operation)
            .unwrap()
            .failure_context
            .insert("report".into(), context);
        state
            .workspaces
            .get_mut(&workspace)
            .unwrap()
            .gate_receipt
            .as_mut()
            .unwrap()
            .report = after.clone();
        let next = entry("root", &first.digest, state);
        let mut bytes = checkpoint(&first).unwrap();
        bytes.push(b'\n');
        bytes.extend(
            encode_delta(
                &next,
                vec![
                    Change::Set {
                        path: vec!["sequence".into()],
                        value: serde_json::json!(next.state.sequence),
                    },
                    Change::Set {
                        path: vec![
                            "operations".into(),
                            operation.clone(),
                            "failure_context".into(),
                            "report".into(),
                            "removed".into(),
                        ],
                        value: Value::Bool(true),
                    },
                    Change::Set {
                        path: vec![
                            "workspaces".into(),
                            workspace.clone(),
                            "gate_receipt".into(),
                            "report".into(),
                            "removed".into(),
                        ],
                        value: Value::Bool(true),
                    },
                ],
            )
            .unwrap(),
        );
        bytes.push(b'\n');
        let mut state = next.state.clone();
        state.sequence += 1;
        state
            .operations
            .get_mut(&operation)
            .unwrap()
            .failure_context
            .insert("report".into(), after);
        let report = &mut state
            .workspaces
            .get_mut(&workspace)
            .unwrap()
            .gate_receipt
            .as_mut()
            .unwrap()
            .report;
        report["later"] = Value::Bool(true);
        report.sort_all_objects();
        let latest = entry("root", &next.digest, state);
        bytes.extend(delta(&next.state, &latest).unwrap());
        bytes.push(b'\n');
        (latest, bytes)
    }

    #[test]
    fn recovery_combines_snapshot_order_without_losing_original_gate_fallback() {
        for snapshot_needed in [true, false] {
            let (latest, bytes) = combined_order_fixture(snapshot_needed);
            let recovered = replay("root", &latest, &bytes).unwrap();
            assert_eq!(encode(&recovered).unwrap(), encode(&latest).unwrap());
            let damaged = String::from_utf8(bytes)
                .unwrap()
                .replace("\"value\":true", "\"value\":false");
            assert_eq!(
                replay("root", &latest, damaged.as_bytes())
                    .unwrap_err()
                    .code,
                "corrupt_journal"
            );
        }
    }

    #[test]
    fn sorted_gate_reports_recover_after_the_receipt_has_been_forgotten() {
        let (first, next, _, operation) = legacy_order_loss();
        let workspace = first.state.operations[&operation].workspace_id.clone();
        let first = entry(
            "root",
            "",
            gate_state(
                first.state,
                &operation,
                &serde_json::json!({"branch":"feature","source":"/acme"}),
            ),
        );
        let next = entry(
            "root",
            &first.digest,
            gate_state(
                next.state,
                &operation,
                &serde_json::json!({"branch":"feature","removed":true,"source":"/acme"}),
            ),
        );
        let mut bytes = checkpoint(&first).unwrap();
        bytes.push(b'\n');
        bytes.extend(
            encode_delta(
                &next,
                vec![
                    Change::Set {
                        path: vec!["sequence".into()],
                        value: serde_json::json!(next.state.sequence),
                    },
                    Change::Set {
                        path: vec![
                            "workspaces".into(),
                            workspace.clone(),
                            "gate_receipt".into(),
                            "report".into(),
                            "removed".into(),
                        ],
                        value: Value::Bool(true),
                    },
                ],
            )
            .unwrap(),
        );
        bytes.push(b'\n');
        let mut forgotten = next.state.clone();
        forgotten.sequence += 1;
        forgotten.workspaces.remove(&workspace);
        forgotten
            .operations
            .retain(|_, operation| operation.workspace_id != workspace);
        forgotten
            .requests
            .retain(|_, operation| forgotten.operations.contains_key(operation));
        forgotten.planning.remove(&workspace);
        let forgotten = entry("root", &next.digest, forgotten);
        bytes.extend(delta(&next.state, &forgotten).unwrap());
        bytes.push(b'\n');
        let recovered = replay("root", &forgotten, &bytes).unwrap();
        assert_eq!(encode(&recovered).unwrap(), encode(&forgotten).unwrap());
        let damaged = String::from_utf8(bytes)
            .unwrap()
            .replace("\"value\":true", "\"value\":false");
        assert_eq!(
            replay("root", &forgotten, damaged.as_bytes())
                .unwrap_err()
                .code,
            "corrupt_journal"
        );
    }

    #[test]
    fn typed_map_deltas_preserve_records_and_nested_json_order() {
        let empty = BTreeMap::new();
        let before = BTreeMap::from([
            (
                "kept".into(),
                serde_json::json!({"payload": "x".repeat(8192)}),
            ),
            ("removed".into(), serde_json::json!([1, 2])),
            (
                "é/~\"".into(),
                serde_json::json!({"nested": {"removed": true, "value": 1}}),
            ),
        ]);
        let after = BTreeMap::from([
            ("kept".into(), before["kept"].clone()),
            ("added".into(), serde_json::json!({"text": "é\\\"\n"})),
            (
                "é/~\"".into(),
                serde_json::json!({"nested": {"added": [1, 3], "value": 2}}),
            ),
        ]);
        for omit_empty in [false, true] {
            for (before, after) in [
                (&empty, &before),
                (&before, &after),
                (&after, &empty),
                (&before, &before),
                (&empty, &empty),
            ] {
                let mut expected = Vec::new();
                let omit: fn(&BTreeMap<String, Value>) -> bool = if omit_empty {
                    |map| map.is_empty()
                } else {
                    |_| false
                };
                changed(&["records"], before, after, omit, &mut expected).unwrap();
                let mut actual = Vec::new();
                changed_map::<_, true>(
                    &["records"],
                    &Records::from(before.clone()),
                    &Records::from(after.clone()),
                    omit_empty,
                    &mut actual,
                    |_, _| false,
                )
                .unwrap();
                for changes in [actual, expected] {
                    let mut reconstructed = serde_json::json!({"records":before});
                    if omit_empty && before.is_empty() {
                        reconstructed
                            .as_object_mut()
                            .unwrap()
                            .shift_remove("records");
                    }
                    for change in changes {
                        apply(&mut reconstructed, change).unwrap();
                    }
                    let recovered: BTreeMap<String, Value> = reconstructed
                        .get("records")
                        .map_or_default(|records| serde_json::from_value(records.clone()).unwrap());
                    // Typed maps restore their own key order; opaque nested
                    // JSON must retain the writer's byte-exact ordering too.
                    assert_eq!(encode(&recovered).unwrap(), encode(after).unwrap());
                }
            }
        }
    }

    #[test]
    fn reconstructed_trees_still_reject_unknown_fields_and_invalid_types() {
        let first = entry("root", "", Registry::default());
        let checkpoint: Value = decode(&checkpoint(&first).unwrap()).unwrap();
        for (field, value) in [
            ("unexpected", serde_json::json!("private-value")),
            ("sequence", serde_json::json!(-1)),
            ("version", serde_json::json!("private-value")),
        ] {
            let mut damaged = checkpoint.clone();
            damaged["changes"][0]["value"][field] = value;
            let mut bytes = encode(&damaged).unwrap();
            bytes.push(b'\n');
            let error = replay("root", &first, &bytes).unwrap_err();
            assert_eq!(error.code, "corrupt_state");
            assert!(!error.to_string().contains("private-value"));
        }
    }

    fn retained_projects() -> Registry {
        let mut state = Registry::default();
        for n in 0..128 {
            let id = format!("{n:032x}");
            state.projects.insert(
                id.clone(),
                super::super::super::model::Project {
                    id,
                    source: Binding {
                        path: PathBuf::from(format!("/acme/project-{n}/é\\\"\n")),
                        identity: Identity {
                            device: 1,
                            inode: n,
                            volume: None,
                            birth: None,
                        },
                    },
                    label: None,
                },
            );
        }
        state
    }

    #[test]
    #[ignore = "bounded retained-history timing comparison; no runtime resources"]
    fn retained_history_replay_measurement() {
        let first = entry("root", "", retained_projects());
        let mut previous = first.clone();
        let mut bytes = checkpoint(&first).unwrap();
        bytes.push(b'\n');
        for sequence in 1..=128 {
            let mut state = previous.state.clone();
            state.sequence = sequence;
            state.gateway_port = Some(4317 + u16::try_from(sequence).unwrap());
            let next = entry("root", &previous.digest, state);
            bytes.extend(delta(&previous.state, &next).unwrap());
            bytes.push(b'\n');
            previous = next;
        }
        for sample in 0..3 {
            let started = std::time::Instant::now();
            let recovered = replay("root", &first, &bytes).unwrap();
            let elapsed = started.elapsed();
            assert_eq!(recovered.digest, previous.digest);
            assert_eq!(encode(&recovered).unwrap(), encode(&previous).unwrap());
            println!(
                "retained-history sample={sample} entries=129 projects=128 replay_ms={:.3}",
                elapsed.as_secs_f64() * 1000.0
            );
        }
    }

    #[test]
    #[ignore = "bounded single-record delta timing comparison; no runtime resources"]
    fn single_record_delta_measurement() {
        let state = retained_projects();
        let mut after = state.clone();
        after.sequence = 1;
        after.projects.first_mut().unwrap().source.identity.inode = 999;
        let next = entry("root", "previous", after);
        for sample in 0..3 {
            let started = std::time::Instant::now();
            for _ in 0..128 {
                let encoded = delta(&state, &next).unwrap();
                assert!(encoded.len() < 1024);
            }
            println!(
                "single-record-delta sample={sample} iterations=128 projects=128 total_ms={:.3}",
                started.elapsed().as_secs_f64() * 1000.0
            );
        }
    }

    #[test]
    fn deltas_recover_after_an_older_snapshot_and_reject_tampering() {
        let first = entry("root", "", Registry::default());
        let mut next = first.state.clone();
        next.sequence = 1;
        next.gateway_port = Some(4317);
        let next = entry("root", &first.digest, next);
        let mut bytes = checkpoint(&first).unwrap();
        bytes.push(b'\n');
        bytes.extend(delta(&first.state, &next).unwrap());
        bytes.push(b'\n');
        assert_eq!(
            replay("root", &first, &bytes).unwrap().state.gateway_port,
            Some(4317)
        );
        assert_eq!(replay("root", &next, &bytes).unwrap().digest, next.digest);
        let damaged = String::from_utf8(bytes.clone())
            .unwrap()
            .replace("4317", "4318");
        assert_eq!(
            replay("root", &first, damaged.as_bytes()).unwrap_err().code,
            "corrupt_journal"
        );
        // A later valid-looking snapshot never masks corrupted earlier deltas.
        assert_eq!(
            replay("root", &next, damaged.as_bytes()).unwrap_err().code,
            "corrupt_journal"
        );
        for field in ["state", "sequence", "previous", "root"] {
            let mut forged = next.clone();
            match field {
                "state" => forged.state.gateway_port = Some(4318),
                "sequence" => forged.state.sequence = 99,
                "previous" => forged.previous = "other".into(),
                _ => forged.root_id = "other".into(),
            }
            assert_eq!(
                replay("root", &forged, &bytes).unwrap_err().code,
                "corrupt_state",
                "{field}"
            );
        }
        bytes.pop();
        assert_eq!(
            replay("root", &first, &bytes).unwrap_err().code,
            "corrupt_journal"
        );
    }

    #[test]
    fn unchanged_large_records_are_not_repeated_by_observation_updates() {
        let mut before = Registry::default();
        for n in 0..100 {
            let id = format!("{n:032x}");
            before.projects.insert(
                id.clone(),
                super::super::super::model::Project {
                    id,
                    source: Binding {
                        path: PathBuf::from(format!("/acme/project-{n}")),
                        identity: Identity {
                            device: 1,
                            inode: n,
                            volume: None,
                            birth: None,
                        },
                    },
                    label: None,
                },
            );
        }
        let first = entry("root", "", before);
        let mut after = first.state.clone();
        after.sequence += 1;
        after.gateway_port = Some(4317);
        let next = entry("root", &first.digest, after);
        let delta = delta(&first.state, &next).unwrap();
        assert!(delta.len() < 1024);
        let mut bytes = checkpoint(&first).unwrap();
        bytes.push(b'\n');
        bytes.extend(delta);
        bytes.push(b'\n');
        assert_eq!(
            replay("root", &first, &bytes).unwrap().state.projects.len(),
            100
        );
    }
    fn retained_executions(count: usize) -> Registry {
        use crate::execution::graph::{Execution, ExecutionPhase, Instance, InstancePhase};
        let mut state = Registry::default();
        for n in 0..count {
            let execution = format!("e{n:031x}");
            let instance = format!("i{n:031x}");
            state.executions.executions.insert(
                execution.clone(),
                Execution {
                    id: execution.clone(),
                    operation_id: format!("operation-{n}"),
                    workspace_id: "acme".into(),
                    manager_id: "manager".into(),
                    request_digest: "x".repeat(64),
                    detached: false,
                    phase: ExecutionPhase::Succeeded,
                    roots: BTreeMap::from([("web".into(), instance.clone())]),
                    nodes: [instance.clone()].into(),
                    service_references: [instance.clone()].into(),
                    references_released: true,
                    reason: None,
                    failure: None,
                    configuration_digest: None,
                    command_kind: None,
                    timeout_ms: None,
                    binding: None,
                    agent_kind: None,
                    finished: None,
                },
            );
            state.executions.instances.insert(
                instance.clone(),
                Instance {
                    started: false,
                    id: instance,
                    creator_execution: execution,
                    workspace_id: "acme".into(),
                    manager_id: "manager".into(),
                    target: "web".into(),
                    kind: crate::features::configuration::graph::TargetKind::Service,
                    fingerprint: "f".repeat(64),
                    dependencies: BTreeMap::new(),
                    service_references: std::collections::BTreeSet::new(),
                    phase: InstancePhase::Stopped,
                    exit_code: Some(0),
                    failure: None,
                    cleanup_errors: Vec::new(),
                },
            );
        }
        state
    }

    #[test]
    fn execution_book_deltas_name_only_changed_records_and_replay_exactly() {
        use crate::execution::graph::{ExecutionPhase, InstancePhase};
        let first = entry("root", "", retained_executions(64));
        let execution = format!("e{:031x}", 7);
        let instance = format!("i{:031x}", 9);
        let removed = format!("e{:031x}", 3);
        let mut steps: Vec<(Registry, Vec<Vec<String>>)> = Vec::new();
        let mut state = first.state.clone();
        state
            .executions
            .executions
            .get_mut(&execution)
            .unwrap()
            .phase = ExecutionPhase::Failed;
        steps.push((
            state.clone(),
            vec![vec![
                "executions".into(),
                "executions".into(),
                execution.clone(),
                "phase".into(),
            ]],
        ));
        state.executions.instances.get_mut(&instance).unwrap().phase =
            InstancePhase::RecoveryRequired;
        steps.push((
            state.clone(),
            vec![vec![
                "executions".into(),
                "instances".into(),
                instance.clone(),
                "phase".into(),
            ]],
        ));
        state.executions.executions.remove(&removed);
        state.executions.draining_workspaces.insert("acme".into());
        steps.push((
            state.clone(),
            vec![
                vec!["executions".into(), "draining_workspaces".into()],
                vec!["executions".into(), "executions".into(), removed.clone()],
            ],
        ));
        steps.push((Registry::default(), vec![vec!["executions".into()]]));
        // Replay's checksum steps without registry validation, which would
        // need operations, runs and plans for every retained execution.
        let mut previous = first.clone();
        let mut reconstructed = value(&first.state).unwrap();
        for (sequence, (mut state, expected)) in (1..).zip(steps) {
            state.sequence = sequence;
            let next = entry("root", &previous.digest, state);
            let encoded = delta(&previous.state, &next).unwrap();
            let decoded: Delta = decode(&encoded).unwrap();
            let paths: Vec<Vec<String>> = decoded
                .changes
                .iter()
                .map(|change| match change {
                    Change::Set { path, .. } | Change::Remove { path } => path.clone(),
                })
                .filter(|path| path.first().map(String::as_str) != Some("sequence"))
                .collect();
            let mut sorted = paths.clone();
            sorted.sort();
            assert_eq!(sorted, expected, "sequence {sequence}");
            // A generic diff can replace a nested typed map to preserve raw
            // JSON order. Both routes must reconstruct the exact typed bytes;
            // the per-record route must still keep its small edit inventory.
            let mut whole = Vec::new();
            changed(
                &["executions"],
                &previous.state.executions,
                &next.state.executions,
                crate::execution::graph::Book::is_empty,
                &mut whole,
            )
            .unwrap();
            let mut whole_state = value(&previous.state).unwrap();
            for change in whole {
                apply(&mut whole_state, change).unwrap();
            }
            let whole_state = Registry::deserialize(&whole_state).unwrap();
            assert_eq!(
                encode(&whole_state.executions).unwrap(),
                encode(&next.state.executions).unwrap()
            );
            // Per-record deltas stay small regardless of retained history.
            if sequence < 4 {
                assert!(encoded.len() < 1024, "sequence {sequence}");
            }
            for change in decoded.changes {
                apply(&mut reconstructed, change).unwrap();
            }
            let recovered = Registry::deserialize(&reconstructed).unwrap();
            assert_eq!(
                digest_version(LEGACY, "root", &previous.digest, &recovered).unwrap(),
                next.digest
            );
            assert_eq!(encode(&recovered).unwrap(), encode(&next.state).unwrap());
            previous = next;
        }
    }

    #[test]
    fn deltas_preserve_nested_changes_and_optional_field_creation_and_removal() {
        let empty = Registry::default();
        let mut populated = empty.clone();
        populated.sequence = 1;
        populated.gateway_port = Some(4317);
        populated
            .stop_sets
            .insert("stop".into(), vec!["first".into()]);
        populated
            .executions
            .draining_workspaces
            .insert("acme".into());
        populated.stop_acknowledgements.insert("stop".into());
        populated.stop_finished.insert("stop".into(), 1);
        populated.execution_hosts.insert(
            "inner".into(),
            vec![super::super::super::model::ExecutionHost {
                execution_id: "outer".into(),
                generation_id: "node".into(),
            }],
        );
        populated
            .requests
            .insert("request".into(), "operation".into());
        let mut changed = populated.clone();
        changed.sequence = 2;
        changed
            .stop_sets
            .get_mut("stop")
            .unwrap()
            .push("second".into());
        changed
            .requests
            .insert("request".into(), "replacement".into());
        changed.gateway_port = Some(4318);
        for (before, after) in [
            (&empty, &populated),
            (&populated, &changed),
            (&changed, &empty),
        ] {
            let entry = Entry {
                version: VERSION,
                root_id: "root".into(),
                previous: "previous".into(),
                state: after.clone(),
                digest: "digest".into(),
            };
            let encoded: Delta = decode(&delta(before, &entry).unwrap()).unwrap();
            let mut reconstructed = value(before).unwrap();
            for change in encoded.changes {
                apply(&mut reconstructed, change).unwrap();
            }
            assert_eq!(reconstructed, value(after).unwrap());
        }
    }
}
