//! Bounded Git discovery through an already connected remote driver.
//! Use one resolver per workspace binding and credential generation.
use super::Error;
use super::identity::{Remote, directory};
use serde_json::Value;
use std::{collections::BTreeMap, future::Future, time::Duration};
use tokio::time::{Instant, timeout};

mod sessions;
pub use sessions::Reconciliation;

/// Optional timing and capacity preset. The host also bounds each
/// output stream while reading and terminates the child on cancellation.
#[derive(Clone, Copy)]
pub struct Limits {
    pub capacity: usize,
    pub timeout: Duration,
    pub bytes: usize,
    pub fresh: Duration,
    pub retry: Duration,
}

pub const OPENCODE: Limits = Limits {
    capacity: 512,
    timeout: Duration::from_secs(5),
    bytes: 65_536,
    fresh: Duration::from_secs(300),
    retry: Duration::from_secs(30),
};

/// Run Git with these separate arguments in the named workspace.
/// Disable prompts and use a reviewed environment and executable.
pub struct Probe {
    pub workspace: String,
    pub cwd: String,
    pub args: &'static [&'static str],
    pub bytes: usize,
}

pub struct Output {
    pub code: i32,
    pub stdout: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Git,
    Directory,
    Unavailable,
    Remembered,
    Cold,
}

/// A candidate project, never authority to open or provision a workspace.
#[derive(Clone, PartialEq, Eq)]
pub struct Resolution {
    workspace: String,
    input: String,
    root: String,
    id: String,
    status: Status,
}

impl Resolution {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[must_use]
    pub fn root(&self) -> &str {
        &self.root
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.status
    }

    #[must_use]
    pub fn workspace(&self) -> &str {
        &self.workspace
    }

    #[must_use]
    pub fn input(&self) -> &str {
        &self.input
    }
}

fn absolute(path: &str) -> bool {
    path == "/"
        || path.starts_with('/')
            && !path.chars().any(char::is_control)
            && path[1..]
                .split('/')
                .all(|part| !matches!(part, "" | "." | ".."))
}

fn relative<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    if !absolute(path) {
        return None;
    }
    if root == path {
        return Some("");
    }
    path.strip_prefix(root.trim_end_matches('/'))?
        .strip_prefix('/')
}

pub struct Resolver {
    workspace: String,
    limits: Limits,
    cache: BTreeMap<String, (Instant, Resolution)>,
}

impl Resolver {
    /// # Errors
    /// Rejects missing workspace IDs and unbounded or empty probes.
    pub fn new(workspace: &str, limits: Limits) -> Result<Self, Error> {
        if workspace.trim().is_empty()
            || workspace.chars().any(char::is_control)
            || limits.timeout.is_zero()
            || limits.bytes == 0
            || Instant::now().checked_add(limits.timeout).is_none()
        {
            return Err(Error::Parameters);
        }
        Ok(Self {
            workspace: workspace.into(),
            limits,
            cache: BTreeMap::new(),
        })
    }

    /// Retire cached probes on a metadata or connection change.
    pub fn invalidate(&mut self) {
        self.cache.clear();
    }

    fn fallback(&self, path: &str, status: Status) -> Resolution {
        Resolution {
            workspace: self.workspace.clone(),
            input: path.into(),
            root: path.into(),
            id: directory(path),
            status,
        }
    }

    /// Resolve an offline location from the latest exact session in
    /// this workspace. No workspace connection or Git access occurs.
    ///
    /// # Errors
    /// Rejects non-canonical POSIX paths.
    pub fn disconnected(&mut self, input: &str, rows: &[Value]) -> Result<Resolution, Error> {
        self.invalidate();
        if !absolute(input) {
            return Err(Error::Parameters);
        }
        Ok(sessions::remember(self.fallback(input, Status::Cold), rows))
    }

    /// Probe a connected workspace under a Tokio timer. The driver
    /// returns an error on denial, or `Ok(None)` for a transient failure.
    /// Dropping its future must stop and reap the process. Cache hits
    /// require the same live binding and authority as a fresh probe.
    ///
    /// # Errors
    /// Refuses invalid paths and propagates explicit driver refusals.
    pub async fn connected<F>(
        &mut self,
        input: &str,
        mut run: impl FnMut(Probe) -> F,
    ) -> Result<Resolution, Error>
    where
        F: Future<Output = Result<Option<Output>, Error>>,
    {
        if !absolute(input) {
            return Err(Error::Parameters);
        }
        let now = Instant::now();
        self.cache.retain(|_, (expiry, _)| *expiry > now);
        if let Some((_, hit)) = self.cache.get(input) {
            return Ok(hit.clone());
        }
        let found = timeout(self.limits.timeout, self.probe(input, &mut run))
            .await
            .unwrap_or(Ok(None))?
            .unwrap_or_else(|| self.fallback(input, Status::Unavailable));
        let ttl = if found.status == Status::Unavailable {
            self.limits.retry
        } else {
            self.limits.fresh
        };
        if self.limits.capacity > 0
            && !ttl.is_zero()
            && let Some(expiry) = Instant::now().checked_add(ttl)
        {
            if self.cache.len() >= self.limits.capacity
                && let Some(oldest) = self
                    .cache
                    .iter()
                    .min_by_key(|(_, entry)| entry.0)
                    .map(|(k, _)| k.clone())
            {
                self.cache.remove(&oldest);
            }
            self.cache.insert(input.into(), (expiry, found.clone()));
        }
        Ok(found)
    }

    async fn probe<F>(
        &self,
        input: &str,
        run: &mut impl FnMut(Probe) -> F,
    ) -> Result<Option<Resolution>, Error>
    where
        F: Future<Output = Result<Option<Output>, Error>>,
    {
        let mut request = |cwd: &str, args: &'static [&'static str]| {
            let bytes = self.limits.bytes;
            let future = run(Probe {
                workspace: self.workspace.clone(),
                cwd: cwd.into(),
                args,
                bytes,
            });
            async move {
                Ok::<_, Error>(future.await?.and_then(|output| {
                    if output.stdout.len() > bytes {
                        return None;
                    }
                    Some((output.code, String::from_utf8(output.stdout).ok()?))
                }))
            }
        };
        let root = match request(input, &["rev-parse", "--show-toplevel"]).await? {
            Some((128, _)) => return Ok(Some(self.fallback(input, Status::Directory))),
            Some((0, path)) => path,
            _ => return Ok(None),
        };
        let root = root.trim_end_matches(['\r', '\n']);
        if !absolute(root) || relative(root, input).is_none() {
            return Ok(None);
        }
        let origin = match request(root, &["remote", "get-url", "origin"]).await? {
            Some((0, url)) => Remote::parse(&url),
            Some((2, _)) => None,
            _ => return Ok(None),
        };
        let id = if let Some(remote) = origin {
            remote.id()
        } else {
            match request(root, &["rev-list", "--max-parents=0", "HEAD"]).await? {
                Some((128, _)) => directory(root),
                Some((0, roots)) => {
                    let ids = roots.lines().map(str::trim).filter(|s| !s.is_empty());
                    if !ids.clone().all(super::identity::commit) {
                        return Ok(None);
                    }
                    ids.min().map_or_else(|| directory(root), str::to_owned)
                }
                _ => return Ok(None),
            }
        };
        Ok(Some(Resolution {
            workspace: self.workspace.clone(),
            input: input.into(),
            root: root.into(),
            id,
            status: Status::Git,
        }))
    }
}
