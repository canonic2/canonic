//! Read only the explicit Codex metadata sources selected by a host.
use super::{Candidate, Error, Format, Key, Result, Stamp, open};
use crate::storage;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[cfg(feature = "history-sqlite")]
mod sqlite;

type Roots = BTreeMap<String, Arc<[PathBuf]>>;

/// Private metadata for one Codex home. Each load replaces that source,
/// including on failure. The application controls scratch path recognition
/// and whether any imported title or project hint should be used.
pub struct CodexIndex {
    home: PathBuf,
    instance: String,
    titles: BTreeMap<String, String>,
    projects: Roots,
    desktop: Roots,
}

impl CodexIndex {
    /// Construct an empty index without opening any metadata files.
    ///
    /// # Errors
    /// Rejects relative or traversing paths and empty instance IDs.
    pub fn new(home: &Path, instance: &str) -> Result<Self> {
        if !home.is_absolute() || home.components().any(|part| part == Component::ParentDir) {
            return Err(Error::Unavailable);
        }
        if instance.trim().is_empty() {
            return Err(Error::Identity);
        }
        Ok(Self {
            home: home.to_owned(),
            instance: instance.to_owned(),
            titles: BTreeMap::new(),
            projects: Roots::new(),
            desktop: Roots::new(),
        })
    }

    /// Read the tail of `session_index.jsonl`. One extra byte tests the first
    /// line boundary. Skip incomplete rows and keep the newest nonblank name.
    ///
    /// # Errors
    /// Rejects missing, linked, unreadable or changed files.
    pub fn read_titles(&mut self, bytes: u64) -> Result<()> {
        self.titles.clear();
        let (contents, start) = snapshot(&self.home.join("session_index.jsonl"), bytes, true)?;
        let mut lines = contents.split(|byte| *byte == b'\n');
        if start {
            lines.next();
        }
        for line in lines {
            let Ok(row) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if let (Some(id), Some(name)) = (row["id"].as_str(), row["thread_name"].as_str())
                && !id.trim().is_empty()
                && !name.trim().is_empty()
            {
                self.titles.insert(id.to_owned(), name.trim().to_owned());
            }
        }
        Ok(())
    }

    /// Read the ordered roots of each assigned thread from `state_5.sqlite`.
    ///
    /// # Errors
    /// Rejects unsafe, missing, inaccessible or malformed databases and
    /// results exceeding the row or combined ID and path byte budget.
    #[cfg(feature = "history-sqlite")]
    pub fn read_projects(&mut self, rows: usize, bytes: usize) -> Result<()> {
        self.projects.clear();
        self.projects = sqlite::projects(&self.home.join("state_5.sqlite"), rows, bytes)?;
        Ok(())
    }

    /// Load Desktop's local project assignments. Use the legacy JSON file
    /// only when the SQLite database is absent. A database requires the
    /// `history-sqlite` feature. Recorded paths remain opaque.
    ///
    /// # Errors
    /// Rejects unsafe, missing, malformed, unsupported or oversized sources.
    pub fn read_desktop(&mut self, bytes: u64) -> Result<()> {
        self.desktop.clear();
        let db = self.home.join(".codex-global-state.sqlite");
        storage::safe(&db).map_err(|_| Error::Unavailable)?;
        if db.try_exists().map_err(|_| Error::Unavailable)? {
            #[cfg(not(feature = "history-sqlite"))]
            return Err(Error::Encoding);
            #[cfg(feature = "history-sqlite")]
            {
                self.desktop = sqlite::desktop(&db, bytes)?;
                return Ok(());
            }
        }
        let (data, _) = snapshot(&self.home.join(".codex-global-state.json"), bytes, false)?;
        let value: Value = serde_json::from_slice(&data).map_err(|_| Error::Malformed)?;
        self.desktop = local_roots(
            &value["thread-project-assignments"],
            &value["local-projects"],
        )?;
        Ok(())
    }

    fn owns(&self, key: &Key) -> bool {
        key.format == Format::Codex && key.instance == self.instance
    }

    #[must_use]
    pub fn title(&self, key: &Key) -> Option<&str> {
        if !self.owns(key) {
            return None;
        }
        self.titles.get(&key.session).map(String::as_str)
    }

    /// State database assignments take precedence over Desktop hints.
    #[must_use]
    pub fn roots(&self, key: &Key) -> &[PathBuf] {
        if !self.owns(key) {
            return &[];
        }
        self.projects
            .get(&key.session)
            .or_else(|| self.desktop.get(&key.session))
            .map_or(&[], AsRef::as_ref)
    }

    /// Suggest the first project root only for a scratch directory identified
    /// by the caller. Never follow a path or change the original candidate.
    pub fn project<'a>(
        &'a self,
        item: &'a Candidate,
        movable: impl FnOnce(&Path) -> bool,
    ) -> &'a Path {
        if let Some(root) = self.roots(item.key()).first()
            && movable(item.cwd())
        {
            return root;
        }
        item.cwd()
    }
}

fn snapshot(path: &Path, bytes: u64, tail: bool) -> Result<(Vec<u8>, bool)> {
    let mut file = open(path)?;
    let stamp = Stamp::new(&file.metadata().map_err(|_| Error::Unavailable)?)?;
    if !tail && stamp.bytes > bytes {
        return Err(Error::Limit);
    }
    let start = stamp.bytes.saturating_sub(bytes.saturating_add(1));
    file.seek(SeekFrom::Start(start))
        .map_err(|_| Error::Unavailable)?;
    let length = stamp.bytes - start;
    let mut data = Vec::new();
    (&file)
        .take(length)
        .read_to_end(&mut data)
        .map_err(|_| Error::Unavailable)?;
    stamp.verify(&file)?;
    if data.len() as u64 != length {
        return Err(Error::Changed);
    }
    Ok((data, stamp.bytes > bytes))
}

fn local_roots(assignments: &Value, projects: &Value) -> Result<Roots> {
    let projects = projects.as_object().ok_or(Error::Malformed)?;
    // A project can have many threads. Share its ordered roots across them.
    let mut roots = BTreeMap::new();
    for (id, project) in projects {
        let Some(paths) = project["rootPaths"].as_array() else {
            continue;
        };
        if !paths.iter().all(Value::is_string) {
            continue;
        }
        let paths: Arc<[PathBuf]> = paths
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .collect();
        if !paths.is_empty() {
            roots.insert(id.as_str(), paths);
        }
    }
    let mut result = Roots::new();
    for (thread, assignment) in assignments.as_object().ok_or(Error::Malformed)? {
        if assignment["projectKind"] == "local"
            && let Some(id) = assignment["projectId"].as_str()
            && let Some(paths) = roots.get(id)
        {
            result.insert(thread.clone(), Arc::clone(paths));
        }
    }
    Ok(result)
}
