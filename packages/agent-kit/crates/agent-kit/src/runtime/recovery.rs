//! Review provider ownership after a supervisor restart.
//!
//! Hold the host's writer lease, verify every record belongs to the same
//! private state directory and process namespace, and include registrations
//! with no children. A machine's display name can change during a launch.
//! This module never filters on that name, reads the process table or
//! signals a process.
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU32,
};

/// The host supplies an exact birth stamp, including a boot identity when
/// the native clock is relative to boot. Never substitute a display label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Birth<S> {
    pub pid: NonZeroU32,
    pub start: S,
}

/// A fresh check of one recorded birth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    /// Gone or replaced by a different birth.
    Gone,
    /// The host cannot verify this identity.
    Unknown,
}

/// One pass over a host's verified controller and launch receipts.
pub struct Inventory<S> {
    owners: BTreeSet<Birth<S>>,
    children: BTreeMap<Birth<S>, BTreeSet<Birth<S>>>,
}

impl<S> Default for Inventory<S> {
    fn default() -> Self {
        Self {
            owners: BTreeSet::new(),
            children: BTreeMap::new(),
        }
    }
}

impl<S: Ord + Clone> Inventory<S> {
    /// Include the supervisor even before it launches a provider. Multiple
    /// receipts for one birth share an observation within this pass.
    pub fn register(&mut self, owner: Birth<S>, providers: impl IntoIterator<Item = Birth<S>>) {
        for child in providers {
            self.children
                .entry(child)
                .or_default()
                .insert(owner.clone());
        }
        self.owners.insert(owner);
    }

    /// Inspect all owners before considering an individual provider. No
    /// candidate is returned when a probe fails. Repeat the scan after any
    /// change of lease, namespace, registration or ownership.
    ///
    /// # Errors
    /// Returns the host's observation error without a partial review.
    pub fn inspect<E>(
        &self,
        current: &Birth<S>,
        mut probe: impl FnMut(&Birth<S>) -> Result<State, E>,
    ) -> Result<Review<S>, E> {
        let mut review = Review {
            other_owner: false,
            uncertain: false,
            candidates: Vec::new(),
        };
        let mut held = BTreeSet::new();
        for owner in &self.owners {
            if owner == current {
                held.insert(owner);
                continue;
            }
            match probe(owner)? {
                State::Gone => continue,
                State::Running => review.other_owner = true,
                State::Unknown => review.uncertain = true,
            }
            held.insert(owner);
        }
        for (child, claims) in &self.children {
            if child.pid == current.pid
                || self.owners.contains(child)
                || claims.iter().any(|key| held.contains(key))
            {
                continue;
            }
            match probe(child)? {
                State::Running => review.candidates.push(child.clone()),
                State::Gone => {}
                State::Unknown => review.uncertain = true,
            }
        }
        Ok(review)
    }
}

/// Evidence from a single observation. Independent child cleanup and a
/// shared service stop require different scopes of ownership.
pub struct Review<S> {
    other_owner: bool,
    uncertain: bool,
    candidates: Vec<Birth<S>>,
}

impl<S> Review<S> {
    /// Another live supervisor shares the host's state.
    #[must_use]
    pub fn other_owner(&self) -> bool {
        self.other_owner
    }

    /// Retain records that could not be verified and retry on a later pass.
    #[must_use]
    pub fn uncertain(&self) -> bool {
        self.uncertain
    }

    /// A shared cleanup must wait for foreign and uncertain ownership.
    /// The caller still checks its own work and every resource receipt.
    #[must_use]
    pub fn blocks_shared_cleanup(&self) -> bool {
        self.other_owner || self.uncertain
    }

    /// Verified survivors with only departed owners. Revalidate their
    /// exact birth and authority immediately before any host action.
    /// Keep receipts until a later observation confirms absence.
    #[must_use]
    pub fn candidates(&self) -> &[Birth<S>] {
        &self.candidates
    }
}
