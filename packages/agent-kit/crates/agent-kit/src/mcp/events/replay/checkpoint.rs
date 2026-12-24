//! Restore retained positions across monotonic clock origins.
use super::{Duration, Instant, Replay, Result, Saved, Value, invalid};
use crate::{document, storage::LIMIT};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    version: u8,
    scope: String,
    definition: Value,
    arguments: Value,
    wall: Duration,
    floor: String,
    entries: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    cursor: String,
    age: Duration,
    id: String,
    timestamp: String,
    data: Value,
}

fn binding(scope: &str) -> bool {
    !scope.trim().is_empty() && scope.len() <= 4096 && !scope.chars().any(char::is_control)
}

fn cursor(token: &str) -> bool {
    token.len() == 32
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Replay {
    /// Save the replay range, including the cursor immediately before it.
    /// Bind `scope` to one approved publisher, principal and policy revision.
    /// Supply simultaneous monotonic and wall readings. Use the same wall
    /// clock epoch across restarts. Protect and atomically replace these
    /// private bytes in the host before publishing their cursors.
    ///
    /// # Errors
    /// Refuses missing or changed scopes, clock regression, future
    /// occurrences or a checkpoint larger
    /// than [`crate::storage::LIMIT`].
    pub fn checkpoint(&mut self, scope: &str, now: Instant, wall: Duration) -> Result<Vec<u8>> {
        if !binding(scope)
            || self.bytes as u64 > LIMIT
            || self
                .last_save
                .as_ref()
                .is_some_and(|(key, at, saved)| key != scope || now < *at || wall < *saved)
            || self.saved.back().is_some_and(|entry| entry.occurred > now)
        {
            return Err(invalid());
        }
        let state = Checkpoint {
            version: 1,
            scope: scope.into(),
            definition: self.definition.clone(),
            arguments: self.arguments.clone(),
            wall,
            floor: self.floor.clone(),
            entries: self
                .saved
                .iter()
                .map(|entry| Entry {
                    cursor: entry.after.clone(),
                    age: entry.age(now),
                    id: entry.event["eventId"].as_str().unwrap_or_default().into(),
                    timestamp: entry.event["timestamp"].as_str().unwrap_or_default().into(),
                    data: entry.event["data"].clone(),
                })
                .collect(),
        };
        let bytes = serde_json::to_vec(&state).map_err(|_| invalid())?;
        if bytes.len() as u64 > LIMIT {
            return Err(invalid());
        }
        self.last_save = Some((scope.into(), now, wall));
        Ok(bytes)
    }

    /// Restore into a fresh log built from the currently approved definition,
    /// arguments and retention limits. Reauthorize before loading. The host
    /// must authenticate the checkpoint and reject older generations. Elapsed
    /// downtime counts towards age limits. Reopen streams with fresh grants.
    ///
    /// # Errors
    /// Rejects nonempty logs, invalid or mismatched state, clock regression,
    /// duplicate positions or IDs and entries outside current retention limits.
    pub fn restore(
        mut self,
        scope: &str,
        now: Instant,
        wall: Duration,
        bytes: &[u8],
    ) -> Result<Self> {
        if !self.saved.is_empty()
            || self.last_save.is_some()
            || !binding(scope)
            || bytes.len() as u64 > LIMIT
        {
            return Err(invalid());
        }
        let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
        let value = document::parse_json_object(text).map_err(|_| invalid())?;
        let state: Checkpoint = serde_json::from_value(value).map_err(|_| invalid())?;
        if state.version != 1
            || state.scope != scope
            || state.definition != self.definition
            || state.arguments != self.arguments
            || !cursor(&state.floor)
            || state.entries.len() > self.capacity
        {
            return Err(invalid());
        }
        let elapsed = wall.checked_sub(state.wall).ok_or_else(invalid)?;
        let mut positions = BTreeSet::from([state.floor.clone()]);
        let mut ids = BTreeSet::new();
        let mut previous = Duration::MAX;
        for entry in state.entries {
            if !cursor(&entry.cursor)
                || !positions.insert(entry.cursor.clone())
                || entry.age > previous
            {
                return Err(invalid());
            }
            previous = entry.age;
            let (event, bytes) = self.prepare(&entry.id, &entry.timestamp, entry.data)?;
            if !ids.insert(entry.id) || bytes > self.budget - self.bytes {
                return Err(invalid());
            }
            self.bytes += bytes;
            self.saved.push_back(Saved {
                occurred: now,
                prior_age: entry.age.checked_add(elapsed).ok_or_else(invalid)?,
                after: entry.cursor,
                event,
                bytes,
            });
        }
        self.floor = state.floor;
        self.identity = std::sync::Arc::new(());
        self.last_save = Some((state.scope, now, wall));
        Ok(self)
    }
}
