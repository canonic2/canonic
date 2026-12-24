//! Replay verified deltas and create a replacement log before retiring one.
use super::{History, Invalid, MAX_SOURCES, Map, REMOVED, Reading, Value};

pub(super) fn apply(current: &mut Map<String, Value>, delta: &Map<String, Value>) {
    for (key, hash) in delta {
        if hash == REMOVED {
            current.shift_remove(key);
        } else {
            current.insert(key.clone(), hash.clone());
        }
    }
}

impl History {
    /// Apply an initial snapshot or one `instructionDelta` from the
    /// host's ordered session journal. Supply a private hash-to-value
    /// resolver for this session, including previously admitted content.
    /// Start recovery with an empty history. Replay the entire retained
    /// epoch before exposing it to any prompt.
    ///
    /// # Errors
    /// Refuses a malformed, out-of-order, redundant or unverifiable event.
    /// The current history remains unchanged on failure. Continuity and
    /// session identity must be verified by the host.
    pub fn replay<'a>(
        &mut self,
        sequence: u64,
        delta: &Map<String, Value>,
        resolve: impl Fn(&str) -> Option<&'a Value>,
    ) -> Result<(), Invalid> {
        if delta.len() > MAX_SOURCES {
            return Err(Invalid);
        }
        let mut observations = Vec::with_capacity(delta.len());
        for (key, value) in delta {
            super::validate(key)?;
            let token = value.as_str().ok_or(Invalid)?;
            let reading = if token == REMOVED {
                Reading::Removed
            } else {
                if token.len() != 64
                    || !token
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(Invalid);
                }
                Reading::Value(resolve(token).ok_or(Invalid)?)
            };
            observations.push((key.as_str(), reading));
        }
        let proposal = self.prepare(sequence, observations)?;
        if proposal.sequence().is_none() || proposal.delta() != delta {
            return Err(Invalid);
        }
        proposal.commit();
        Ok(())
    }

    /// Prepare a replacement that excludes everything from `boundary`
    /// onward. A boundary at or before the epoch starts a fresh history.
    /// The original remains usable until the host durably commits a revert.
    ///
    /// # Errors
    /// Rejects an inconsistent retained log.
    pub fn rewind(&self, boundary: u64) -> Result<Self, Invalid> {
        let mut next = Self::default();
        for event in self.log.iter().take_while(|r| r.sequence < boundary) {
            next.replay(event.sequence, &event.delta, |hash| self.values.get(hash))?;
        }
        Ok(next)
    }

    /// Stage the current values as the entire initial revision of a new
    /// epoch. Commit after replacing the baseline in the model's context
    /// and in durable storage. Omit earlier values when retiring that epoch.
    ///
    /// # Errors
    /// Refuses a missing baseline or a sequence before the last notice.
    pub fn compact(&self, sequence: u64) -> Result<Self, Invalid> {
        if self.through().is_none_or(|last| sequence < last) {
            return Err(Invalid);
        }
        let mut next = Self::default();
        next.replay(sequence, &self.current, |hash| self.values.get(hash))?;
        Ok(next)
    }

    /// Initial revision and subsequent notices for replacing an epoch
    /// or transferring an approved branch. Supply `values` separately.
    pub fn revisions(&self) -> impl Iterator<Item = (u64, &Map<String, Value>)> {
        self.log.iter().map(|event| (event.sequence, &event.delta))
    }

    /// All distinct values referenced in this epoch, including superseded
    /// content. Store them in the host's private, scoped blob store.
    #[must_use]
    pub fn values(&self) -> &std::collections::BTreeMap<String, Value> {
        &self.values
    }
}
