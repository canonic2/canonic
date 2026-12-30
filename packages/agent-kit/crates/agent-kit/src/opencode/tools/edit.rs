//! Parse one edit, replacement or multi-file patch before any file reads.
//! The host resolves aliases and checks every target against the same file
//! system snapshot. Preview is separate from publication.
use super::Error;
use crate::opencode::approval::{Check, Target};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
pub mod hints;
mod matching;
mod patch;
use patch::{Hunk, Section};

/// Text replacement policy. Never broaden an exact edit silently.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Matching {
    Exact,
    /// Try line-ending normalization, then typographic equivalents, then
    /// whole lines ignoring trailing whitespace. Preserve the UTF-8 byte
    /// order mark on native edits, writes and patch moves.
    Native,
}

/// Host budgets for each proposal. Count both source and destination bytes.
/// Work limits bound repeated scans for hunk anchors and context lines.
#[derive(Clone, Copy)]
pub struct Limits {
    pub input: usize,
    pub paths: usize,
    pub total_bytes: usize,
    pub comparison_bytes: usize,
}

pub enum Proposal<'a> {
    Replace {
        path: &'a str,
        old: &'a str,
        new: &'a str,
        all: bool,
    },
    Write {
        path: &'a str,
        content: &'a str,
    },
    Patch(&'a str),
}

/// A resolved set of still-unapproved edits. No path can be named twice,
/// including by distinct spellings or as a move destination.
pub struct Plan<'a> {
    actions: Vec<(PathBuf, Action<'a>)>,
    targets: Vec<(PathBuf, Target)>,
    limits: Limits,
}

enum Action<'a> {
    Replace {
        old: &'a str,
        new: &'a str,
        all: bool,
    },
    Write(&'a str),
    Create(String),
    Remove,
    Update(Option<PathBuf>, Vec<Hunk<'a>>),
}

/// One expectation and output in a single application transaction. Absence
/// means the path must be missing on input or removed on output.
pub struct Change {
    pub path: PathBuf,
    pub before: Option<String>,
    pub after: Option<String>,
    /// A move destination gets its ordinary permissions from this source.
    pub moved_from: Option<PathBuf>,
}

pub struct Batch(Vec<Change>);

impl<'a> Proposal<'a> {
    /// Describe an empty or identical replacement without reading a file.
    /// Escape the original proposal path for the intended audience.
    #[must_use]
    pub fn issue(&self) -> Option<hints::Issue<'a>> {
        match *self {
            Self::Replace { path, old, new, .. } if old == new => {
                Some(hints::Issue::Identical(path))
            }
            Self::Replace { path, old: "", .. } => Some(hints::Issue::Empty(path)),
            _ => None,
        }
    }

    /// Resolve every spelling, including missing files and both ends of a move.
    /// The resolver returns the host's canonical absolute identity for that
    /// spelling. Resolve relative spellings against the intended location.
    ///
    /// # Errors
    /// Malformed input, alias collisions and unresolvable paths fail together.
    pub fn plan(
        self,
        location: &Path,
        worktree: Option<&Path>,
        limits: Limits,
        mut resolve: impl FnMut(&Path) -> Result<PathBuf, Error>,
    ) -> Result<Plan<'a>, Error> {
        if self.issue().is_some() {
            return Err(Error::Input);
        }
        let mut identities = BTreeSet::new();
        let mut targets = vec![];
        let mut bind = |name: &str| -> Result<PathBuf, Error> {
            if name.is_empty() || name.contains(['\0', '\r', '\n']) {
                return Err(Error::Input);
            }
            if targets.len() >= limits.paths {
                return Err(Error::Limit);
            }
            let path = resolve(Path::new(name))?;
            if !identities.insert(path.clone()) {
                return Err(Error::Conflict);
            }
            let target = Target::file(&path, location, worktree).map_err(|_| Error::Target)?;
            targets.push((path.clone(), target));
            Ok(path)
        };
        let mut actions = vec![];
        match self {
            Self::Replace {
                path,
                old,
                new,
                all,
            } => {
                if old.contains('\0') || new.contains('\0') {
                    return Err(Error::Input);
                }
                if path
                    .len()
                    .saturating_add(old.len())
                    .saturating_add(new.len())
                    > limits.input
                {
                    return Err(Error::Limit);
                }
                actions.push((bind(path)?, Action::Replace { old, new, all }));
            }
            Self::Write { path, content } => {
                if content.contains('\0') {
                    return Err(Error::Binary);
                }
                if path.len().saturating_add(content.len()) > limits.input {
                    return Err(Error::Limit);
                }
                actions.push((bind(path)?, Action::Write(content)));
            }
            Self::Patch(source) => {
                if source.len() > limits.input {
                    return Err(Error::Limit);
                }
                if source.contains('\0') {
                    return Err(Error::Binary);
                }
                for section in patch::parse(source)? {
                    let (name, action) = match section {
                        Section::Add(name, content) => (name, Action::Create(content)),
                        Section::Delete(name) => (name, Action::Remove),
                        Section::Update(name, destination, hunks) => (
                            name,
                            Action::Update(destination.map(&mut bind).transpose()?, hunks),
                        ),
                    };
                    actions.push((bind(name)?, action));
                }
            }
        }
        // Creating a directory for one output must never occupy another
        // target. Ancestors precede all descendants in component order.
        let mut sorted = identities.iter();
        if let Some(mut prior) = sorted.next() {
            for path in sorted {
                if path.starts_with(prior) {
                    return Err(Error::Conflict);
                }
                prior = path;
            }
        }
        Ok(Plan {
            actions,
            targets,
            limits,
        })
    }
}

impl Plan<'_> {
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.targets.iter().map(|(path, _)| path.as_path())
    }

    /// Includes external directory checks for all creations, deletions and moves.
    pub fn checks(&self) -> impl Iterator<Item = Check<'_>> {
        self.targets
            .iter()
            .flat_map(|(_, target)| target.checks("edit"))
    }

    /// Call only after authorization. Read each identity once from the
    /// host's bounded snapshot. A failed preview publishes nothing.
    ///
    /// # Errors
    /// Refuses missing sources, occupied destinations, stale context,
    /// ambiguous matches and exhausted budgets.
    pub fn preview(
        self,
        read: impl FnMut(&Path) -> Result<Option<String>, Error>,
    ) -> Result<Batch, Error> {
        self.preview_with(Matching::Exact, read)
    }

    /// Preview an authorized proposal with the selected replacement
    /// policy. Native mode treats a leading UTF-8 byte order mark as
    /// metadata. The snapshots and byte budgets still include it.
    ///
    /// # Errors
    /// Same as [`Self::preview`]. Native matching also charges comparison
    /// work for alternative spellings and mixed line-ending alignment.
    pub fn preview_with(
        self,
        matching: Matching,
        read: impl FnMut(&Path) -> Result<Option<String>, Error>,
    ) -> Result<Batch, Error> {
        self.preview_inner(matching, read, |_| {})
    }

    /// Preview an authorized native proposal. On a missing or ambiguous
    /// replacement, offer a one-time diagnostic from this same snapshot.
    /// Read permission for excerpts is independent of edit permission.
    ///
    /// # Errors
    /// As for [`Self::preview_with`]. A diagnostic never approves a retry.
    pub fn preview_reporting(
        self,
        read: impl FnMut(&Path) -> Result<Option<String>, Error>,
        report: impl FnMut(hints::Conflict<'_>),
    ) -> Result<Batch, Error> {
        self.preview_inner(Matching::Native, read, report)
    }

    fn preview_inner(
        self,
        matching: Matching,
        mut read: impl FnMut(&Path) -> Result<Option<String>, Error>,
        mut report: impl FnMut(hints::Conflict<'_>),
    ) -> Result<Batch, Error> {
        let mut total = self.limits.total_bytes;
        let mut work = self.limits.comparison_bytes;
        let mut changes = Vec::with_capacity(self.targets.len());
        for (path, action) in self.actions {
            let before = read(&path)?;
            let source = before.as_deref();
            if source.is_some_and(|s| s.contains('\0')) {
                return Err(Error::Binary);
            }
            total = total
                .checked_sub(source.map_or(0, str::len))
                .ok_or(Error::Limit)?;
            let marked = source.is_some_and(|text| text.starts_with(BOM));
            let native = matching == Matching::Native;
            let source = if native {
                source.map(|text| text.trim_start_matches(BOM))
            } else {
                source
            };
            let output = |text| preserve_mark(text, native, marked);
            let after = match action {
                Action::Replace { old, new, all } => {
                    let source = source.ok_or(Error::Target)?;
                    Some(output(match matching {
                        Matching::Exact => replace(source, old, new, all, total)?,
                        Matching::Native => {
                            let (_, target) = self.targets.first().ok_or(Error::Target)?;
                            matching::replace(
                                source,
                                old,
                                new,
                                all,
                                total,
                                &mut work,
                                |spans, budget| {
                                    report(hints::Conflict {
                                        target,
                                        path: &path,
                                        source,
                                        old,
                                        new,
                                        spans,
                                        budget,
                                    });
                                },
                            )?
                        }
                    }))
                }
                Action::Write(content) => {
                    if content.len() > total {
                        return Err(Error::Limit);
                    }
                    Some(output(content.to_owned()))
                }
                Action::Create(content) => {
                    if source.is_some() {
                        return Err(Error::Conflict);
                    }
                    Some(output(content))
                }
                Action::Remove => {
                    source.ok_or(Error::Target)?;
                    None
                }
                Action::Update(destination, hunks) => {
                    let output = output(patch::apply(
                        source.ok_or(Error::Target)?,
                        &hunks,
                        total,
                        &mut work,
                    )?);
                    if let Some(target) = destination {
                        if read(&target)?.is_some() {
                            return Err(Error::Conflict);
                        }
                        total = total.checked_sub(output.len()).ok_or(Error::Limit)?;
                        changes.push(Change {
                            path: target,
                            before: None,
                            after: Some(output),
                            moved_from: Some(path.clone()),
                        });
                        None
                    } else {
                        Some(output)
                    }
                }
            };
            total = total
                .checked_sub(after.as_ref().map_or(0, String::len))
                .ok_or(Error::Limit)?;
            changes.push(Change {
                path,
                before,
                after,
                moved_from: None,
            });
        }
        Ok(Batch(changes))
    }
}

pub(super) const BOM: char = '\u{feff}';

fn preserve_mark(text: String, native: bool, marked: bool) -> String {
    if native {
        let keep = marked || text.starts_with(BOM);
        with_mark(text, keep)
    } else {
        text
    }
}

pub(super) fn with_mark(mut text: String, marked: bool) -> String {
    let prefix = text.len() - text.trim_start_matches(BOM).len();
    let keep = if marked { BOM.len_utf8() } else { 0 };
    if prefix > keep {
        text.drain(keep..prefix);
    } else if prefix < keep {
        text.insert(0, BOM);
    }
    text
}

fn replace(source: &str, old: &str, new: &str, all: bool, max: usize) -> Result<String, Error> {
    let matches = if all {
        source.matches(old).count()
    } else {
        let first = source.find(old).ok_or(Error::Conflict)?;
        if source.rfind(old) != Some(first) {
            return Err(Error::Conflict);
        }
        1
    };
    if matches == 0 {
        return Err(Error::Conflict);
    }
    let retained = source.len() - matches * old.len();
    let size = new
        .len()
        .checked_mul(matches)
        .and_then(|bytes| bytes.checked_add(retained))
        .ok_or(Error::Limit)?;
    if size > max {
        return Err(Error::Limit);
    }
    Ok(source.replace(old, new))
}

impl Batch {
    /// The host can also commit this exact set with its own atomic storage.
    #[must_use]
    pub fn changes(&self) -> &[Change] {
        &self.0
    }

    /// Apply all changes to an in-memory workspace after validating every
    /// expectation. Check filesystem identity and mode separately on disk.
    ///
    /// # Errors
    /// Any drift leaves the whole snapshot untouched.
    pub fn apply(self, files: &mut BTreeMap<PathBuf, String>) -> Result<(), Error> {
        if self
            .0
            .iter()
            .any(|change| files.get(&change.path) != change.before.as_ref())
        {
            return Err(Error::Conflict);
        }
        for change in self.0 {
            if let Some(content) = change.after {
                files.insert(change.path, content);
            } else {
                files.remove(&change.path);
            }
        }
        Ok(())
    }
}
