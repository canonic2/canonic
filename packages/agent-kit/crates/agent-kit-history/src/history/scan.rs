//! Discover conversations under one explicit, trusted transcript directory.
//! Metadata is private and untrusted. Host approval precedes a full read.
use super::{Base, Error, Format, Header, Limits, Result, Transcript, Window, codex, read, rows};
use crate::storage;
use input::Range;
use std::{
    collections::BTreeSet,
    fs::{self, File, Metadata},
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

mod index;
mod input;

pub use index::CodexIndex;

/// Per-source discovery bounds. A directory entry counts even if ignored.
#[derive(Clone, Copy)]
pub struct Discovery {
    pub entries: usize,
    pub files: usize,
    pub bytes: u64,
    pub prefix_bytes: u64,
    pub prefix_records: usize,
}

impl Default for Discovery {
    fn default() -> Self {
        Self {
            entries: 20_000,
            files: 5_000,
            bytes: 64 * 1024 * 1024,
            prefix_bytes: 1024 * 1024,
            prefix_records: 1_000,
        }
    }
}

/// An application-supplied instance scopes the native session ID.
/// Use different instances for different accounts, hosts and profiles.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub format: Format,
    pub instance: String,
    pub session: String,
}

#[derive(PartialEq, Eq)]
pub(crate) struct Stamp {
    modified: SystemTime,
    bytes: u64,
    #[cfg(unix)]
    file: (u64, u64),
}

impl Stamp {
    pub(crate) fn new(info: &Metadata) -> Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            modified: info.modified().map_err(|_| Error::Unavailable)?,
            bytes: info.len(),
            #[cfg(unix)]
            file: (info.dev(), info.ino()),
        })
    }

    pub(crate) fn verify(&self, file: &File) -> Result<()> {
        let current = file.metadata().map_err(|_| Error::Unavailable)?;
        if *self != Self::new(&current)? {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

fn open(path: &Path) -> Result<File> {
    storage::open_regular(path)
        .map_err(|_| Error::Unavailable)?
        .ok_or(Error::Changed)
}

/// No file contents or open descriptors are retained between discovery
/// and review. The recorded project is a claim, never a path to follow.
pub struct Candidate {
    key: Key,
    cwd: PathBuf,
    base: Option<Base>,
    path: PathBuf,
    stamp: Stamp,
}

impl Candidate {
    /// Untrusted reference. The host chooses and authorizes each ancestor.
    #[must_use]
    pub fn base(&self) -> Option<&Base> {
        self.base.as_ref()
    }

    #[must_use]
    pub fn key(&self) -> &Key {
        &self.key
    }

    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn modified(&self) -> SystemTime {
        self.stamp.modified
    }

    /// Size on disk. Decoded rollouts may be larger.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.stamp.bytes
    }

    /// Read a selected conversation and verify its identity and project.
    /// Only use trusted profile directories protected from other writers.
    ///
    /// # Errors
    /// Rejects stale file metadata, changed identity, link traversal and
    /// any invalid or oversized conversation.
    pub fn read(&self, limits: Limits) -> Result<Transcript> {
        Budget::new(limits.bytes).read(self, limits)
    }

    /// Reconstruct a Codex history from explicitly approved predecessors
    /// in oldest-first order. A fork can change thread ID.
    ///
    /// # Errors
    /// Rejects a missing, repeated, stale, cross-profile or cross-project
    /// predecessor, bad offsets and malformed or oversized histories.
    pub fn read_with_bases(&self, ancestors: &[&Self], limits: Limits) -> Result<Transcript> {
        Budget::new(limits.bytes).read_with_bases(self, ancestors, limits)
    }
}

/// Remaining bytes for one import pass. Both counters include read-ahead
/// and failed parses. Use a fresh budget for each import pass.
pub struct Budget {
    pub stored: u64,
    pub decoded: u64,
}

impl Budget {
    #[must_use]
    pub fn new(bytes: u64) -> Self {
        Self {
            stored: bytes,
            decoded: bytes,
        }
    }

    fn limited<T>(&mut self, bytes: u64, run: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let stored = self.stored.min(bytes);
        let decoded = self.decoded.min(bytes);
        let mut part = Self { stored, decoded };
        let result = run(&mut part);
        self.stored -= stored - part.stored;
        self.decoded -= decoded - part.decoded;
        result
    }

    /// Like [`Candidate::read`], charging this pass as well as the per-file limits.
    ///
    /// # Errors
    /// Returns the candidate's read errors or an exhausted pass limit.
    pub fn read(&mut self, item: &Candidate, mut limits: Limits) -> Result<Transcript> {
        let fallback = item.path.file_stem().and_then(|name| name.to_str());
        let transcript = self.limited(limits.bytes, |budget| {
            limits.bytes = budget.decoded;
            input::consume(&item.path, &item.stamp, Range::Full, budget, |reader| {
                read(item.key.format, reader, fallback, limits)
            })
        })?;
        if transcript.session != item.key.session
            || transcript.missing_base != item.base
            || transcript.cwd.as_ref().map(|p| p.as_os_str()) != Some(item.cwd.as_os_str())
        {
            return Err(Error::Changed);
        }
        Ok(transcript)
    }

    /// Charge the predecessors and final rollout to a single pass. Each
    /// inherited offset counts decoded bytes from the start of that file.
    ///
    /// # Errors
    /// Returns the chain's read errors or an exhausted pass limit.
    pub fn read_with_bases(
        &mut self,
        latest: &Candidate,
        ancestors: &[&Candidate],
        limits: Limits,
    ) -> Result<Transcript> {
        self.limited(limits.bytes, |budget| {
            budget.chain(latest, ancestors, limits)
        })
    }

    fn chain(
        &mut self,
        latest: &Candidate,
        ancestors: &[&Candidate],
        mut limits: Limits,
    ) -> Result<Transcript> {
        if latest.key.format != Format::Codex {
            return Err(Error::Base);
        }
        if limits.messages == 0 {
            return Err(Error::Limit);
        }
        let mut paths = BTreeSet::new();
        let mut prior = None;
        let mut session = codex::Session::default();
        let mut window = Window::new(limits);
        for (index, item) in ancestors
            .iter()
            .copied()
            .chain(std::iter::once(latest))
            .enumerate()
        {
            if item.key.format != Format::Codex
                || item.key.instance != latest.key.instance
                || item.cwd.as_os_str() != latest.cwd.as_os_str()
                || !paths.insert(&item.path)
                || item.base().map(|base| base.session.as_str()) != prior
            {
                return Err(Error::Base);
            }
            let range = if index < ancestors.len() {
                let next = ancestors.get(index + 1).copied().unwrap_or(latest);
                Range::Prefix(next.base().ok_or(Error::Base)?.bytes)
            } else {
                Range::Full
            };
            limits.bytes = self.decoded;
            let mut header = Header::default();
            let used = input::consume(&item.path, &item.stamp, range, self, |reader| {
                rows(reader, limits, |row| {
                    header.observe(Format::Codex, row)?;
                    window.header_bytes = header.cost();
                    session.observe(row, &mut window)?;
                    window.check(0)?;
                    Ok(true)
                })
            })?;
            if header.id.as_ref() != Some(&item.key.session)
                || header.base != item.base
                || header.cwd.as_deref() != item.cwd.to_str()
            {
                return Err(Error::Changed);
            }
            prior = Some(item.key.session.as_str());
            limits.records -= used;
        }
        session.flush(&mut window)?;
        window.finish(
            Format::Codex,
            Header {
                id: Some(latest.key.session.clone()),
                cwd: latest.cwd.to_str().map(str::to_owned),
                base: None,
            },
            None,
        )
    }
}

/// Newest first. Rewound rollouts in the same project share a key. At
/// equal timestamps the later native filename wins. A host can aggregate
/// multiple sources after applying its own project and profile policy.
pub struct Catalog {
    pub candidates: Vec<Candidate>,
    /// Older rollouts are available only for explicit history reconstruction.
    pub superseded: Vec<Candidate>,
    pub skipped: Vec<(PathBuf, Error)>,
    pub truncated: bool,
}

/// Reserve input bytes before attempting to parse selected transcripts.
/// Rebuild a pass excluding already imported or reviewed keys to continue.
pub struct Pass<'a> {
    pub selected: Vec<&'a Candidate>,
    pub deferred: usize,
    pub bytes: u64,
}

impl Catalog {
    /// Apply account, project, time and prior-import filters before charging
    /// the per-pass count and byte budgets. No file contents are read here.
    pub fn select(
        &self,
        count: usize,
        bytes: u64,
        mut include: impl FnMut(&Candidate) -> bool,
    ) -> Pass<'_> {
        let mut pass = Pass {
            selected: Vec::new(),
            deferred: 0,
            bytes: 0,
        };
        for item in &self.candidates {
            if !include(item) {
                continue;
            }
            if pass.selected.len() == count || item.bytes() > bytes - pass.bytes {
                pass.deferred += 1;
                continue;
            }
            pass.bytes += item.bytes();
            pass.selected.push(item);
        }
        pass
    }
}

struct FileInfo {
    path: PathBuf,
    stamp: Stamp,
}

impl FileInfo {
    fn probe(self, format: Format, instance: &str, budget: &mut Discovery) -> Result<Candidate> {
        let available = budget.prefix_bytes.saturating_add(1).min(budget.bytes);
        let mut prefix = Budget::new(available);
        let mut header = Header::default();
        let limits = Limits {
            bytes: available - 1,
            record_bytes: available - 1,
            records: budget.prefix_records,
            ..Limits::default()
        };
        let result = input::consume(
            &self.path,
            &self.stamp,
            Range::Probe,
            &mut prefix,
            |reader| {
                rows(reader, limits, |row| {
                    header.observe(format, row)?;
                    Ok(header.cwd.is_none()
                        || (header.id.is_none() && format != Format::ClaudeCode))
                })
            },
        );
        budget.bytes -= available - prefix.stored.min(prefix.decoded);
        result?;
        let fallback = self.path.file_stem().and_then(|name| name.to_str());
        let session = header.identity(format, fallback)?;
        Ok(Candidate {
            key: Key {
                format,
                instance: instance.to_owned(),
                session,
            },
            base: header.base,
            cwd: PathBuf::from(header.cwd.ok_or(Error::Identity)?),
            path: self.path,
            stamp: self.stamp,
        })
    }
}

fn files(
    root: &Path,
    format: Format,
    budget: Discovery,
    catalog: &mut Catalog,
) -> Result<Vec<FileInfo>> {
    let mut dirs = vec![root.to_owned()];
    let mut remaining = budget.entries;
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        storage::safe(&dir).map_err(|_| Error::Unavailable)?;
        for entry in fs::read_dir(&dir).map_err(|_| Error::Unavailable)? {
            if remaining == 0 {
                return Err(Error::Limit);
            }
            remaining -= 1;
            let entry = entry.map_err(|_| Error::Unavailable)?;
            let path = entry.path();
            let Ok(info) = entry.metadata() else {
                catalog.skipped.push((path, Error::Unavailable));
                continue;
            };
            if info.is_dir() {
                if format != Format::ClaudeCode || entry.file_name() != "subagents" {
                    dirs.push(path);
                }
            } else if !info.is_file() {
                catalog.skipped.push((path, Error::Unavailable));
            } else if input::compressed(&path)
                && !(format == Format::Codex && cfg!(feature = "history-zstd"))
            {
                catalog.skipped.push((path, Error::Encoding));
            } else if path.extension().is_some_and(|ext| ext == "jsonl") || input::compressed(&path)
            {
                files.push(FileInfo {
                    path,
                    stamp: Stamp::new(&info)?,
                });
            }
        }
    }
    files.sort_unstable_by(|a, b| {
        b.stamp
            .modified
            .cmp(&a.stamp.modified)
            .then_with(|| b.path.file_name().cmp(&a.path.file_name()))
            .then_with(|| b.path.cmp(&a.path))
    });
    if files.len() > budget.files {
        files.truncate(budget.files);
        catalog.truncated = true;
    }
    Ok(files)
}

/// Search one authorized directory such as a profile's `projects` or
/// `sessions` directory. Does not consult home, environment or user settings.
/// Missing and rejected entries never consume an import slot.
///
/// # Errors
/// Refuses relative, traversing, linked or unreadable roots, a missing
/// instance and directory walks beyond the caller's entry budget.
pub fn discover(
    root: &Path,
    format: Format,
    instance: &str,
    mut budget: Discovery,
) -> Result<Catalog> {
    if !root.is_absolute() || root.components().any(|c| c == Component::ParentDir) {
        return Err(Error::Unavailable);
    }
    if instance.trim().is_empty() {
        return Err(Error::Identity);
    }
    let mut catalog = Catalog {
        candidates: Vec::new(),
        superseded: Vec::new(),
        skipped: Vec::new(),
        truncated: false,
    };
    let mut seen = BTreeSet::new();
    for item in files(root, format, budget, &mut catalog)? {
        if budget.bytes == 0 {
            catalog.truncated = true;
            break;
        }
        let path = item.path.clone();
        match item.probe(format, instance, &mut budget) {
            Ok(candidate) => {
                if seen.insert((candidate.key.clone(), candidate.cwd.clone())) {
                    catalog.candidates.push(candidate);
                } else {
                    catalog.superseded.push(candidate);
                }
            }
            Err(reason) => catalog.skipped.push((path, reason)),
        }
    }
    Ok(catalog)
}
