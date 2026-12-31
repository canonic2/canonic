//! Stage a native Claude fork in a private profile. The host owns the
//! provider, process, checkout admission, deadline timer and readback.
//! Hold the authorized project directory stable throughout the operation.
use super::{context::fits_sdk_fork, session::is_id};
const PROJECTS: &str = "projects";
use crate::storage;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tempfile::{Builder, TempDir, TempPath};

#[derive(Clone, Copy)]
pub struct Limits {
    pub deadline: Duration,
    pub release_checkout: Duration,
    pub bytes: u64,
}

impl Limits {
    /// Optional T3 side chat timing and the whole-file SDK size limit.
    pub const T3: Self = Self {
        deadline: Duration::from_mins(20),
        release_checkout: Duration::from_secs(5),
        bytes: (1 << 31) - 1,
    };
}

/// No paths, provider diagnostics or transcript fragments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Invalid or unavailable Claude transcript")]
    Unavailable,
    #[error("Claude transcript exceeds the copy limit")]
    Limit,
    #[error("Claude fork startup timed out")]
    Timeout,
    #[error("Claude fork is no longer active")]
    Inactive,
    #[error("Claude fork destination already exists")]
    Conflict,
    #[error("Could not remove the private Claude fork profile")]
    Cleanup,
}

type Result<T> = std::result::Result<T, Error>;

/// A launch is offered once, even after releasing checkout admission.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Copying {
        bytes: u64,
    },
    /// Set `CLAUDE_CONFIG_DIR` for the worker only, before loading the SDK.
    Start {
        home: PathBuf,
    },
    /// Keep driving the existing worker.
    Waiting,
}

/// The same provider stays reserved. If `checkout` is absent, reacquire
/// admission and recheck the destination before starting the turn.
pub struct Published<S, C> {
    pub transcript: PathBuf,
    pub session: S,
    pub checkout: Option<C>,
}

struct Copy {
    input: File,
    output: File,
    length: u64,
    written: u64,
    buffer: Vec<u8>,
}

impl Copy {
    fn advance(&mut self) -> Result<bool> {
        let left = self.length - self.written;
        let bytes = usize::try_from(left)
            .unwrap_or(usize::MAX)
            .min(self.buffer.len());
        let part = &mut self.buffer[..bytes];
        self.input
            .read_exact(part)
            .map_err(|_| Error::Unavailable)?;
        self.output
            .write_all(part)
            .map_err(|_| Error::Unavailable)?;
        self.written += bytes as u64;
        if self.written < self.length {
            return Ok(false);
        }
        if self.input.metadata().map_err(|_| Error::Unavailable)?.len() != self.length {
            return Err(Error::Unavailable);
        }
        Ok(true)
    }
}

/// One private copy. Drop or cancel after stopping and joining the worker.
/// Keep the source stable until [`Step::Start`]. The guards belong to the
/// application and must release their respective reservations on drop.
pub struct Job<S, C> {
    copy: Option<Copy>,
    home: TempDir,
    original: PathBuf,
    staged: PathBuf,
    project: PathBuf,
    session: S,
    checkout: Option<C>,
    limits: Limits,
    started: Instant,
    active: bool,
}

fn transcript(project: &Path, id: &str) -> Result<PathBuf> {
    if !is_id(id) {
        return Err(Error::Unavailable);
    }
    Ok(project.join(format!("{id}.jsonl")))
}

fn open(path: &Path, limit: u64) -> Result<(File, u64)> {
    let file = storage::open_regular(path)
        .map_err(|_| Error::Unavailable)?
        .ok_or(Error::Unavailable)?;
    let bytes = file.metadata().map_err(|_| Error::Unavailable)?.len();
    if bytes == 0 {
        return Err(Error::Unavailable);
    }
    if bytes > limit || !fits_sdk_fork(&file).map_err(|_| Error::Unavailable)? {
        return Err(Error::Limit);
    }
    Ok((file, bytes))
}

fn private(project: &Path) -> Result<TempDir> {
    let mut builder = Builder::new();
    builder.prefix(".claude-fork-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(project).map_err(|_| Error::Unavailable)
}

impl<S, C> Job<S, C> {
    /// Stage only the selected parent. `project` is the absolute directory
    /// containing its JSONL file. Supply the two guards
    /// for this start attempt, or `()` when no reservation is needed.
    ///
    /// # Errors
    /// Refuses invalid IDs, linked paths, empty or oversized inputs and
    /// unavailable storage before any worker may start.
    pub fn begin(
        project: &Path,
        parent: &str,
        limits: Limits,
        started: Instant,
        session: S,
        checkout: C,
    ) -> Result<Self> {
        if !project.is_absolute()
            || project
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            return Err(Error::Unavailable);
        }
        let scope = project.file_name().ok_or(Error::Unavailable)?;
        let original = transcript(project, parent)?;
        let (input, length) = open(&original, limits.bytes)?;
        let home = private(project)?;
        let staged = home.path().join(PROJECTS).join(scope);
        fs::create_dir_all(&staged).map_err(|_| Error::Unavailable)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let output = options
            .open(transcript(&staged, parent)?)
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            copy: Some(Copy {
                input,
                output,
                length,
                written: 0,
                buffer: vec![0; 256 * 1024],
            }),
            home,
            original,
            staged,
            project: project.to_owned(),
            session,
            checkout: Some(checkout),
            limits,
            started,
            active: true,
        })
    }

    fn check(&mut self, now: Instant) -> Result<()> {
        if !self.active {
            return Err(Error::Inactive);
        }
        let elapsed = now.saturating_duration_since(self.started);
        if elapsed >= self.limits.release_checkout {
            self.checkout = None;
        }
        if elapsed >= self.limits.deadline {
            self.active = false;
            return Err(Error::Timeout);
        }
        Ok(())
    }

    /// Advance by at most 256 KiB. Keep calling at lease and deadline
    /// boundaries while the worker runs. On error, stop the worker and
    /// cancel the job. Releasing the checkout never creates another copy.
    ///
    /// # Errors
    /// A timeout or I/O failure retires the job permanently.
    pub fn step(&mut self, now: Instant) -> Result<Step> {
        self.check(now)?;
        let Some(copy) = &mut self.copy else {
            return Ok(Step::Waiting);
        };
        let done = copy.advance().inspect_err(|_| self.active = false)?;
        if done {
            self.copy = None;
            Ok(Step::Start {
                home: self.home.path().to_owned(),
            })
        } else {
            Ok(Step::Copying {
                bytes: copy.written,
            })
        }
    }

    /// Stop and join any worker first. Dropping the job also attempts cleanup.
    ///
    /// # Errors
    /// Reports failure to remove the temporary profile.
    pub fn cancel(self) -> Result<()> {
        drop(self.copy);
        self.home.close().map_err(|_| Error::Cleanup)
    }

    /// Publish only after the worker has finished, the host has verified
    /// its reply and readback, and access has been rechecked. The host
    /// supplies the acknowledged new ID. Nothing here resumes the child.
    ///
    /// # Errors
    /// Rejects late or premature publication, invalid output, storage
    /// failures and existing destinations. Never replaces another transcript.
    pub fn publish(mut self, child: &str, now: Instant) -> Result<Published<S, C>> {
        self.check(now)?;
        let destination = transcript(&self.project, child)?;
        if self.copy.is_some() || destination == self.original {
            return Err(Error::Unavailable);
        }
        let source = transcript(&self.staged, child)?;
        let (file, _) = open(&source, self.limits.bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if file.metadata().map_err(|_| Error::Unavailable)?.nlink() != 1 {
                return Err(Error::Unavailable);
            }
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|_| Error::Unavailable)?;
        }
        #[cfg(windows)]
        let file = {
            drop(file);
            OpenOptions::new()
                .write(true)
                .open(&source)
                .map_err(|_| Error::Unavailable)?
        };
        storage::sync(&file).map_err(|_| Error::Unavailable)?;
        drop(file);
        TempPath::try_from_path(source)
            .map_err(|_| Error::Unavailable)?
            .persist_noclobber(&destination)
            .map_err(|failure| {
                if failure.error.kind() == std::io::ErrorKind::AlreadyExists {
                    Error::Conflict
                } else {
                    Error::Unavailable
                }
            })?;
        Ok(Published {
            transcript: destination,
            session: self.session,
            checkout: self.checkout,
        })
    }
}
