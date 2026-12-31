//! Batch and cache reads for one host-selected tenant and access scope.
use super::{Error, Secret};
use std::collections::{BTreeMap, BTreeSet};

/// Treat references as private metadata. The provider validates its own syntax.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reference {
    provider: String,
    path: String,
}

impl Reference {
    /// Construct a provider reference without contacting the provider.
    ///
    /// # Errors
    /// Rejects invalid slugs, multiline references and paths over 1024 UTF-16 units.
    pub fn new(provider: &str, path: &str) -> Result<Self, Error> {
        let provider = provider.trim();
        let path = path.trim();
        if provider.len() > 64
            || !provider.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !provider
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || path.is_empty()
            || path.contains(char::is_control)
            || path.encode_utf16().count() > 1024
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            provider: provider.into(),
            path: path.into(),
        })
    }

    #[must_use]
    pub fn provider(&self) -> &str {
        &self.provider
    }

    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Read an answer directly. Do not reuse or retain a cached answer.
    ///
    /// # Errors
    /// Refuses a missing, revoked, ambiguous or unreadable result.
    pub fn once(&self, driver: &mut impl Driver) -> Result<Secret, Error> {
        let revision = driver.revision(self).ok_or(Error::Provider)?;
        let mut values = driver.read(&self.provider, revision, &[self.path()]);
        if values.len() != 1 || driver.revision(self) != Some(revision) {
            return Err(Error::Provider);
        }
        values.pop().flatten().ok_or(Error::Provider)
    }
}

/// The host implements authorization and driver dispatch. A revision must
/// change whenever account, configuration or access changes. Never reuse it
/// across grant lifetimes. Check again at the actual read.
pub trait Driver {
    /// Return None for unconfigured, invalid, or unauthorized references.
    fn revision(&self, reference: &Reference) -> Option<u64>;

    /// Return one position per path. Do not surface provider errors or output.
    fn read(&mut self, provider: &str, revision: u64, paths: &[&str]) -> Vec<Option<Secret>>;
}

struct Cached {
    revision: u64,
    value: Option<Secret>,
}

/// One scope per cache. Evict explicitly when an account is revoked.
#[derive(Default)]
pub struct Cache {
    entries: BTreeMap<Reference, Cached>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Reuse,
    /// Probe again. A failed probe returns no value but leaves a prior
    /// successful value for the same configuration intact.
    Probe,
}

impl Cache {
    pub fn invalidate(&mut self, refs: &[Reference]) {
        for key in refs {
            self.entries.remove(key);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Group uncached paths by provider and revision. Return results in
    /// request order, including repeats. Cache misses and failed reads too.
    /// Set a total distinct reference budget for this scope.
    ///
    /// # Errors
    /// Rejects batches that would exceed the budget before any provider I/O.
    pub fn read<'a>(
        &'a mut self,
        driver: &mut impl Driver,
        refs: &[Reference],
        mode: Mode,
        limit: usize,
    ) -> Result<Vec<Option<&'a Secret>>, Error> {
        let mut seen = BTreeSet::new();
        let mut extra = 0usize;
        for key in refs {
            if seen.insert(key) && !self.entries.contains_key(key) {
                extra += 1;
            }
        }
        if self.entries.len().saturating_add(extra) > limit {
            return Err(Error::Limit);
        }
        let mut batches = BTreeMap::<(&str, u64), Vec<&Reference>>::new();
        for key in refs {
            if !seen.remove(key) {
                continue;
            }
            let revision = driver.revision(key);
            if self
                .entries
                .get(key)
                .is_some_and(|c| Some(c.revision) != revision)
            {
                self.entries.remove(key);
            }
            if let Some(stamp) = revision
                && (mode == Mode::Probe || !self.entries.contains_key(key))
            {
                batches
                    .entry((key.provider(), stamp))
                    .or_default()
                    .push(key);
            }
        }
        let mut missed = BTreeSet::new();
        for ((provider, revision), keys) in batches {
            let paths: Vec<_> = keys.iter().map(|key| key.path()).collect();
            let values = driver.read(provider, revision, &paths);
            let aligned = values.len() == keys.len();
            let mut answers = values.into_iter();
            for key in keys {
                let value = if aligned {
                    answers.next().flatten()
                } else {
                    None
                };
                if value.is_none() {
                    missed.insert(key);
                    if mode == Mode::Probe && self.entries.contains_key(key) {
                        continue;
                    }
                }
                self.entries.insert(key.clone(), Cached { revision, value });
            }
        }
        Ok(refs
            .iter()
            .map(|key| {
                let value = self.entries.get(key)?;
                if missed.contains(key) || driver.revision(key) != Some(value.revision) {
                    return None;
                }
                value.value.as_ref()
            })
            .collect())
    }
}
