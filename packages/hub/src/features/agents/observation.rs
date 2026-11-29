//! Bounded host-status cache; it never changes agent records or the task.

use super::model::{Observation, Observations};
use crate::features::task::storage::Reference;
use crate::workspaces::{Error, Result, storage};

const BYTES: usize = 256 * 1024;
const RECORDS: usize = 64;

pub(crate) fn load(reference: Option<&Reference>) -> Result<Observations> {
    let Some(reference) = reference else {
        return Ok(Observations::default());
    };
    storage::verify(&reference.directory)?;
    let file = reference.directory.path.join("observations.json");
    if !file.try_exists()? {
        return Ok(Observations::default());
    }
    let bytes = storage::read(&file)?;
    if bytes.len() > BYTES {
        return Err(Error::new(
            "corrupt_state",
            "agent observation cache exceeds 256 KiB",
        ));
    }
    storage::decode(&bytes)
}

fn save(reference: &Reference, cache: &Observations) -> Result<()> {
    storage::verify(&reference.directory)?;
    let bytes = storage::encode(cache)?;
    if bytes.len() > BYTES || cache.records.len() > RECORDS {
        return Err(Error::new(
            "corrupt_state",
            "agent observation cache reached its bound",
        ));
    }
    storage::atomic(&reference.directory.path.join("observations.json"), &bytes)
}

/// Writers call this while holding the workspace mutex. Read-only callers
/// must not prune persisted entries against an older snapshot.
pub(crate) fn retain(cache: &mut Observations, doc: &crate::features::task::model::Document) {
    cache.records.retain(|id, _| doc.agents.contains_key(id));
}

/// Observations are replaceable, never ownership receipts. Age them out
/// rather than letting old agents deny new saves.
fn compact(cache: &mut Observations) -> Result<()> {
    while cache.records.len() > RECORDS || storage::encode(cache)?.len() > BYTES {
        let Some(oldest) = cache
            .records
            .iter()
            .min_by_key(|(id, value)| (value.observed_at, *id))
            .map(|(id, _)| id.clone())
        else {
            return Err(Error::new(
                "corrupt_state",
                "agent observation cache metadata exceeds its bound",
            ));
        };
        cache.records.remove(&oldest);
        cache.evictions = cache.evictions.saturating_add(1);
    }
    Ok(())
}

/// A short cache-only lock never spans host I/O or becomes a record writer.
pub(crate) fn transaction<T>(
    reference: &Reference,
    change: impl FnOnce(&mut Observations) -> Result<T>,
) -> Result<T> {
    storage::verify(&reference.directory)?;
    let mut options = storage::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW);
    }
    let file = options.open(reference.directory.path.join("observations.lock"))?;
    file.try_lock().map_err(|_| {
        Error::new(
            "agent_busy",
            "another short observation update is in progress; refresh again",
        )
    })?;
    let mut cache = load(Some(reference))?;
    let before = cache.clone();
    let result = change(&mut cache)?;
    compact(&mut cache)?;
    if cache != before {
        if cache.sequence == before.sequence {
            cache.sequence = cache
                .sequence
                .checked_add(1)
                .ok_or_else(|| Error::new("corrupt_state", "observation sequence exhausted"))?;
        }
        save(reference, &cache)?;
    }
    Ok(result)
}

pub(crate) fn update(cache: &mut Observations, observation: Observation) -> Result<()> {
    if serde_json::to_vec(&observation)?.len() > 4096 {
        return Err(Error::new(
            "agent_unavailable",
            "host observation exceeds its metadata bound",
        ));
    }
    cache.sequence = cache
        .sequence
        .checked_add(1)
        .ok_or_else(|| Error::new("corrupt_state", "observation sequence exhausted"))?;
    cache
        .records
        .insert(observation.agent_id.clone(), observation);
    compact(cache)
}

/// A durable record commit is already published; cache maintenance failures
/// are reported separately and never turn it into an apparent failure.
pub(crate) fn retire(
    reference: &Reference,
    doc: &crate::features::task::model::Document,
) -> Result<()> {
    if !reference
        .directory
        .path
        .join("observations.json")
        .try_exists()?
    {
        return Ok(());
    }
    transaction(reference, |cache| {
        retain(cache, doc);
        Ok(())
    })
}

#[cfg(test)]
mod tests;
