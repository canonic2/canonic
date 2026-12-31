//! Host-managed instruction history. No source is read or rendered here.
//! Keep the log, values and even their hashes private to a single session.
mod canonical;
mod recovery;

use super::{Invalid, MAX_SOURCES};
use crate::storage::LIMIT;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum encoded size of one client-managed context value.
pub const ENTRY_BYTES: usize = 256 * 1024;
const REMOVED: &str = "removed";

fn segment(text: &str, slash: bool) -> bool {
    let simple = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    text.bytes().next().is_some_and(simple)
        && text
            .bytes()
            .all(|b| simple(b) || matches!(b, b'.' | b'_' | b'-') || (slash && b == b'/'))
}

/// # Errors
/// Rejects unsafe history keys and values outside the entry limits.
pub fn entry(key: &str, value: Option<&Value>) -> Result<(), Invalid> {
    if !segment(key, false) {
        return Err(Invalid);
    }
    if let Some(value) = value {
        canonical::digest(value, ENTRY_BYTES)?;
    }
    Ok(())
}

fn validate(key: &str) -> Result<(), Invalid> {
    let (prefix, suffix) = key.split_once('/').ok_or(Invalid)?;
    if !segment(prefix, false) || !segment(suffix, prefix != "api") || key.len() > 4096 {
        return Err(Invalid);
    }
    Ok(())
}

/// Digest of a JSON instruction value in the native instruction log.
/// This is an identity, never proof of origin or permission to disclose.
///
/// # Errors
/// Rejects excessive nesting or size and lossy integer conversion.
pub fn fingerprint(value: &Value) -> Result<String, Invalid> {
    canonical::digest(value, usize::try_from(LIMIT).map_err(|_| Invalid)?)
}

#[derive(Clone, Copy)]
pub enum Reading<'a> {
    Value(&'a Value),
    Removed,
    /// A temporary failure, never an authorization denial.
    Unavailable,
}

/// Previous and proposed value for one changed source. A present JSON
/// null is distinct from an absent value. The host owns all rendering.
pub struct Change<'a> {
    pub key: &'a str,
    pub previous: Option<&'a Value>,
    pub current: Option<&'a Value>,
}

struct Revision {
    sequence: u64,
    delta: Map<String, Value>,
}

/// One instruction epoch. Persist the first revision and every nonempty
/// delta plus its values in the host's authenticated session journal.
#[derive(Default)]
pub struct History {
    log: Vec<Revision>,
    current: Map<String, Value>,
    values: BTreeMap<String, Value>,
    bytes: u64,
}

/// An exclusive proposal. Drop it on failed delivery. Only `commit`
/// advances the visible state.
pub struct Proposal<'a> {
    history: &'a mut History,
    next: Revision,
    admitted: BTreeMap<String, Value>,
    bytes: u64,
}

impl History {
    /// Prepare an ordered set of observations at a new sequence. Omitted
    /// keys keep their prior values. Report explicit removals on retirement.
    ///
    /// # Errors
    /// Refuses missing initial sources, duplicates, invalid values,
    /// stale sequences and excessive history. Compact before retrying a
    /// full log only after the host has replaced its context baseline.
    pub fn prepare<'a>(
        &mut self,
        sequence: u64,
        observations: impl IntoIterator<Item = (&'a str, Reading<'a>)>,
    ) -> Result<Proposal<'_>, Invalid> {
        if self.through().is_some_and(|last| sequence <= last) {
            return Err(Invalid);
        }
        let mut seen = BTreeSet::new();
        let mut delta = Map::new();
        let mut admitted = BTreeMap::new();
        let mut bytes = self.bytes;
        let mut count = self.current.len();
        for (key, value) in observations {
            validate(key)?;
            if !seen.insert(key) || seen.len() > MAX_SOURCES {
                return Err(Invalid);
            }
            let previous = self.current.get(key);
            let hash = match value {
                Reading::Unavailable if self.log.is_empty() => return Err(Invalid),
                Reading::Unavailable => continue,
                Reading::Removed => {
                    if previous.is_none() {
                        continue;
                    }
                    count -= 1;
                    REMOVED.into()
                }
                Reading::Value(value) => {
                    let hash = if key.starts_with("api/") {
                        canonical::digest(value, ENTRY_BYTES)?
                    } else {
                        fingerprint(value)?
                    };
                    if previous.and_then(Value::as_str) == Some(hash.as_str()) {
                        continue;
                    }
                    count += usize::from(previous.is_none());
                    if !self.values.contains_key(&hash) && !admitted.contains_key(&hash) {
                        bytes = charge(bytes, value)?;
                        admitted.insert(hash.clone(), value.clone());
                    }
                    hash
                }
            };
            delta.insert(key.to_owned(), Value::String(hash));
        }
        if count > MAX_SOURCES {
            return Err(Invalid);
        }
        if self.log.is_empty() || !delta.is_empty() {
            bytes = charge(bytes, &delta)?;
        }
        Ok(Proposal {
            history: self,
            next: Revision { sequence, delta },
            admitted,
            bytes,
        })
    }

    /// Sequence of the last committed instruction event.
    #[must_use]
    pub fn through(&self) -> Option<u64> {
        self.log.last().map(|r| r.sequence)
    }

    /// Current value after all committed notices.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(self.current.get(key)?.as_str()?)
    }

    /// Read model-visible context for an earlier sequence in this epoch.
    /// Returns `None` for a boundary before the retained epoch.
    #[must_use]
    pub fn at(&self, sequence: u64) -> Option<BTreeMap<&str, &Value>> {
        if self.log.first()?.sequence > sequence {
            return None;
        }
        let mut values = BTreeMap::new();
        for event in self.log.iter().take_while(|r| r.sequence <= sequence) {
            for (key, hash) in &event.delta {
                if hash == REMOVED {
                    values.remove(key.as_str());
                } else {
                    values.insert(key.as_str(), self.values.get(hash.as_str()?)?);
                }
            }
        }
        Some(values)
    }
}

fn charge(bytes: u64, value: &impl serde::Serialize) -> Result<u64, Invalid> {
    let size = serde_json::to_vec(value).map_err(|_| Invalid)?.len() as u64;
    let next = bytes.saturating_add(size).saturating_add(80);
    if next > LIMIT {
        return Err(Invalid);
    }
    Ok(next)
}

impl Proposal<'_> {
    #[must_use]
    pub fn initial(&self) -> bool {
        self.history.log.is_empty()
    }

    /// Persist even an empty initial set. Later no-ops have no sequence.
    #[must_use]
    pub fn sequence(&self) -> Option<u64> {
        (self.initial() || !self.next.delta.is_empty()).then_some(self.next.sequence)
    }

    /// Source key to native digest or the string `removed`.
    #[must_use]
    pub fn delta(&self) -> &Map<String, Value> {
        &self.next.delta
    }

    #[must_use]
    pub fn additions(&self) -> &BTreeMap<String, Value> {
        &self.admitted
    }

    /// Changed values in observation order, for host-provided renderers.
    pub fn changes(&self) -> impl Iterator<Item = Change<'_>> {
        self.next.delta.iter().map(|(key, hash)| Change {
            key,
            previous: self.history.get(key),
            current: hash.as_str().and_then(|value| {
                self.admitted
                    .get(value)
                    .or_else(|| self.history.values.get(value))
            }),
        })
    }

    /// Acknowledge durable publication under the same host session and sequence.
    pub fn commit(self) {
        if self.sequence().is_none() {
            return;
        }
        let history = self.history;
        history.values.extend(self.admitted);
        history.bytes = self.bytes;
        recovery::apply(&mut history.current, &self.next.delta);
        history.log.push(self.next);
    }
}
/// Encode the ordered files for the optional `core/instructions` source.
/// Empty discovery means removal. Do not call this after an unavailable
/// read. Supply `Reading::Unavailable` instead.
///
/// # Errors
/// Refuses repeated or malformed sources and excessive content.
pub fn files(documents: &[super::Document]) -> Result<Option<Value>, Invalid> {
    if documents.is_empty() {
        return Ok(None);
    }
    let mut seen = BTreeSet::new();
    let mut entries = Vec::new();
    let mut bytes = 0;
    for doc in documents {
        let path = match &doc.source {
            super::Source::File(path) => {
                super::checked(path)?;
                path.to_str().ok_or(Invalid)?
            }
            super::Source::Remote(url)
                if url.starts_with("https://") || url.starts_with("http://") =>
            {
                url
            }
            super::Source::Remote(_) => return Err(Invalid),
        };
        if !seen.insert(path) || seen.len() > MAX_SOURCES || path.chars().any(char::is_control) {
            return Err(Invalid);
        }
        bytes = charge(charge(bytes, &path)?, &doc.body)?;
        entries.push(serde_json::json!({"path":path, "content":doc.body}));
    }
    Ok(Some(Value::Array(entries)))
}
