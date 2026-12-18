//! Canonical per-run records and their disposable search index.

use super::{
    Coverage, ExecutionMetadata, Filters, MAX_EXECUTIONS, Metadata, Normalized, Report, VERSION,
    model_label, overall_outcome, settings,
};
use crate::{
    features::pagination,
    workspaces::{Error, Result, model, storage},
};
use canonic_mcp_kit::page::{Builder, Casing, Error as PageError, Limits, Position};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, BinaryHeap},
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    time::SystemTime,
};

const DIRECTORY: &str = "run-reports";
/// Version 2 adds timings, counters and parent IDs. Any other version is
/// rebuilt from the canonical record on its next read.
const INDEX_VERSION: u32 = 2;
const TASK_PREVIEW: usize = 16;
const MAX_SCAN: usize = 256;
/// Aggregates read at most this many newest reports and say when they stop early.
const MAX_ANALYSIS: usize = 10_000;
const MAX_REPORT_BYTES: usize = 256 * 1024;

#[derive(Serialize, Deserialize)]
struct Index {
    version: u32,
    stamp: FileStamp,
    row: Metadata,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct FileStamp {
    bytes: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(not(unix))]
    created: Option<SystemTime>,
}

impl FileStamp {
    fn read(path: &Path) -> Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;

        storage::regular(path)?;
        let metadata = fs::symlink_metadata(path)?;
        if metadata.len() > MAX_REPORT_BYTES as u64 {
            return Err(report_invalid());
        }
        Ok(Self {
            bytes: metadata.len(),
            modified: metadata.modified()?,
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
            #[cfg(not(unix))]
            created: metadata.created().ok(),
        })
    }
}

#[derive(Clone, Copy)]
enum Access {
    Read,
    #[cfg(any(target_os = "macos", test))]
    Create,
    Write,
    #[cfg(target_os = "macos")]
    TryWrite,
}

struct Store {
    path: PathBuf,
    _lock: File,
}

impl Store {
    fn open(root: &Path, access: Access) -> Result<Option<Self>> {
        let create = match access {
            #[cfg(any(target_os = "macos", test))]
            Access::Create => true,
            _ => false,
        };
        let path = root.join(DIRECTORY);
        if create {
            storage::private_directory(root)?;
            if !exists(&path)? {
                storage::directory(&path)?;
            }
        } else if !exists(&path)? {
            return Ok(None);
        }
        storage::private_directory(&path)?;
        let lock_path = path.join("lock");
        let lock = if create {
            lock_file(&lock_path)?
        } else {
            storage::regular(&lock_path)?;
            storage::options().read(true).write(true).open(&lock_path)?
        };
        match access {
            Access::Read => fs2::FileExt::lock_shared(&lock)?,
            #[cfg(target_os = "macos")]
            Access::TryWrite if !exclusive(&lock)? => {
                return Err(Error::new("report_busy", "The report store is busy"));
            }
            #[cfg(target_os = "macos")]
            Access::TryWrite => {}
            #[cfg(any(target_os = "macos", test))]
            Access::Create => fs2::FileExt::lock_exclusive(&lock)?,
            Access::Write => fs2::FileExt::lock_exclusive(&lock)?,
        }
        let records = path.join("records");
        if create && !exists(&records)? {
            storage::directory(&records)?;
        }
        storage::private_directory(&records)?;
        Ok(Some(Self { path, _lock: lock }))
    }

    fn records(&self) -> PathBuf {
        self.path.join("records")
    }

    fn record(&self, id: &str) -> PathBuf {
        self.records().join(format!("{id}.json"))
    }

    fn index(&self, id: &str) -> PathBuf {
        self.record(id).with_extension("index")
    }

    fn owner(&self, execution: &str) -> PathBuf {
        self.path.join(format!("{execution}.execution"))
    }

    fn read(&self, id: &str) -> Result<Report> {
        let path = self.record(id);
        if !exists(&path)? {
            return Err(report_missing());
        }
        let bytes = read_bounded(&path)?;
        let Ok(record) = storage::decode::<Report>(&bytes) else {
            #[derive(Deserialize)]
            struct Version {
                version: u64,
            }
            if let Ok(header) = storage::decode::<Version>(&bytes)
                && header.version != u64::from(VERSION)
            {
                return Err(report_version(header.version));
            }
            return Err(report_invalid());
        };
        if record.version != VERSION {
            return Err(report_version(u64::from(record.version)));
        }
        if record.id != id || record.task_id != record.workspace_id || !valid_report(&record) {
            return Err(report_invalid());
        }
        Ok(record)
    }

    fn metadata(&self, id: &str) -> Result<Metadata> {
        let path = self.record(id);
        let stamp = FileStamp::read(&path)?;
        if let Ok(bytes) = read_bounded(&self.index(id))
            && let Ok(index) = storage::decode::<Index>(&bytes)
            && index.version == INDEX_VERSION
            && index.stamp == stamp
            && index.row.id == id
            && model::valid_id(&index.row.task_id)
            && (1..=MAX_EXECUTIONS).contains(&index.row.executions.len())
        {
            return Ok(index.row);
        }
        let row = self.read(id)?.metadata();
        if FileStamp::read(&path)? != stamp {
            return Err(Error::new(
                "report_changed",
                "The report changed during inspection",
            ));
        }
        // Canonical records are locked across our read. Concurrent Hub readers
        // can rebuild the same receipt, each publishing it atomically.
        self.cache(stamp, &row);
        Ok(row)
    }

    fn cache(&self, stamp: FileStamp, row: &Metadata) {
        let path = self.index(&row.id);
        if exists(&path).is_ok_and(|present| !present || storage::regular(&path).is_ok())
            && let Ok(bytes) = storage::encode(&Index {
                version: INDEX_VERSION,
                stamp,
                row: row.clone(),
            })
        {
            let _ = write_bounded(&path, &bytes);
        }
    }

    fn candidates(&self, after: Option<&str>, limit: usize) -> Result<Vec<String>> {
        let mut ids = BinaryHeap::<String>::new();
        for entry in fs::read_dir(self.records())? {
            let path = entry?.path();
            let Some(id) = path
                .file_stem()
                .and_then(|name| name.to_str())
                .filter(|name| {
                    model::valid_id(name) && path.extension().is_some_and(|ext| ext == "json")
                })
            else {
                continue;
            };
            if after.is_some_and(|after| id <= after) {
                continue;
            }
            if ids.len() == limit && ids.peek().is_some_and(|last| id >= last.as_str()) {
                continue;
            }
            ids.push(id.to_owned());
            if ids.len() > limit {
                ids.pop();
            }
        }
        Ok(ids.into_sorted_vec())
    }

    #[cfg(any(target_os = "macos", test))]
    fn parent(&self, execution: &str) -> Result<Option<Report>> {
        super::id(execution)?;
        let owner = self.owner(execution);
        if !exists(&owner)? {
            return Ok(None);
        }
        let bytes = read_bounded(&owner)?;
        let report_id = std::str::from_utf8(&bytes).map_err(|_| report_invalid())?;
        if !model::valid_id(report_id) {
            return Err(report_invalid());
        }
        let report = self.read(report_id)?;
        if !report.executions.iter().any(|row| row.id == execution) {
            return Err(Error::new(
                "report_owner_unavailable",
                "The parent report does not contain its verified execution",
            ));
        }
        Ok(Some(report))
    }

    #[cfg(any(target_os = "macos", test))]
    fn write(&self, report: &Report) -> Result<()> {
        let path = self.record(&report.id);
        write_bounded(&path, &storage::encode(report)?)?;
        // A cache outage cannot turn a committed canonical outcome into an
        // incomplete execution. The next query can rebuild just this row.
        if let Ok(stamp) = FileStamp::read(&path) {
            self.cache(stamp, &report.metadata());
        }
        Ok(())
    }

    #[cfg(any(target_os = "macos", test))]
    fn lease(&self, id: &str) -> Result<File> {
        lock_file(&self.lease_path(id))
    }

    fn lease_path(&self, id: &str) -> PathBuf {
        self.path.join(format!("{id}.lease"))
    }

    fn inactive(&self, id: &str) -> Result<bool> {
        let path = self.lease_path(id);
        if !exists(&path)? {
            return Ok(true);
        }
        storage::regular(&path)?;
        exclusive(&storage::options().read(true).write(true).open(path)?)
    }

    fn delete_record(&self, id: &str, executions: Option<&[ExecutionMetadata]>) -> Result<()> {
        if let Some(executions) = executions {
            for execution in executions {
                let path = self.owner(&execution.id);
                if read_bounded(&path).is_ok_and(|bytes| bytes == id.as_bytes()) {
                    remove_if_present(&path)?;
                }
            }
        } else {
            // An explicit deletion of corrupt state has no trustworthy
            // execution list. Remove only receipts that name this exact ID.
            for entry in fs::read_dir(&self.path)? {
                let path = entry?.path();
                if path.extension().is_some_and(|suffix| suffix == "execution")
                    && read_bounded(&path).is_ok_and(|bytes| bytes == id.as_bytes())
                {
                    remove_if_present(&path)?;
                }
            }
        }
        storage::sync(&File::open(&self.path)?)?;
        fs::remove_file(self.record(id))?;
        storage::sync(&File::open(self.records())?)?;
        // An unusable sidecar cannot make a committed deletion fail. It is
        // invisible to discovery once the authoritative filename is gone.
        let _ = remove_if_present(&self.index(id));
        remove_if_present(&self.lease_path(id))?;
        storage::sync(&File::open(&self.path)?)?;
        Ok(())
    }
}

fn report_missing() -> Error {
    Error::new("report_missing", "This project has no report with that ID")
}

fn report_invalid() -> Error {
    Error::new(
        "report_invalid",
        "The saved report is unreadable or invalid",
    )
}

fn report_version(version: u64) -> Error {
    let mut error = Error::new(
        "report_version",
        "Use a compatible Hub version to inspect or delete this report",
    );
    error
        .context
        .insert("observed_version".into(), json!(version));
    error
        .context
        .insert("supported_version".into(), json!(VERSION));
    error
}

fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    storage::regular(path)?;
    let mut bytes = Vec::new();
    File::open(path)?
        .take((MAX_REPORT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_REPORT_BYTES {
        return Err(report_invalid());
    }
    Ok(bytes)
}

fn write_bounded(path: &Path, bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_REPORT_BYTES {
        return Err(Error::new(
            "report_capacity",
            "The report exceeds its storage size limit",
        ));
    }
    storage::atomic(path, bytes)
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn lock_file(path: &Path) -> Result<File> {
    match storage::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => Ok(file),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            storage::regular(path)?;
            Ok(storage::options().read(true).write(true).open(path)?)
        }
        Err(error) => Err(error.into()),
    }
}

fn valid_report(report: &Report) -> bool {
    if !model::valid_id(&report.task_id) || report.executions.len() > MAX_EXECUTIONS {
        return false;
    }
    let Some(root) = report.executions.first() else {
        return false;
    };
    if root.workspace_id != report.workspace_id || root.parent_execution_id.is_some() {
        return false;
    }
    let mut ids = BTreeSet::new();
    report.executions.iter().enumerate().all(|(index, row)| {
        model::valid_id(&row.id)
            && model::valid_id(&row.workspace_id)
            && (index == 0
                || row
                    .parent_execution_id
                    .as_deref()
                    .is_some_and(|parent| ids.contains(parent)))
            && row.facets.model.as_deref().is_none_or(model_label)
            && row.facets.evidence.valid_labels()
            && row
                .facets
                .evidence
                .step
                .as_deref()
                .is_none_or(model::valid_id)
            && ids.insert(row.id.as_str())
    })
}

pub(crate) fn list(root: &Path, filter: &Filters, page: &pagination::Arguments) -> Result<Value> {
    filter.validate()?;
    let scope = pagination::scope("report_list", &(root, filter))?;
    let seek = pagination::start(&scope, page)?;
    let key = seek
        .as_deref()
        .map(|key| {
            std::str::from_utf8(key)
                .ok()
                .filter(|id| model::valid_id(id))
                .ok_or(PageError::InvalidCursor)
        })
        .transpose()?;
    let store = Store::open(root, Access::Read)?;
    let Some(store) = store else {
        return pagination::collect(
            &scope,
            page,
            std::iter::empty::<(Vec<u8>, Value)>(),
            Ok,
            "report_show",
        );
    };
    let candidates = store.candidates(key, MAX_SCAN + 1)?;
    let mut builder = Builder::new(
        &scope,
        Limits::STANDARD.limit(page.limit)?,
        Limits::STANDARD,
        1024 * 1024,
        "report_show",
    )?;
    let mut unavailable = Unavailable::default();
    let mut examined = None;
    for id in candidates.iter().take(MAX_SCAN) {
        if builder.is_full() {
            break;
        }
        if let Some(row) = unavailable.metadata(&store, id)
            && filter.matches(&row)
            && !builder.push(row.view(), &Position::Keyset(id.as_bytes().to_vec()))?
        {
            break;
        }
        examined = Some(id);
    }
    let more = examined != candidates.last();
    let mut result = builder.finish(more).render(Casing::Snake);
    // A selective query can spend a whole inspection batch without a match.
    // Resume after the last examined record, even when this page is empty.
    if more && let Some(id) = examined {
        result["next_cursor"] = json!(scope.encode(&Position::Keyset(id.as_bytes().to_vec()))?);
    }
    unavailable.add_to(&mut result);
    Ok(result)
}

/// Index rows of every report matching `filter`, newest first, for aggregate
/// views. Each row comes from its index sidecar when that is current.
#[derive(Default)]
pub(super) struct Scanned {
    pub(super) rows: Vec<Metadata>,
    pub(super) unavailable_total: usize,
    pub(super) unavailable: Vec<Value>,
    /// The scan stopped at the analysis limit with older candidates left.
    pub(super) truncated: bool,
}

/// Hub's report IDs start with the complement of the report's start second,
/// so they sort newest first and reports newer than `before` are skipped
/// without reading them. The limit counts matching reports, so an old window
/// behind many newer reports is still reached.
pub(super) fn scan(root: &Path, filter: &Filters) -> Result<Scanned> {
    scan_up_to(root, filter, MAX_ANALYSIS)
}

pub(super) fn scan_up_to(root: &Path, filter: &Filters, limit: usize) -> Result<Scanned> {
    filter.validate()?;
    let Some(store) = Store::open(root, Access::Read)? else {
        return Ok(Scanned::default());
    };
    let mut scanned = Scanned::default();
    let mut unavailable = Unavailable::default();
    for id in store.candidates(None, usize::MAX)? {
        let start = encoded_start(&id);
        if filter
            .before
            .is_some_and(|before| start.is_some_and(|start| start >= before))
        {
            continue;
        }
        let older = filter
            .since
            .is_some_and(|since| start.is_some_and(|start| start < since));
        if scanned.rows.len() == limit {
            scanned.truncated = !older;
            break;
        }
        let Some(row) = unavailable.metadata(&store, &id) else {
            continue;
        };
        // Once a verified ID is older than the window, every later one is too.
        if older && start == Some(row.started_at) {
            break;
        }
        if filter.matches(&row) {
            scanned.rows.push(row);
        }
    }
    scanned.unavailable_total = unavailable.total;
    scanned.unavailable = unavailable.items;
    Ok(scanned)
}

/// Saves a complete canonical record and its index, as settlement would.
#[cfg(test)]
pub(super) fn write_fixture(root: &Path, report: &Report) {
    Store::open(root, Access::Create)
        .unwrap()
        .unwrap()
        .write(report)
        .unwrap();
}

/// The index sidecar's path for a record, for upgrade tests.
#[cfg(test)]
pub(super) fn index_path(root: &Path, id: &str) -> PathBuf {
    root.join(DIRECTORY)
        .join("records")
        .join(format!("{id}.index"))
}

fn encoded_start(id: &str) -> Option<u64> {
    u64::from_str_radix(id.get(..16)?, 16)
        .ok()
        .map(|complement| u64::MAX - complement)
}

pub(crate) fn show(root: &Path, id: &str) -> Result<Value> {
    super::id(id)?;
    let report = Store::open(root, Access::Read)?
        .ok_or_else(report_missing)?
        .read(id)?;
    let outcome = overall_outcome(
        report.executions.iter().map(|row| row.facets.outcome),
        report.omitted_executions,
    );
    let mut result = serde_json::to_value(&report)?;
    result["outcome"] = json!(outcome);
    result["wall_elapsed_ms"] = json!(report.executions[0].elapsed_ms);
    // Comparable counts beside each provider's raw counters; measured rows only.
    let mut total = Normalized::default();
    for (index, execution) in report.executions.iter().enumerate() {
        if execution.facets.coverage == Coverage::Unknown {
            continue;
        }
        let tokens = Normalized::from_raw(execution.facets.agent, execution.tokens);
        total.add(&tokens);
        result["executions"][index]["normalized_tokens"] = tokens.view();
    }
    let coverage = Coverage::combined(
        report.executions.iter().map(|row| row.facets.coverage),
        report.omitted_executions,
    );
    result["coverage"] = json!(coverage);
    result["tokens"] = if coverage == Coverage::Unknown {
        Value::Null
    } else {
        total.view()
    };
    Ok(result)
}

pub(crate) fn task_links(root: &Path, task: &str) -> Value {
    let result = (|| -> Result<Value> {
        let Some(store) = Store::open(root, Access::Read)? else {
            return Ok(json!({"items":[],"total":0}));
        };
        let candidates = store.candidates(None, MAX_SCAN + 1)?;
        let mut items = Vec::new();
        let mut total = 0;
        let mut unavailable = Unavailable::default();
        for id in candidates.iter().take(MAX_SCAN) {
            if let Some(row) = unavailable.metadata(&store, id)
                && row.task_id == task
            {
                if items.len() < TASK_PREVIEW {
                    items.push(row.view());
                }
                total += 1;
            }
        }
        let complete = candidates.len() <= MAX_SCAN && unavailable.total == 0;
        let mut result = json!({
            "items":items, "has_more":!complete || total > TASK_PREVIEW,
            "tool":"report_list", "arguments":{"task":task},
        });
        if complete {
            result["total"] = json!(total);
        }
        unavailable.add_to(&mut result);
        Ok(result)
    })();
    result.unwrap_or_else(|error| json!({"status":"unavailable","code":error.code}))
}

#[derive(Default)]
struct Unavailable {
    total: usize,
    items: Vec<Value>,
}

impl Unavailable {
    fn metadata(&mut self, store: &Store, id: &str) -> Option<Metadata> {
        match store.metadata(id) {
            Ok(row) => Some(row),
            Err(error) => {
                self.total += 1;
                if self.items.len() < TASK_PREVIEW {
                    self.items.push(json!({"id":id,"code":error.code}));
                }
                None
            }
        }
    }

    fn add_to(self, result: &mut Value) {
        if self.total > 0 {
            result["unavailable_total"] = json!(self.total);
            result["unavailable"] = json!(self.items);
        }
    }
}

fn exclusive(file: &File) -> Result<bool> {
    match fs2::FileExt::try_lock_exclusive(file) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn delete(root: &Path, id: &str, yes: bool) -> Result<Value> {
    super::id(id)?;
    let access = if yes { Access::Write } else { Access::Read };
    let store = Store::open(root, access)?.ok_or_else(report_missing)?;
    let row = match store.read(id) {
        Ok(report) => Some(report.metadata()),
        Err(error) if error.code == "report_invalid" => None,
        Err(error) => return Err(error),
    };
    if !store.inactive(id)? {
        return Err(Error::new(
            "report_active",
            "This report has an active execution",
        ));
    }
    if yes {
        // The project write lock prevents new admissions after the lease check.
        store.delete_record(id, row.as_ref().map(|row| row.executions.as_slice()))?;
    }
    let mut result = json!({"id":id,"outcome":if yes {"deleted"} else {"preview"}});
    if row.is_none() {
        result["record_status"] = json!("report_invalid");
    }
    Ok(result)
}

pub(crate) fn prune(root: &Path, yes: bool) -> Result<Value> {
    let days = settings(root)?
        .retention
        .and_then(|retention| retention.max_age_days)
        .ok_or_else(|| {
            Error::new(
                "report_retention_unset",
                "Set reporting.retention.max_age_days before pruning reports",
            )
        })?;
    let cutoff = model::now().saturating_sub(u64::from(days.get()) * 86_400);
    let access = if yes { Access::Write } else { Access::Read };
    let Some(store) = Store::open(root, access)? else {
        return Ok(json!({"eligible":0,"deleted":0}));
    };
    let mut unavailable = Unavailable::default();
    let mut eligible = 0;
    for id in store.candidates(None, usize::MAX)? {
        let Some(row) = unavailable.metadata(&store, &id) else {
            continue;
        };
        if row.last_activity >= cutoff {
            continue;
        }
        if store.inactive(&row.id)? {
            if yes {
                // Never delete on cached retention evidence alone.
                let canonical = store.read(&row.id)?.metadata();
                if canonical.last_activity >= cutoff {
                    continue;
                }
                store.delete_record(&canonical.id, Some(&canonical.executions))?;
            }
            eligible += 1;
        }
    }
    let mut result = json!({"eligible":eligible,"deleted":if yes {eligible} else {0}});
    unavailable.add_to(&mut result);
    Ok(result)
}

#[cfg(any(target_os = "macos", test))]
pub(crate) use capture::Measurement;
#[cfg(any(target_os = "macos", test))]
mod capture;
