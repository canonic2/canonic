//! Package state under an application-owned exclusive lease. Loading a
//! cached release and checking for updates are independent decisions.
//! Verify provenance, source policy and activation before committing.
use super::{
    Invalid, Value,
    package::{Range, Target, commit, exact},
    valid,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

#[derive(PartialEq, Eq, Clone, Serialize, Deserialize)]
pub struct Release {
    /// Canonical source from the resolver. Never include credentials.
    pub source: String,
    /// Exact npm version or full Git object ID.
    pub revision: String,
    /// Lowercase SHA-256 of the reviewed immutable package.
    pub digest: String,
}

impl Release {
    fn valid(&self, target: &Target<'_>) -> bool {
        if !valid(&self.source)
            || self.digest.len() != 64
            || !self
                .digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return false;
        }
        match target {
            Target::Npm { name, selector } => {
                let Some(version) = exact(&self.revision) else {
                    return false;
                };
                self.source == *name
                    && !self.revision.starts_with('v')
                    && selector.is_none_or(|s| {
                        if let Some(pin) = exact(s) {
                            version == pin
                        } else if let Ok(range) = Range::parse(s) {
                            range.matches(&version)
                        } else {
                            super::package::component(s)
                        }
                    })
            }
            Target::Git { repository, .. } | Target::GitRange { repository, .. } => {
                self.source == repository.url()
                    && commit(&self.revision)
                    && !self.revision.bytes().any(|b| b.is_ascii_uppercase())
                    && repository
                        .branch()
                        .filter(|b| commit(b))
                        .is_none_or(|b| b.eq_ignore_ascii_case(&self.revision))
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Installed {
    active: Release,
    previous: Option<Release>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Lock {
    scope: String,
    packages: BTreeMap<String, Installed>,
}

pub struct Packages {
    state: Lock,
    epoch: Arc<()>,
}

pub enum Lookup<'a> {
    Install,
    Pinned(&'a Release),
    Check(&'a Release),
}

/// No change takes effect until the host commits a proposal.
pub struct Change {
    epoch: Arc<()>,
    target: String,
    replacement: Option<Release>,
}

impl Change {
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }
    #[must_use]
    pub fn replacement(&self) -> Option<&Release> {
        self.replacement.as_ref()
    }
}

impl Packages {
    /// # Errors
    /// Supply a private scope for one trust domain.
    pub fn new(scope: String) -> Result<Self, Invalid> {
        if !valid(&scope) {
            return Err(Invalid);
        }
        Ok(Self {
            state: Lock {
                scope,
                packages: BTreeMap::new(),
            },
            epoch: Arc::new(()),
        })
    }

    /// # Errors
    /// Rejects inconsistent releases, cross-scope imports and invalid pins.
    /// Revalidate all stored bytes, access and policies before execution.
    pub fn restore(scope: &str, lock: Value) -> Result<Self, Invalid> {
        let state: Lock = serde_json::from_value(lock).map_err(|_| Invalid)?;
        if !valid(scope) || scope != state.scope {
            return Err(Invalid);
        }
        for (name, installed) in &state.packages {
            let target = Target::parse(name)?;
            if !installed.active.valid(&target)
                || installed.previous.as_ref().is_some_and(|prior| {
                    !prior.valid(&target) || prior.revision == installed.active.revision
                })
            {
                return Err(Invalid);
            }
        }
        Ok(Self {
            state,
            epoch: Arc::new(()),
        })
    }

    /// # Errors
    /// Reports an unserializable record.
    pub fn snapshot(&self) -> Result<Value, Invalid> {
        serde_json::to_value(&self.state).map_err(|_| Invalid)
    }

    pub fn list(&self) -> impl Iterator<Item = (&str, &Release)> {
        self.state
            .packages
            .iter()
            .map(|(name, installed)| (name.as_str(), &installed.active))
    }

    /// # Errors
    /// Only remote package targets participate in update checks.
    pub fn lookup(&self, name: &str) -> Result<Lookup<'_>, Invalid> {
        let target = Target::parse(name)?;
        Ok(match self.state.packages.get(name) {
            None => Lookup::Install,
            Some(installed) if target.pinned() => Lookup::Pinned(&installed.active),
            Some(installed) => Lookup::Check(&installed.active),
        })
    }

    /// Compare the resolver's approved selection. A changed tag can
    /// intentionally move backwards. Let the host decide whether to apply
    /// any proposed change. Checks alone never alter a release.
    ///
    /// # Errors
    /// Rejects invalid revisions, source, pin or range mismatches, and
    /// different bytes reported under the same revision. Use
    /// [`Self::consider_tag`] for a Git range.
    pub fn consider(&self, name: &str, release: Release) -> Result<Option<Change>, Invalid> {
        let target = Target::parse(name)?;
        if matches!(target, Target::GitRange { .. }) || !release.valid(&target) {
            return Err(Invalid);
        }
        self.proposal(name, release)
    }

    /// Prepare a Git range release after the host verified that the
    /// supplied tag points to this exact commit and approved its bytes.
    ///
    /// # Errors
    /// Refuses missing range selectors, mismatched versions, invalid Git
    /// releases and changed bytes for the same commit.
    pub fn consider_tag(
        &self,
        name: &str,
        tag: &str,
        release: Release,
    ) -> Result<Option<Change>, Invalid> {
        let target = Target::parse(name)?;
        let Target::GitRange { selector, .. } = &target else {
            return Err(Invalid);
        };
        if !Range::parse(selector)?.matches(&exact(tag).ok_or(Invalid)?) || !release.valid(&target)
        {
            return Err(Invalid);
        }
        self.proposal(name, release)
    }

    fn proposal(&self, name: &str, release: Release) -> Result<Option<Change>, Invalid> {
        if let Some(current) = self.state.packages.get(name) {
            if release == current.active {
                return Ok(None);
            }
            if std::iter::once(&current.active)
                .chain(&current.previous)
                .any(|old| old.revision == release.revision && old != &release)
            {
                return Err(Invalid);
            }
        }
        Ok(Some(self.change(name, Some(release))))
    }

    fn change(&self, name: &str, replacement: Option<Release>) -> Change {
        Change {
            epoch: Arc::clone(&self.epoch),
            target: name.to_owned(),
            replacement,
        }
    }

    #[must_use]
    pub fn rollback(&self, name: &str) -> Option<Change> {
        Some(self.change(name, Some(self.state.packages.get(name)?.previous.clone()?)))
    }

    #[must_use]
    pub fn remove(&self, name: &str) -> Option<Change> {
        self.state
            .packages
            .contains_key(name)
            .then(|| self.change(name, None))
    }

    /// Publish a reviewed change after successful staging and health
    /// checks. Persist the next lock before changing in-memory state.
    /// Discard the proposal on failure. Replan concurrent changes.
    ///
    /// # Errors
    /// Rejects stale or foreign proposals. A failed atomic write leaves
    /// the active version intact.
    pub fn publish(
        &mut self,
        change: Change,
        save: impl FnOnce(Value) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        if !Arc::ptr_eq(&self.epoch, &change.epoch) {
            return Err(Invalid);
        }
        let mut state = self.state.clone();
        let previous = state
            .packages
            .remove(&change.target)
            .map(|installed| installed.active);
        if let Some(active) = change.replacement {
            state
                .packages
                .insert(change.target, Installed { active, previous });
        }
        save(serde_json::to_value(&state).map_err(|_| Invalid)?)?;
        self.state = state;
        self.epoch = Arc::new(());
        Ok(())
    }
}
