use super::{Result, invalid};
use crate::storage;
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

/// A host-driven watch of one account's model-cache stamp. Only a changed
/// stamp suggests another native discovery pass. The cached models are
/// never treated as proof of availability.
pub struct CacheWatch {
    path: PathBuf,
    initial: Option<String>,
    deadline: Instant,
    terminal: Option<Refresh>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refresh {
    Waiting,
    Changed,
    Expired,
}

#[derive(Deserialize)]
struct Stamp {
    fetched_at: String,
}

fn read(path: &Path) -> Result<Option<String>> {
    let Some((bytes, _)) = storage::read_bounded(path, 4 * 1024 * 1024).map_err(|_| invalid())?
    else {
        return Ok(None);
    };
    let stamp = serde_json::from_slice::<Stamp>(&bytes).map_err(|_| invalid())?;
    if stamp.fetched_at.trim().is_empty() || stamp.fetched_at.len() > 128 {
        return Err(invalid());
    }
    Ok(Some(stamp.fetched_at))
}

impl CacheWatch {
    /// Capture a baseline before launching a provider. Supply its absolute
    /// account home and the optional cache partition, for example "editor".
    ///
    /// # Errors
    /// Rejects ambiguous or linked paths and malformed or oversized caches.
    pub fn start(home: &Path, partition: Option<&str>, deadline: Instant) -> Result<Self> {
        if !home.is_absolute()
            || home
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(invalid());
        }
        let name = match partition {
            Some(id)
                if !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
            {
                format!("models_cache.{id}.json")
            }
            Some(_) => return Err(invalid()),
            None => "models_cache.json".into(),
        };
        let path = home.join(name);
        let initial = read(&path)?;
        Ok(Self {
            path,
            initial,
            deadline,
            terminal: None,
        })
    }

    /// Check once on the host's schedule, without sleeping. Expiration
    /// leaves the first discovery intact. On change, repeat the query only
    /// if the original provider and account are still selected.
    ///
    /// # Errors
    /// Refuses a linked, unreadable, malformed or oversized cache.
    pub fn poll(&mut self, now: Instant) -> Result<Refresh> {
        if let Some(outcome) = self.terminal {
            return Ok(outcome);
        }
        let outcome = if now >= self.deadline {
            Refresh::Expired
        } else if read(&self.path)?.is_some_and(|stamp| Some(&stamp) != self.initial.as_ref()) {
            Refresh::Changed
        } else {
            return Ok(Refresh::Waiting);
        };
        self.terminal = Some(outcome);
        Ok(outcome)
    }
}
