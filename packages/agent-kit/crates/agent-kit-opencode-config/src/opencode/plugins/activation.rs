//! Ordered plugin lifetimes within one host-selected location.
use super::{BTreeSet, Invalid, valid};
use std::{collections::BTreeMap, sync::Arc};

/// A reviewed identity. Change the revision whenever executable bytes,
/// options, effective grants or the source identity change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    pub id: String,
    pub revision: String,
}

/// A fresh instance for every successful load, including restoration.
pub struct Instance<T> {
    pub revision: Revision,
    pub value: T,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Active,
    Restored,
    Failed,
    Disabled,
}

pub struct Slot<T> {
    selected: Revision,
    running: Option<Arc<Instance<T>>>,
    status: Status,
}

impl<T> Slot<T> {
    fn owns(&self, instance: &Arc<Instance<T>>) -> bool {
        self.running()
            .is_some_and(|live| Arc::ptr_eq(instance, live))
    }

    #[must_use]
    pub fn selected(&self) -> &Revision {
        &self.selected
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.status
    }

    /// A restored instance has its own revision. Check that revision
    /// before granting access. Do not use the failed selection's grants.
    #[must_use]
    pub fn running(&self) -> Option<&Arc<Instance<T>>> {
        self.running.as_ref()
    }
}

/// Failures are reported in operation order. They may contain private
/// host details. A failed retirement never reactivates the old instance.
pub enum Failure<E> {
    Retire(Revision, E),
    Load(Revision, E),
    Restore(Revision, E),
}

/// One independently authorized list. Supply disposal and initialization
/// from the embedding runtime. No modules are resolved or executed here.
pub struct Activation<T> {
    slots: Vec<Slot<T>>,
}

impl<T> Default for Activation<T> {
    fn default() -> Self {
        Self { slots: Vec::new() }
    }
}

impl<T> Activation<T> {
    #[must_use]
    pub fn slots(&self) -> &[Slot<T>] {
        &self.slots
    }

    /// Capture this exact instance for an admitted callback. A replacement
    /// can retire its registrations while the callback retains its handle.
    #[must_use]
    pub fn instance(&self, id: &str) -> Option<Arc<Instance<T>>> {
        self.slots
            .iter()
            .find(|slot| slot.selected.id == id)?
            .running
            .clone()
    }

    #[must_use]
    pub fn current(&self, instance: &Arc<Instance<T>>) -> bool {
        self.slots.iter().any(|slot| slot.owns(instance))
    }

    /// Withdraw a failed transform and return it for host cleanup. Ignore
    /// late failures. Suppress reactivation until its revision changes.
    #[must_use]
    pub fn disable(&mut self, instance: &Arc<Instance<T>>) -> Option<Arc<Instance<T>>> {
        let slot = self.slots.iter_mut().find(|slot| slot.owns(instance))?;
        slot.status = Status::Disabled;
        slot.running.take()
    }

    /// Keep the identical ordered prefix. Retire the remaining instances
    /// in reverse, then activate the new suffix in order. On setup failure,
    /// ask the host before loading a previous working revision again.
    ///
    /// Supply an empty list for shutdown. Complete the transition under the
    /// host's exclusive writer. Cancellation leaves a partial list and drops
    /// outstanding handles, so use drop-safe resources and reconcile before
    /// accepting new work. Use separate lists for different principals.
    ///
    /// # Errors
    /// Rejects duplicate or malformed identities before any side effect.
    pub async fn reconcile<E>(
        &mut self,
        selected: &[Revision],
        mut retire: impl AsyncFnMut(Arc<Instance<T>>) -> Result<(), E>,
        mut load: impl AsyncFnMut(&Revision) -> Result<T, E>,
        mut restore: impl FnMut(&Revision) -> bool,
    ) -> Result<Vec<Failure<E>>, Invalid> {
        let mut ids = BTreeSet::new();
        for item in selected {
            if !valid(&item.id) || !valid(&item.revision) || !ids.insert(&item.id) {
                return Err(Invalid);
            }
        }
        let prefix = selected
            .iter()
            .zip(&self.slots)
            .take_while(|(item, slot)| **item == slot.selected)
            .count();
        let mut failures = Vec::new();
        let mut previous = BTreeMap::new();
        for mut slot in self.slots.split_off(prefix).into_iter().rev() {
            let fallback = if let Some(instance) = slot.running.take() {
                let revision = instance.revision.clone();
                if let Err(error) = retire(instance).await {
                    failures.push(Failure::Retire(revision.clone(), error));
                }
                Some(revision)
            } else {
                None
            };
            previous.insert(slot.selected.id.clone(), (slot, fallback));
        }
        for next in &selected[prefix..] {
            let mut fallback = None;
            if let Some((slot, revision)) = previous.remove(&next.id) {
                if slot.status == Status::Disabled && slot.selected == *next {
                    self.slots.push(slot);
                    continue;
                }
                fallback = revision;
            }
            let mut slot = Slot {
                selected: next.clone(),
                running: None,
                status: Status::Failed,
            };
            match load(next).await {
                Ok(value) => {
                    slot.status = Status::Active;
                    slot.running = Some(Arc::new(Instance {
                        revision: next.clone(),
                        value,
                    }));
                }
                Err(error) => {
                    failures.push(Failure::Load(next.clone(), error));
                    if let Some(prior) = fallback.filter(&mut restore) {
                        match load(&prior).await {
                            Ok(value) => {
                                slot.status = Status::Restored;
                                slot.running = Some(Arc::new(Instance {
                                    revision: prior,
                                    value,
                                }));
                            }
                            Err(error) => failures.push(Failure::Restore(prior, error)),
                        }
                    }
                }
            }
            self.slots.push(slot);
        }
        Ok(failures)
    }
}
