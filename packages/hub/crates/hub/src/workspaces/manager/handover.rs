//! Durable coordinator succession and the fence shared by runtime passes.
use crate::execution::process::model::Native;
use crate::workspaces::model::{Error, Registry, Result, valid_id};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::time::Instant;
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Condvar, Mutex},
};

#[cfg(unix)]
pub(crate) mod checkpoint;
#[cfg(unix)]
mod endpoints;
#[cfg(target_os = "macos")]
pub(crate) mod installation;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Committed,
    Adopting,
    Active,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Progress {
    pub(crate) id: String,
    pub(crate) phase: String,
    pub(crate) error: Option<Error>,
    pub(crate) selection: Option<Selection>,
    #[serde(skip)]
    pub(crate) candidate: std::path::PathBuf,
    /// In-memory only. A fresh manager may reconsider a prior deferral.
    #[cfg(unix)]
    #[serde(skip)]
    pub(crate) retry: Option<DeferredRetry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(unix)]
pub(crate) struct CandidateStamp {
    device: u64,
    inode: u64,
    changed: (i64, i64),
}

#[derive(Debug, Clone)]
#[cfg(unix)]
pub(crate) struct DeferredRetry {
    candidate: Option<CandidateStamp>,
    until: Instant,
}

#[cfg(unix)]
impl CandidateStamp {
    pub(crate) fn read(candidate: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = std::fs::metadata(candidate).ok()?;
        Some(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

#[cfg(unix)]
impl DeferredRetry {
    pub(crate) fn new(candidate: Option<CandidateStamp>, now: Instant) -> Self {
        Self {
            candidate,
            until: now + std::time::Duration::from_secs(30),
        }
    }

    pub(crate) fn applies(&self, candidate: Option<&CandidateStamp>, now: Instant) -> bool {
        self.candidate.as_ref() == candidate && now < self.until
    }
}

#[cfg(unix)]
impl Progress {
    pub(crate) fn suppresses_retry(
        &self,
        options: &succession::Options,
        stamp: Option<&CandidateStamp>,
        now: Instant,
    ) -> bool {
        self.phase == "deferred"
            && self.candidate == options.candidate
            && self.selection == options.selection
            && self
                .retry
                .as_ref()
                .is_some_and(|retry| retry.applies(stamp, now))
    }
}

/// Terminal outcome metadata, independent of resource or mutation authority.
#[derive(Default)]
pub(crate) struct History {
    entries: std::collections::VecDeque<(Progress, usize)>,
    bytes: usize,
    binding: Option<crate::workspaces::model::Binding>,
    root_id: String,
}
impl History {
    pub(crate) fn open(root: &Path, root_id: &str) -> Result<Self> {
        // Keep owned-root validation strict. History carries no authority and
        // malformed/future diagnostic bytes must not block ordinary work.
        crate::workspaces::storage::binding(root)?;
        match Self::read(root, root_id) {
            Ok(history) => Ok(history),
            Err(error) => {
                eprintln!(
                    "hub manager: handover history unavailable; original bytes preserved: {error}"
                );
                Ok(Self {
                    root_id: root_id.into(),
                    ..Self::default()
                })
            }
        }
    }

    fn read(root: &Path, root_id: &str) -> Result<Self> {
        use crate::workspaces::storage;
        let path = root.join("handover-history.json");
        let mut history = Self {
            binding: Some(storage::binding(root)?),
            root_id: root_id.into(),
            ..Self::default()
        };
        if path.try_exists()? {
            if std::fs::metadata(&path)?.len() > 1024 * 1024 {
                return Err(Error::new(
                    "handover_history",
                    "retained handover outcomes exceed capacity",
                ));
            }
            let record: Outcomes = storage::decode(&storage::read(&path)?)?;
            if record.version != 1 || record.root_id != root_id || record.entries.len() > 32 {
                return Err(Error::new(
                    "handover_history",
                    "retained handover outcomes have incompatible identity or schema",
                ));
            }
            for mut entry in record.entries {
                if !valid_id(&entry.progress.id)
                    || !matches!(
                        entry.progress.phase.as_str(),
                        "active" | "deferred" | "failed"
                    )
                    || !(entry.candidate.is_absolute()
                        || entry.candidate.as_os_str().is_empty()
                            && entry.progress.phase == "failed")
                    || entry.candidate.as_os_str().len() > 4096
                {
                    return Err(Error::new(
                        "handover_history",
                        "invalid retained handover outcome",
                    ));
                }
                entry.progress.candidate = entry.candidate;
                history.retain(entry.progress)?;
            }
        }
        Ok(history)
    }

    pub(crate) fn flush(&self, store: &crate::workspaces::storage::Store) -> Result<()> {
        use crate::workspaces::storage;
        let Some(binding) = &self.binding else {
            return Ok(());
        };
        storage::verify(binding)?;
        if binding.path != store.root || self.root_id != store.root_id {
            return Err(Error::new(
                "handover_history",
                "outcome writer has another project identity",
            ));
        }
        let entries = self
            .entries
            .iter()
            .map(|(progress, _)| Outcome {
                candidate: progress.candidate.clone(),
                progress: progress.clone(),
            })
            .collect();
        let bytes = storage::encode(&Outcomes {
            version: 1,
            root_id: self.root_id.clone(),
            entries,
        })?;
        if bytes.len() > 1024 * 1024 {
            return Err(Error::new(
                "handover_history",
                "retained handover outcomes exceed capacity",
            ));
        }
        store.handover_outcomes(&bytes)
    }

    pub(crate) fn find(&self, request: &str) -> Option<&Progress> {
        self.entries
            .iter()
            .find(|(progress, _)| progress.id == request)
            .map(|(progress, _)| progress)
    }
    #[cfg(unix)]
    /// The latest outcome, for status. Once `running` is the release a deferral
    /// selected or a later one, that deferral would read as a pending handover
    /// to an older build, so only `find` still returns it.
    pub(crate) fn latest(&self, running: &str) -> Option<&Progress> {
        let (progress, _) = self.entries.back()?;
        let superseded = progress.phase == "deferred"
            && progress
                .selection
                .as_ref()
                .is_some_and(|selection| !super::newer_build(&selection.build, running));
        (!superseded).then_some(progress)
    }

    #[cfg(unix)]
    pub(crate) fn recent_deferral(
        &self,
        options: &succession::Options,
        stamp: Option<&CandidateStamp>,
        now: Instant,
    ) -> Option<&Progress> {
        self.entries
            .iter()
            .rev()
            .map(|(progress, _)| progress)
            .find(|progress| progress.suppresses_retry(options, stamp, now))
    }

    pub(crate) fn retain(&mut self, progress: Progress) -> Result<()> {
        if let Some(index) = self
            .entries
            .iter()
            .position(|(previous, _)| previous.id == progress.id)
        {
            self.bytes -= self.entries.remove(index).expect("known entry").1;
        }
        let bytes = serde_json::to_vec(&Outcome {
            candidate: progress.candidate.clone(),
            progress: progress.clone(),
        })?
        .len();
        if bytes > 64 * 1024 {
            return Ok(());
        }
        while self.entries.len() >= 32 || self.bytes + bytes > 1024 * 1024 - 64 * 1024 {
            let Some((_, removed)) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= removed;
        }
        self.bytes += bytes;
        self.entries.push_back((progress, bytes));
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    progress: Progress,
    candidate: std::path::PathBuf,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcomes {
    version: u32,
    root_id: String,
    entries: Vec<Outcome>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub(crate) build: String,
    pub(crate) protocol: u32,
    pub(crate) state: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub(crate) generation: String,
    pub(crate) target: String,
    pub(crate) guard: Native,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnerEntry {
    pub(crate) execution: String,
    pub(crate) token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) process: Option<Native>,
}

/// Maximum foreground owners representable to every version-1 record reader.
pub(crate) const V1_OWNER_LIMIT: usize = 8;

pub(crate) fn valid_owners(owners: &[OwnerEntry]) -> bool {
    let mut executions = BTreeSet::new();
    owners.iter().all(|owner| {
        valid_id(&owner.execution) && valid_id(&owner.token) && executions.insert(&owner.execution)
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub(crate) version: u32,
    pub(crate) id: String,
    pub(crate) root_id: String,
    pub(crate) predecessor: String,
    pub(crate) successor: String,
    pub(crate) process: Native,
    pub(crate) revision: u64,
    pub(crate) digest: String,
    pub(crate) entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) owners: Vec<OwnerEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gateway: Option<crate::execution::routing::gateway::worker::Inventory>,
    pub(crate) phase: Phase,
}
impl Record {
    pub(crate) fn pending(&self) -> bool {
        matches!(self.phase, Phase::Committed | Phase::Adopting)
    }
}

pub(crate) fn validate(state: &Registry, previous: Option<&Registry>) -> Result<()> {
    validate_after(state, previous.and_then(|s| s.handover.as_ref()))
}

/// [`validate`] against the transfer record the previous state held.
pub(crate) fn validate_after(state: &Registry, previous: Option<&Record>) -> Result<()> {
    if let Some(record) = &state.handover {
        let unique = record
            .entries
            .iter()
            .map(|e| (&e.generation, &e.target))
            .collect::<std::collections::BTreeSet<_>>();
        if record.version != 1
            || !valid_id(&record.id)
            || !valid_id(&record.root_id)
            || !valid_id(&record.predecessor)
            || !valid_id(&record.successor)
            || record.predecessor == record.successor
            || record.digest.len() != 64
            || !record.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            || record.process.pid == 0
            || record.entries.len() + usize::from(record.gateway.is_some()) > 1024
            || record.owners.len() > V1_OWNER_LIMIT
            || !valid_owners(&record.owners)
            || record.gateway.as_ref().is_some_and(|gateway| {
                !valid_id(&gateway.id)
                    || gateway.process.pid == 0
                    || gateway.snapshot.port == Some(0)
                    || gateway.snapshot.routes.len() > 4096
                    || gateway.snapshot.routes.iter().any(|route| {
                        !valid_id(&route.workspace)
                            || !valid_id(&route.generation)
                            || route.host.is_empty()
                            || route.host.len() > 253
                            || route
                                .upstream
                                .is_some_and(|upstream| upstream.address().port() == 0)
                    })
            })
            || record.owners.iter().any(|owner| {
                record.pending()
                    && !state
                        .executions
                        .executions
                        .get(&owner.execution)
                        .is_some_and(|execution| !execution.detached && !execution.phase.terminal())
            })
            || unique.len() != record.entries.len()
            || record.revision >= state.sequence
            || record.entries.iter().any(|e| {
                !valid_id(&e.generation)
                    || e.target.is_empty()
                    || e.guard.pid == 0
                    || (record.pending()
                        && state
                            .runs
                            .get(&e.generation)
                            .and_then(|run| run.services.get(&e.target))
                            .and_then(|observation| observation.guard.as_ref())
                            != Some(&e.guard))
            })
        {
            return Err(Error::new(
                "handover_state",
                "invalid durable ownership transfer",
            ));
        }
        if let Some(old) = previous.filter(|r| r.pending()) {
            let mut expected = old.clone();
            expected.phase = record.phase;
            if expected != *record
                || !matches!(
                    (old.phase, record.phase),
                    (
                        Phase::Committed,
                        Phase::Committed | Phase::Adopting | Phase::Failed
                    ) | (
                        Phase::Adopting,
                        Phase::Adopting | Phase::Active | Phase::Failed
                    )
                )
            {
                return Err(Error::new(
                    "handover_state",
                    "committed transfer identity cannot change",
                ));
            }
        }
    } else if previous.is_some_and(Record::pending) {
        return Err(Error::new(
            "handover_state",
            "unresolved transfer cannot be discarded",
        ));
    }
    Ok(())
}

/// Gate before capability publication, migration or orphan cleanup. Only the
/// actual named candidate may enter adoption; another owner waits while it lives.
#[cfg(unix)]
pub(crate) fn writer_admission(_root: &Path, state: &Registry) -> Result<()> {
    match state.handover.as_ref().filter(|r| r.pending()) {
        Some(record) => pending_writer_admission(record),
        None => Ok(()),
    }
}

/// Guard-copy evidence cannot override a live successor's fence. Once it has
/// settled, ordinary copy recovery still leaves guards belonging elsewhere
/// untouched.
#[cfg(target_os = "macos")]
fn pending_writer_admission(record: &Record) -> Result<()> {
    use crate::execution::process::native;
    let own = native::identity(std::process::id())?;
    if own.as_ref() == Some(&record.process) {
        return Ok(());
    }
    if native::observe(&record.process)? != native::Observation::Gone {
        let mut error = Error::new(
            "handover_pending",
            "the committed successor must finish adoption before another writer starts",
        );
        error
            .context
            .insert("successor".into(), serde_json::json!(record.successor));
        error.context.insert(
            "successor_process".into(),
            serde_json::json!(record.process),
        );
        return Err(error);
    }
    Ok(())
}

/// Without native process identities, a pending transfer cannot be reconciled.
#[cfg(all(unix, not(target_os = "macos")))]
fn pending_writer_admission(_record: &Record) -> Result<()> {
    Err(Error::new(
        "handover_pending",
        "native transfer reconciliation requires its supported host",
    ))
}

#[derive(Default)]
#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only the Unix workspace manager hands over")
)]
struct State {
    paused: bool,
    retired: bool,
    active: usize,
}
#[derive(Default)]
#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only the Unix workspace manager hands over")
)]
pub(crate) struct Gate {
    state: Mutex<State>,
    changed: Condvar,
}
#[cfg(unix)]
pub(crate) struct Pass<'a>(&'a Gate);
#[cfg(unix)]
impl Drop for Pass<'_> {
    fn drop(&mut self) {
        let mut state = self
            .0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.active -= 1;
        self.0.changed.notify_all();
    }
}
#[cfg(unix)]
impl Gate {
    pub(crate) fn enter(&self) -> Option<Pass<'_>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while state.paused && !state.retired {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        if state.retired {
            return None;
        }
        state.active += 1;
        Some(Pass(self))
    }
    pub(crate) fn pause(&self, until: Instant) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| Error::new("handover_state", "runtime fence lock failed"))?;
        if state.paused || state.retired {
            return Err(Error::new("handover_state", "runtime already paused"));
        }
        state.paused = true;
        while state.active != 0 {
            let Some(left) = until.checked_duration_since(Instant::now()) else {
                state.paused = false;
                self.changed.notify_all();
                return Err(Error::new(
                    "handover_busy",
                    "runtime did not reach a safe boundary",
                ));
            };
            state = self
                .changed
                .wait_timeout(state, left)
                .map_err(|_| Error::new("handover_state", "runtime fence lock failed"))?
                .0;
        }
        Ok(())
    }
    pub(crate) fn resume(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.retired {
            state.paused = false;
        }
        self.changed.notify_all();
    }
    pub(crate) fn retire(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.retired = true;
        self.changed.notify_all();
    }
    pub(crate) fn retired(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retired
    }
}

#[cfg(unix)]
pub(crate) mod succession;

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::{
        execution::process::native,
        workspaces::{model::id, storage::Store},
    };

    #[test]
    fn automatic_handover_reuses_a_recent_deferral_until_the_image_changes() {
        use crate::workspaces::{
            engine::Engine,
            model::{IPC_VERSION, STATE_VERSION},
        };
        let temporary = tempfile::tempdir().unwrap();
        let engine = std::sync::Arc::new(Engine::open(&temporary.path().join("state")).unwrap());
        let candidate = temporary.path().join("missing-hub");
        let options = || succession::Options {
            version: 1,
            candidate: candidate.clone(),
            selection: Some(Selection {
                build: "999.0.0".into(),
                protocol: IPC_VERSION,
                state: STATE_VERSION,
            }),
        };
        let deferred = |request: &str| {
            let until = Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let status = succession::lookup(&engine, request).unwrap();
                if status["phase"] == "deferred" {
                    return status;
                }
                assert!(Instant::now() < until, "{status}");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let first = id().unwrap();
        succession::start(&engine, &first, options()).unwrap();
        let outcome = deferred(&first);
        let second = id().unwrap();
        assert_eq!(
            succession::start(&engine, &second, options()).unwrap()["id"],
            outcome["id"]
        );
        let now = Instant::now();
        assert!(
            !DeferredRetry::new(None, now).applies(None, now + std::time::Duration::from_secs(30))
        );

        std::fs::write(&candidate, "different candidate").unwrap();
        let third = id().unwrap();
        assert_eq!(
            succession::start(&engine, &third, options()).unwrap()["id"],
            third
        );
        deferred(&third);
    }
    #[test]
    fn a_deferral_stops_being_reported_once_its_selected_build_is_running() {
        let deferral = |build: Option<&str>| Progress {
            id: "a".repeat(32),
            phase: "deferred".into(),
            error: None,
            candidate: "/example/hub".into(),
            selection: build.map(|build| Selection {
                build: build.into(),
                protocol: 1,
                state: 1,
            }),
            retry: None,
        };
        for (build, reported) in [
            (Some("0.85.0"), false),
            (Some("0.90.0"), false),
            (Some("0.91.0"), true),
            (None, true),
        ] {
            let mut history = History::default();
            history.retain(deferral(build)).unwrap();
            assert_eq!(history.latest("0.90.0").is_some(), reported, "{build:?}");
            assert!(history.find(&"a".repeat(32)).is_some());
        }
    }
    #[test]
    fn handover_history_evicts_oldest_outcomes_within_count_and_byte_bounds() {
        let progress = |number: usize, message: &str| Progress {
            id: format!("{number:032x}"),
            phase: "deferred".into(),
            error: Some(Error::new("handover_deferred", message)),
            candidate: "/example/hub".into(),
            selection: None,
            retry: None,
        };
        let mut history = History::default();
        for number in 0..40 {
            history.retain(progress(number, "busy")).unwrap();
        }
        assert!(history.find(&format!("{:032x}", 7)).is_none());
        assert!(history.find(&format!("{:032x}", 8)).is_some());
        assert!(history.find(&format!("{:032x}", 39)).is_some());
        let message = "x".repeat(48 * 1024);
        for number in 40..80 {
            history.retain(progress(number, &message)).unwrap();
        }
        assert!(history.find(&format!("{:032x}", 40)).is_none());
        assert!(history.find(&format!("{:032x}", 79)).is_some());
        assert!(history.entries.len() < 31);
        assert!(history.bytes <= 1024 * 1024 - 64 * 1024);
        history
            .retain(progress(80, &"x".repeat(64 * 1024)))
            .unwrap();
        assert!(history.find(&format!("{:032x}", 80)).is_none());
        assert!(history.find(&format!("{:032x}", 79)).is_some());
    }

    #[test]
    fn handover_history_survives_reopen_and_refuses_frozen_or_foreign_writers() {
        let temporary = tempfile::tempdir().unwrap();
        let mut store = Store::open(&temporary.path().join("state")).unwrap();
        let mut history = History::open(&store.root, &store.root_id).unwrap();
        let request = id().unwrap();
        history
            .retain(Progress {
                id: request.clone(),
                phase: "deferred".into(),
                error: Some(Error::new("busy", "copying")),
                candidate: "/example/hub".into(),
                selection: None,
                retry: None,
            })
            .unwrap();
        history.flush(&store).unwrap();
        let reloaded = History::open(&store.root, &store.root_id).unwrap();
        assert_eq!(
            reloaded
                .find(&request)
                .unwrap()
                .error
                .as_ref()
                .unwrap()
                .message,
            "copying"
        );
        assert!(
            History::open(&store.root, &id().unwrap())
                .unwrap()
                .find(&request)
                .is_none()
        );
        let frozen = Store::inspection(&store.root).unwrap();
        assert!(reloaded.flush(&frozen).is_err());
        store.handover_fenced = true;
        assert_eq!(reloaded.flush(&store).unwrap_err().code, "handover_fenced");
    }
    #[test]
    fn handover_history_preserves_invalid_bytes_and_keeps_run_local_outcomes() {
        let temporary = tempfile::tempdir().unwrap();
        let store = Store::open(&temporary.path().join("state")).unwrap();
        let path = store.root.join("handover-history.json");
        for bytes in [
            b"{".to_vec(),
            b"{\"version\":999}".to_vec(),
            vec![b'x'; 1024 * 1024 + 1],
        ] {
            crate::workspaces::storage::atomic(&path, &bytes).unwrap();
            let mut history = History::open(&store.root, &store.root_id).unwrap();
            assert!(history.entries.is_empty());
            let request = id().unwrap();
            history
                .retain(Progress {
                    id: request.clone(),
                    phase: "failed".into(),
                    error: None,
                    candidate: std::path::PathBuf::new(),
                    selection: None,
                    retry: None,
                })
                .unwrap();
            assert!(history.find(&request).is_some());
            history.flush(&store).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    struct Reap(std::process::Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    #[test]
    fn handover_barrier_fences_retained_stores_and_blocks_other_startup_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        let mut store = Store::open(&root).unwrap();
        let child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let process = native::identity(child.id()).unwrap().unwrap();
        let mut child = Reap(child);
        let record = Record {
            version: 1,
            id: id().unwrap(),
            root_id: store.root_id.clone(),
            predecessor: id().unwrap(),
            successor: id().unwrap(),
            process,
            revision: store.state.sequence,
            digest: "a".repeat(64),
            entries: Vec::new(),
            owners: Vec::new(),
            gateway: None,
            phase: Phase::Committed,
        };
        store.commit_handover(record.clone()).unwrap();
        let state = store.state.clone();
        assert_eq!(store.commit(state).unwrap_err().code, "handover_fenced");
        assert_eq!(Store::open(&root).err().unwrap().code, "manager_busy");
        store.release_handover_writer().unwrap();
        assert_eq!(Store::open(&root).err().unwrap().code, "handover_pending");
        assert_eq!(Store::snapshot(&root).unwrap().handover.unwrap(), record);
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        let mut next = Store::open(&root).unwrap();
        let mut state = next.state.clone();
        state.handover.as_mut().unwrap().successor = id().unwrap();
        assert_eq!(next.commit(state).unwrap_err().code, "handover_state");
        let mut state = next.state.clone();
        state.handover.as_mut().unwrap().phase = Phase::Failed;
        next.commit(state).unwrap();
        let preview = crate::workspaces::engine::Engine::inspection(&root).unwrap();
        assert_eq!(
            preview
                .handover_history
                .lock()
                .unwrap()
                .find(&record.id)
                .unwrap()
                .phase,
            "failed"
        );
        assert!(
            !root.join("handover-history.json").exists(),
            "inspection wrote outcome metadata"
        );
        assert_eq!(
            store.commit(store.state.clone()).unwrap_err().code,
            "handover_fenced"
        );
    }
    #[test]
    fn handover_runtime_passes_resume_before_commit_and_cannot_resume_after_retirement() {
        let gate = std::sync::Arc::new(Gate::default());
        gate.pause(Instant::now() + std::time::Duration::from_secs(1))
            .unwrap();
        let other = std::sync::Arc::clone(&gate);
        let (tx, rx) = std::sync::mpsc::channel();
        let started = std::sync::Arc::new(std::sync::Barrier::new(2));
        let waiting = std::sync::Arc::clone(&started);
        let worker = std::thread::spawn(move || {
            waiting.wait();
            let pass = other.enter();
            tx.send(pass.is_some()).unwrap();
        });
        started.wait();
        assert!(rx.try_recv().is_err());
        gate.resume();
        assert!(rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap());
        worker.join().unwrap();
        gate.pause(Instant::now() + std::time::Duration::from_secs(1))
            .unwrap();
        gate.retire();
        gate.resume();
        assert!(gate.enter().is_none());
    }
}
