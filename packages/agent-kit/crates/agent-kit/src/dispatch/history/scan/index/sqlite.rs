//! Fixed read-only queries against a selected private Codex profile.
use super::{Error, Path, PathBuf, Result, Roots, Value, local_roots, storage};
use rusqlite::{Connection, OpenFlags, limits::Limit};
use std::{collections::BTreeMap, fs, time::Duration};

fn connect(path: &Path, bytes: u64) -> Result<Connection> {
    storage::safe(path).map_err(|_| Error::Unavailable)?;
    for suffix in ["", "-journal", "-shm", "-wal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match fs::symlink_metadata(name) {
            Ok(meta) if meta.is_file() => {}
            Err(e) if !suffix.is_empty() && e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(Error::Unavailable),
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let mut db = Connection::open_with_flags(path, flags).map_err(|_| Error::Unavailable)?;
    db.busy_timeout(Duration::from_millis(100))
        .map_err(|_| Error::Unavailable)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")
        .map_err(|_| Error::Unavailable)?;
    // Allow space for row framing, keys and SQLite's own schema records.
    let length = i32::try_from(bytes.saturating_add(65_536)).unwrap_or(i32::MAX);
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, length)
        .map_err(|_| Error::Unavailable)?;
    let mut remaining = 10_000;
    db.progress_handler(
        1_000,
        Some(move || {
            remaining -= 1;
            remaining <= 0
        }),
    )
    .map_err(|_| Error::Unavailable)?;
    Ok(db)
}

pub(super) fn projects(path: &Path, limit: usize, mut bytes: usize) -> Result<Roots> {
    let db = connect(path, bytes as u64)?;
    let cap = i64::try_from(limit.saturating_add(1)).map_err(|_| Error::Limit)?;
    let mut statement = db
        .prepare(
            "SELECT t.id, r.path FROM threads AS t
         JOIN project_roots AS r ON r.project_id = t.project_id
         ORDER BY t.rowid DESC, r.position LIMIT ?1",
        )
        .map_err(|_| Error::Unavailable)?;
    let mut rows = statement.query([cap]).map_err(|_| Error::Unavailable)?;
    let mut roots: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut remaining = limit;
    while let Some(row) = rows.next().map_err(|_| Error::Unavailable)? {
        remaining = remaining.checked_sub(1).ok_or(Error::Limit)?;
        let thread: String = row.get(0).map_err(|_| Error::Malformed)?;
        let path: String = row.get(1).map_err(|_| Error::Malformed)?;
        bytes = bytes
            .checked_sub(thread.len().saturating_add(path.len()))
            .ok_or(Error::Limit)?;
        if !thread.trim().is_empty() && !path.trim().is_empty() {
            roots.entry(thread).or_default().push(PathBuf::from(path));
        }
    }
    Ok(roots
        .into_iter()
        .map(|(key, paths)| (key, paths.into()))
        .collect())
}

pub(super) fn desktop(path: &Path, mut bytes: u64) -> Result<Roots> {
    let db = connect(path, bytes)?;
    let mut statement = db
        .prepare(
            "SELECT key, value FROM settings WHERE scope = 'global'
         AND key IN ('local-projects', 'thread-project-assignments') LIMIT 3",
        )
        .map_err(|_| Error::Unavailable)?;
    let mut rows = statement.query([]).map_err(|_| Error::Unavailable)?;
    let mut projects = None;
    let mut assignments = None;
    while let Some(row) = rows.next().map_err(|_| Error::Unavailable)? {
        let key: String = row.get(0).map_err(|_| Error::Malformed)?;
        let data: String = row.get(1).map_err(|_| Error::Malformed)?;
        bytes = bytes.checked_sub(data.len() as u64).ok_or(Error::Limit)?;
        let slot = match key.as_str() {
            "local-projects" => &mut projects,
            "thread-project-assignments" => &mut assignments,
            _ => return Err(Error::Malformed),
        };
        if slot.is_some() {
            return Err(Error::Malformed);
        }
        *slot = Some(serde_json::from_str::<Value>(&data).map_err(|_| Error::Malformed)?);
    }
    local_roots(
        &assignments.ok_or(Error::Malformed)?,
        &projects.ok_or(Error::Malformed)?,
    )
}
