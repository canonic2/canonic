//! Persist only changed grant records in one transaction. An exclusive
//! connection keeps the in-memory indexes authoritative until shutdown.

use super::{
    AccessRecord, CodeRecord, FamilyRecord, GrantStore, MemoryStore, PendingRecord, Record, State,
    StoreError,
};
use crate::json;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::{collections::BTreeSet, fs, io, path::Path, time::Duration};

const MAX_BYTES: usize = 128 * 1024;
// Covers both the SQLite schema and the Serde representation of each key
// and record. Incompatible changes need a new version and a migration.
const VERSION: i64 = 1;

/// Opens `grants.sqlite3` in an existing, dedicated private directory.
/// Enable `durable-grants`. Keep the directory and its ancestors trusted and
/// stable. Restrict access to the server account (on Unix, mode 0700).
/// This synchronous store holds one exclusive connection until dropped.
/// Share it between requests and use a separate directory per issuer.
///
/// `capacity` has the same per-pool meaning as [`MemoryStore::with_capacity`].
/// Writes commit before returning. If a write fails, stop serving and reopen
/// the same store after addressing the failure. Never retry a spent grant.
///
/// # Errors
/// Returns [`StoreError::Unavailable`] for invalid capacity, unsafe paths,
/// contention, incompatible data or I/O errors, and [`StoreError::Full`]
/// if the saved records exceed the requested capacity.
pub fn open_sqlite(root: &Path, capacity: usize) -> Result<impl GrantStore + use<>, StoreError> {
    open(root, capacity)
}

pub(in crate::oauth) fn open(root: &Path, capacity: usize) -> Result<MemoryStore, StoreError> {
    let mut store = MemoryStore::with_capacity(capacity)
        .map_err(|error| StoreError::Unavailable(error.to_string()))?;
    let marker = root.join("grants.ready");
    let (path, ready) = location(root, &marker).map_err(|_| {
        StoreError::Unavailable("cannot open grant database in a private directory".into())
    })?;
    let mut connection = connect(&path).map_err(|error| sql(&error))?;
    let state = store.state.get_mut().map_err(|_| unavailable())?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Exclusive)
        .map_err(|error| sql(&error))?;
    let version: i64 = tx
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|error| sql(&error))?;
    match version {
        VERSION => {
            restore(&tx, state, capacity)?;
            if !ready && !state.due.is_empty() {
                return Err(unavailable());
            }
        }
        0 if !ready => initialize(&tx)?,
        _ => {
            return Err(StoreError::Unavailable(format!(
                "unsupported grant database version {version}, reopen with a compatible server"
            )));
        }
    }
    tx.commit().map_err(|error| sql(&error))?;
    // Until the first successful initialization, a crash can leave a blank
    // file. Once published, a missing or truncated database must fail closed.
    if !ready {
        fs::File::create_new(marker).map_err(|_| unavailable())?;
        #[cfg(unix)]
        rustix::fs::fsync(fs::File::open(root).map_err(|_| unavailable())?)
            .map_err(|_| unavailable())?;
    }
    state.database = Some(Database {
        connection,
        changed: BTreeSet::new(),
    });
    Ok(store)
}

fn sql(error: &rusqlite::Error) -> StoreError {
    if matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    ) {
        return StoreError::Unavailable("grant database is already in use".into());
    }
    unavailable()
}

fn initialize(db: &Connection) -> Result<(), StoreError> {
    let empty: bool = db
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)",
            [],
            |row| row.get(0),
        )
        .map_err(|error| sql(&error))?;
    if !empty {
        return Err(unavailable());
    }
    db.execute_batch(
        "CREATE TABLE grants (
            sequence INTEGER PRIMARY KEY,
            key BLOB UNIQUE NOT NULL,
            value BLOB NOT NULL
        ) STRICT;",
    )
    .map_err(|error| sql(&error))?;
    db.pragma_update(None, "user_version", VERSION)
        .map_err(|error| sql(&error))
}

fn private(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == rustix::process::geteuid().as_raw()
            // The low six bits grant access to the group and others.
            && meta.mode().trailing_zeros() >= 6
            && (meta.is_dir() || meta.nlink() == 1)
    }
    #[cfg(not(unix))]
    {
        // Access control on these platforms belongs to the provisioning host.
        !meta.is_symlink()
    }
}

fn location(root: &Path, marker: &Path) -> io::Result<(std::path::PathBuf, bool)> {
    let meta = fs::symlink_metadata(root)?;
    if !meta.is_dir() || !private(&meta) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let path = root.canonicalize()?.join("grants.sqlite3");
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let ready = match fs::symlink_metadata(marker) {
        Ok(meta) if meta.is_file() => true,
        Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    if !ready {
        match options.write(true).create_new(true).open(&path) {
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
    }
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() || !private(&meta) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok((path, ready))
}

fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::ZERO)?;
    // Keep the write lock even between transactions.
    db.execute_batch(
        "PRAGMA trusted_schema = OFF;
         PRAGMA locking_mode = EXCLUSIVE;
         PRAGMA journal_mode = DELETE;
         PRAGMA synchronous = EXTRA;",
    )?;
    Ok(db)
}

pub(super) fn unavailable() -> StoreError {
    StoreError::Unavailable("cannot open or commit the OAuth grant database".into())
}

pub(super) struct Database {
    connection: Connection,
    changed: BTreeSet<Record>,
}

impl Database {
    pub(super) fn changed(&mut self, key: &Record) {
        self.changed.insert(key.clone());
    }

    pub(super) fn failed(&self) -> bool {
        // Only checked on entry under the lock. Outstanding changes there
        // mean the previous commit failed and the working state is unsafe.
        !self.changed.is_empty()
    }

    pub(super) fn commit(&mut self, state: &State) -> Result<(), StoreError> {
        if self.changed.is_empty() {
            return Ok(());
        }
        let tx = self.connection.transaction().map_err(|error| sql(&error))?;
        {
            let mut put = tx
                .prepare_cached("INSERT OR REPLACE INTO grants(key, value) VALUES (?1, ?2)")
                .map_err(|error| sql(&error))?;
            let mut delete = tx
                .prepare_cached("DELETE FROM grants WHERE key = ?1")
                .map_err(|error| sql(&error))?;
            for record in &self.changed {
                let key = encode(record)?;
                if let Some(value) = value(state, record)? {
                    put.execute([key, value]).map_err(|error| sql(&error))?;
                } else {
                    delete.execute([key]).map_err(|error| sql(&error))?;
                }
            }
        }
        tx.commit().map_err(|error| sql(&error))?;
        self.changed.clear();
        Ok(())
    }
}

fn encode(value: &impl serde::Serialize) -> Result<Vec<u8>, StoreError> {
    json::encode(value, MAX_BYTES).map_err(|_| unavailable())
}

fn value(state: &State, key: &Record) -> Result<Option<Vec<u8>>, StoreError> {
    match key {
        Record::Pending(id) => state.pending.get(id).map(|(_, pending)| encode(pending)),
        Record::Code(id) => state.codes.get(id).map(encode),
        Record::Family(id) => state.families.get(id).map(encode),
        Record::Access(id) => state.access.get(id).map(encode),
        Record::Assertion(pool, id) => state.assertions[*pool as usize].get(id).map(encode),
    }
    .transpose()
}

fn restore(db: &Connection, state: &mut State, capacity: usize) -> Result<(), StoreError> {
    // Sequence preserves pending eviction and generation-zero issuance order,
    // even when records have identical timestamps.
    let mut read = db
        .prepare("SELECT key, value FROM grants ORDER BY sequence")
        .map_err(|error| sql(&error))?;
    let mut rows = read.query([]).map_err(|error| sql(&error))?;
    while let Some(row) = rows.next().map_err(|error| sql(&error))? {
        let key = row
            .get_ref(0)
            .map_err(|error| sql(&error))?
            .as_blob()
            .map_err(|_| unavailable())?;
        let bytes = row
            .get_ref(1)
            .map_err(|error| sql(&error))?
            .as_blob()
            .map_err(|_| unavailable())?;
        let record: Record = decode(key)?;
        if encode(&record)? != key {
            return Err(unavailable());
        }
        insert(state, record, bytes, capacity)?;
    }
    // An expired access token may already have been purged. Every remaining
    // token must be its own family's current token with at most its scopes.
    for access in state.access.values() {
        let family = state
            .families
            .get(&access.family_id)
            .ok_or_else(unavailable)?;
        if family.access != access.digest
            || !access.scopes.iter().all(|s| family.scopes.contains(s))
        {
            return Err(unavailable());
        }
    }
    if state.family_codes.len() != state.codes.len() {
        return Err(unavailable());
    }
    Ok(())
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, StoreError> {
    if bytes.len() > MAX_BYTES {
        return Err(unavailable());
    }
    serde_json::from_slice(bytes).map_err(|_| unavailable())
}

fn insert(state: &mut State, key: Record, bytes: &[u8], capacity: usize) -> Result<(), StoreError> {
    let count = match key {
        Record::Pending(id) => {
            let pending: PendingRecord = decode(bytes)?;
            if pending.reference != id {
                return Err(unavailable());
            }
            state.add_pending(pending);
            state.pending.len()
        }
        Record::Code(id) => {
            let code: CodeRecord = decode(bytes)?;
            if code.digest != id {
                return Err(unavailable());
            }
            state.add_code(code);
            state.codes.len()
        }
        Record::Access(id) => {
            let access: AccessRecord = decode(bytes)?;
            if access.digest != id {
                return Err(unavailable());
            }
            state.add_access(access);
            state.access.len()
        }
        Record::Family(id) => {
            let family: FamilyRecord = decode(bytes)?;
            if family.id != id {
                return Err(unavailable());
            }
            if family.generation == 0 {
                state.add_single_family(family);
            } else {
                state.add_family(family);
            }
            state.families.len()
        }
        Record::Assertion(pool, digest) => {
            state.add_assertion(pool, digest, decode(bytes)?);
            state.assertions[pool as usize].len()
        }
    };
    if count > capacity {
        return Err(StoreError::Full);
    }
    Ok(())
}
