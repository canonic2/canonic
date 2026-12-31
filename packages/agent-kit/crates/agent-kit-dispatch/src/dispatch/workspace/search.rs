//! Search a host-approved, bounded file list. Hosts decide which files
//! to include, apply ignore rules, watch for changes and serialize access
//! against writers. Use a fresh index if authorization or selection changes.
mod prepared;
mod results;
mod text;
use prepared::Prepared;
pub use results::{Results, Ticket};
pub(in crate::dispatch) use text::Matcher;
pub use text::{Location, Match};

use crate::{
    relay::{Error, Result, error},
    storage,
};
use std::{
    collections::BTreeSet,
    fs,
    num::NonZeroUsize,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

/// Paths and contents can have different disclosure policies. The caller
/// supplies a separate list for each and limits its size before returning it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Query<'a> {
    Paths(&'a str),
    /// Project-relative composer input after the trigger. Leading
    /// `./`, `../` and `/` are ignored. Interior spaces remain literal.
    Mention(&'a str),
    Contents(Match<'a>),
    /// Keep matches beginning within the first `columns` UTF-16 units
    /// of each line. If there are none, keep its first later hit.
    Preview {
        pattern: Match<'a>,
        columns: NonZeroUsize,
    },
}

/// Hard limits for one workspace. Name bytes count native encoded bytes
/// per list. File bytes are counted again on each content search.
#[derive(Clone, Copy)]
pub struct Limits {
    pub entries: usize,
    pub name_bytes: usize,
    pub file_bytes: u64,
    pub read_bytes: u64,
    pub hits: usize,
}

pub struct Hit {
    pub path: Arc<Path>,
    /// Only content matches have a location.
    pub location: Option<Location>,
}

#[derive(Default)]
pub struct Page {
    pub hits: Vec<Hit>,
    pub bytes_read: u64,
    /// A result or byte limit stopped the search, or an oversized file
    /// was skipped. No file contents are included.
    pub limited: bool,
}

fn changed() -> Error {
    error(
        "workspace_changed",
        "Workspace identity or approved entries changed",
    )
}

fn invalid() -> Error {
    error(
        "workspace_search",
        "Invalid workspace query, file list or limits",
    )
}

struct Listing {
    names: Vec<Arc<Path>>,
    searched: Instant,
}

impl Listing {
    fn new(
        source: impl IntoIterator<Item = PathBuf>,
        limits: Limits,
        searched: Instant,
    ) -> Result<Self> {
        let mut left = limits.name_bytes;
        let mut seen = BTreeSet::new();
        let mut names = Vec::new();
        for name in source {
            if names.len() == limits.entries
                || name.as_os_str().is_empty()
                || name
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_)))
            {
                return Err(invalid());
            }
            left = left
                .checked_sub(name.as_os_str().len())
                .ok_or_else(invalid)?;
            let name: Arc<Path> = name.into();
            if !seen.insert(Arc::clone(&name)) {
                return Err(invalid());
            }
            names.push(name);
        }
        Ok(Self { names, searched })
    }
}

/// One approved physical root. On Unix keep the directory open so its
/// inode cannot be recycled during a rename. Other platforms re-enumerate
/// for every request and require the host to guarantee a stable directory.
pub struct Index {
    path: PathBuf,
    limits: Limits,
    root: Option<Root>,
    paths: Option<Listing>,
    contents: Option<Listing>,
}

impl Index {
    /// # Errors
    /// Requires an approved absolute, unlinked directory and nonzero limits.
    pub fn open(path: &Path, limits: Limits) -> Result<Self> {
        if !path.is_absolute()
            || path.components().any(|c| c == Component::ParentDir)
            || limits.entries == 0
            || limits.name_bytes == 0
            || limits.file_bytes == 0
            || limits.file_bytes > storage::LIMIT
            || limits.read_bytes == 0
            || limits.hits == 0
        {
            return Err(invalid());
        }
        storage::safe(path).map_err(|_| changed())?;
        let root = Root::open(path)?;
        Ok(Self {
            path: path.to_owned(),
            limits,
            root: Some(root),
            paths: None,
            contents: None,
        })
    }

    fn verify(&mut self) -> Result<()> {
        let valid = self
            .root
            .as_ref()
            .is_some_and(|root| storage::safe(&self.path).is_ok() && root.matches(&self.path));
        if !valid {
            self.root = None;
            self.invalidate();
            return Err(changed());
        }
        Ok(())
    }

    /// Call before the next search after a file was added, removed or renamed.
    /// A refresh invalidates both lists without reading any file.
    pub fn invalidate(&mut self) {
        self.paths = None;
        self.contents = None;
    }

    /// Evict idle lists independently. Maintenance does not count as a query.
    pub fn expire(&mut self, now: Instant, idle: Duration) {
        for list in [&mut self.paths, &mut self.contents] {
            if list
                .as_ref()
                .is_some_and(|listing| now.saturating_duration_since(listing.searched) >= idle)
            {
                *list = None;
            }
        }
    }

    /// Search literal paths or current UTF-8 contents, in authorized order.
    /// Provide an iterator over relative file names on a cache miss. The
    /// application holds its root and authorization locks across the call.
    /// Keep directory watches and results private to the same scope.
    ///
    /// # Errors
    /// Refuses unsafe entries, failed reads, invalid limits and changed
    /// roots. On root replacement both lists retire together, permanently.
    /// Review the new directory and call [`Self::open`] again.
    pub fn search<I: IntoIterator<Item = PathBuf>>(
        &mut self,
        query: Query<'_>,
        now: Instant,
        list: impl FnOnce(&Path) -> Result<I>,
    ) -> Result<Page> {
        self.verify()?;
        let query = Prepared::new(query)?;
        let paths = !matches!(query, Prepared::Contents(..));
        let slot = if paths { &self.paths } else { &self.contents };
        if !cfg!(unix) || slot.is_none() {
            let listing = list(&self.path).and_then(|names| Listing::new(names, self.limits, now));
            self.verify()?;
            let slot = if paths {
                &mut self.paths
            } else {
                &mut self.contents
            };
            *slot = Some(listing?);
        }
        let listing = if paths {
            &mut self.paths
        } else {
            &mut self.contents
        };
        let listing = listing.as_mut().ok_or_else(changed)?;
        listing.searched = now;
        let result = scan(&self.path, self.limits, &query, &listing.names);
        self.verify()?;
        if result.is_err() {
            self.invalidate();
        }
        result
    }
}

fn scan(root: &Path, limits: Limits, query: &Prepared<'_>, names: &[Arc<Path>]) -> Result<Page> {
    let mut page = Page::default();
    for name in names {
        if page.hits.len() >= limits.hits {
            page.limited = true;
            break;
        }
        let path = root.join(name);
        storage::safe(&path).map_err(|_| changed())?;
        let meta = fs::symlink_metadata(&path).map_err(|_| changed())?;
        if !meta.is_file() {
            return Err(changed());
        }
        match query {
            Prepared::Literal(_) | Prepared::Mention(_) => {
                if query.matches(name) {
                    page.hits.push(Hit {
                        path: Arc::clone(name),
                        location: None,
                    });
                }
            }
            Prepared::Contents(pattern, preview) => {
                if meta.len() > limits.file_bytes {
                    page.limited = true;
                    continue;
                }
                let left = limits.read_bytes - page.bytes_read;
                if meta.len() > left {
                    page.limited = true;
                    break;
                }
                let (data, _) = storage::read_bounded(&path, left.min(limits.file_bytes))
                    .map_err(|_| changed())?
                    .ok_or_else(changed)?;
                page.bytes_read += data.len() as u64;
                if let Ok(text) = std::str::from_utf8(&data)
                    && !text.contains('\0')
                    && pattern.visit(text, *preview, |location, _| {
                        page.hits.push(Hit {
                            path: Arc::clone(name),
                            location: Some(location),
                        });
                        page.hits.len() == limits.hits
                    })
                {
                    page.limited = true;
                    break;
                }
            }
        }
    }
    Ok(page)
}

#[cfg(unix)]
struct Root(fs::File);

#[cfg(unix)]
impl Root {
    fn open(path: &Path) -> Result<Self> {
        use nix::fcntl::OFlag;
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_DIRECTORY).bits())
            .open(path)
            .map(Self)
            .map_err(|_| changed())
    }

    fn matches(&self, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let (Ok(saved), Ok(live)) = (self.0.metadata(), fs::symlink_metadata(path)) else {
            return false;
        };
        live.is_dir() && live.dev() == saved.dev() && live.ino() == saved.ino()
    }
}

#[cfg(not(unix))]
struct Root(std::time::SystemTime);

#[cfg(not(unix))]
impl Root {
    fn open(path: &Path) -> Result<Self> {
        let meta = fs::symlink_metadata(path).map_err(|_| changed())?;
        if !meta.is_dir() {
            return Err(changed());
        }
        meta.created().map(Self).map_err(|_| changed())
    }

    fn matches(&self, path: &Path) -> bool {
        Self::open(path).is_ok_and(|current| current.0 == self.0)
    }
}
