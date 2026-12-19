//! Finite success/failure directory alternatives, separate from policy decisions.
use super::State;
use crate::policy::Error;
use std::{
    borrow::Cow,
    path::{Component, Path, PathBuf},
};

const MAX_ALTERNATIVES: usize = 8;

#[cfg(test)]
mod tests;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Directory {
    pub(super) physical: String,
    pub(super) logical: Option<String>,
    /// Only established shell bookkeeping, never ambient OLDPWD.
    pub(super) previous: Option<String>,
}

#[derive(Clone, Default)]
pub(super) struct Set {
    pub(super) paths: Vec<Directory>,
    pub(super) unknown: bool,
}

impl Set {
    pub(super) fn join(&mut self, other: &Self) {
        self.unknown |= other.unknown;
        if self.unknown {
            self.paths.clear();
            return;
        }
        for path in &other.paths {
            if path.logical.is_none()
                || self.paths.iter().any(|existing| {
                    existing.physical == path.physical && existing.logical.is_none()
                })
            {
                let first = self
                    .paths
                    .iter()
                    .position(|existing| existing.physical == path.physical);
                self.paths
                    .retain(|existing| existing.physical != path.physical);
                self.paths.insert(
                    first.unwrap_or(self.paths.len()),
                    Directory {
                        physical: path.physical.clone(),
                        logical: None,
                        previous: None,
                    },
                );
            } else if !self.paths.contains(path) {
                self.paths.push(path.clone());
            }
        }
        // Widen the finite context abstraction; ordinary operation/evidence
        // budgets still bound the source traversal and block on exhaustion.
        if self.paths.len() > MAX_ALTERNATIVES {
            self.paths.clear();
            self.unknown = true;
        }
    }
}

impl State {
    pub(super) fn retained_directory_bytes(&self) -> Result<usize, Error> {
        self.cwd_paths
            .iter()
            .chain(self.cwd_success.iter().flat_map(|set| &set.paths))
            .chain(self.cwd_failure.iter().flat_map(|set| &set.paths))
            .try_fold(
                3 * std::mem::size_of::<Vec<Directory>>(),
                |bytes, directory| {
                    bytes
                        .checked_add(std::mem::size_of::<Directory>())
                        .and_then(|bytes| bytes.checked_add(directory.physical.len()))
                        .and_then(|bytes| {
                            bytes.checked_add(directory.logical.as_ref().map_or(0, String::len))
                        })
                        .and_then(|bytes| {
                            bytes.checked_add(directory.previous.as_ref().map_or(0, String::len))
                        })
                        .ok_or(Error::Limit)
                },
            )
    }

    pub(super) fn directories(&self) -> Set {
        Set {
            paths: self.cwd_paths.clone(),
            unknown: self.cwd_unknown,
        }
    }

    pub(super) fn set_directories(&mut self, directories: Set) {
        self.cwd_unknown = directories.unknown;
        self.cwd_paths = directories.paths;
    }

    pub(super) fn command_outcomes(&mut self) {
        self.cwd_success = Some(self.directories());
        self.cwd_failure = Some(self.directories());
    }

    pub(super) fn include_failure(&mut self, before: &Set) {
        let mut failure = self
            .cwd_failure
            .clone()
            .unwrap_or_else(|| self.directories());
        failure.join(before);
        self.cwd_failure = Some(failure);
        let mut directories = self.directories();
        directories.join(before);
        self.set_directories(directories);
    }

    pub(super) fn outcome(&self, success: bool) -> Self {
        let mut state = self.clone();
        let directories = if success {
            &self.cwd_success
        } else {
            &self.cwd_failure
        };
        if let Some(directories) = directories {
            state.set_directories(directories.clone());
        }
        state.command_outcomes();
        state
    }

    /// Invalidate observations for later `cd` targets. The shell remains
    /// bound to its current directory, with the same rename exposure as the
    /// starting directory.
    pub(super) fn filesystem_mutation(&mut self) {
        self.filesystem_unknown = true;
        self.directories_only = false;
        self.edits_only = false;
    }

    /// A literal sed edit in place that creates nothing: later names observed
    /// absent stay absent, but `cd` targets may have been replaced.
    pub(super) fn in_place_edit(&mut self) {
        let only = !self.filesystem_unknown || self.edits_only;
        self.filesystem_mutation();
        self.edits_only = only;
    }

    /// A literal `mkdir`: later `cd` targets may exist only once it runs, but
    /// no existing path component can have become a link.
    pub(super) fn directory_creation(&mut self) {
        let only = !self.filesystem_unknown || self.directories_only;
        self.filesystem_mutation();
        self.directories_only = only;
    }

    /// Opening an output can create a name, but it does not rename the shell's
    /// already observed directory, and it creates no link, so a preceding
    /// `mkdir` alone keeps `directories_only`.
    pub(super) fn output_opening(&mut self) {
        self.filesystem_unknown = true;
        self.edits_only = false;
    }
}

fn logical(path: &Path) -> Option<PathBuf> {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            _ => result.push(part.as_os_str()),
        }
    }
    result.is_absolute().then_some(result)
}

/// The Windows folder that Git Bash changes to for `target`, with a `/c/` drive
/// mount spelled `C:/`. `None` when Windows could name another folder: other
/// POSIX mounts, network and drive-relative paths, and names it aliases.
fn windows_target(target: &str) -> Option<Cow<'_, str>> {
    let (native, names) = match target.as_bytes() {
        [b'/', letter] if letter.is_ascii_alphabetic() => {
            (Cow::Owned(format!("{}:/", char::from(*letter))), "")
        }
        [b'/', letter, b'/', ..] if letter.is_ascii_alphabetic() => {
            let names = &target[2..];
            (
                Cow::Owned(format!("{}:{names}", char::from(*letter))),
                names,
            )
        }
        [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic() => {
            (Cow::Borrowed(target), &target[2..])
        }
        [b'/' | b'\\', ..] => return None,
        _ => (Cow::Borrowed(target), target),
    };
    // Windows drops trailing dots and spaces, and reads `:` as a stream.
    names
        .split(['/', '\\'])
        .all(|name| {
            matches!(name, "." | "..")
                || !name.ends_with(['.', ' '])
                    && !name.contains(|character: char| {
                        character.is_control() || ":*?\"<>|".contains(character)
                    })
        })
        .then_some(native)
}

/// The folder that the submitted `cd` operand names, with `-` as the previous one.
fn target_folder<'a>(
    submitted: &'a str,
    current: &'a Directory,
    environment_unknown: bool,
) -> Option<Cow<'a, str>> {
    if submitted == "-" {
        let previous = current.previous.as_deref()?;
        (!environment_unknown).then_some(Cow::Borrowed(previous))
    } else if cfg!(windows) {
        windows_target(submitted)
    } else {
        Some(Cow::Borrowed(submitted))
    }
}

pub(super) fn resolve(
    words: &[String],
    state: &State,
    cdpath_empty: bool,
    observer: &crate::location::directory::Directories,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Option<Directory>, Error> {
    if state.cwd_unknown
        || state.filesystem_unknown && !state.directories_only
        || words.first().is_none_or(|name| name != "cd")
    {
        return Ok(None);
    }
    let [current] = state.cwd_paths.as_slice() else {
        return Ok(None);
    };
    let mut arguments = &words[1..];
    let mut physical = false;
    let mut explicit = false;
    if let Some(mode) = arguments
        .first()
        .filter(|mode| matches!(mode.as_str(), "-L" | "-P"))
    {
        physical = mode == "-P";
        explicit = true;
        arguments = &arguments[1..];
    }
    if arguments.first().is_some_and(|argument| argument == "--") {
        arguments = &arguments[1..];
    }
    let [submitted] = arguments else {
        return Ok(None);
    };
    let Some(target) = target_folder(submitted, current, state.environment_unknown) else {
        return Ok(None);
    };
    let target = target.as_ref();
    if target.is_empty() || target.starts_with('-') || (!explicit && state.environment_unknown) {
        return Ok(None);
    }
    let path = Path::new(target);
    if !physical && target.starts_with("//") {
        return Ok(None);
    }
    let first = path.components().next();
    if !path.is_absolute()
        && !matches!(first, Some(Component::CurDir | Component::ParentDir))
        && (!cdpath_empty || state.environment_unknown)
    {
        return Ok(None);
    }
    let parent = path.components().any(|part| part == Component::ParentDir);
    // The host may have inherited `set -P`; reported variables do not prove
    // its shell option state. Parent traversal needs an explicit mode.
    if parent && !explicit {
        return Ok(None);
    }
    // Windows applies `..` by name, before following a link it comes after.
    if cfg!(windows)
        && physical
        && path
            .components()
            .skip_while(|part| matches!(part, Component::ParentDir | Component::CurDir))
            .any(|part| part == Component::ParentDir)
    {
        return Ok(None);
    }
    let current_logical = (!state.environment_unknown)
        .then_some(current.logical.as_ref())
        .flatten();
    let candidate = if physical {
        Path::new(&current.physical).join(path)
    } else if path.is_absolute() {
        let Some(path) = logical(path) else {
            return Ok(None);
        };
        path
    } else if let Some(base) = current_logical {
        let Some(path) = logical(&Path::new(base).join(path)) else {
            return Ok(None);
        };
        path
    } else if parent {
        return Ok(None);
    } else {
        Path::new(&current.physical).join(path)
    };
    // An earlier `mkdir` may have created the folder as a real directory.
    // Resolve it through its nearest existing ancestor; the redirect or
    // command is then checked against that folder like any other. Not with
    // `..`: when the cleaned logical folder is missing, Bash retries the
    // submitted spelling, which can land in a different physical folder.
    let missing = state.filesystem_unknown && !parent;
    let Some(destination) = observer.observe(&candidate, missing, checkpoint)? else {
        return Ok(None);
    };
    let logical = if physical {
        Some(destination.clone())
    } else if (path.is_absolute() || current_logical.is_some())
        && (explicit || candidate == Path::new(&destination))
    {
        candidate.to_str().map(str::to_owned)
    } else {
        None
    };
    Ok(Some(Directory {
        physical: destination,
        logical,
        previous: current_logical.cloned(),
    }))
}

pub(super) fn change(state: &mut State, target: Option<Directory>) {
    let before = state.directories();
    let success = target.map_or_else(
        || Set {
            paths: vec![],
            unknown: true,
        },
        |path| Set {
            paths: vec![path],
            unknown: false,
        },
    );
    let mut failure = before.clone();
    for directory in &mut failure.paths {
        directory.previous = None;
    }
    let mut changed_failure = success.clone();
    for directory in &mut changed_failure.paths {
        // chdir may have succeeded before updating readonly PWD/OLDPWD failed.
        directory.logical = None;
        directory.previous = None;
    }
    failure.join(&changed_failure);
    state.cwd_success = Some(success.clone());
    state.cwd_failure = Some(failure.clone());
    let mut after = before;
    after.join(&success);
    after.join(&failure);
    state.set_directories(after);
}

pub(super) fn unchanged(state: &mut State) {
    // Even a physical no-op may reset logical PWD under inherited -P. Keep
    // physical context, but do not guess which logical spelling survived.
    let mut success = state.directories();
    for directory in &mut success.paths {
        directory.previous = (!state.environment_unknown)
            .then(|| directory.logical.clone())
            .flatten();
        directory.logical = None;
    }
    let mut failure = success.clone();
    for directory in &mut failure.paths {
        directory.previous = None;
    }
    state.set_directories(failure.clone());
    state.cwd_success = Some(success);
    state.cwd_failure = Some(failure);
}
