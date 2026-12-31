//! Local plugin discovery and change notifications. All paths, inventories,
//! times and subscriptions come from the host. No reads or imports occur.
use super::{BTreeSet, Invalid, Parts, Path, PathBuf, Source, discovered};
use crate::opencode::config::{
    root,
    watch::{Inputs, Match, Root, Watch},
};
use std::{
    sync::{Arc, Weak},
    time::Duration,
};

pub(super) const NAMES: [&str; 2] = ["plugin", "plugins"];

/// Quiet period used by the 2.7.0 plugin supervisor.
pub const DEBOUNCE: Duration = Duration::from_millis(100);

/// Reviewed candidates from one configuration directory. Supply the
/// resolved directory for a nested Git worktree comparison. Each entry
/// carries its absolute path and whether it resolves to a directory.
pub struct Directory<'a> {
    pub origin: Source,
    pub config: &'a Path,
    pub entries: &'a [(&'a Path, bool)],
}

/// Select direct scripts and packages in root order and lexical order
/// within a root. Pass only viable candidates after server containment
/// and part checks, so an ignored entry cannot mask a working one.
/// For a Git worktree supply the canonical and checkout project paths.
/// A nested checkout shadows the same relative target in the canonical
/// project's hidden directory. Explicit operations follow this list.
#[must_use]
pub fn ordered<'a>(
    directories: &[Directory<'a>],
    git: Option<(&Path, &Path)>,
) -> Vec<(Source, &'a Path)> {
    let mut items = Vec::new();
    for dir in directories {
        let start = items.len();
        for &(path, directory) in dir.entries {
            if discovered(dir.origin, dir.config, path, directory) {
                items.push((dir.origin, dir.config, path));
            }
        }
        items[start..].sort_by_key(|&(_, _, path)| path);
    }
    if let Some((canonical, checkout)) = git
        && root(canonical).is_ok()
        && root(checkout).is_ok()
        && canonical != checkout
        && checkout.starts_with(canonical)
    {
        let outer = canonical.join(".opencode");
        let inner = checkout.join(".opencode");
        let shadowed: BTreeSet<_> = items
            .iter()
            .filter(|(_, dir, _)| *dir == inner)
            .filter_map(|(_, _, path)| path.strip_prefix(&inner).ok())
            .collect();
        items.retain(|&(_, dir, path)| {
            dir != outer
                || !path
                    .strip_prefix(&outer)
                    .is_ok_and(|name| shadowed.contains(name))
        });
    }
    items
        .into_iter()
        .map(|(origin, _, path)| (origin, path))
        .collect()
}

impl Parts {
    /// Millisecond modification hint for a directory or a direct script
    /// with its parent as `directory`. Supply reviewed modification times
    /// since the Unix epoch. Missing timestamps count as zero. Verify the
    /// actual bytes and grants before admission even if the time is unchanged.
    ///
    /// # Errors
    /// Rejects relative directories, escaping paths and denied metadata.
    pub fn modified(
        &self,
        directory: &Path,
        mut time: impl FnMut(&Path) -> Result<Option<u64>, Invalid>,
    ) -> Result<u64, Invalid> {
        root(directory)?;
        let manifest = directory.join("package.json");
        let mut latest = 0;
        for path in [self.server.as_ref(), self.rpc.as_ref(), Some(&manifest)]
            .into_iter()
            .flatten()
        {
            root(path)?;
            if path == directory || !path.starts_with(directory) {
                return Err(Invalid);
            }
            latest = latest.max(time(path)?.unwrap_or_default());
        }
        Ok(latest)
    }
}

/// A resolved, explicit local addition. An existing direct script is
/// eligible only for implicit discovery. Keep missing additions observable
/// so the host can reclassify them when they appear.
#[derive(Clone, Copy)]
pub enum Target<'a> {
    Directory(&'a Path),
    Missing(&'a Path),
}

/// Observe both plugin folders in the host's configuration watches.
/// Request additional subscriptions only for explicit sources outside
/// these folders. Rebuild the plan after configuration or type changes.
pub struct Plan {
    folders: BTreeSet<PathBuf>,
    files: BTreeSet<PathBuf>,
    extra: Inputs,
}

impl Plan {
    /// # Errors
    /// Rejects relative or escaping paths and missing volume roots.
    pub fn new(config: &[&Path], configured: &[Target<'_>]) -> Result<Self, Invalid> {
        let mut folders = BTreeSet::new();
        for &dir in config {
            root(dir)?;
            folders.extend(NAMES.map(|name| dir.join(name)));
        }
        let mut files = Vec::new();
        let mut directories = Vec::new();
        for target in configured {
            match *target {
                Target::Directory(directory) => {
                    root(directory)?;
                    if !folders.iter().any(|dir| directory.starts_with(dir)) {
                        directories.push(Root {
                            directory,
                            present: true,
                            replaceable: false,
                        });
                    }
                }
                Target::Missing(path) => {
                    root(path)?;
                    if !folders.iter().any(|dir| path.starts_with(dir)) {
                        files.push(path.to_owned());
                    }
                }
            }
        }
        let extra = Inputs::plan(&directories, &files, &[], Match::Exact, |_| Ok(None))?;
        folders.extend(directories.iter().map(|dir| dir.directory.to_owned()));
        Ok(Self {
            folders,
            files: files.into_iter().collect(),
            extra,
        })
    }

    #[must_use]
    pub fn subscriptions(&self) -> &BTreeSet<Watch> {
        self.extra.watches()
    }

    /// Feed both sides of a rename after applying the host's ignore rules.
    /// On an event gap schedule an unconditional rescan.
    #[must_use]
    pub fn contains(&self, path: &Path) -> bool {
        root(path).is_ok()
            && (self.files.contains(path) || self.folders.iter().any(|dir| path.starts_with(dir)))
    }
}

/// Use one queue per authority and location. Notify it for matching paths,
/// module changes and package updates on a single monotonic clock. Hold
/// new dispatch while a deadline is present.
#[derive(Default)]
pub struct Reload {
    pending: Option<(Duration, Arc<()>)>,
}

/// A proposal for exactly one generation of changes.
pub struct Scan(Weak<()>);

impl Reload {
    pub fn notify(&mut self, now: Duration, delay: Duration) {
        let due = now.saturating_add(delay);
        self.pending = Some((self.deadline().map_or(due, |t| t.max(due)), Arc::new(())));
    }

    #[must_use]
    pub fn deadline(&self) -> Option<Duration> {
        self.pending.as_ref().map(|(due, _)| *due)
    }

    /// A dropped or failed scan leaves the refresh due.
    #[must_use]
    pub fn scan(&self, now: Duration) -> Option<Scan> {
        let (due, epoch) = self.pending.as_ref()?;
        (now >= *due).then(|| Scan(Arc::downgrade(epoch)))
    }

    /// Publish only if this succeeds. Keep the host's writer lock across
    /// this check and publication. Queue notifications during activation.
    #[must_use]
    pub fn accept(&mut self, scan: &Scan) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, epoch)| scan.0.ptr_eq(&Arc::downgrade(epoch)))
        {
            self.pending = None;
            return true;
        }
        false
    }
}
