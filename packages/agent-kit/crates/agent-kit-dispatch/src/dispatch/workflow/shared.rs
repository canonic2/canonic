//! Shared state for workflows under one private tenant root.
//! Transactions protect only this database. Never run an external action
//! or wait for input inside a transaction.
mod pools;
mod signals;
pub use pools::{Admission, Pool, Ticket};
pub use signals::mailbox::{Candidate, Mail, Mailbox};
pub use signals::{Address, Delivery};

use super::{Error, Result, Store, conflict, storage, valid};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, TransactionBehavior, limits::Limit, params,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{fs, time::Duration};

/// Reusable connection to a dedicated workflow store.
pub struct Shared {
    db: Connection,
    owner: String,
    store: Store,
}

/// Scoped access for one atomic group of workflow state operations.
pub struct Entries<'a>(&'a Connection);

fn database(mut error: rusqlite::Error) -> Error {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    let rusqlite::Error::SqliteFailure(cause, detail) = &mut error else {
        return Error::Io(std::io::Error::other("Workflow storage operation failed"));
    };
    if matches!(cause.code, DatabaseBusy | DatabaseLocked) {
        return Error::Conflict("Workflow storage is busy".into());
    }
    // Preserve the native code without retaining SQL or private values.
    *detail = None;
    Error::Io(std::io::Error::other(error))
}

fn check_key(key: &str) -> Result<()> {
    if !valid(key) {
        return Err(Error::invalid("Invalid workflow state key"));
    }
    Ok(())
}

fn encode(value: &Value) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(|_| conflict())?;
    if &decode::<Value>(&bytes)? != value {
        return Err(conflict());
    }
    Ok(bytes)
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    if bytes.len() as u64 > storage::LIMIT {
        return Err(conflict());
    }
    serde_json::from_slice(bytes).map_err(|_| Error::invalid("Invalid workflow state value"))
}

impl Store {
    /// Open the tenant's shared state. Keep the root private, on a local
    /// filesystem, and separate from untrusted projects and plugins.
    ///
    /// # Errors
    /// Refuses links, foreign stores, unknown schemas and database failures.
    pub fn shared(&self) -> Result<Shared> {
        let dir = self.root.join("state");
        storage::directory(&dir, true)?;
        for file in [
            "shared.db",
            "shared.db-journal",
            "shared.db-wal",
            "shared.db-shm",
        ] {
            match fs::symlink_metadata(dir.join(file)) {
                Ok(meta) if meta.is_file() => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(conflict()),
            }
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let mut db = Connection::open_with_flags(dir.join("shared.db"), flags).map_err(database)?;
        db.busy_timeout(Duration::ZERO).map_err(database)?;
        db.set_limit(Limit::SQLITE_LIMIT_LENGTH, 17 * 1024 * 1024)
            .map_err(database)?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")
            .map_err(database)?;
        let owner = storage::identity(&self.root);
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database)?;
        let empty: bool = tx
            .query_row("SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)", [], |r| {
                r.get(0)
            })
            .map_err(database)?;
        if empty {
            tx.execute_batch(
                "CREATE TABLE workflow_store (version INTEGER NOT NULL, owner TEXT NOT NULL) STRICT;
                 CREATE TABLE entries (key TEXT PRIMARY KEY, value BLOB NOT NULL) STRICT;",
            )
            .map_err(database)?;
            tx.execute_batch(pools::SCHEMA).map_err(database)?;
            tx.execute_batch(signals::SCHEMA).map_err(database)?;
            tx.execute("INSERT INTO workflow_store VALUES (1, ?1)", [&owner])
                .map_err(database)?;
        }
        verify(&tx, &owner)?;
        tx.commit().map_err(database)?;
        Ok(Shared {
            db,
            owner,
            store: Store {
                root: self.root.clone(),
            },
        })
    }
}

fn verify(db: &Connection, owner: &str) -> Result<()> {
    let identity: (i64, String) = db
        .query_row("SELECT version, owner FROM workflow_store", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .map_err(database)?;
    if identity.0 != 1 || identity.1 != owner {
        return Err(conflict());
    }
    Ok(())
}

impl Shared {
    /// Run short, synchronous reads and writes under one writer reservation.
    /// Returning an error rolls back the entire transaction.
    ///
    /// # Errors
    /// Propagates contention, schema changes, callback errors and commit failures.
    pub fn transaction<T>(&mut self, edit: impl FnOnce(&Entries<'_>) -> Result<T>) -> Result<T> {
        self.write(|db, _| edit(&Entries(db)))
    }

    fn write<T>(&mut self, edit: impl FnOnce(&Connection, &str) -> Result<T>) -> Result<T> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database)?;
        verify(&tx, &self.owner)?;
        let result = edit(&tx, &self.owner)?;
        tx.commit().map_err(database)?;
        Ok(result)
    }
}

impl Entries<'_> {
    /// # Errors
    /// Rejects invalid keys and stored values that cannot decode as `T`.
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        check_key(key)?;
        let bytes: Option<Vec<u8>> = self
            .0
            .query_row("SELECT value FROM entries WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(database)?;
        bytes.as_deref().map(decode).transpose()
    }

    /// # Errors
    /// Refuses invalid keys, values that cannot be reopened and database failures.
    pub fn set(&self, key: &str, value: &Value) -> Result<()> {
        check_key(key)?;
        let bytes = encode(value)?;
        self.0
            .execute(
                "INSERT INTO entries (key,value) VALUES (?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, bytes],
            )
            .map_err(database)?;
        Ok(())
    }

    /// Delete a key. Returns false if it was already absent.
    ///
    /// # Errors
    /// Refuses invalid keys and failed writes.
    pub fn delete(&self, key: &str) -> Result<bool> {
        check_key(key)?;
        Ok(self
            .0
            .execute("DELETE FROM entries WHERE key=?1", [key])
            .map_err(database)?
            != 0)
    }

    /// Read matching keys in binary order, treating the prefix literally.
    /// An empty prefix selects every key. The byte budget includes keys.
    ///
    /// # Errors
    /// Refuses partial results on excess rows, bytes, decode or storage errors.
    pub fn entries<T: DeserializeOwned>(
        &self,
        prefix: &str,
        max_rows: usize,
        max_bytes: usize,
    ) -> Result<Vec<(String, T)>> {
        self.scan(
            "SELECT key,value FROM entries WHERE key>=?1 ORDER BY key",
            prefix,
            max_rows,
            max_bytes,
            |row, key, budget| {
                let bytes: Vec<u8> = row.get(1).map_err(database)?;
                *budget = budget.checked_sub(bytes.len()).ok_or_else(conflict)?;
                Ok((key, decode(&bytes)?))
            },
        )
    }

    /// Read only the private index, without loading the associated values.
    ///
    /// # Errors
    /// Returns database errors or a failure to respect the scan bounds.
    pub fn keys(&self, prefix: &str, max_rows: usize) -> Result<Vec<String>> {
        self.scan(
            "SELECT key FROM entries WHERE key>=?1 ORDER BY key",
            prefix,
            max_rows,
            usize::MAX,
            |_, key, _| Ok(key),
        )
    }

    fn scan<T>(
        &self,
        sql: &str,
        prefix: &str,
        max_rows: usize,
        mut max_bytes: usize,
        mut read: impl FnMut(&rusqlite::Row<'_>, String, &mut usize) -> Result<T>,
    ) -> Result<Vec<T>> {
        if !prefix.is_empty() {
            check_key(prefix)?;
        }
        let mut query = self.0.prepare(sql).map_err(database)?;
        let mut rows = query.query([prefix]).map_err(database)?;
        let mut results = Vec::new();
        while let Some(row) = rows.next().map_err(database)? {
            let key: String = row.get(0).map_err(database)?;
            if !key.starts_with(prefix) {
                break;
            }
            if results.len() >= max_rows {
                return Err(conflict());
            }
            check_key(&key)?;
            max_bytes = max_bytes.checked_sub(key.len()).ok_or_else(conflict)?;
            results.push(read(row, key, &mut max_bytes)?);
        }
        Ok(results)
    }
}
