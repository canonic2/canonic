//! In-place commits whose cost follows the records they touch.
//!
//! [`Store::update`] lets a change edit the committed registry directly while
//! its record families save the original of each record it touches. The commit
//! then stamps, converts, compares and encodes only those records and the small
//! whole-value fields; unrelated history is neither copied, compared, encoded
//! nor dropped. A refused change or commit puts every touched record back.
//!
//! The entry joins the journal writer's queue ([`super::writer`]).
//! [`Store::update`] waits for it to be durable while holding the store;
//! [`Store::update_pending`] returns at once, so its caller can release the
//! store and wait outside it, letting later commits join the same flush.

use super::{Error, Registry, Result, Store, Version, journal, portability, regular};
use crate::execution::graph::{Book, ExecutionPhase};
#[cfg(debug_assertions)]
use crate::workspaces::model::unscanned;
use crate::workspaces::model::{Fields, Indexed, Originals, Records};
use portability::Stored;
use std::{collections::BTreeMap, path::Path, sync::Arc};

/// A commit queued for the journal: its ticket, whether every earlier entry
/// was durable when it was queued, and what restores the registry when its
/// own flush fails.
struct Queued {
    ticket: u64,
    alone: bool,
    originals: Originals,
    fields: Fields,
}

impl Store {
    /// Applies `change` to the committed registry in place and commits what
    /// it changed, as one durable journal entry; a change that leaves every
    /// record and field as it was commits nothing. A failed change or commit
    /// restores the registry exactly.
    pub(crate) fn update<T>(
        &mut self,
        change: impl FnOnce(&mut Registry) -> Result<T>,
    ) -> Result<T> {
        self.refuse_fenced()?;
        self.update_unfenced(false, change)
    }

    /// [`Store::update`] that returns once the entry is queued. Callers may
    /// keep reading the registry, which holds the change, then release the
    /// store and wait on the [`super::Pending`] before any effect the commit
    /// authorizes. Later commits queue behind this one and share its flush.
    /// A failed flush poisons the writer and leaves memory ahead of the
    /// journal; the next writer replays the durable state.
    pub(crate) fn update_pending<T>(
        &mut self,
        change: impl FnOnce(&mut Registry) -> Result<T>,
    ) -> Result<(T, super::Pending)> {
        self.refuse_fenced()?;
        let (value, queued) = self.apply(false, change)?;
        let pending = queued.map_or_else(super::Pending::none, |queued| {
            super::Pending::of(&self.writer, queued.ticket)
        });
        Ok((value, pending))
    }

    /// [`Store::update`] that commits a new entry even when nothing changed.
    #[cfg(test)]
    pub(crate) fn update_forced<T>(
        &mut self,
        change: impl FnOnce(&mut Registry) -> Result<T>,
    ) -> Result<T> {
        self.refuse_fenced()?;
        self.update_unfenced(true, change)
    }

    /// [`Store::update`] for a caller done with the store: releases `store`
    /// before waiting for the entry to be durable, so later commits can join
    /// its flush. Returns once durable, like [`Store::update`].
    pub(crate) fn commit_released<T>(
        mut store: std::sync::MutexGuard<'_, Self>,
        change: impl FnOnce(&mut Registry) -> Result<T>,
    ) -> Result<T> {
        let (value, pending) = store.update_pending(change)?;
        drop(store);
        pending.wait()?;
        Ok(value)
    }

    fn refuse_fenced(&self) -> Result<()> {
        if self.handover_fenced {
            return Err(Error::new(
                "handover_fenced",
                "this writer permanently transferred its authority",
            ));
        }
        Ok(())
    }

    /// The commit of [`Store::update`] without its fence check, for the
    /// commit that sets the fence itself.
    pub(super) fn update_unfenced<T>(
        &mut self,
        force: bool,
        change: impl FnOnce(&mut Registry) -> Result<T>,
    ) -> Result<T> {
        let (value, queued) = self.apply(force, change)?;
        let Some(queued) = queued else {
            return Ok(value);
        };
        // Nothing queues behind this entry while the store is held, so this
        // waiter flushes it together with any released commits before it.
        if let Err(error) = self.writer.wait(queued.ticket) {
            self.poisoned = true;
            // A flush of this entry alone failed: memory can return to the
            // durable state exactly.
            if queued.alone {
                self.state.revert(queued.originals, queued.fields);
                // The owned work held now is the durable state's again.
                self.refresh_owner();
            }
            return Err(error);
        }
        self.compact_if_due();
        Ok(value)
    }

    /// Applies `change` and queues its entry; `None` when it changed nothing.
    /// A refused change or commit restores the registry.
    fn apply<T>(
        &mut self,
        force: bool,
        change: impl FnOnce(&mut Registry) -> Result<T>,
    ) -> Result<(T, Option<Queued>)> {
        // Released commits may have left a compaction due. Compaction checks
        // that memory matches the journal and can fence writes on failure.
        self.compact_if_due();
        if self.writer.failed().is_some() {
            self.poisoned = true;
        }
        if self.poisoned {
            return Err(Error::new(
                "recovery_required",
                "a durable write failed; restart and inspect the journal",
            ));
        }
        let fields = self.state.fields();
        #[cfg(debug_assertions)]
        let (before, resolved_before) =
            unscanned(|| (self.debug_stored_state(), self.state.clone()));
        self.state.track();
        let changed = change(&mut self.state).inspect(|_| stamp_touched(&mut self.state));
        let originals = match self.state.take_originals() {
            Ok(originals) => originals,
            Err(error) => {
                // Memory no longer matches the journal and cannot be put
                // back; the next writer replays the durable state. Readers
                // keep the last committed version, marked poisoned.
                self.poisoned = true;
                self.versions.publish_poisoned();
                return Err(error);
            }
        };
        let value = match changed {
            Ok(value) => value,
            Err(error) => {
                self.state.revert(originals, fields);
                return Err(error);
            }
        };
        // Debug builds, which every test runs, require the touched-record
        // delta to reproduce the whole committed registry and the result to
        // pass the complete validation replay applies.
        #[cfg(debug_assertions)]
        let check = |store: &Self, changes: &journal::Changes| {
            unscanned(|| {
                assert!(store.state.indexes_exact(), "a record index drifted");
                changes.check(&before, &store.debug_stored_state())?;
                super::check_rewrite(&store.state, &resolved_before)
            })
        };
        #[cfg(not(debug_assertions))]
        let check = |_: &Self, _: &journal::Changes| Ok(());
        match self.commit_touched(&originals, &fields, force, check) {
            Ok(None) => Ok((value, None)),
            Ok(Some((ticket, alone))) => Ok((
                value,
                Some(Queued {
                    ticket,
                    alone,
                    originals,
                    fields,
                }),
            )),
            Err(error) => {
                self.state.revert(originals, fields);
                Err(error)
            }
        }
    }

    /// Queues the touched records of the registry, which already holds their
    /// new values, as the next journal entry. `check` sees the changes before
    /// they are encoded. Returns the entry's ticket and whether every earlier
    /// entry was durable, or `None` when nothing changed.
    fn commit_touched(
        &mut self,
        originals: &Originals,
        fields: &Fields,
        force: bool,
        check: impl FnOnce(&Self, &journal::Changes) -> Result<()>,
    ) -> Result<Option<(u64, bool)>> {
        if self.lease.is_none() {
            return Err(Error::new(
                "read_only",
                "inspection cannot commit registry changes",
            ));
        }
        let _traced = crate::interface::trace::span("state.commit");
        if self.poisoned {
            return Err(Error::new(
                "recovery_required",
                "a durable write failed; restart and inspect the journal",
            ));
        }
        if !super::identity(&self.root)?.matches(&self.native_identity) {
            return Err(Error::new("path_replaced", "data root was replaced"));
        }
        let project = super::super::project::root_of(&self.root).to_owned();
        let plans = self.touched_plans(&project, originals);
        let mut changes = journal::Changes::default();
        self.record_changes(&project, originals, fields, &plans, &mut changes)?;
        if changes.is_empty() && !force {
            return Ok(None);
        }
        let state = &mut self.state;
        // Workspace registrations and tombstones are outside the outcome
        // budget, so creating or keeping a workspace never fills it.
        let total = state.outcomes() + state.controls.len();
        let created = originals
            .operations
            .iter()
            .filter(|(id, o)| o.is_none() && !state.workspace_operation(id))
            .count();
        let over_capacity = total > 4096 || {
            let promised = total + state.reserved_controls();
            promised > 4096 || (created > 0 && promised + 8 > 4096)
        };
        if over_capacity {
            return Err(Error::new(
                "runtime_capacity",
                "outcome capacity is reserved for exact stop and recovery controls",
            ));
        }
        state.sequence = fields
            .sequence
            .checked_add(1)
            .ok_or_else(|| Error::new("state_limit", "sequence exhausted"))?;
        changes.field(&["sequence"], &fields.sequence, &state.sequence, |_| false)?;
        crate::workspaces::manager::handover::validate_after(state, fields.handover.as_ref())?;
        check(self, &changes)?;
        let settled = self.committed_records(&project, originals)?;
        crate::interface::trace::count("state.commit.records", touched_count(originals));
        let (digest, mut bytes) = changes.line(&self.root_id, &self.digest, self.state.sequence)?;
        bytes.push(b'\n');
        regular(&self.journal_path)?;
        // The journal as written, or as this writer's queued entries will
        // leave it, whichever is longer.
        let length = std::fs::metadata(&self.journal_path)?.len();
        let length = usize::try_from(length)
            .unwrap_or(usize::MAX)
            .max(self.journal_bytes);
        super::journal_room(length, &self.state, bytes.len())?;
        // Memory now holds what a reader of the journal will: committed
        // locations, without runtime identities.
        for settle in settled {
            settle(&mut self.state);
        }
        for (id, stored) in plans {
            if let (Some(resolved), Some(stored)) = (self.state.node_plans.get(&id), stored) {
                self.resolved_node_plans
                    .insert(id.clone(), Arc::clone(resolved));
                self.stored_node_plans.insert(id, stored);
            } else {
                self.resolved_node_plans.remove(&id);
                self.stored_node_plans.remove(&id);
            }
        }
        // A segment drops the bundles this entry retires once it is durable.
        self.history_due.extend(
            originals
                .history
                .iter()
                .filter(|(id, _)| !self.state.history.contains_key(id.as_str()))
                .filter_map(|(_, before)| before.as_ref().map(|entry| entry.workspace_id.clone())),
        );
        self.previous = std::mem::replace(&mut self.digest, digest);
        self.entries += 1;
        self.journal_bytes += bytes.len();
        self.refresh_owner();
        // Readers see this version once the entry is durable.
        let version = Version {
            state: self.state.clone(),
            root: self.root.clone(),
            root_id: self.root_id.clone(),
            poisoned: false,
        };
        Ok(Some(self.writer.push(&bytes, version)))
    }

    /// For each touched record still present, the change that replaces it
    /// with its committed form, prepared before the append so that nothing
    /// can fail once the entry is durable. Node plans keep their resolved
    /// allocation, which their stored form already pairs with.
    fn committed_records(&self, project: &Path, originals: &Originals) -> Result<Vec<Settle>> {
        fn settle<T: Stored + Indexed + Clone + 'static>(
            originals: &BTreeMap<String, Option<T>>,
            current: &Records<T>,
            project: &Path,
            slot: fn(&mut Registry) -> &mut Records<T>,
        ) -> Result<Settle> {
            let committed: Vec<(String, T)> = originals
                .keys()
                .filter_map(|key| current.get(key).map(|record| (key, record)))
                .map(|(key, record)| Ok((key.clone(), record.committed(project)?)))
                .collect::<Result<_>>()?;
            Ok(Box::new(move |state| {
                let records = slot(state);
                for (key, record) in committed {
                    if let Some(current) = records.get_mut(&key) {
                        *current = record;
                    }
                }
            }))
        }
        let state = &self.state;
        Ok(vec![
            settle(&originals.projects, &state.projects, project, |s| {
                &mut s.projects
            })?,
            settle(&originals.workspaces, &state.workspaces, project, |s| {
                &mut s.workspaces
            })?,
            settle(&originals.operations, &state.operations, project, |s| {
                &mut s.operations
            })?,
            settle(&originals.planning, &state.planning, project, |s| {
                &mut s.planning
            })?,
            settle(&originals.runs, &state.runs, project, |s| &mut s.runs)?,
        ])
    }

    /// The stored form of each touched node plan: the exact bytes stored
    /// before for a retained allocation, otherwise a new conversion; `None`
    /// for a removed plan.
    fn touched_plans(&self, project: &Path, originals: &Originals) -> StoredPlans {
        originals
            .node_plans
            .keys()
            .map(|id| {
                let stored = match self.state.node_plans.get(id) {
                    None => None,
                    Some(plan)
                        if self
                            .resolved_node_plans
                            .get(id)
                            .is_some_and(|old| Arc::ptr_eq(old, plan)) =>
                    {
                        self.stored_node_plans.get(id).cloned()
                    }
                    Some(plan) => Some(portability::stored_plan(project, plan)),
                };
                (id.clone(), stored)
            })
            .collect()
    }

    /// The changes of the touched records and the whole-value fields, in the
    /// registry's field order, each record in its stored form.
    fn record_changes(
        &self,
        project: &Path,
        originals: &Originals,
        fields: &Fields,
        plans: &StoredPlans,
        changes: &mut journal::Changes,
    ) -> Result<()> {
        let state = &self.state;
        // A keyed family: its name, whether its records embed free-form JSON,
        // and whether an empty map is omitted.
        macro_rules! family {
            ($name:ident, $json:literal, $omit_empty:literal) => {
                family::<_, $json>(
                    changes,
                    &[stringify!($name)],
                    &originals.$name,
                    &state.$name,
                    project,
                    $omit_empty,
                )?;
            };
        }
        changes.field(&["version"], &fields.version, &state.version, |_| false)?;
        changes.field(
            &["handover"],
            &fields.handover,
            &state.handover,
            Option::is_none,
        )?;
        changes.field(
            &["root_registration_suppressed"],
            &fields.root_registration_suppressed,
            &state.root_registration_suppressed,
            |value| !value,
        )?;
        family!(projects, false, false);
        family!(workspaces, true, false);
        family!(operations, true, false);
        family!(requests, false, false);
        family!(planning, true, true);
        family!(runs, false, true);
        self.book_changes(project, originals, fields, changes)?;
        self.plan_changes(originals, plans, changes)?;
        family!(controls, true, true);
        family!(stop_sets, false, true);
        family!(stop_finished, false, true);
        changes.field(
            &["stop_acknowledgements"],
            &fields.stop_acknowledgements,
            &state.stop_acknowledgements,
            std::collections::BTreeSet::is_empty,
        )?;
        family!(execution_hosts, false, true);
        family!(closures, true, true);
        family!(history, false, true);
        changes.field(
            &["gateway_port"],
            &fields.gateway_port,
            &state.gateway_port,
            Option::is_none,
        )
    }

    /// Touched node plans, compared by allocation first; the stored form
    /// before is the exact one this writer stored.
    fn plan_changes(
        &self,
        originals: &Originals,
        plans: &StoredPlans,
        changes: &mut journal::Changes,
    ) -> Result<()> {
        let before: StoredPlans = originals
            .node_plans
            .iter()
            .map(|(id, original)| {
                let stored = original.as_ref().and(self.stored_node_plans.get(id));
                (id.clone(), stored.cloned())
            })
            .collect();
        let pairs = pairs(&before, plans);
        let whole = emptiness(&pairs, self.state.node_plans.len());
        changes.records::<_, true>(
            &["node_plans"],
            view(&pairs),
            whole.as_ref().map(|(before, after)| (before, after)),
            Arc::ptr_eq,
        )
    }

    /// The execution book, omitted while empty: replaced whole when it
    /// becomes or stops being empty, otherwise compared record by record.
    fn book_changes(
        &self,
        project: &Path,
        originals: &Originals,
        fields: &Fields,
        changes: &mut journal::Changes,
    ) -> Result<()> {
        let book = &self.state.executions;
        let executions = stored_pairs(&originals.executions, &book.executions, project)?;
        let instances = stored_pairs(&originals.instances, &book.instances, project)?;
        let before_empty = len_before(&executions, book.executions.len()) == 0
            && len_before(&instances, book.instances.len()) == 0
            && fields.draining_workspaces.is_empty();
        if before_empty || book.is_empty() {
            let side = |after: bool| Book {
                executions: side_map(&executions, after),
                instances: side_map(&instances, after),
                draining_workspaces: if after {
                    book.draining_workspaces.clone()
                } else {
                    fields.draining_workspaces.clone()
                },
            };
            return changes.field(&["executions"], &side(false), &side(true), Book::is_empty);
        }
        changes.records::<_, false>(
            &["executions", "executions"],
            view(&executions),
            None,
            |_, _| false,
        )?;
        changes.records::<_, false>(
            &["executions", "instances"],
            view(&instances),
            None,
            |_, _| false,
        )?;
        changes.field(
            &["executions", "draining_workspaces"],
            &fields.draining_workspaces,
            &book.draining_workspaces,
            |_| false,
        )
    }

    /// The registry as storage would write it, for debug checks.
    #[cfg(debug_assertions)]
    fn debug_stored_state(&self) -> Registry {
        let mut stored = self.state.clone();
        stored.node_plans = self
            .state
            .node_plans
            .keys()
            .map(|id| {
                let plan = match self.resolved_node_plans.get(id) {
                    Some(old) if Arc::ptr_eq(old, &self.state.node_plans[id]) => {
                        Arc::clone(&self.stored_node_plans[id])
                    }
                    _ => portability::stored_plan(
                        super::super::project::root_of(&self.root),
                        &self.state.node_plans[id],
                    ),
                };
                (id.clone(), plan)
            })
            .collect();
        portability::store_paths(super::super::project::root_of(&self.root), &mut stored);
        stored
    }
}

/// Puts one family's touched records in their committed form after an append.
type Settle = Box<dyn FnOnce(&mut Registry)>;

/// `(key, before, after)` of each touched record, both in stored form.
type Pairs<T> = Vec<(String, Option<T>, Option<T>)>;

/// The stored form of each touched node plan; `None` for a removed one.
type StoredPlans = BTreeMap<String, Option<Arc<crate::execution::process::model::Plan>>>;

/// A touched execution's finishing stamp and phase before the change.
type Finished = Option<(Option<u64>, ExecutionPhase)>;

fn stored_pairs<T: Stored>(
    originals: &BTreeMap<String, Option<T>>,
    current: &Records<T>,
    project: &Path,
) -> Result<Pairs<T>> {
    originals
        .iter()
        .map(|(key, before)| {
            Ok((
                key.clone(),
                before
                    .as_ref()
                    .map(|record| record.stored(project))
                    .transpose()?,
                current
                    .get(key)
                    .map(|record| record.stored(project))
                    .transpose()?,
            ))
        })
        .collect()
}

fn pairs<T: Clone>(
    before: &BTreeMap<String, Option<T>>,
    after: &BTreeMap<String, Option<T>>,
) -> Pairs<T> {
    before
        .iter()
        .map(|(key, old)| (key.clone(), old.clone(), after.get(key).cloned().flatten()))
        .collect()
}

fn view<T>(pairs: &Pairs<T>) -> impl Iterator<Item = (&str, Option<&T>, Option<&T>)> {
    pairs
        .iter()
        .map(|(key, before, after)| (key.as_str(), before.as_ref(), after.as_ref()))
}

/// How many records the family held before this commit.
fn len_before<T>(pairs: &Pairs<T>, now: usize) -> usize {
    let removed = pairs
        .iter()
        .filter(|(_, b, a)| b.is_some() && a.is_none())
        .count();
    let created = pairs
        .iter()
        .filter(|(_, b, a)| b.is_none() && a.is_some())
        .count();
    now + removed - created
}

/// One side of a family that is or was empty; every record on the other
/// side was touched, so the touched records are the whole family.
fn side_map<T: Clone + Indexed>(pairs: &Pairs<T>, after: bool) -> Records<T> {
    pairs
        .iter()
        .filter_map(|(key, before, now)| {
            let record = if after { now } else { before };
            record.clone().map(|record| (key.clone(), record))
        })
        .collect()
}

/// Both complete sides of a family an empty map omits, when it becomes or
/// stops being empty.
fn emptiness<T: Clone + Indexed>(
    pairs: &Pairs<T>,
    now: usize,
) -> Option<(BTreeMap<String, T>, BTreeMap<String, T>)> {
    let before = len_before(pairs, now);
    ((before == 0) != (now == 0)).then(|| {
        (
            side_map(pairs, false).into_map(),
            side_map(pairs, true).into_map(),
        )
    })
}

fn family<T: Stored + Indexed + serde::Serialize + PartialEq, const JSON: bool>(
    changes: &mut journal::Changes,
    parent: &[&str],
    originals: &BTreeMap<String, Option<T>>,
    current: &Records<T>,
    project: &Path,
    omit_empty: bool,
) -> Result<()> {
    let pairs = stored_pairs(originals, current, project)?;
    let whole = omit_empty
        .then(|| emptiness(&pairs, current.len()))
        .flatten();
    changes.records::<_, JSON>(
        parent,
        view(&pairs),
        whole.as_ref().map(|(b, a)| (b, a)),
        |_, _| false,
    )
}

fn touched_count(originals: &Originals) -> u64 {
    let counts = [
        originals.projects.len(),
        originals.workspaces.len(),
        originals.operations.len(),
        originals.requests.len(),
        originals.planning.len(),
        originals.runs.len(),
        originals.executions.len(),
        originals.instances.len(),
        originals.node_plans.len(),
        originals.controls.len(),
        originals.stop_sets.len(),
        originals.stop_finished.len(),
        originals.execution_hosts.len(),
        originals.closures.len(),
        originals.history.len(),
    ];
    counts.iter().sum::<usize>() as u64
}

/// Stamps the commit sequence on what this tracked change finished: each
/// execution that became terminal, and each workspace-wide stop whose
/// operation settled. Only touched records can have changed, so only they
/// are inspected. Idempotent within one change.
pub(crate) fn stamp_touched(state: &mut Registry) {
    let now = state.sequence.saturating_add(1);
    let touched: Vec<(String, Finished)> = state
        .executions
        .executions
        .originals()
        .into_iter()
        .flatten()
        .map(|(id, old)| {
            (
                id.clone(),
                old.as_ref().map(|old| (old.finished, old.phase)),
            )
        })
        .collect();
    for (id, old) in touched {
        let needs = state
            .executions
            .executions
            .get(&id)
            .is_some_and(|execution| execution.finished.is_none() && execution.phase.finished());
        if !needs {
            continue;
        }
        // A record already terminal keeps its stamp, including a missing
        // legacy one; one finishing now gets this commit's sequence.
        let execution = state
            .executions
            .executions
            .get_mut(&id)
            .expect("touched execution");
        execution.finished = match old {
            Some((finished, phase)) if phase.finished() => finished,
            _ => Some(now),
        };
    }
    let settled = |operation: &crate::workspaces::model::Operation| !operation.phase.unsettled();
    let mut stamped = Vec::new();
    let candidates: Vec<String> = state
        .operations
        .originals()
        .into_iter()
        .flatten()
        .map(|(id, _)| id.clone())
        .chain(
            state
                .stop_sets
                .originals()
                .into_iter()
                .flatten()
                .map(|(id, _)| id.clone()),
        )
        .collect();
    for id in candidates {
        if !state.stop_sets.contains_key(&id) || state.stop_finished.contains_key(&id) {
            continue;
        }
        let now_settled = state.operations.get(&id).is_some_and(settled);
        let before = match state.operations.originals().and_then(|o| o.get(&id)) {
            Some(original) => original.as_ref().is_some_and(settled),
            None => now_settled,
        };
        if now_settled && !before {
            stamped.push(id);
        }
    }
    for id in stamped {
        state.stop_finished.insert(id, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspaces::{engine::Engine, model::id};
    use serde_json::Value;

    /// A store over a project with two registered workspaces; returns their
    /// registration operations.
    fn store() -> (tempfile::TempDir, std::path::PathBuf, Vec<String>) {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let root = temp.path().join("state");
        let engine = Engine::open(&root).unwrap();
        let operations = ["acme", "acme-2"]
            .into_iter()
            .map(|name| {
                let checkout = temp.path().join(name);
                std::fs::create_dir(&checkout).unwrap();
                engine
                    .reserve(name.into(), &project, &checkout, &id().unwrap())
                    .unwrap()
                    .0
                    .id
            })
            .collect();
        drop(engine);
        (temp, root, operations)
    }

    fn report(store: &mut Store, operation: &str, report: Value) -> Result<()> {
        store.update(|state| {
            state
                .operations
                .get_mut(operation)
                .expect("operation")
                .failure_context
                .insert("report".into(), report);
            Ok(())
        })
    }

    fn journal_len(store: &Store) -> u64 {
        std::fs::metadata(&store.journal_path).unwrap().len()
    }

    #[test]
    fn an_update_appends_only_the_records_it_touched() {
        let (_temp, root, operations) = store();
        let mut store = Store::open(&root).unwrap();
        // Retained history the next commits never touch.
        report(
            &mut store,
            &operations[0],
            Value::String("x".repeat(4 * 1024 * 1024)),
        )
        .unwrap();
        for port in 0..8 {
            let before = journal_len(&store);
            report(
                &mut store,
                &operations[1],
                serde_json::json!({ "port": port }),
            )
            .unwrap();
            let appended = journal_len(&store) - before;
            assert!(appended < 1024, "commit appended {appended} bytes");
        }
        let expected = store.state.clone();
        drop(store);
        assert_eq!(Store::open(&root).unwrap().state, expected);
        assert_eq!(Store::snapshot(&root).unwrap(), expected);
    }

    #[test]
    fn a_refused_change_restores_the_registry_and_appends_nothing() {
        let (_temp, root, operations) = store();
        let mut store = Store::open(&root).unwrap();
        let before = store.state.clone();
        let journal = journal_len(&store);
        let refused: Result<()> = store.update(|state| {
            state.operations.remove(&operations[0]);
            state.gateway_port = Some(4317);
            state.requests.insert(id().unwrap(), operations[1].clone());
            Err(Error::new("refused", "the change is refused"))
        });
        assert_eq!(refused.unwrap_err().code, "refused");
        assert_eq!(store.state, before);
        assert_eq!(journal_len(&store), journal);
        // A change that leaves everything as it was commits nothing either.
        store
            .update(|state| {
                let label = state.projects.values().next().unwrap().label.clone();
                let project = state.projects.keys().next().unwrap().clone();
                state.projects.get_mut(&project).unwrap().label = label;
                Ok(())
            })
            .unwrap();
        assert_eq!(store.state, before);
        assert_eq!(journal_len(&store), journal);
        assert!(!store.poisoned);
    }

    /// Holds the next flush before it writes until the returned sender sends.
    fn hold_flush(store: &Store) -> std::sync::mpsc::Sender<()> {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let mut once = true;
        *store.writer.before_flush.lock().unwrap() = Some(Box::new(move || {
            if std::mem::take(&mut once) {
                held.lock().unwrap().recv().unwrap();
            }
        }));
        release
    }

    fn reported(store: &Store, operation: &str) -> Option<Value> {
        store
            .versions
            .current()
            .state
            .operations
            .get(operation)
            .and_then(|operation| operation.failure_context.get("report").cloned())
    }

    #[test]
    fn released_commits_share_a_flush_in_order_while_readers_see_durable_versions() {
        let (_temp, root, operations) = store();
        let store = Arc::new(std::sync::Mutex::new(Store::open(&root).unwrap()));
        let release = hold_flush(&store.lock().unwrap());
        let journal = |store: &Store| journal_len(store);
        let before = journal(&store.lock().unwrap());
        let commit = |port: u32| {
            store
                .lock()
                .unwrap()
                .update_pending(|state| {
                    state
                        .operations
                        .get_mut(&operations[0])
                        .unwrap()
                        .failure_context
                        .insert("report".into(), serde_json::json!({ "port": port }));
                    Ok(())
                })
                .unwrap()
                .1
        };
        // The first waiter leads a flush, which is held before it writes.
        let first = commit(1);
        let leader = std::thread::spawn(move || first.wait());
        while !store.lock().unwrap().writer.flushing() {
            std::thread::yield_now();
        }
        // Commits made meanwhile queue behind it; the store stays available
        // and readers see only durable versions.
        let later = [commit(2), commit(3)];
        assert_eq!(reported(&store.lock().unwrap(), &operations[0]), None);
        assert_eq!(journal(&store.lock().unwrap()), before);
        let waiting: Vec<_> = later
            .into_iter()
            .map(|pending| std::thread::spawn(move || pending.wait()))
            .collect();
        release.send(()).unwrap();
        leader.join().unwrap().unwrap();
        for waiter in waiting {
            waiter.join().unwrap().unwrap();
        }
        let expected = {
            let store = store.lock().unwrap();
            assert_eq!(store.writer.flushes(), 2, "later commits share one flush");
            assert_eq!(
                reported(&store, &operations[0]),
                Some(serde_json::json!({ "port": 3 }))
            );
            store.state.clone()
        };
        drop(store);
        let reopened = Store::open(&root).unwrap();
        assert_eq!(
            reopened.state, expected,
            "the journal holds every commit in order"
        );
    }

    #[test]
    #[ignore = "concurrent commit measurement; prints flushes and elapsed time"]
    fn concurrent_commit_flushes_and_time() {
        const THREADS: u32 = 8;
        const COMMITS: u32 = 25;
        for released in [false, true] {
            let (_temp, root, operations) = store();
            let opened = Store::open(&root).unwrap();
            // Debug commits apply slower than a flush; a 2 ms flush models a
            // release build on a device whose flush outlasts the apply.
            *opened.writer.before_flush.lock().unwrap() = Some(Box::new(|| {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }));
            let store = Arc::new(std::sync::Mutex::new(opened));
            let started = std::time::Instant::now();
            let workers: Vec<_> = (0..THREADS)
                .map(|thread| {
                    let store = Arc::clone(&store);
                    let operation = operations[thread as usize % 2].clone();
                    std::thread::spawn(move || {
                        for commit in 0..COMMITS {
                            let change = |state: &mut Registry| {
                                state
                                    .operations
                                    .get_mut(&operation)
                                    .unwrap()
                                    .failure_context
                                    .insert("report".into(), serde_json::json!([thread, commit]));
                                Ok(())
                            };
                            let mut guard = store.lock().unwrap();
                            if released {
                                let ((), pending) = guard.update_pending(change).unwrap();
                                drop(guard);
                                pending.wait().unwrap();
                            } else {
                                guard.update(change).unwrap();
                            }
                        }
                    })
                })
                .collect();
            for worker in workers {
                worker.join().unwrap();
            }
            let elapsed = started.elapsed();
            let flushes = store.lock().unwrap().writer.flushes();
            eprintln!(
                "{} commits from {THREADS} threads, released {released}: \
                 {flushes} flushes, {elapsed:?}",
                THREADS * COMMITS
            );
        }
    }

    #[test]
    fn a_background_checkpoint_keeps_every_commit_made_while_it_runs() {
        let (_temp, root, operations) = store();
        let mut store = Store::open(&root).unwrap();
        store.background_checkpoints = true;
        // Grow the journal past its compaction bound, then keep committing
        // while the checkpoint thread runs.
        let mut started = false;
        for round in 0..64 {
            report(
                &mut store,
                &operations[round % 2],
                Value::String(format!("{round}:{}", "x".repeat(64 * 1024))),
            )
            .unwrap();
            started |= store.background.is_some();
            if started && round % 8 == 0 {
                store.install_checkpoint(true);
            }
        }
        assert!(started, "the journal outgrew its checkpoint");
        let expected = store.state.clone();
        drop(store);
        let reopened = Store::open(&root).unwrap();
        assert_eq!(
            reopened.state, expected,
            "no commit was lost to a checkpoint"
        );
        let journal = std::fs::read(&reopened.journal_path).unwrap();
        assert!(
            journal.len() < 64 * 64 * 1024,
            "the journal was replaced by a checkpoint and its tail"
        );
        assert_eq!(Store::snapshot(&root).unwrap(), expected);
    }

    fn pause_write() -> (
        impl FnMut() + Send,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (ready, paused) = std::sync::mpsc::channel();
        let (resume, wait) = std::sync::mpsc::channel();
        (
            move || {
                ready.send(()).unwrap();
                wait.recv().unwrap();
            },
            paused,
            resume,
        )
    }

    fn replace_root(store: &Store) -> Vec<(std::path::PathBuf, Vec<u8>)> {
        let moved = store.root.with_extension("moved");
        std::fs::rename(&store.root, &moved).unwrap();
        super::super::directory(&store.root).unwrap();
        [&store.registry_path, &store.journal_path]
            .into_iter()
            .map(|path| {
                let relative = path.strip_prefix(&store.root).unwrap();
                let mut parent = store.root.clone();
                for part in relative.parent().unwrap().components() {
                    parent.push(part);
                    super::super::directory(&parent).unwrap();
                }
                std::fs::copy(moved.join(relative), path).unwrap();
                (path.clone(), std::fs::read(path).unwrap())
            })
            .collect()
    }

    #[test]
    fn a_paused_flush_refuses_a_replacement_state_directory() {
        let (_temp, root, _) = store();
        let mut store = Store::open(&root).unwrap();
        let (pause, paused, resume) = pause_write();
        *store.writer.before_flush.lock().unwrap() = Some(Box::new(pause));
        let ((), pending) = store
            .update_pending(|state| {
                state.gateway_port = Some(4317);
                Ok(())
            })
            .unwrap();
        let worker = std::thread::spawn(move || pending.wait());
        paused
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let copies = replace_root(&store);
        resume.send(()).unwrap();
        let error = worker.join().unwrap().unwrap_err();
        assert_eq!(error.code, "recovery_required");
        assert!(error.message.contains("was replaced"), "{error}");
        for (path, before) in copies {
            assert_eq!(std::fs::read(path).unwrap(), before);
        }
    }

    #[test]
    fn a_paused_checkpoint_refuses_a_replacement_state_directory() {
        let (_temp, root, _) = store();
        Store::rewrite_as_format(&root, 16);
        let mut store = Store::open(&root).unwrap();
        let (pause, paused, resume) = pause_write();
        *store.writer.before_checkpoint.lock().unwrap() = Some(Box::new(pause));
        store.start_checkpoint();
        paused
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let copies = replace_root(&store);
        resume.send(()).unwrap();
        let error = store
            .background
            .take()
            .unwrap()
            .handle
            .join()
            .unwrap()
            .unwrap_err();
        assert_eq!(error.code, "path_replaced");
        for (path, before) in copies {
            assert_eq!(std::fs::read(path).unwrap(), before);
        }
    }

    #[test]
    fn a_failed_flush_fails_its_group_and_poisons_the_writer() {
        use std::os::unix::fs::PermissionsExt;
        let (_temp, root, operations) = store();
        let mut store = Store::open(&root).unwrap();
        let durable = store.state.clone();
        let path = store.journal_path.clone();
        *store.writer.before_flush.lock().unwrap() = Some(Box::new(move || {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        }));
        let ((), first) = store
            .update_pending(|state| {
                state.gateway_port = Some(4317);
                Ok(())
            })
            .unwrap();
        let ((), second) = store
            .update_pending(|state| {
                state.operations.get_mut(&operations[1]).unwrap().message = Some("x".into());
                Ok(())
            })
            .unwrap();
        assert_eq!(first.wait().unwrap_err().code, "recovery_required");
        assert_eq!(second.wait().unwrap_err().code, "recovery_required");
        let version = store.versions.current();
        assert!(version.poisoned);
        assert_eq!(version.state, durable, "readers keep the durable version");
        let refused = store.update(|state| {
            state.gateway_port = None;
            Ok(())
        });
        assert_eq!(refused.unwrap_err().code, "recovery_required");
        assert!(store.poisoned);
        std::fs::set_permissions(&store.journal_path, std::fs::Permissions::from_mode(0o600))
            .unwrap();
        drop(store);
        assert_eq!(Store::open(&root).unwrap().state, durable);
    }

    #[test]
    fn a_checkpoint_rename_without_a_directory_sync_refuses_further_appends() {
        let (_temp, root, _) = store();
        let mut store = Store::open(&root).unwrap();
        let durable = store.state.clone();
        let prior = std::fs::read(&store.journal_path).unwrap();
        let (checkpoint, snapshot) = super::super::encode_checkpoint(
            &store.root,
            (&store.root_id, &store.previous, &store.digest),
            &mut store.state,
            &mut store.stored_node_plans,
        )
        .unwrap();
        let writer = &store.writer;
        writer
            .records()
            .unwrap()
            .atomic(&store.registry_path, &snapshot)
            .unwrap();
        let error = writer
            .quiesced(|| {
                writer.replace_checkpoint(&checkpoint, |_| {
                    Err(Error::new(
                        "sync_fixture",
                        "directory sync failed after replacement",
                    ))
                })
            })
            .unwrap_err();
        assert_eq!(error.code, "sync_fixture");
        assert_eq!(std::fs::read(&store.journal_path).unwrap(), checkpoint);
        assert_ne!(checkpoint, prior);
        let refused: Result<()> =
            store.update(|_| panic!("checkpoint failure must fence the writer"));
        assert_eq!(refused.unwrap_err().code, "recovery_required");
        drop(store);
        assert_eq!(Store::open(&root).unwrap().state, durable);
    }

    #[test]
    fn replacing_a_record_family_during_an_update_poisons_the_writer() {
        for background in [false, true] {
            let (_temp, root, operations) = store();
            let mut store = Store::open(&root).unwrap();
            store.background_checkpoints = background;
            store.compact_retry_at = usize::MAX;
            report(
                &mut store,
                &operations[0],
                Value::String("x".repeat(super::super::MIN_JOURNAL_TAIL + 1)),
            )
            .unwrap();
            assert!(super::super::compaction_due(
                store.journal_bytes,
                store.checkpoint_bytes,
                &store.state
            ));
            let durable = store.state.clone();
            let journal = journal_len(&store);
            let replaced = store.update(|state| {
                state.gateway_port = Some(4317);
                state.runs = Records::new();
                Ok(())
            });
            assert_eq!(replaced.unwrap_err().code, "state_tracking");
            assert!(store.poisoned);
            store.compact_retry_at = 0;
            let second = store.update(|_| panic!("a poisoned store must refuse before editing"));
            let second: Result<()> = second;
            assert_eq!(second.unwrap_err().code, "recovery_required");
            store.compact_if_due();
            store.compact();
            store.start_checkpoint();
            assert!(store.background.is_none());
            assert_eq!(journal_len(&store), journal);
            drop(store);
            assert_eq!(Store::open(&root).unwrap().state, durable);
        }
    }
}
