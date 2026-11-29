//! One scheduler pass over the live part of the execution book. The record
//! families' indexes name the live records once per registry commit; the
//! pass works on their closure and reports typed edits, so a tick that
//! changes nothing neither clones the registry nor commits it, and no pass
//! reads retained history.

use super::{stop_outcome, unsettled_stops};
use crate::execution::graph::{Book, Execution, ExecutionPhase, InstancePhase};
use crate::features::configuration::graph::TargetKind;
use crate::workspaces::model::{Phase, Registry, Result, Tag};
#[cfg(test)]
use crate::workspaces::removal::retention;
use std::collections::BTreeSet;

/// Executions, instances and workspace-wide stops a pass can change, read from one
/// registry sequence. Every registry change is a commit with a new sequence,
/// and settled records never become live again, so between commits the index
/// stays exact without another read.
pub(super) struct LiveIndex {
    sequence: Option<u64>,
    executions: Vec<String>,
    instances: Vec<String>,
    stops: Vec<String>,
    /// The workspace has more settled executions or stops in the registry
    /// than it keeps there, so a commit should move some to history.
    retire: bool,
    #[cfg(test)]
    pub(super) rebuilds: usize,
}

impl LiveIndex {
    pub(super) fn new() -> Self {
        Self {
            sequence: None,
            executions: Vec::new(),
            instances: Vec::new(),
            stops: Vec::new(),
            retire: false,
            #[cfg(test)]
            rebuilds: 0,
        }
    }

    /// Rebuilds the index when `state` carries a newer commit. Returns whether
    /// it scanned the registry.
    pub(super) fn refresh(&mut self, state: &Registry, workspace: &str) -> bool {
        if self.sequence == Some(state.sequence) {
            return false;
        }
        let book = &state.executions;
        self.executions = unsettled_executions(state);
        self.instances = book.instances.live().map(|(id, _)| id.clone()).collect();
        self.stops = unsettled_stops(state).map(|(id, _)| id.clone()).collect();
        // More settled work than the registry keeps belongs in history.
        self.retire = crate::workspaces::removal::retention::movable(state, workspace);
        self.sequence = Some(state.sequence);
        #[cfg(test)]
        {
            self.rebuilds += 1;
        }
        true
    }
}

/// The executions a pass can change, in key order: live ones and finished
/// ones whose operation has not settled.
fn unsettled_executions(state: &Registry) -> Vec<String> {
    let executions = &state.executions.executions;
    let mut ids: BTreeSet<&String> = executions.live().map(|(id, _)| id).collect();
    for (operation, _) in state.operations.live() {
        ids.extend(executions.find(Tag::Operation, operation).map(|(id, _)| id));
    }
    ids.into_iter()
        .filter(|id| !settled(state, &executions[*id]))
        .cloned()
        .collect()
}

/// A finished execution that no pass changes: released, its operation
/// settled. Legacy commands without finishing stamps are equally settled.
fn settled(state: &Registry, execution: &Execution) -> bool {
    execution.phase.finished()
        && execution.references_released
        && state
            .operations
            .get(&execution.operation_id)
            .is_some_and(|operation| !operation.phase.unsettled())
}

/// Whether a finite command of `workspace` finished in this pass without its
/// finishing commit recorded yet.
fn newly_finished(state: &Registry, book: &Book, workspace: &str) -> bool {
    book.executions.values().any(|execution| {
        execution.workspace_id == workspace
            && execution.phase.finished()
            && execution.finished.is_none()
            && !state
                .executions
                .executions
                .get(&execution.id)
                .is_some_and(|old| old.phase.finished())
            && execution.finite_command(|id| book.instances.get(id))
    })
}

/// The outcome of one pass: the working book after scheduling, the operation
/// and run edits it implies and the effects to carry out after the commit.
pub(super) struct Pass {
    book: Book,
    operations: Vec<(String, Phase, Option<String>)>,
    stops: Vec<String>,
    /// A newly finished command needs its finishing commit recorded.
    stamp: bool,
    pub(super) launches: Vec<String>,
    pub(super) unstarted: Vec<String>,
    pub(super) withdrawn: Vec<String>,
    pub(super) active: bool,
}

/// Prepare the ordinary first pass for a portless shell in an idle workspace.
/// Any existing work stays with the workspace scheduler.
pub(super) fn initial_shell(
    state: &Registry,
    workspace: &str,
    execution: &str,
    generation: &str,
) -> Result<Option<Pass>> {
    if unsettled_executions(state).iter().any(|other| {
        other != execution && state.executions.executions[other].workspace_id == workspace
    }) || state
        .executions
        .instances
        .live()
        .any(|(id, other)| other.workspace_id == workspace && id != generation)
        || unsettled_stops(state).any(|(_, operation)| operation.workspace_id == workspace)
    {
        return Ok(None);
    }
    let mut live = LiveIndex::new();
    live.executions.push(execution.into());
    live.instances.push(generation.into());
    let pass = schedule(state, &live, workspace)?;
    Ok((pass.launches == [generation]).then_some(pass))
}

/// Schedules every live execution against borrowed state. The pure book rules
/// run on the live closure, which holds every record their scans can select.
pub(super) fn schedule(state: &Registry, live: &LiveIndex, workspace: &str) -> Result<Pass> {
    let mut book = state.executions.working(&live.executions, &live.instances);
    let cancelled: Vec<_> = book
        .executions
        .values()
        .filter(|execution| {
            let operation = &state.operations[&execution.operation_id];
            !operation.phase.terminal() && operation.cancellation_requested
        })
        .map(|execution| execution.id.clone())
        .collect();
    for execution in cancelled {
        book.cancel(&execution, "interrupt")?;
    }
    book.advance();
    let mut operations = Vec::new();
    stop_operation_edits(state, &book, &live.stops, &mut operations);
    let selected: Vec<_> = book
        .commands_to_cancel()
        .into_iter()
        .chain(book.unreferenced_services())
        .filter(|generation| {
            let instance = &book.instances[generation];
            instance.workspace_id == workspace
                && (instance.kind == TargetKind::Command || book.initialization_clean(generation))
        })
        .collect();
    let withdrawn = selected
        .iter()
        .filter(|generation| book.instances[*generation].phase != InstancePhase::Stopping)
        .cloned()
        .collect();
    let mut unstarted = Vec::new();
    let mut stops = Vec::new();
    for generation in selected {
        let instance = book
            .instances
            .get_mut(&generation)
            .expect("stopping instance");
        if instance.phase == InstancePhase::Preparing {
            unstarted.push(generation.clone());
        }
        instance.phase = InstancePhase::Stopping;
        if state
            .runs
            .get(&generation)
            .is_none_or(|run| !run.stop_requested)
        {
            stops.push(generation);
        }
    }
    let mut launches = Vec::new();
    for generation in book.runnable() {
        if book.instances[&generation].workspace_id != workspace {
            continue;
        }
        match book.claim_launch(&generation) {
            Ok(()) => launches.push(generation),
            Err(error) if error.code == "command_capacity" => {}
            Err(error) => return Err(error),
        }
    }
    execution_operation_edits(state, &book, workspace, &mut operations);
    let stamp = newly_finished(state, &book, workspace);
    let active = book
        .executions
        .values()
        .any(|execution| execution.workspace_id == workspace && !execution.phase.terminal())
        || book.instances.values().any(|instance| {
            instance.workspace_id == workspace
                && !matches!(
                    instance.phase,
                    InstancePhase::Stopped | InstancePhase::RecoveryRequired
                )
        });
    Ok(Pass {
        book,
        operations,
        stops,
        stamp,
        launches,
        unstarted,
        withdrawn,
        active,
    })
}

/// The settlement rule for workspace-wide stops, as edits to unsettled ones only.
fn stop_operation_edits(
    state: &Registry,
    book: &Book,
    stops: &[String],
    edits: &mut Vec<(String, Phase, Option<String>)>,
) {
    for operation in stops {
        let saved = &state.operations[operation];
        let phases = state.stop_sets[operation].iter().map(|id| {
            book.executions
                .get(id)
                .unwrap_or_else(|| &state.executions.executions[id])
                .phase
        });
        if let Some((phase, detail)) = stop_outcome(phases)
            && (saved.phase, &saved.detail) != (phase, &detail)
        {
            edits.push((operation.clone(), phase, detail));
        }
    }
}

/// Startup operation phases of the workspace's live executions.
fn execution_operation_edits(
    state: &Registry,
    book: &Book,
    workspace: &str,
    edits: &mut Vec<(String, Phase, Option<String>)>,
) {
    for execution in book
        .executions
        .values()
        .filter(|execution| execution.workspace_id == workspace)
    {
        let operation = state
            .operations
            .get(&execution.operation_id)
            .expect("execution operation");
        if !operation.phase.unsettled() {
            continue;
        }
        let phase = match execution.phase {
            ExecutionPhase::Succeeded => Phase::Succeeded,
            ExecutionPhase::Cancelled => Phase::Cancelled,
            ExecutionPhase::Failed => Phase::Failed,
            ExecutionPhase::RecoveryRequired => Phase::RecoveryRequired,
            _ if book.startup_ready(&execution.id)
                && execution.phase != ExecutionPhase::Stopping =>
            {
                Phase::Succeeded
            }
            _ => Phase::EffectPending,
        };
        if (operation.phase, &operation.detail) != (phase, &execution.failure) {
            edits.push((
                execution.operation_id.clone(),
                phase,
                execution.failure.clone(),
            ));
        }
    }
}

impl Pass {
    /// Whether the pass changed any record, compared as typed values.
    pub(super) fn changed(&self, state: &Registry) -> bool {
        let saved = &state.executions;
        self.stamp
            || !self.operations.is_empty()
            || !self.stops.is_empty()
            || self.book.draining_workspaces != saved.draining_workspaces
            || self
                .book
                .executions
                .iter()
                .any(|(id, execution)| saved.executions.get(id) != Some(execution))
            || self
                .book
                .instances
                .iter()
                .any(|(id, instance)| saved.instances.get(id) != Some(instance))
    }

    /// Writes the pass into a candidate registry.
    pub(super) fn apply(&mut self, state: &mut Registry) {
        let book = std::mem::take(&mut self.book);
        state.executions.executions.extend(book.executions);
        state.executions.instances.extend(book.instances);
        state.executions.draining_workspaces = book.draining_workspaces;
        for (operation, phase, detail) in self.operations.drain(..) {
            let saved = state
                .operations
                .get_mut(&operation)
                .expect("scheduled operation");
            saved.phase = phase;
            saved.detail = detail;
        }
        for generation in self.stops.drain(..) {
            state
                .runs
                .get_mut(&generation)
                .expect("instance run")
                .stop_requested = true;
        }
    }
}

/// Whether a commit of this pass should also apply retention: a command
/// finished, or the commit that rebuilt the index left more than the kept count.
pub(super) fn retires(live: &LiveIndex, rebuilt: bool, pass: &Pass) -> bool {
    pass.stamp || (rebuilt && live.retire)
}

#[cfg(test)]
mod tests;
