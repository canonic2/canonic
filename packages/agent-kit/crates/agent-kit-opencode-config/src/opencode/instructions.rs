//! Plan opt-in instruction reads. Nothing here opens a file or sends
//! text to a model. All paths, URLs and document bodies are private.
pub mod history;
mod local;
pub mod watch;
use super::{config::Settings, definitions::Invalid};
use crate::storage::LIMIT;
pub use local::Local;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// An ordered, host-reviewed workspace and scope. Supply resolved paths
/// and recheck them at each actual filesystem access.
#[derive(Clone, Copy)]
pub struct Roots<'a> {
    pub workspace: &'a Path,
    pub project: &'a Path,
    pub home: Option<&'a Path>,
    /// Directory containing the global `AGENTS.md` file. Omit to skip global discovery.
    pub global: Option<&'a Path>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    File(PathBuf),
    Remote(String),
}

pub enum Read {
    Text(String),
    Missing,
    /// Temporary error only. For an authorization failure return an error.
    Unavailable,
}

/// A host controls all I/O. Check the final destination, redirects, links,
/// ordinary read policy, timeouts and byte budgets before reading.
pub trait Reader {
    /// Return authorized absolute matches. Enforce the supplied search
    /// pattern, including its root. Missing patterns have no matches.
    ///
    /// # Errors
    /// Reject unauthorized patterns and uncertain discovery.
    fn expand(&mut self, pattern: &Path) -> Result<Vec<PathBuf>, Invalid>;
    /// # Errors
    /// Refuse unapproved sources. Only temporary failures may reuse text.
    fn read(&mut self, source: &Source, timeout: Option<Duration>) -> Result<Read, Invalid>;
}

const MAX_SOURCES: usize = 4096;

/// Actual target of a successful tool read in an approved workspace.
#[derive(Clone, Copy)]
pub enum Target<'a> {
    File(&'a Path),
    Directory(&'a Path),
}

pub struct Plan {
    files: Vec<(Source, Option<Source>)>,
    identity: Arc<()>,
}

/// Which conventional sources to discover. Explicit configuration is
/// handled separately, including authorized absolute paths and URLs.
#[derive(Clone, Copy)]
pub struct Discovery {
    pub global: bool,
    pub project: bool,
    pub claude: bool,
}

impl Discovery {
    #[must_use]
    pub const fn opencode() -> Self {
        Self {
            global: true,
            project: true,
            claude: true,
        }
    }
}

fn checked(path: &Path) -> Result<(), Invalid> {
    if !path.is_absolute()
        || path.components().any(|c| c == Component::ParentDir)
        || path
            .to_str()
            .is_none_or(|s| s.chars().any(char::is_control))
    {
        return Err(Invalid);
    }
    Ok(())
}

fn through<'a>(start: &'a Path, end: &'a Path) -> impl Iterator<Item = &'a Path> {
    start
        .ancestors()
        .take_while(move |dir| dir.starts_with(end))
}

impl Roots<'_> {
    fn validate(&self) -> Result<(), Invalid> {
        for path in [
            Some(self.workspace),
            Some(self.project),
            self.global,
            self.home,
        ]
        .into_iter()
        .flatten()
        {
            checked(path)?;
        }
        if !self.workspace.starts_with(self.project) {
            return Err(Invalid);
        }
        Ok(())
    }

    /// Resolve a configuration snapshot. Repeat on configuration changes
    /// to rediscover glob matches. Keep this plan for between-turn updates.
    ///
    /// # Errors
    /// Refuses invalid roots, unsafe paths, unresolved home references,
    /// malformed configuration and excessive discovery.
    pub fn plan(&self, settings: &Settings, reader: &mut impl Reader) -> Result<Plan, Invalid> {
        self.plan_with(settings, Discovery::opencode(), reader)
    }

    /// Plan under explicit discovery settings. Turning off global
    /// discovery also excludes its files from an overlapping ancestor
    /// walk. Without project discovery, relative settings are resolved
    /// against the global config directory only when enabled.
    ///
    /// # Errors
    /// Applies the same validation as [`Self::plan`].
    pub fn plan_with(
        &self,
        settings: &Settings,
        discovery: Discovery,
        reader: &mut impl Reader,
    ) -> Result<Plan, Invalid> {
        self.validate()?;
        let mut plan = Plan {
            files: Vec::new(),
            identity: Arc::new(()),
        };
        let global = self.global.map(|dir| Source::File(dir.join("AGENTS.md")));
        let claude = self
            .home
            .filter(|_| discovery.claude)
            .map(|dir| Source::File(dir.join(".claude/CLAUDE.md")));
        if discovery.global
            && let Some(file) = &global
        {
            plan.add(file.clone(), claude.clone())?;
        }
        let boundary = self
            .home
            .filter(|home| self.workspace.starts_with(home))
            .unwrap_or(self.project);
        if discovery.project {
            for dir in through(self.workspace, boundary) {
                let mut files = ["AGENTS.md", "CLAUDE.md"]
                    .into_iter()
                    .take(if discovery.claude { 2 } else { 1 })
                    .map(|name| Source::File(dir.join(name)))
                    .filter(|file| {
                        discovery.global
                            || (Some(file) != global.as_ref() && Some(file) != claude.as_ref())
                    });
                if let Some(first) = files.next() {
                    plan.add(first, files.next())?;
                }
            }
        }
        if let Some(instructions) = settings.values().get("instructions") {
            for entry in instructions.as_array().ok_or(Invalid)? {
                let name = entry
                    .as_str()
                    .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
                    .ok_or(Invalid)?;
                if name.starts_with("http://") || name.starts_with("https://") {
                    plan.add(Source::Remote(name.to_owned()), None)?;
                } else if name.contains("://") {
                    return Err(Invalid);
                } else if let Some(relative) = name.strip_prefix("~/") {
                    let home = self.home.ok_or(Invalid)?;
                    let path = home.join(relative);
                    if !path.starts_with(home) {
                        return Err(Invalid);
                    }
                    plan.configured(path, reader)?;
                } else if Path::new(name).is_absolute() {
                    plan.configured(PathBuf::from(name), reader)?;
                } else if discovery.project {
                    for dir in through(self.workspace, self.project) {
                        plan.configured(dir.join(name), reader)?;
                    }
                } else if let Some(dir) = self.global.filter(|_| discovery.global) {
                    plan.configured(dir.join(name), reader)?;
                }
            }
        }
        Ok(plan)
    }

    /// Resolve guidance below the workspace after reading a file or listing
    /// a directory. Pass the actual directory or the file's parent. Supply
    /// the sources still present in model-visible history after any revert
    /// or compaction. Commit discovered entries alongside their history.
    ///
    /// # Errors
    /// Refuses paths outside the workspace, unsafe reads and excessive text.
    pub fn nested(
        &self,
        directory: &Path,
        visible: &BTreeSet<Source>,
        reader: &mut impl Reader,
    ) -> Result<Vec<Document>, Invalid> {
        self.discover(
            Target::Directory(directory),
            &["AGENTS.md"],
            visible,
            usize::MAX,
            reader,
            |_, _| Ok(false),
        )
    }

    /// Follow the native per-directory precedence for an approved read,
    /// with a host-selected list such as `["AGENTS.md", "CLAUDE.md"]`.
    /// Supply resolved paths, the visible history and an authorized
    /// reader. Serialize discovery through publication in each session.
    /// The reader should bound each file read to 512 KiB plus one byte.
    ///
    /// # Errors
    /// Rejects invalid filenames and paths, policy failures and overflow.
    pub fn after_read(
        &self,
        target: Target<'_>,
        names: &[&str],
        visible: &BTreeSet<Source>,
        reader: &mut impl Reader,
    ) -> Result<Vec<Document>, Invalid> {
        self.discover(target, names, visible, 512 * 1024, reader, |_, _| Ok(false))
    }

    fn discover<R: Reader>(
        &self,
        target: Target<'_>,
        names: &[&str],
        visible: &BTreeSet<Source>,
        limit: usize,
        reader: &mut R,
        mut excluded: impl FnMut(&Path, &mut R) -> Result<bool, Invalid>,
    ) -> Result<Vec<Document>, Invalid> {
        self.validate()?;
        let mut distinct = BTreeSet::new();
        if names.len() > MAX_SOURCES
            || names.iter().any(|name| {
                matches!(*name, "" | "." | "..")
                    || name.contains(['/', '\\', ':'])
                    || name.chars().any(char::is_control)
                    || !distinct.insert(*name)
            })
        {
            return Err(Invalid);
        }
        let (directory, file) = match target {
            Target::Directory(dir) => (dir, None),
            Target::File(file) => {
                checked(file)?;
                (file.parent().ok_or(Invalid)?, Some(file))
            }
        };
        checked(directory)?;
        if !directory.starts_with(self.workspace) {
            return Err(Invalid);
        }
        let mut docs = Vec::new();
        let mut remaining = LIMIT;
        for dir in directory.ancestors().take_while(|p| *p != self.workspace) {
            if excluded(dir, reader)? {
                break;
            }
            for (index, name) in names.iter().enumerate() {
                let path = dir.join(name);
                if file == Some(path.as_path()) {
                    if index == 0 {
                        break;
                    }
                    continue;
                }
                let key = Source::File(path);
                if visible.contains(&key) {
                    break;
                }
                match reader.read(&key, None)? {
                    Read::Text(body) if body.len() <= limit => {
                        push(&mut docs, &mut remaining, key, body)?;
                        break;
                    }
                    Read::Unavailable => break,
                    Read::Missing | Read::Text(_) => {}
                }
            }
        }
        Ok(docs)
    }
}

impl Plan {
    fn add(&mut self, primary: Source, backup: Option<Source>) -> Result<(), Invalid> {
        if self.files.len() >= MAX_SOURCES {
            return Err(Invalid);
        }
        self.files.push((primary, backup));
        Ok(())
    }

    fn configured(&mut self, path: PathBuf, reader: &mut impl Reader) -> Result<(), Invalid> {
        checked(&path)?;
        if path.to_str().ok_or(Invalid)?.contains(['*', '?', '[', '{']) {
            let fixed: PathBuf = path
                .components()
                .take_while(|c| {
                    c.as_os_str()
                        .to_str()
                        .is_some_and(|s| !s.contains(['*', '?', '[', '{']))
                })
                .collect();
            let mut matches = reader.expand(&path)?;
            if matches.len() > MAX_SOURCES - self.files.len() {
                return Err(Invalid);
            }
            matches.sort();
            for entry in matches {
                checked(&entry)?;
                if !entry.starts_with(&fixed) {
                    return Err(Invalid);
                }
                self.add(Source::File(entry), None)?;
            }
            Ok(())
        } else {
            self.add(Source::File(path), None)
        }
    }
}

/// The host stores active documents privately. Publish only reviewed
/// source identifiers and never include a document body in client events.
#[derive(Clone, PartialEq, Eq)]
pub struct Document {
    pub source: Source,
    pub body: String,
}

fn push(
    docs: &mut Vec<Document>,
    budget: &mut u64,
    source: Source,
    body: String,
) -> Result<(), Invalid> {
    if docs.len() >= MAX_SOURCES {
        return Err(Invalid);
    }
    *budget = budget.checked_sub(body.len() as u64).ok_or(Invalid)?;
    docs.push(Document { source, body });
    Ok(())
}

#[derive(Default)]
pub struct State {
    docs: Vec<Document>,
    loaded: bool,
    identity: Option<Arc<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    /// Fetch remote entries once with an explicit host-enforced deadline.
    Configuration,
    /// Local bodies may change. Preserve remote bodies until the next load.
    BeforeTurn,
}

pub struct Update<'a> {
    prior: &'a mut State,
    next: Vec<Document>,
    identity: Arc<()>,
}

impl State {
    /// Restore a previously admitted private snapshot for this session.
    /// Recheck the current plan with a configuration refresh before use.
    ///
    /// # Errors
    /// Refuses duplicates, malformed paths and oversized input.
    pub fn restore(snapshot: Vec<Document>) -> Result<Self, Invalid> {
        let mut seen = BTreeSet::new();
        let mut budget = LIMIT;
        if snapshot.len() > MAX_SOURCES {
            return Err(Invalid);
        }
        for entry in &snapshot {
            if !seen.insert(&entry.source) {
                return Err(Invalid);
            }
            match &entry.source {
                Source::File(path) => checked(path)?,
                Source::Remote(url)
                    if !(url.starts_with("https://") || url.starts_with("http://")) =>
                {
                    return Err(Invalid);
                }
                Source::Remote(_) => {}
            }
            budget = budget.checked_sub(entry.body.len() as u64).ok_or(Invalid)?;
        }
        Ok(Self {
            docs: snapshot,
            loaded: true,
            identity: None,
        })
    }

    /// Reconcile a complete plan before pending input. Reuse a state on a
    /// move only within the same trust boundary. Clear it on a committed
    /// revert. Drop the proposed update to leave the last delivery intact.
    ///
    /// # Errors
    /// Returns no partial snapshot after denial, overflow or uncertain scope.
    pub fn refresh(
        &mut self,
        plan: &Plan,
        phase: Refresh,
        reader: &mut impl Reader,
    ) -> Result<Update<'_>, Invalid> {
        if phase == Refresh::BeforeTurn
            && self
                .identity
                .as_ref()
                .is_none_or(|id| !Arc::ptr_eq(id, &plan.identity))
        {
            return Err(Invalid);
        }
        let mut next = Vec::new();
        let previous: BTreeMap<_, _> = self.docs.iter().map(|d| (&d.source, &d.body)).collect();
        let mut seen: BTreeMap<&Source, bool> = BTreeMap::new();
        let mut remaining = LIMIT;
        for (primary, fallback) in &plan.files {
            for source in std::iter::once(primary).chain(fallback) {
                if let Some(present) = seen.get(source) {
                    if *present {
                        break;
                    }
                    continue;
                }
                let remote = matches!(source, Source::Remote(_));
                let read = if phase == Refresh::BeforeTurn && remote {
                    Read::Unavailable
                } else {
                    reader.read(source, remote.then_some(Duration::from_secs(5)))?
                };
                let body = match read {
                    Read::Text(body) => Some(body),
                    Read::Missing if !remote => None,
                    Read::Missing | Read::Unavailable => previous.get(source).copied().cloned(),
                };
                seen.insert(source, body.is_some());
                if let Some(text) = body {
                    push(&mut next, &mut remaining, source.clone(), text)?;
                    break;
                }
            }
        }
        Ok(Update {
            prior: self,
            next,
            identity: Arc::clone(&plan.identity),
        })
    }

    pub fn revert(&mut self) {
        *self = Self::default();
    }
}

impl Update<'_> {
    #[must_use]
    pub fn initial(&self) -> bool {
        !self.prior.loaded
    }

    /// True on first load, removal of the last source and reordering.
    #[must_use]
    pub fn changed(&self) -> bool {
        self.initial() || self.prior.docs != self.next
    }

    #[must_use]
    pub fn previous(&self) -> &[Document] {
        &self.prior.docs
    }

    #[must_use]
    pub fn documents(&self) -> &[Document] {
        &self.next
    }

    /// Accept only once the host has recorded the corresponding guidance.
    pub fn commit(self) {
        self.prior.docs = self.next;
        self.prior.loaded = true;
        self.prior.identity = Some(self.identity);
    }
}

/// Optional order for host-selected text. No formatting or wrapping is
/// applied. Supply exactly the guidance permitted for this turn.
pub struct Sections<'a> {
    pub system: Option<&'a str>,
    pub code_mode: Option<&'a str>,
    pub tools: &'a [&'a str],
    pub ambient: &'a [Document],
    pub environment: &'a [&'a str],
    pub session: &'a [&'a str],
}

impl Sections<'_> {
    pub fn ordered(&self) -> impl Iterator<Item = &str> {
        self.system
            .into_iter()
            .chain(self.code_mode)
            .chain(self.tools.iter().copied())
            .chain(self.ambient.iter().map(|doc| doc.body.as_str()))
            .chain(self.environment.iter().copied())
            .chain(self.session.iter().copied())
    }
}
