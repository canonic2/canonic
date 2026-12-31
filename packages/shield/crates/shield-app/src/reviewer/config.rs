//! User-global (`~/.shield/reviewer.yml`) and project-local (`.shield/config.local.yml`)
//! reviewer configuration resolution, atomic persistence, and executable lookup.
use crate::{configuration::settings::Reviewer, review::Error};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const USER_DIR: &str = ".shield";
const USER_FILE: &str = "reviewer.yml";
const MAX_CONFIG_BYTES: u64 = 64 * 1024;

/// Which configuration layer supplied the active reviewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    User,
    Local,
}

impl Source {
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Local => "local",
        }
    }
}

/// Active reviewer configuration and where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Effective {
    pub(crate) reviewer: Reviewer,
    pub(crate) source: Source,
}

/// User home directory used for `~/.shield/reviewer.yml`.
pub(crate) fn home_dir() -> Result<PathBuf, Error> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME");
    let home = home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or(Error::Invalid(
            "home directory is unset or not absolute; cannot locate ~/.shield/reviewer.yml",
        ))?;
    Ok(home)
}

/// Path to the user-global reviewer configuration file.
pub(crate) fn user_path() -> Result<PathBuf, Error> {
    Ok(home_dir()?.join(USER_DIR).join(USER_FILE))
}

fn reject_symlink(path: &Path) -> Result<(), Error> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(Error::Invalid(
            "refusing symlinked user reviewer configuration path",
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Read and validate `~/.shield/reviewer.yml`, returning `None` when absent.
pub(crate) fn read_user() -> Result<Option<Reviewer>, Error> {
    let dir = home_dir()?.join(USER_DIR);
    reject_symlink(&dir)?;
    let path = dir.join(USER_FILE);
    reject_symlink(&path)?;
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !meta.file_type().is_file() {
        return Err(Error::Invalid(
            "~/.shield/reviewer.yml must be a regular file",
        ));
    }
    if meta.len() > MAX_CONFIG_BYTES {
        return Err(Error::Invalid("~/.shield/reviewer.yml exceeds size limit"));
    }
    let text = fs::read_to_string(&path)?;
    let reviewer: Reviewer = crate::policy::parse(&text)?;
    reviewer.validate()?;
    Ok(Some(reviewer))
}

/// Atomically write `~/.shield/reviewer.yml` after validating `reviewer`.
pub(crate) fn write_user(reviewer: &Reviewer) -> Result<PathBuf, Error> {
    reviewer.validate()?;
    let home = home_dir()?;
    if !home.is_dir() {
        return Err(Error::Invalid("home directory does not exist"));
    }
    let dir = home.join(USER_DIR);
    reject_symlink(&dir)?;
    if !dir.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            builder.create(&dir)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&dir)?;
    } else if !dir.is_dir() {
        return Err(Error::Invalid("~/.shield must be a directory"));
    }
    let path = dir.join(USER_FILE);
    reject_symlink(&path)?;
    let yaml = render_yaml(reviewer);
    let mut temp = tempfile::Builder::new()
        .prefix(".reviewer.yml.")
        .suffix(".tmp")
        .tempfile_in(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(yaml.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(&path)
        .map_err(|error| Error::Io(error.error))?;
    Ok(path)
}

/// Remove `~/.shield/reviewer.yml` if present. Returns whether a file existed.
pub(crate) fn remove_user() -> Result<bool, Error> {
    let dir = home_dir()?.join(USER_DIR);
    reject_symlink(&dir)?;
    let path = dir.join(USER_FILE);
    reject_symlink(&path)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Read the local project override from `.shield/config.local.yml`, if any.
pub(crate) fn read_local(root: &Path) -> Result<Option<Reviewer>, Error> {
    crate::review::configured_reviewer(root)
}

/// Effective reviewer configuration: project-local `.shield/config.local.yml`
/// takes precedence over user-global `~/.shield/reviewer.yml`.
pub(crate) fn effective(root: Option<&Path>) -> Result<Option<Effective>, Error> {
    if let Some(root) = root
        && let Some(reviewer) = read_local(root)?
    {
        return Ok(Some(Effective {
            reviewer,
            source: Source::Local,
        }));
    }
    Ok(read_user()?.map(|reviewer| Effective {
        reviewer,
        source: Source::User,
    }))
}

/// Locate the executable file for `reviewer`, either from its explicit
/// absolute path or from the current `PATH`.
#[must_use]
pub(crate) fn resolve_executable(reviewer: &Reviewer) -> Option<PathBuf> {
    if let Some(explicit) = &reviewer.executable {
        let path = PathBuf::from(explicit);
        return (path.is_absolute() && is_executable_file(&path)).then_some(path);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        #[cfg(windows)]
        let candidates = [
            dir.join(format!("{}.exe", reviewer.agent)),
            dir.join(format!("{}.cmd", reviewer.agent)),
            dir.join(format!("{}.bat", reviewer.agent)),
            dir.join(&reviewer.agent),
        ];
        #[cfg(not(windows))]
        let candidates = [dir.join(&reviewer.agent)];
        for candidate in candidates {
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Build the structured status report for `shield reviewer show`.
pub(crate) fn status(root: Option<&Path>) -> Result<Value, Error> {
    let user = read_user()?;
    let local = match root {
        Some(root) => read_local(root)?,
        None => None,
    };
    let effective = local
        .as_ref()
        .map(|reviewer| (Source::Local, reviewer))
        .or_else(|| user.as_ref().map(|reviewer| (Source::User, reviewer)));
    let resolved = effective.and_then(|(_, reviewer)| resolve_executable(reviewer));
    let user_file = user_path().ok().map(|p| p.display().to_string());
    Ok(json!({
        "configured": effective.is_some(),
        "source": effective.map(|(source, _)| source.as_str()),
        "effective": effective.map(|(_, reviewer)| reviewer_json(reviewer)),
        "available": resolved.is_some(),
        "resolved_executable": resolved.map(|p| p.display().to_string()),
        "user": user.as_ref().map(reviewer_json),
        "user_file": user_file,
        "local": local.as_ref().map(reviewer_json),
        "project": root.map(|p| p.display().to_string()),
    }))
}

pub(crate) fn reviewer_json(reviewer: &Reviewer) -> Value {
    json!({
        "agent": reviewer.agent,
        "model": reviewer.model,
        "executable": reviewer.executable,
        "timeout_seconds": reviewer.timeout(),
    })
}

fn render_yaml(reviewer: &Reviewer) -> String {
    use std::fmt::Write as _;
    let mut out = format!("agent: {}\n", reviewer.agent);
    if let Some(model) = &reviewer.model {
        let _ = writeln!(out, "model: {}", yaml_string(model));
    }
    if let Some(executable) = &reviewer.executable {
        let _ = writeln!(out, "executable: {}", yaml_string(executable));
    }
    if let Some(timeout) = reviewer.timeout_seconds {
        let _ = writeln!(out, "timeout_seconds: {timeout}");
    }
    out
}

fn yaml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("\"{value}\""))
}
