//! A keyed registry record family: a persistent ordered map that indexes its
//! records and can record which records a commit touched.
//!
//! Records live behind shared pointers in an [`imbl::OrdMap`], so copying a
//! family shares every record and node with the original, and a later change
//! copies only the path to the record it changes. A durable registry version
//! is published for readers without copying the registry.
//!
//! While tracking, the first change to each key saves its original value, so
//! a commit encodes, converts and validates only those records and a refused
//! commit restores them. Every record also names its index entries
//! ([`Indexed`]): whether it is live work, its workspace, the records it
//! refers to. Each change reclassifies the records it changed, so a commit
//! reads live work and a record's references through [`Records::find`]
//! instead of scanning retained history. Every change goes through these
//! methods.

use imbl::{OrdMap, OrdSet, shared_ptr::DefaultSharedPtr};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{borrow::Borrow, collections::BTreeMap, ops::Bound, sync::Arc};

/// What an index entry says about a record. Each entry pairs a tag with a
/// name; [`Tag::Live`] uses the empty name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Tag {
    /// The record is unsettled work that commits and scheduler passes act on.
    Live,
    /// The workspace's live execution, instance or generation.
    LiveWorkspace,
    /// The record belongs to the named workspace.
    Workspace,
    /// The record belongs to the named operation.
    Operation,
    /// The record refers to the named record: a control's target, an alias's
    /// operation, a stop's execution or a caller host's execution.
    Target,
    /// The record depends on the named generation.
    Dependency,
    /// A run that has not released its ports, stopped or not.
    Unreleased,
    /// A workspace retired as a tombstone.
    Removed,
}

/// How many [`Tag`] variants there are: the length of [`Index::counts`].
const TAGS: usize = Tag::Removed as usize + 1;

/// The index entries of a record family's values.
pub(crate) trait Indexed {
    /// Calls `add` with each of this record's index entries. A record that
    /// names none is in no index.
    fn entries(&self, _add: &mut dyn FnMut(Tag, &str)) {}
}

impl Indexed for u64 {}
#[cfg(test)]
impl Indexed for u32 {}
#[cfg(test)]
impl Indexed for serde_json::Value {}

/// A request alias refers to its operation.
impl Indexed for String {
    fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
        add(Tag::Target, self);
    }
}

/// A workspace-wide stop refers to each execution it stops.
impl Indexed for Vec<String> {
    fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
        for execution in self {
            add(Tag::Target, execution);
        }
    }
}

type Map<V> = OrdMap<String, Arc<V>>;

/// An index entry: its tag and the name it pairs with.
type Entry = (Tag, Arc<str>);

/// One ordered set of `(tag, name, record key)` triples holds every entry,
/// so an entry costs one slot rather than a set of its own. Every record key
/// and entry name is one shared allocation however many triples hold it.
#[derive(Clone, Debug, Default)]
struct Index {
    keys: OrdSet<(Tag, Arc<str>, Arc<str>)>,
    /// The entries each indexed key was classified under.
    entries: OrdMap<Arc<str>, Arc<[Entry]>>,
    /// How many records hold each tag with the empty name, such as
    /// [`Tag::Live`], so counting them reads no records.
    counts: [usize; TAGS],
    /// The key last handed out mutably, whose entries may have changed since
    /// it was classified. At most one can be outstanding: its borrow ends
    /// before any other change or read of the family.
    pending: Option<String>,
}

impl Index {
    fn of<V: Indexed>(map: &Map<V>) -> Self {
        let mut index = Self::default();
        for (key, value) in map {
            index.reclassify(key, Some(&**value));
        }
        index
    }

    /// Replaces `key`'s entries with those of its current value.
    fn classify<V: Indexed>(&mut self, map: &Map<V>, key: &str) {
        self.reclassify(key, map.get(key).map(|value| &**value));
    }

    /// Replaces `key`'s entries with those of `value`; none when absent.
    fn reclassify<V: Indexed>(&mut self, key: &str, value: Option<&V>) {
        let old = self.entries.remove_with_key(key);
        // The record keeps one shared key across reclassifications.
        let shared = old.as_ref().map(|(shared, _)| Arc::clone(shared));
        if let Some((shared, old)) = old {
            for (tag, name) in old.iter() {
                if name.is_empty() {
                    self.counts[*tag as usize] -= 1;
                }
                self.keys
                    .remove(&(*tag, Arc::clone(name), Arc::clone(&shared)));
            }
        }
        let Some(value) = value else { return };
        let mut entries: Vec<Entry> = Vec::new();
        value.entries(&mut |tag, name| {
            // A name already in the index is shared rather than copied.
            let name = self
                .first(tag, name)
                .map_or_else(|| Arc::from(name), |(_, existing, _)| Arc::clone(existing));
            entries.push((tag, name));
        });
        if entries.is_empty() {
            return;
        }
        let shared = shared.unwrap_or_else(|| Arc::from(key));
        for (tag, name) in &entries {
            if name.is_empty() {
                self.counts[*tag as usize] += 1;
            }
            self.keys
                .insert((*tag, Arc::clone(name), Arc::clone(&shared)));
        }
        self.entries.insert(shared, entries.into());
    }

    /// The triples with entry `(tag, name)`, in record key order.
    fn members(
        &self,
        tag: Tag,
        name: &str,
        start: Bound<&str>,
    ) -> impl Iterator<Item = &(Tag, Arc<str>, Arc<str>)> + use<'_> {
        let name: Arc<str> = name.into();
        let key = |key: &str| (tag, Arc::clone(&name), Arc::<str>::from(key));
        let start = match start {
            Bound::Unbounded => Bound::Included(key("")),
            start => start.map(key),
        };
        self.keys
            .range((start, Bound::Unbounded))
            .take_while(move |(t, n, _)| *t == tag && n == &name)
    }

    fn first(&self, tag: Tag, name: &str) -> Option<&(Tag, Arc<str>, Arc<str>)> {
        self.members(tag, name, Bound::Unbounded).next()
    }
}

fn has<V: Indexed>(value: &V, tag: Tag, name: &str) -> bool {
    let mut found = false;
    value.entries(&mut |t, n| found |= t == tag && n == name);
    found
}

#[cfg(test)]
thread_local! {
    static SCANNED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(Some(0)) };
    static INDEX_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn index_reads() -> usize {
    INDEX_READS.get()
}

/// Records this thread read through whole-family iteration, for tests that
/// guard against scans of retained history.
#[cfg(test)]
pub(crate) fn scanned() -> u64 {
    SCANNED.get().unwrap_or_default()
}

/// Runs `check` without counting its scans, for debug-only validation.
#[cfg(test)]
pub(crate) fn unscanned<T>(check: impl FnOnce() -> T) -> T {
    let saved = SCANNED.replace(None);
    let value = check();
    SCANNED.set(saved);
    value
}

#[cfg(all(not(test), debug_assertions))]
pub(crate) fn unscanned<T>(check: impl FnOnce() -> T) -> T {
    check()
}

/// Every key and record of a family, in key order.
pub(crate) struct Iter<'a, V>(imbl::ordmap::Iter<'a, String, Arc<V>, DefaultSharedPtr>);

impl<'a, V> Iterator for Iter<'a, V> {
    type Item = (&'a String, &'a V);
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(key, value)| (key, &**value))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<V> DoubleEndedIterator for Iter<'_, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back().map(|(key, value)| (key, &**value))
    }
}

impl<V> ExactSizeIterator for Iter<'_, V> {}

impl<V> Clone for Iter<'_, V> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

#[derive(Debug)]
pub(crate) struct Records<V> {
    map: Map<V>,
    index: Index,
    /// Original values of the keys changed since tracking began; `None` for a
    /// key that did not exist. Absent while not tracking.
    originals: Option<BTreeMap<String, Option<V>>>,
}

impl<V> Records<V> {
    pub(crate) fn new() -> Self {
        Self {
            map: OrdMap::new(),
            index: Index::default(),
            originals: None,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        String: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.map.get(key).map(|value| &**value)
    }

    pub(crate) fn get_key_value<Q>(&self, key: &Q) -> Option<(&String, &V)>
    where
        String: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.map
            .get_key_value(key)
            .map(|(key, value)| (key, &**value))
    }

    pub(crate) fn contains_key<Q>(&self, key: &Q) -> bool
    where
        String: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.map.contains_key(key)
    }

    /// Whether `self` and `other` are the same version: equal without
    /// comparing records.
    #[cfg(test)]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        self.map.ptr_eq(&other.map)
    }

    /// Counts a whole-family read: `records.scanned` in traces.
    fn scan(&self) {
        let len = self.map.len() as u64;
        crate::interface::trace::count("records.scanned", len);
        #[cfg(test)]
        SCANNED.set(SCANNED.get().map(|count| count + len));
    }

    /// Every record; a scan, counted as one. Commit paths read live work and
    /// references through [`Records::find`] instead.
    pub(crate) fn values(&self) -> impl DoubleEndedIterator<Item = &V> + ExactSizeIterator + Clone {
        self.iter().map(|(_, value)| value)
    }

    /// Every key and record; a scan, counted as one.
    pub(crate) fn iter(&self) -> Iter<'_, V> {
        self.scan();
        Iter(self.map.iter())
    }

    /// The records whose keys are in `range`, in key order; reads only those.
    pub(crate) fn range<Q, R>(
        &self,
        range: R,
    ) -> impl DoubleEndedIterator<Item = (&String, &V)> + use<'_, Q, R, V>
    where
        R: std::ops::RangeBounds<Q>,
        String: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.map.range(range).map(|(key, value)| (key, &**value))
    }

    /// Every key; a scan, counted as one.
    pub(crate) fn keys(
        &self,
    ) -> impl DoubleEndedIterator<Item = &String> + ExactSizeIterator + Clone {
        self.iter().map(|(key, _)| key)
    }
}

impl<V: Indexed> Records<V> {
    /// The records with the index entry `(tag, name)`, in key order. Reads
    /// only those records, whatever else the family retains.
    pub(crate) fn find<'a>(
        &'a self,
        tag: Tag,
        name: &str,
    ) -> impl Iterator<Item = (&'a String, &'a V)> + Clone + use<'a, V> {
        self.find_from(tag, name, Bound::Unbounded)
            .collect::<Vec<_>>()
            .into_iter()
    }

    /// Seek to an indexed record key and read only as far as the consumer needs.
    pub(crate) fn find_from<'a>(
        &'a self,
        tag: Tag,
        name: &str,
        start: Bound<&str>,
    ) -> impl Iterator<Item = (&'a String, &'a V)> + use<'a, V> {
        let pending = self.index.pending.as_deref();
        let mut updated = pending
            .filter(|&key| match start {
                Bound::Included(first) => key >= first,
                Bound::Excluded(last) => key > last,
                Bound::Unbounded => true,
            })
            .and_then(|key| self.get_key_value(key))
            .filter(|(_, value)| has(*value, tag, name));
        let mut found = self
            .index
            .members(tag, name, start)
            .filter(move |(_, _, key)| {
                #[cfg(test)]
                INDEX_READS.set(INDEX_READS.get() + 1);
                Some(&**key) != pending
            })
            .filter_map(|(_, _, key)| self.get_key_value(&**key))
            .peekable();
        std::iter::from_fn(move || {
            if let Some((key, _)) = updated
                && found.peek().is_none_or(|(next, _)| key < *next)
            {
                return updated.take();
            }
            found.next()
        })
    }

    /// Whether the index, with its pending key reclassified, matches a
    /// rebuild from the records.
    #[cfg(debug_assertions)]
    pub(crate) fn index_exact(&self) -> bool {
        let mut current = self.index.clone();
        if let Some(key) = current.pending.take() {
            current.classify(&self.map, &key);
        }
        let rebuilt = Index::of(&self.map);
        current.keys == rebuilt.keys
            && current.entries == rebuilt.entries
            && current.counts == rebuilt.counts
    }

    /// How many records hold `tag` with the empty name; reads at most the
    /// record last handed out mutably.
    pub(crate) fn count(&self, tag: Tag) -> usize {
        let mut count = self.index.counts[tag as usize];
        if let Some(key) = self.index.pending.as_deref() {
            let classified = self
                .index
                .entries
                .get(key)
                .is_some_and(|entries| entries.iter().any(|(t, n)| *t == tag && n.is_empty()));
            let current = self.get(key).is_some_and(|value| has(value, tag, ""));
            count = count + usize::from(current) - usize::from(classified);
        }
        count
    }

    /// The live records; see [`Tag::Live`].
    pub(crate) fn live(&self) -> impl Iterator<Item = (&String, &V)> + Clone {
        self.find(Tag::Live, "")
    }

    /// Reclassifies what an earlier mutable borrow may have changed.
    fn settle(&mut self) {
        if let Some(key) = self.index.pending.take() {
            self.index.classify(&self.map, &key);
        }
    }
}

impl<V: Clone + Indexed> Records<V> {
    fn touch(&mut self, key: &str) {
        if let Some(originals) = &mut self.originals
            && !originals.contains_key(key)
        {
            let original = self.map.get(key).map(|value| V::clone(value));
            originals.insert(key.to_owned(), original);
        }
    }

    pub(crate) fn insert(&mut self, key: String, value: V) -> Option<V> {
        self.settle();
        self.touch(&key);
        self.index.reclassify(&key, Some(&value));
        self.map
            .insert(key, Arc::new(value))
            .map(Arc::unwrap_or_clone)
    }

    /// The record at `key`, copied first when an earlier version shares it.
    pub(crate) fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        String: Borrow<Q>,
        Q: Ord + AsRef<str> + ?Sized,
    {
        self.settle();
        if self.map.contains_key(key) {
            self.touch(key.as_ref());
            self.index.pending = Some(key.as_ref().to_owned());
        }
        self.map.get_mut(key).map(Arc::make_mut)
    }

    pub(crate) fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        String: Borrow<Q>,
        Q: Ord + AsRef<str> + ?Sized,
    {
        self.settle();
        if !self.map.contains_key(key) {
            return None;
        }
        self.touch(key.as_ref());
        let old = self.map.remove(key).map(Arc::unwrap_or_clone);
        self.index.reclassify::<V>(key.as_ref(), None);
        old
    }

    /// Keeps the records `keep` accepts; only removed records count as
    /// touched. A scan: commit paths remove records by key instead.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&String, &V) -> bool) {
        self.settle();
        let removed: Vec<String> = self
            .iter()
            .filter(|(key, value)| !keep(key, value))
            .map(|(key, _)| key.clone())
            .collect();
        for key in removed {
            self.remove(&key);
        }
    }

    /// Changes every record. While tracking this saves every record, so
    /// commit paths change records by key instead.
    pub(crate) fn for_each_mut(&mut self, mut change: impl FnMut(&mut V)) {
        let changed: Result<(), std::convert::Infallible> = self.try_for_each_mut(|value| {
            change(value);
            Ok(())
        });
        let Ok(()) = changed;
    }

    /// [`Records::try_for_each_mut`] for a change that leaves every index
    /// entry as it was, such as converting locations: the index is kept, and
    /// debug builds check it still matches a rebuild.
    pub(crate) fn try_for_each_mut_keeping_index<E>(
        &mut self,
        mut change: impl FnMut(&mut V) -> Result<(), E>,
    ) -> Result<(), E> {
        self.settle();
        self.touch_all();
        let keys: Vec<String> = self.map.keys().cloned().collect();
        for key in keys {
            if let Some(value) = self.map.get_mut(&key) {
                change(Arc::make_mut(value))?;
            }
        }
        #[cfg(debug_assertions)]
        assert!(self.index_exact(), "a location change moved an index entry");
        Ok(())
    }

    /// The record with the smallest key.
    #[cfg(test)]
    pub(crate) fn first_mut(&mut self) -> Option<&mut V> {
        let key = self.map.get_min()?.0.clone();
        self.get_mut(&key)
    }

    /// [`Records::for_each_mut`] that stops at the first error.
    pub(crate) fn try_for_each_mut<E>(
        &mut self,
        mut change: impl FnMut(&mut V) -> Result<(), E>,
    ) -> Result<(), E> {
        self.settle();
        self.touch_all();
        let keys: Vec<String> = self.map.keys().cloned().collect();
        let mut changed = Ok(());
        for key in keys {
            if let Some(value) = self.map.get_mut(&key) {
                changed = change(Arc::make_mut(value));
                if changed.is_err() {
                    break;
                }
            }
        }
        self.index = Index::of(&self.map);
        changed
    }

    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.touch_all();
        self.map = OrdMap::new();
        self.index = Index::default();
    }

    pub(crate) fn extend(&mut self, records: impl IntoIterator<Item = (String, V)>) {
        for (key, value) in records {
            self.insert(key, value);
        }
    }

    /// The record at `key`, inserting `make()` first when it is absent.
    pub(crate) fn get_or_insert_with(&mut self, key: &str, make: impl FnOnce() -> V) -> &mut V {
        self.settle();
        self.touch(key);
        self.index.pending = Some(key.to_owned());
        Arc::make_mut(
            self.map
                .entry(key.to_owned())
                .or_insert_with(|| Arc::new(make())),
        )
    }

    fn touch_all(&mut self) {
        if let Some(originals) = &mut self.originals {
            crate::interface::trace::count("records.touch_all", 1);
            for (key, value) in &self.map {
                originals
                    .entry(key.clone())
                    .or_insert_with(|| Some(V::clone(value)));
            }
        }
    }

    /// Starts recording original values; a no-op while already tracking.
    pub(crate) fn track(&mut self) {
        self.originals.get_or_insert_with(BTreeMap::new);
    }

    /// Ends tracking and returns the originals of the touched keys.
    pub(crate) fn take_originals(&mut self) -> BTreeMap<String, Option<V>> {
        self.originals.take().unwrap_or_default()
    }

    /// The originals recorded so far, while tracking.
    pub(crate) fn originals(&self) -> Option<&BTreeMap<String, Option<V>>> {
        self.originals.as_ref()
    }

    /// Puts back `originals` that [`Self::take_originals`] returned.
    pub(crate) fn revert(&mut self, originals: BTreeMap<String, Option<V>>) {
        self.settle();
        for (key, original) in originals {
            match original {
                Some(value) => {
                    self.map.insert(key.clone(), Arc::new(value));
                }
                None => {
                    self.map.remove(&key);
                }
            }
            self.index.classify(&self.map, &key);
        }
    }

    /// The records by value, for code that needs a plain map.
    pub(crate) fn into_map(self) -> BTreeMap<String, V> {
        self.into_iter().collect()
    }
}

impl<V> Default for Records<V> {
    fn default() -> Self {
        Self::new()
    }
}

/// A copy is a new version sharing every record: it carries no tracking.
impl<V> Clone for Records<V> {
    fn clone(&self) -> Self {
        Self {
            map: self.map.clone(),
            index: self.index.clone(),
            originals: None,
        }
    }
}

impl<V: PartialEq> PartialEq for Records<V> {
    fn eq(&self, other: &Self) -> bool {
        self.map == other.map
    }
}

impl<V: Eq> Eq for Records<V> {}

impl<V, Q> std::ops::Index<&Q> for Records<V>
where
    String: Borrow<Q>,
    Q: Ord + ?Sized,
{
    type Output = V;
    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("no record for key")
    }
}

impl<V: Indexed> From<BTreeMap<String, V>> for Records<V> {
    fn from(map: BTreeMap<String, V>) -> Self {
        map.into_iter().collect()
    }
}

impl<V: Indexed> FromIterator<(String, V)> for Records<V> {
    fn from_iter<I: IntoIterator<Item = (String, V)>>(records: I) -> Self {
        let mut map = OrdMap::new();
        for (key, value) in records {
            map.insert(key, Arc::new(value));
        }
        Self {
            index: Index::of(&map),
            map,
            originals: None,
        }
    }
}

impl<'a, V> IntoIterator for &'a Records<V> {
    type Item = (&'a String, &'a V);
    type IntoIter = Iter<'a, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

type Consuming<V> = std::iter::Map<
    imbl::ordmap::ConsumingIter<String, Arc<V>, DefaultSharedPtr>,
    fn((String, Arc<V>)) -> (String, V),
>;

impl<V: Clone> IntoIterator for Records<V> {
    type Item = (String, V);
    type IntoIter = Consuming<V>;
    fn into_iter(self) -> Self::IntoIter {
        fn unshare<V: Clone>((key, value): (String, Arc<V>)) -> (String, V) {
            (key, Arc::unwrap_or_clone(value))
        }
        self.map.into_iter().map(unshare as fn(_) -> _)
    }
}

impl<V: Serialize> Serialize for Records<V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.map.iter().map(|(key, value)| (key, &**value)))
    }
}

impl<'de, V: Deserialize<'de> + Indexed> Deserialize<'de> for Records<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        BTreeMap::deserialize(deserializer).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records() -> Records<u32> {
        [
            ("a".to_owned(), 1),
            ("b".to_owned(), 2),
            ("c".to_owned(), 3),
        ]
        .into_iter()
        .collect()
    }

    fn map(records: &Records<u32>) -> BTreeMap<String, u32> {
        records.clone().into_map()
    }

    #[test]
    fn untracked_changes_record_nothing() {
        let mut records = records();
        records.insert("d".into(), 4);
        *records.get_mut("a").unwrap() = 10;
        assert!(records.originals().is_none());
        assert_eq!(records.take_originals(), BTreeMap::new());
    }

    #[test]
    fn tracking_saves_each_first_original_and_restore_reverts_every_change() {
        let mut records = records();
        let before = records.clone();
        records.track();
        *records.get_mut("a").unwrap() = 10;
        *records.get_mut("a").unwrap() = 11;
        records.insert("d".into(), 4);
        records.remove("b");
        records.retain(|key, _| key != "c");
        assert!(records.get_mut("missing").is_none());
        let originals = records.originals().unwrap();
        assert_eq!(
            originals,
            &BTreeMap::from([
                ("a".to_owned(), Some(1)),
                ("b".to_owned(), Some(2)),
                ("c".to_owned(), Some(3)),
                ("d".to_owned(), None),
            ])
        );
        assert_eq!(
            map(&records),
            BTreeMap::from([("a".to_owned(), 11), ("d".to_owned(), 4)])
        );
        let originals = records.take_originals();
        records.revert(originals);
        assert_eq!(records, before);
        assert!(records.originals().is_none());
    }

    #[test]
    fn whole_map_access_saves_every_record_and_copies_carry_no_tracking() {
        let mut records = records();
        records.track();
        records.for_each_mut(|value| *value += 1);
        assert_eq!(records.originals().unwrap().len(), 3);
        assert!(records.clone().originals().is_none());
        assert_eq!(
            serde_json::to_string(&records).unwrap(),
            r#"{"a":2,"b":3,"c":4}"#
        );
        let decoded: Records<u32> = serde_json::from_str(r#"{"a":2,"b":3,"c":4}"#).unwrap();
        assert_eq!(decoded, records);
    }

    #[test]
    fn a_copy_is_a_version_that_later_changes_leave_unchanged() {
        let mut records: Records<u32> = (0..10_000).map(|n| (format!("{n:05}"), n)).collect();
        let version = records.clone();
        assert!(version.ptr_eq(&records));
        *records.get_mut("00007").unwrap() = 70;
        records.insert("10000".into(), 1);
        records.remove("00008");
        assert_eq!(version.get("00007"), Some(&7));
        assert_eq!(version.get("00008"), Some(&8));
        assert!(!version.contains_key("10000"));
        assert_eq!(version.len(), 10_000);
        assert_eq!(records.get("00007"), Some(&70));
        assert!(!version.ptr_eq(&records));
    }

    /// A record that is live while odd and refers to its remainder by 3.
    #[derive(Clone, Debug, PartialEq)]
    struct Work(u32);

    impl Indexed for Work {
        fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
            if self.0 % 2 == 1 {
                add(Tag::Live, "");
            }
            add(Tag::Target, &(self.0 % 3).to_string());
        }
    }

    fn live(records: &Records<Work>) -> Vec<&str> {
        records.live().map(|(key, _)| key.as_str()).collect()
    }

    #[test]
    fn indexed_seek_merges_a_pending_change_after_the_boundary() {
        let mut records: Records<Work> = [
            ("a".into(), Work(1)),
            ("b".into(), Work(2)),
            ("c".into(), Work(3)),
        ]
        .into_iter()
        .collect();
        records.get_mut("b").unwrap().0 = 5;
        let keys = |records: &Records<Work>, boundary| {
            records
                .find_from(Tag::Live, "", Bound::Excluded(boundary))
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(&records, "a"), ["b", "c"]);
        assert_eq!(keys(&records, "b"), ["c"]);
        records.get_mut("c").unwrap().0 = 4;
        assert_eq!(keys(&records, "a"), ["b"]);
    }

    #[test]
    fn the_index_follows_every_change_and_reads_only_matching_records() {
        let mut records: Records<Work> = (0..1000)
            .map(|n| (format!("{n:04}"), Work(n * 2)))
            .collect();
        records.insert("0001".into(), Work(1));
        assert_eq!(live(&records), ["0001"]);
        // A record changed through a mutable borrow is found before and after
        // the next change reclassifies it.
        records.get_mut("0002").unwrap().0 = 5;
        assert_eq!(live(&records), ["0001", "0002"]);
        records.get_mut("0001").unwrap().0 = 4;
        assert_eq!(live(&records), ["0002"]);
        *records.get_or_insert_with("1000", || Work(0)) = Work(7);
        records.remove("0002");
        assert_eq!(live(&records), ["1000"]);
        let targets: Vec<_> = records
            .find(Tag::Target, "1")
            .map(|(key, _)| key.as_str())
            .take(2)
            .collect();
        assert_eq!(targets, ["0001", "0005"]);
        // Whole-family mutation and a refused change both leave it exact.
        records.track();
        records.for_each_mut(|work| work.0 += 1);
        assert_eq!(live(&records).len(), 999);
        let originals = records.take_originals();
        records.revert(originals);
        assert_eq!(live(&records), ["1000"]);
        let before = scanned();
        assert_eq!(records.clone().live().count(), 1);
        assert_eq!(scanned(), before, "an index read scans nothing");
    }

    #[test]
    fn counts_follow_every_change_and_read_no_records() {
        let mut records: Records<Work> = (0..1000).map(|n| (format!("{n:04}"), Work(n))).collect();
        assert_eq!(records.count(Tag::Live), 500);
        // Named entries are not counted.
        assert_eq!(records.count(Tag::Target), 0);
        // A pending mutable borrow counts with its current value.
        records.get_mut("0001").unwrap().0 = 2;
        assert_eq!(records.count(Tag::Live), 499);
        records.get_mut("0000").unwrap().0 = 3;
        assert_eq!(records.count(Tag::Live), 500);
        records.remove("0003");
        records.insert("1000".into(), Work(9));
        assert_eq!(records.count(Tag::Live), 500);
        records.track();
        records.for_each_mut(|work| work.0 += 1);
        assert_eq!(records.count(Tag::Live), 500);
        let originals = records.take_originals();
        records.revert(originals);
        assert_eq!(records.count(Tag::Live), 500);
        assert!(records.index_exact());
        let before = scanned();
        assert_eq!(records.count(Tag::Live), 500);
        assert_eq!(scanned(), before, "a count scans nothing");
    }
}
