//! Finds the configuration root for a command: an explicit project folder,
//! the nearest configured ancestor within its checkout, or the home folder for
//! explicit user scope. Discovery reads markers only; it writes nothing.

use super::{
    Error, Result,
    layout::{self, Root, Scope},
};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// What one folder holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// A marker: `.hub/config.yml`, else `.config/hub/config.yml`. Holds the
    /// source folder relative to the directory.
    Configured(PathBuf),
    /// A source folder with other content and no marker.
    Incomplete,
    /// No agent configuration; runtime state, workflow-plugin selections and
    /// regular OS metadata files may exist.
    Absent,
}

impl State {
    pub(crate) fn project_root(self, dir: &Path) -> Option<Root> {
        let Self::Configured(source) = self else {
            return None;
        };
        Some(Root {
            path: dir.to_path_buf(),
            scope: Scope::Project,
            source,
        })
    }
}

fn exists(path: &Path) -> Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn refuse_link(path: &Path, metadata: &std::fs::Metadata) -> Result<()> {
    if metadata.file_type().is_symlink() {
        return Err(Error::invalid(
            path.to_string_lossy(),
            "",
            "linked configuration paths are refused",
        ));
    }
    Ok(())
}

/// Classify `dir` without reading past its own markers: the root `.hub/`
/// first, then `.config/hub/` when the root folder is absent or holds only
/// runtime state and OS metadata. An incomplete root folder refuses even when a
/// grouped marker exists, so the grouped tree cannot hide it; the two trees
/// are never merged.
pub(crate) fn classify(dir: &Path) -> Result<State> {
    match classify_source(dir, Path::new(layout::SOURCE), true)? {
        State::Absent => {
            let grouped = Path::new(layout::GROUPED_SOURCE);
            if let Some(parent) = grouped.parent()
                && let Some(metadata) = exists(&dir.join(parent))?
            {
                refuse_link(parent, &metadata)?;
                return classify_source(dir, grouped, false);
            }
            Ok(State::Absent)
        }
        state => Ok(state),
    }
}

/// Whether `dir` holds a grouped source tree with content and no marker,
/// which initialization completes in place instead of creating the root one.
pub(crate) fn grouped_incomplete(dir: &Path) -> Result<bool> {
    Ok(classify_source(dir, Path::new(layout::GROUPED_SOURCE), false)? == State::Incomplete)
}

/// `source` within `dir`. Only the root folder also holds runtime state and
/// workflow-plugin selections, which alone are not agent configuration.
fn classify_source(dir: &Path, source: &Path, runtime: bool) -> Result<State> {
    let folder = dir.join(source);
    let Some(metadata) = exists(&folder)? else {
        return Ok(State::Absent);
    };
    refuse_link(source, &metadata)?;
    let marker = folder.join("config.yml");
    if let Some(metadata) = exists(&marker)? {
        refuse_link(&source.join("config.yml"), &metadata)?;
        return Ok(State::Configured(source.to_path_buf()));
    }
    let only_ignored_entries = std::fs::read_dir(&folder)?.all(|entry| {
        entry.is_ok_and(|entry| match entry.file_name().to_str() {
            Some("local") if runtime => entry.file_type().is_ok(),
            Some("plugins") if runtime => entry.file_type().is_ok_and(|kind| kind.is_dir()),
            Some(name) if layout::os_metadata(name) => {
                entry.file_type().is_ok_and(|kind| kind.is_file())
            }
            _ => false,
        })
    });
    Ok(if only_ignored_entries {
        State::Absent
    } else {
        State::Incomplete
    })
}

/// A checkout or project configuration boundary discovery does not cross,
/// in its root or grouped form.
fn boundary(dir: &Path) -> bool {
    dir.join(".git").exists()
        || crate::features::configuration::location::present(dir)
        || crate::workspaces::project::gate_project(dir)
}

fn home() -> Result<PathBuf> {
    let home = crate::integrations::mcp_auth::account_home()?;
    Ok(std::fs::canonicalize(home)?)
}

/// Resolve the project root for `start`. An explicit root is used exactly.
/// `marker` is the absolute `--agent-config` file: it selects the source
/// folder within the project the same selection finds, never another project.
pub(crate) fn discover(start: &Path, explicit: bool, marker: Option<&Path>) -> Result<Root> {
    let home = home()?;
    match marker {
        None => discover_below(start, explicit, &home),
        Some(marker) => select_marker(start, explicit, marker, &home),
    }
}

/// The project for an explicit marker: the exact `--project` folder, else the
/// nearest configured project or checkout boundary above `start`. The marker
/// must be a regular, unlinked `config.yml` inside it.
fn select_marker(start: &Path, explicit: bool, marker: &Path, home: &Path) -> Result<Root> {
    let project = match discover_below(start, explicit, home) {
        Ok(root) => root.path,
        Err(Error::NotConfigured { suggestion, .. }) => suggestion,
        // An incomplete default tree does not stop an explicit selection.
        Err(Error::Incomplete { root, .. }) if !home.starts_with(&root) => root,
        Err(error) => return Err(error),
    };
    let invalid = |message: &str| {
        Error::invalid(
            marker.to_string_lossy(),
            "",
            format!("--agent-config {message}; no other location is tried"),
        )
    };
    let marker = marker
        .canonicalize()
        .ok()
        .filter(|_| marker.symlink_metadata().is_ok_and(|meta| meta.is_file()))
        .ok_or_else(|| invalid("must name an existing, unlinked config.yml file"))?;
    if marker.file_name().is_none_or(|name| name != "config.yml") {
        return Err(invalid("must name a config.yml marker"));
    }
    let source = marker
        .parent()
        .and_then(|folder| folder.strip_prefix(&project).ok())
        .filter(|source| !source.as_os_str().is_empty())
        .ok_or_else(|| invalid(&format!("must be in a folder inside {}", project.display())))?
        .to_path_buf();
    // Every component below the project is checked, as for default sources.
    crate::integrations::mcp_project::checked(&project, &source.join("config.yml"))
        .map_err(|error| invalid(&format!("{error:#}")))?;
    Ok(Root {
        path: project,
        scope: Scope::Project,
        source,
    })
}

/// The user-scope root: the home folder, whose `.hub/config.yml` is the
/// personal baseline. Personal sources never move.
pub(crate) fn user_root() -> Result<Root> {
    let account = home()?;
    let isolated = crate::integrations::mcp_auth::Overrides::from_environment()
        .user_dir
        .is_some();
    // Windows already finds the account's home through `USERPROFILE`.
    if cfg!(unix) && isolated {
        let home = test_home(std::env::var_os("HOME"), &account)?;
        // Variables such as `CODEX_HOME` move agent files out of that home.
        for path in crate::integrations::agent_setup::agent_homes().values() {
            let path = path.canonicalize().unwrap_or_else(|_| path.clone());
            if path.starts_with(&account) && !path.starts_with(&home) {
                return Err(Error::InvalidSelection(format!(
                    "HUB_TEST_USER_DIR isolates this debug build, but an agent home variable selects {}; unset it or point it at the test home",
                    path.display()
                )));
            }
        }
        return user_root_at(home);
    }
    user_root_at(account)
}

/// The home folder of a debug build running with `HUB_TEST_USER_DIR`: `HOME`,
/// where setup also finds agent files and locks. Refuses the real home.
fn test_home(home: Option<OsString>, account: &Path) -> Result<PathBuf> {
    home.map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .and_then(|path| path.canonicalize().ok())
        .filter(|path| path != account)
        .ok_or_else(|| {
            Error::InvalidSelection(
                "HUB_TEST_USER_DIR isolates this debug build; set HOME to an existing test folder before using --scope user"
                    .into(),
            )
        })
}

pub(crate) fn user_root_at(path: PathBuf) -> Result<Root> {
    match classify_user(&path)? {
        State::Configured(_) => Ok(Root::new(path, Scope::User)),
        _ => Err(Error::NotConfigured {
            start: path.clone(),
            suggestion: path,
        }),
    }
}

fn classify_user(home: &Path) -> Result<State> {
    let marker = home.join(layout::CONFIG);
    match exists(&marker)? {
        Some(metadata) => {
            refuse_link(Path::new(layout::CONFIG), &metadata)?;
            Ok(State::Configured(PathBuf::from(layout::SOURCE)))
        }
        None => Ok(State::Absent),
    }
}

fn outcome(state: State, dir: &Path) -> Result<Option<Root>> {
    if state == State::Incomplete {
        return Err(Error::Incomplete {
            root: dir.to_path_buf(),
            message: format!(
                "A .hub or .config/hub folder with agent configuration sources but no config.yml; `hub setup` creates {} there",
                layout::CONFIG
            ),
        });
    }
    Ok(state.project_root(dir))
}

pub(crate) fn discover_below(start: &Path, explicit: bool, home: &Path) -> Result<Root> {
    let start = std::fs::canonicalize(start).map_err(|error| {
        Error::Other(anyhow::Error::new(error).context("Resolve project directory"))
    })?;
    if !start.is_dir() {
        return Err(Error::Other(anyhow::anyhow!("Project must be a directory")));
    }
    if explicit {
        if home.starts_with(&start) {
            return Err(home_refusal(&start));
        }
        return outcome(classify(&start)?, &start)?.ok_or(Error::NotConfigured {
            suggestion: start.clone(),
            start,
        });
    }
    for dir in start.ancestors() {
        if home.starts_with(dir) || dir.parent().is_none() {
            break;
        }
        if let Some(root) = outcome(classify(dir)?, dir)? {
            return Ok(root);
        }
        if boundary(dir) {
            return Err(Error::NotConfigured {
                start: start.clone(),
                suggestion: dir.to_path_buf(),
            });
        }
    }
    Err(Error::NotConfigured {
        suggestion: start.clone(),
        start,
    })
}

fn home_refusal(path: &Path) -> Error {
    Error::Incomplete {
        root: path.to_path_buf(),
        message: "This is your home folder or contains it, not a project; pass --scope user for personal configuration"
            .into(),
    }
}

/// Refuse roots that are, or contain, the home folder.
pub(crate) fn admit_project_root(path: &Path) -> Result<()> {
    if home()?.starts_with(path) {
        Err(home_refusal(path))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
