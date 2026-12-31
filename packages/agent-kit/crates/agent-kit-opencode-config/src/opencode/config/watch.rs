//! Plan watches for explicitly selected configuration sources. A reload
//! replaces settings and their policy together, invalidating old users
//! before discovery starts. No filesystem reads or subscriptions are implicit.
use super::{Invalid, Path, PathBuf, Settings, root};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    sync::{Arc, Weak},
};

#[derive(Clone, Copy)]
pub enum Match {
    Exact,
    /// Compare normalized UTF-8 names without case, as in `OpenCode`.
    Folded,
}

/// One selected configuration directory. Watch a parent entry for missing
/// or replaceable roots. A permanent global directory can omit that watch.
pub struct Root<'a> {
    pub directory: &'a Path,
    pub present: bool,
    pub replaceable: bool,
}

/// The application reviews each requested watch and supplies ignore rules.
/// An entries watch covers immediate children with the exact listed names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Watch {
    Directory(PathBuf),
    Entries {
        parent: PathBuf,
        names: BTreeSet<OsString>,
    },
}

pub struct Inputs {
    comparison: Match,
    paths: BTreeSet<PathBuf>,
    watches: BTreeSet<Watch>,
}

impl Match {
    fn key(self, path: &Path) -> Result<PathBuf, Invalid> {
        root(path)?;
        let path: PathBuf = path.components().collect();
        match self {
            Self::Exact => Ok(path),
            Self::Folded => Ok(path.to_str().ok_or(Invalid)?.to_lowercase().into()),
        }
    }
}

impl Inputs {
    /// Combine all roots, direct files and references from the fully loaded
    /// configuration, including overlays. Resolve each reference once after
    /// discovery. Return none for a missing target. Keep both the link and
    /// its destination visible. Review external locations before watching.
    ///
    /// # Errors
    /// Refuses invalid paths and propagates resolution failures.
    pub fn plan(
        roots: &[Root<'_>],
        files: &[PathBuf],
        references: &[PathBuf],
        comparison: Match,
        mut resolve: impl FnMut(&Path) -> Result<Option<PathBuf>, Invalid>,
    ) -> Result<Self, Invalid> {
        let mut paths = BTreeSet::new();
        let mut entries = BTreeSet::new();
        let mut directories = BTreeSet::new();
        for source in roots {
            let directory = source.directory;
            paths.insert(comparison.key(directory)?);
            for name in ["opencode.json", "opencode.jsonc"] {
                paths.insert(comparison.key(&directory.join(name))?);
            }
            if source.present {
                directories.insert(directory.to_owned());
            }
            if source.replaceable || !source.present {
                entries.insert(directory.to_owned());
            }
        }
        entries.extend(files.iter().cloned());
        for path in references.iter().collect::<BTreeSet<_>>() {
            root(path)?;
            entries.insert(path.clone());
            if let Some(real) = resolve(path)? {
                entries.insert(real);
            }
        }
        let mut parents: BTreeMap<PathBuf, BTreeSet<OsString>> = BTreeMap::new();
        for path in entries {
            paths.insert(comparison.key(&path)?);
            if directories
                .iter()
                .any(|dir| path != *dir && path.starts_with(dir))
            {
                continue;
            }
            let parent = path.parent().ok_or(Invalid)?;
            let name = path.file_name().ok_or(Invalid)?;
            parents
                .entry(parent.to_owned())
                .or_default()
                .insert(name.to_owned());
        }
        let mut watches: BTreeSet<_> = directories.into_iter().map(Watch::Directory).collect();
        watches.extend(
            parents
                .into_iter()
                .map(|(parent, names)| Watch::Entries { parent, names }),
        );
        Ok(Self {
            comparison,
            paths,
            watches,
        })
    }

    #[must_use]
    pub fn watches(&self) -> &BTreeSet<Watch> {
        &self.watches
    }

    /// Check exact input membership. Directory watches are recursive but
    /// unrelated descendant writes do not invalidate the current settings.
    ///
    /// # Errors
    /// Rejects invalid event paths. Rescan on an event gap or lost root.
    pub fn contains(&self, path: &Path) -> Result<bool, Invalid> {
        Ok(self.paths.contains(&self.comparison.key(path)?))
    }
}

/// A single-use publication token. A newer reload supersedes all earlier
/// discoveries, including when the newer one fails.
pub struct Reload(Weak<()>);

impl Reload {
    /// Discover inputs, wait for approved watches to attach, then rescan
    /// to cover writes during setup. Keep the returned subscriptions alive
    /// across publication. Each attempt owns independent subscriptions.
    /// Dropping a rejected set must release just those subscriptions.
    ///
    /// # Errors
    /// Fails on supersession, discovery or attachment failure, or if the
    /// watch set keeps changing through the selected attempt limit.
    pub fn settle<T>(
        &self,
        attempts: usize,
        mut discover: impl FnMut() -> Result<(Inputs, Settings), Invalid>,
        mut attach: impl FnMut(&BTreeSet<Watch>) -> Result<T, Invalid>,
    ) -> Result<(Inputs, Settings, T), Invalid> {
        let check = || {
            if self.0.strong_count() == 0 {
                Err(Invalid)
            } else {
                Ok(())
            }
        };
        check()?;
        if attempts == 0 {
            return Err(Invalid);
        }
        let (mut candidate, _) = discover()?;
        for _ in 0..attempts {
            check()?;
            let subscription = attach(candidate.watches())?;
            check()?;
            let (observed, settings) = discover()?;
            check()?;
            if observed.watches() == candidate.watches() {
                return Ok((observed, settings, subscription));
            }
            candidate = observed;
        }
        Err(Invalid)
    }
}

/// A revision proof that does not retain settings or credentials.
#[derive(Clone)]
pub struct Revision(Weak<()>);
impl Revision {
    #[must_use]
    pub fn current(&self) -> bool {
        self.0.strong_count() > 0
    }

    #[must_use]
    pub fn same(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

/// One configuration scope. Hold the host's publication lock across each
/// change notification and start of reload. Discard on principal changes.
#[derive(Default)]
pub struct Live {
    epoch: Arc<()>,
    inputs: Option<Inputs>,
    settings: Option<Settings>,
}

impl Live {
    /// Immediately invalidate previous users. Keep the old input list
    /// for recovery if any part of the reload fails.
    #[must_use]
    pub fn begin(&mut self) -> Reload {
        self.epoch = Arc::new(());
        self.settings = None;
        Reload(Arc::downgrade(&self.epoch))
    }

    /// Invalidate on a matching update. After a stream gap call `begin`
    /// directly. Check both sides of an observed rename.
    ///
    /// # Errors
    /// Invalid events also retire this revision and require a rescan.
    pub fn change(&mut self, path: &Path) -> Result<Option<Reload>, Invalid> {
        // While new roots are being installed, an event can affect an input
        // that the previous version did not know about.
        let observed = match &self.inputs {
            Some(inputs) => inputs.contains(path),
            None => root(path).map(|()| true),
        };
        match observed {
            Ok(false) if self.settings.is_some() => Ok(None),
            Ok(_) => Ok(Some(self.begin())),
            Err(error) => {
                let _ = self.begin();
                Err(error)
            }
        }
    }

    /// After all new watches are installed and the discovery is still
    /// current, publish the full settings before rebuilding any services.
    ///
    /// # Errors
    /// Rejects an unrelated or superseded discovery.
    pub fn publish(
        &mut self,
        reload: Reload,
        inputs: Inputs,
        settings: Settings,
    ) -> Result<Revision, Invalid> {
        if !reload.0.ptr_eq(&Arc::downgrade(&self.epoch)) {
            return Err(Invalid);
        }
        self.inputs = Some(inputs);
        self.settings = Some(settings);
        Ok(Revision(reload.0))
    }

    #[must_use]
    pub fn inputs(&self) -> Option<&Inputs> {
        self.inputs.as_ref()
    }

    #[must_use]
    pub fn settings(&self) -> Option<&Settings> {
        self.settings.as_ref()
    }

    #[must_use]
    pub fn revision(&self) -> Option<Revision> {
        self.settings
            .as_ref()
            .map(|_| Revision(Arc::downgrade(&self.epoch)))
    }
}
