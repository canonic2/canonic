//! Retained history outside the registry. When an execution or a
//! workspace-wide stop settles with nothing else referring to it, retention
//! moves it, with every record only it uses, to its workspace's history
//! segment: `history/<workspace>.jsonl` in the state folder, one bundle per
//! line, with locations in their portable form. The registry keeps only a
//! directory of the moved IDs ([`crate::workspaces::model::HistoryRef`]), so
//! commits, opening and every launch, admission and supervision path follow
//! live work, while inspection that names history reads one workspace's
//! segment.
//!
//! A bundle is appended and flushed before the commit that removes it from
//! the registry. A crash in between leaves a copy in both places; the
//! registry's copy wins and the segment's is dropped when it is next
//! rewritten. A torn final line, from a crash during an append, is ignored.

use super::portability::{self, Stored};
use super::{Error, Result, atomic, directory, options, regular, sync, sync_directory};
use crate::execution::graph::{Execution, Instance};
use crate::execution::process::model::{Plan, Run};
use crate::workspaces::manager::control::{Action, Record};
use crate::workspaces::model::{
    ExecutionHost, HistoryKind, HistoryRef, Operation, Registry, valid_id,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

/// An execution or a settled workspace-wide stop with every record only it
/// uses, as its workspace's history keeps them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bundle {
    /// The execution's ID, or the stop operation's.
    pub(crate) id: String,
    /// The commit that finished it, for retention's order; 0 for legacy
    /// records without a stamp.
    pub(crate) finished: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) execution: Option<Execution>,
    /// A stop's captured executions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) stop: Option<Vec<String>>,
    /// Whether a stop acknowledged terminating its caller.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) acknowledged: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) operations: BTreeMap<String, Operation>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) aliases: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) instances: BTreeMap<String, Instance>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) runs: BTreeMap<String, Run>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) plans: BTreeMap<String, Arc<Plan>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) hosts: Vec<ExecutionHost>,
    /// The execution's finished stop and recovery controls, so their retries
    /// keep their outcome.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) controls: BTreeMap<String, Record>,
    /// Those controls that acknowledged stopping their caller.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) control_acknowledgements: BTreeSet<String>,
}

/// What retention counts a bundle against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Command,
    Service,
    Stop,
}

impl Bundle {
    pub(crate) fn class(&self) -> Class {
        match &self.execution {
            None => Class::Stop,
            Some(execution) if execution.finite_command(|id| self.instances.get(id)) => {
                Class::Command
            }
            Some(_) => Class::Service,
        }
    }

    /// The directory entries the registry keeps for this bundle, by ID.
    pub(crate) fn refs(&self, workspace: &str) -> BTreeMap<String, HistoryRef> {
        let entry = |kind| HistoryRef {
            workspace_id: workspace.to_owned(),
            kind,
            bundle: self.id.clone(),
            nodes: 0,
            command: false,
            finished: 0,
        };
        // One ID can name several records, such as a command's generation
        // and its node operation; later kinds take precedence, so a
        // generation keeps its folder and an execution its counts.
        let mut refs = BTreeMap::new();
        for id in self.aliases.keys() {
            refs.insert(id.clone(), entry(HistoryKind::Alias));
        }
        for id in self.operations.keys() {
            refs.insert(id.clone(), entry(HistoryKind::Operation));
        }
        for id in self.runs.keys().chain(self.instances.keys()) {
            refs.insert(id.clone(), entry(HistoryKind::Generation));
        }
        for id in self.controls.keys() {
            refs.insert(id.clone(), entry(HistoryKind::Control));
        }
        match &self.execution {
            Some(execution) => {
                refs.insert(
                    execution.id.clone(),
                    HistoryRef {
                        nodes: u32::try_from(execution.nodes.len()).unwrap_or(u32::MAX),
                        command: self.class() == Class::Command,
                        finished: self.finished,
                        ..entry(HistoryKind::Execution)
                    },
                );
            }
            None => {
                refs.insert(
                    self.id.clone(),
                    HistoryRef {
                        finished: self.finished,
                        ..entry(HistoryKind::Stop)
                    },
                );
            }
        }
        refs
    }

    /// This bundle as a segment stores it: every location portable.
    fn stored(&self, project: &Path) -> Result<Self> {
        let mut stored = self.clone();
        for operation in stored.operations.values_mut() {
            *operation = operation.stored(project)?;
        }
        for run in stored.runs.values_mut() {
            *run = run.stored(project)?;
        }
        for plan in stored.plans.values_mut() {
            *plan = portability::stored_plan(project, plan);
        }
        Ok(stored)
    }

    /// This bundle as the registry would hold it: locations resolved.
    fn resolved(self, project: &Path) -> Result<Self> {
        let mut resolved = self;
        for operation in resolved.operations.values_mut() {
            *operation = operation.committed(project)?;
        }
        for run in resolved.runs.values_mut() {
            *run = run.committed(project)?;
        }
        for plan in resolved.plans.values_mut() {
            *plan = portability::resolved_plan(project, plan)?;
        }
        Ok(resolved)
    }
}

/// Collects execution `id` and every record only it uses from `state`, in
/// the registry's resolved form; `None` when it is not there.
pub(crate) fn execution_bundle(state: &Registry, id: &str) -> Option<Bundle> {
    let execution = state.executions.executions.get(id)?.clone();
    let mut bundle = Bundle {
        id: id.to_owned(),
        finished: execution.finished.unwrap_or_default(),
        hosts: state.execution_hosts.get(id).cloned().unwrap_or_default(),
        ..Bundle::default()
    };
    let mut operations = vec![execution.operation_id.clone()];
    for generation in &execution.nodes {
        if let Some(instance) = state.executions.instances.get(generation) {
            bundle
                .instances
                .insert(generation.clone(), instance.clone());
        }
        if let Some(run) = state.runs.get(generation) {
            operations.push(run.operation_id.clone());
            operations.extend(
                state
                    .operations
                    .find(crate::workspaces::model::Tag::Target, generation)
                    .map(|(id, _)| id.clone()),
            );
            bundle.runs.insert(generation.clone(), run.clone());
        }
        if let Some(plan) = state.node_plans.get(generation) {
            bundle.plans.insert(generation.clone(), Arc::clone(plan));
        }
    }
    collect_operations(state, &operations, &mut bundle);
    // The stop and recovery controls the registry deletes with the execution.
    for target in std::iter::once(id).chain(execution.nodes.iter().map(String::as_str)) {
        use crate::workspaces::model::Tag;
        for (request, record) in state.controls.find(Tag::Target, target) {
            let moves = match &record.action {
                Action::StopExecution { execution, .. } => execution == id,
                Action::RecoverGeneration { generation, .. } => {
                    bundle.runs.contains_key(generation)
                }
                _ => false,
            };
            if moves {
                bundle.controls.insert(request.clone(), record.clone());
                if state.stop_acknowledgements.contains(request) {
                    bundle.control_acknowledgements.insert(request.clone());
                }
            }
        }
    }
    bundle.execution = Some(execution);
    Some(bundle)
}

/// Collects settled stop `id` with its aliases and captured set.
pub(crate) fn stop_bundle(state: &Registry, id: &str) -> Option<Bundle> {
    let stop = state.stop_sets.get(id)?.clone();
    let mut bundle = Bundle {
        id: id.to_owned(),
        finished: state.stop_finished.get(id).copied().unwrap_or_default(),
        stop: Some(stop),
        acknowledged: state.stop_acknowledgements.contains(id),
        ..Bundle::default()
    };
    collect_operations(state, &[id.to_owned()], &mut bundle);
    Some(bundle)
}

fn collect_operations(state: &Registry, operations: &[String], bundle: &mut Bundle) {
    use crate::workspaces::model::Tag;
    for id in operations {
        if let Some(operation) = state.operations.get(id) {
            bundle.operations.insert(id.clone(), operation.clone());
        }
        for (alias, target) in state.requests.find(Tag::Target, id) {
            bundle.aliases.insert(alias.clone(), target.clone());
        }
    }
}

/// The segment of `workspace` in state folder `root`.
fn segment(root: &Path, workspace: &str) -> Result<PathBuf> {
    if !valid_id(workspace) {
        return Err(Error::new(
            "corrupt_state",
            "history names an invalid workspace",
        ));
    }
    Ok(root.join("history").join(format!("{workspace}.jsonl")))
}

/// Appends `bundles` to `workspace`'s segment and flushes them.
pub(crate) fn append(
    root: &Path,
    project: &Path,
    workspace: &str,
    bundles: &[Bundle],
) -> Result<()> {
    if bundles.is_empty() {
        return Ok(());
    }
    let bytes = encode_lines(project, bundles)?;
    let folder = root.join("history");
    directory(&folder)?;
    let path = segment(root, workspace)?;
    let created = match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => return Err(error.into()),
        Ok(_) => false,
    };
    let mut options = options();
    options.read(true).write(true).create(true).truncate(false);
    // Never follow a link put where the segment goes.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, nix::libc::O_NOFOLLOW);
    let mut file = options.open(&path)?;
    private_file(&file.metadata()?)?;
    // An append a crash cut short is dropped, so this one starts on a line
    // of its own and the segment stays whole lines.
    let whole = whole_lines(&mut file)?;
    if whole < file.metadata()?.len() {
        file.set_len(whole)?;
    }
    file.seek(SeekFrom::Start(whole))?;
    file.write_all(&bytes)?;
    sync(&file)?;
    // A new segment's name is durable before the registry refers to it.
    if created {
        sync_directory(&folder)?;
    }
    Ok(())
}

/// Refuses a segment that is not a private regular file, as state reads do.
fn private_file(metadata: &std::fs::Metadata) -> Result<()> {
    #[cfg(unix)]
    let shared = std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o077 != 0;
    #[cfg(not(unix))]
    let shared = false;
    if !metadata.is_file() || shared {
        return Err(Error::new(
            "state_file",
            "expected a private regular state file",
        ));
    }
    Ok(())
}

/// The length of `file` up to the end of its last complete line, read from
/// the end so a segment of any size costs only its torn tail.
fn whole_lines(file: &mut std::fs::File) -> Result<u64> {
    let mut end = file.metadata()?.len();
    let mut chunk = vec![0; 64 * 1024];
    while end > 0 {
        let start = end.saturating_sub(chunk.len() as u64);
        let buffer = &mut chunk[..usize::try_from(end - start).unwrap_or(0)];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(buffer)?;
        if let Some(at) = buffer.iter().rposition(|byte| *byte == b'\n') {
            return Ok(start + at as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

/// `bundles` in their stored form, one line each.
fn encode_lines(project: &Path, bundles: &[Bundle]) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for bundle in bundles {
        bytes.extend(super::encode(&bundle.stored(project)?)?);
        bytes.push(b'\n');
    }
    Ok(bytes)
}

fn corrupt() -> Error {
    Error::new(
        "corrupt_history",
        "a workspace history segment is damaged; preserve it for inspection",
    )
}

/// Streams `workspace`'s segment and returns the stored line of the latest
/// copy of each bundle `keep` accepts, in order of first append. Memory
/// follows what is kept, not the segment's size; each line is bounded like
/// any state input. A missing segment is empty; a torn final line, from an
/// append a crash cut short, is ignored.
fn latest_lines(
    root: &Path,
    workspace: &str,
    keep: impl Fn(&str) -> bool,
) -> Result<Vec<(String, Vec<u8>)>> {
    use std::io::{BufRead, Read};
    #[derive(Deserialize)]
    struct Head {
        id: String,
    }
    let path = segment(root, workspace)?;
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
        Ok(_) => regular(&path)?,
    }
    let mut reader = std::io::BufReader::new(std::fs::File::open(&path)?);
    let mut lines: Vec<(String, Vec<u8>)> = Vec::new();
    let mut at: BTreeMap<String, usize> = BTreeMap::new();
    loop {
        let mut line = Vec::new();
        (&mut reader)
            .take(super::MAX_STATE as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if line.pop() != Some(b'\n') {
            if line.len() >= super::MAX_STATE {
                return Err(corrupt());
            }
            break;
        }
        if line.is_empty() {
            continue;
        }
        let head: Head = super::decode(&line).map_err(|_| corrupt())?;
        if !keep(&head.id) {
            continue;
        }
        if let Some(index) = at.get(&head.id) {
            lines[*index].1 = line;
        } else {
            at.insert(head.id.clone(), lines.len());
            lines.push((head.id, line));
        }
    }
    Ok(lines)
}

/// The bundles of `lines` in their resolved form.
fn decoded(project: &Path, lines: Vec<(String, Vec<u8>)>) -> Result<Vec<Bundle>> {
    lines
        .into_iter()
        .map(|(_, line)| {
            super::decode::<Bundle>(&line)
                .map_err(|_| corrupt())?
                .resolved(project)
        })
        .collect()
}

/// `workspace`'s bundles in their resolved form, oldest first by append; a
/// later copy of a bundle replaces an earlier one. A missing segment is
/// empty history.
#[cfg(test)]
pub(crate) fn load(root: &Path, project: &Path, workspace: &str) -> Result<Vec<Bundle>> {
    decoded(project, latest_lines(root, workspace, |_| true)?)
}

/// Replaces `workspace`'s segment with exactly `lines`; none deletes it.
fn write_lines(root: &Path, workspace: &str, lines: &[Vec<u8>]) -> Result<()> {
    let path = segment(root, workspace)?;
    if lines.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    }
    let mut bytes = Vec::with_capacity(lines.iter().map(|line| line.len() + 1).sum());
    for line in lines {
        bytes.extend_from_slice(line);
        bytes.push(b'\n');
    }
    directory(&root.join("history"))?;
    atomic(&path, &bytes)
}

/// Replaces `workspace`'s segment with exactly `bundles`; none deletes it.
#[cfg(test)]
pub(crate) fn rewrite(
    root: &Path,
    project: &Path,
    workspace: &str,
    bundles: &[Bundle],
) -> Result<()> {
    let lines = bundles
        .iter()
        .map(|bundle| super::encode(&bundle.stored(project)?))
        .collect::<Result<Vec<_>>>()?;
    write_lines(root, workspace, &lines)
}

/// A copy of `state` with `bundles` added as registry records, so the
/// registry's own views read history the way they read live records. The
/// copy shares every record of `state`; a record still in `state` wins.
pub(crate) fn overlay(state: &Registry, bundles: &[Bundle]) -> Registry {
    let mut view = state.clone();
    for bundle in bundles {
        if let Some(execution) = &bundle.execution
            && !view.executions.executions.contains_key(&execution.id)
        {
            view.executions
                .executions
                .insert(execution.id.clone(), execution.clone());
        }
        if let Some(stop) = &bundle.stop
            && !view.stop_sets.contains_key(&bundle.id)
        {
            view.stop_sets.insert(bundle.id.clone(), stop.clone());
            view.stop_finished
                .insert(bundle.id.clone(), bundle.finished);
            if bundle.acknowledged {
                view.stop_acknowledgements.insert(bundle.id.clone());
            }
        }
        for (id, control) in &bundle.controls {
            if !view.controls.contains_key(id) {
                view.controls.insert(id.clone(), control.clone());
                if bundle.control_acknowledgements.contains(id) {
                    view.stop_acknowledgements.insert(id.clone());
                }
            }
        }
        for (id, operation) in &bundle.operations {
            if !view.operations.contains_key(id) {
                view.operations.insert(id.clone(), operation.clone());
            }
        }
        for (alias, target) in &bundle.aliases {
            if !view.requests.contains_key(alias) {
                view.requests.insert(alias.clone(), target.clone());
            }
        }
        for (id, instance) in &bundle.instances {
            if !view.executions.instances.contains_key(id) {
                view.executions
                    .instances
                    .insert(id.clone(), instance.clone());
            }
        }
        for (id, run) in &bundle.runs {
            if !view.runs.contains_key(id) {
                view.runs.insert(id.clone(), run.clone());
            }
        }
        for (id, plan) in &bundle.plans {
            if !view.node_plans.contains_key(id) {
                view.node_plans.insert(id.clone(), Arc::clone(plan));
            }
        }
        if !bundle.hosts.is_empty()
            && let Some(execution) = &bundle.execution
            && !view.execution_hosts.contains_key(&execution.id)
        {
            view.execution_hosts
                .insert(execution.id.clone(), bundle.hosts.clone());
        }
    }
    view
}

/// A copy of `state` with the history of the workspace that retains `id`,
/// when the registry itself does not hold `id`; `state` itself otherwise.
pub(crate) fn with_history_of(state: &Registry, root: &Path, id: &str) -> Result<Option<Registry>> {
    let Some(entry) = state.history.get(id) else {
        return Ok(None);
    };
    with_workspace_history(state, root, &entry.workspace_id).map(Some)
}

/// A copy of `state` with all of `workspace`'s retained history.
pub(crate) fn with_workspace_history(
    state: &Registry,
    root: &Path,
    workspace: &str,
) -> Result<Registry> {
    Ok(overlay(state, &retained(state, root, workspace)?))
}

/// The bundles of `workspace`'s segment that the directory still names;
/// retention drops a bundle from the directory before its line is removed.
pub(crate) fn retained(state: &Registry, root: &Path, workspace: &str) -> Result<Vec<Bundle>> {
    retained_matching(root, workspace, |id| state.history.contains_key(id))
}

/// Archived generation reports authorize volume reuse/removal and keep
/// archived generations' temporary folders in cleanup and reset inventories.
pub(crate) fn generation_history(
    state: &Registry,
    root: &Path,
    workspace: &str,
) -> Result<Vec<Bundle>> {
    let mut expected = BTreeMap::<_, Vec<_>>::new();
    for (id, entry) in state
        .history
        .find(crate::workspaces::model::Tag::Workspace, workspace)
        .filter(|(_, entry)| entry.kind == HistoryKind::Generation)
    {
        expected.entry(entry.bundle.as_str()).or_default().push(id);
    }
    if expected.is_empty() {
        return Ok(Vec::new());
    }
    let bundles = retained_matching(root, workspace, |id| expected.contains_key(id))?;
    if bundles.len() != expected.len()
        || bundles.iter().any(|bundle| {
            expected
                .get(bundle.id.as_str())
                .is_none_or(|ids| ids.iter().any(|id| !bundle.runs.contains_key(*id)))
        })
    {
        return Err(Error::new(
            "corrupt_history",
            "archived generation receipts are missing",
        ));
    }
    Ok(bundles)
}

pub(crate) fn retained_matching(
    root: &Path,
    workspace: &str,
    wanted: impl Fn(&str) -> bool,
) -> Result<Vec<Bundle>> {
    let project = crate::workspaces::project::root_of(root);
    decoded(project, latest_lines(root, workspace, wanted)?)
}

/// Rewrites `workspace`'s segment without the bundles retention dropped,
/// once it holds well more than the directory names: at least 1 MiB and
/// over 32 KiB per retained bundle. Reading history then stays bounded by
/// what is retained.
pub(crate) fn compact(state: &Registry, root: &Path, workspace: &str) -> Result<()> {
    use crate::workspaces::model::Tag;
    let path = segment(root, workspace)?;
    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
        return Ok(());
    };
    let bundles = state
        .history
        .find(Tag::Workspace, workspace)
        .filter(|(_, entry)| matches!(entry.kind, HistoryKind::Execution | HistoryKind::Stop))
        .count() as u64;
    if metadata.len() <= (1024 * 1024_u64).max(bundles * 32 * 1024) {
        return Ok(());
    }
    // Retained lines are copied as stored; only their IDs are decoded.
    let lines: Vec<Vec<u8>> = latest_lines(root, workspace, |id| state.history.contains_key(id))?
        .into_iter()
        .map(|(_, line)| line)
        .collect();
    write_lines(root, workspace, &lines)
}

/// Deletes segments whose workspace the registry no longer has, as a
/// forgotten workspace leaves behind. Run when the writer opens.
#[cfg(unix)]
pub(crate) fn delete_orphans(root: &Path, state: &Registry) {
    let Ok(entries) = std::fs::read_dir(root.join("history")) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(workspace) = name.to_str().and_then(|name| name.strip_suffix(".jsonl")) else {
            continue;
        };
        if valid_id(workspace)
            && !state.workspaces.contains_key(workspace)
            && let Err(error) = std::fs::remove_file(entry.path())
        {
            eprintln!("hub manager: delete forgotten history {workspace}: {error}");
        }
    }
}

#[cfg(test)]
mod tests;
