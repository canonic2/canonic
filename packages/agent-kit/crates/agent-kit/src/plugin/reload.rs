//! Swap a reviewed replacement into an existing dispatch slot.
use super::{Error, Plugin, Value};
use std::sync::Arc;

#[derive(PartialEq)]
struct Identity {
    id: String,
    location: Value,
}

/// Opaque identity for exactly one loaded instance. Retain it alongside
/// reviewed tools and routes to invalidate stale work after a reload.
#[derive(Clone)]
pub struct Generation(Arc<Identity>);

impl Generation {
    pub(super) fn new(id: &str, location: &Value) -> Self {
        Self(Arc::new(Identity {
            id: id.into(),
            location: location.clone(),
        }))
    }
}

/// The active process is unambiguous even if retiring a child failed.
/// The inner result reports only the discarded process's cleanup.
pub enum Reload {
    Retained(Result<(), Error>),
    Replaced(Result<(), Error>),
}

impl Plugin {
    #[must_use]
    pub fn generation(&self) -> Generation {
        self.generation.clone()
    }

    #[must_use]
    pub fn current(&self, generation: &Generation) -> bool {
        Arc::ptr_eq(&self.generation.0, &generation.0)
    }

    /// Start and test the candidate separately, under an isolated policy.
    /// Activation requires this exact prior generation, matching plugin ID
    /// and location, an available candidate and a successful publication.
    /// The callback can review the manifest and persist a package lock.
    /// Return false on failure. No await separates publication from the
    /// swap. Cancellation during cleanup cannot undo an accepted change.
    pub async fn reload(
        &mut self,
        prior: &Generation,
        mut candidate: Self,
        publish: impl FnOnce(&Self) -> bool,
    ) -> Reload {
        if !self.current(prior)
            || self.generation.0 != candidate.generation.0
            || candidate.child.is_none()
            || !publish(&candidate)
        {
            return Reload::Retained(candidate.close().await);
        }
        std::mem::swap(self, &mut candidate);
        Reload::Replaced(candidate.close().await)
    }
}
