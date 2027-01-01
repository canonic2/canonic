//! Finite success/failure directory alternatives, separate from policy decisions.
use super::{State, structure::Node};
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
    /// The folder was entered through a link and `logical` does not say which
    /// spelling the shell kept, so `..` could name either parent.
    pub(super) aliased: bool,
    /// The shell is here only if a `cd` to a folder it could enter failed.
    pub(super) after_failed_cd: bool,
}

/// A `cd` operand that names no existing folder.
#[derive(Clone)]
pub(crate) struct MissingFolder {
    /// The existing folder the same operand names from the project root.
    pub(crate) from_project: Option<String>,
}

/// What Shield observed about the folder a `cd` names.
#[derive(Default)]
pub(super) struct Target {
    /// Where the shell is if the `cd` succeeds, when that is known.
    pub(super) directory: Option<Directory>,
    pub(super) missing: Option<MissingFolder>,
    /// The folder exists and the shell can enter it.
    enterable: bool,
}

impl Directory {
    /// Whether the shell names this folder through a link.
    fn linked(&self) -> bool {
        self.logical
            .as_deref()
            .is_some_and(|logical| Path::new(logical) != Path::new(&self.physical))
    }

    fn may_be_linked(&self) -> bool {
        self.aliased || self.linked()
    }

    /// Drop the recorded spelling, keeping whether a link was involved.
    fn forget_logical(&mut self) {
        self.aliased = self.may_be_linked();
        self.logical = None;
    }

    fn same_spelling(&self, other: &Self) -> bool {
        self.physical == other.physical
            && self.logical == other.logical
            && self.previous == other.previous
            && self.aliased == other.aliased
    }
}

#[derive(Clone, Default)]
pub(super) struct Set {
    pub(super) paths: Vec<Directory>,
    pub(super) unknown: bool,
    pub(super) unresolved_cd: Option<super::state::UnresolvedCd>,
}

impl Set {
    pub(super) fn join(&mut self, other: &Self) {
        self.unresolved_cd = match (self.unknown, other.unknown) {
            (true, true) => self
                .unresolved_cd
                .as_ref()
                .zip(other.unresolved_cd.as_ref())
                .map(|(left, right)| super::state::UnresolvedCd {
                    blocker: left.blocker.clone().or_else(|| right.blocker.clone()),
                }),
            (true, false) => self.unresolved_cd.clone(),
            (false, true) => other.unresolved_cd.clone(),
            (false, false) => None,
        };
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
                let mut merged = path.clone();
                merged.forget_logical();
                merged.previous = None;
                merged.after_failed_cd &= self
                    .paths
                    .iter()
                    .filter(|existing| existing.physical == path.physical)
                    .all(|existing| existing.after_failed_cd);
                merged.aliased |= self
                    .paths
                    .iter()
                    .any(|existing| existing.physical == path.physical && existing.may_be_linked());
                self.paths
                    .retain(|existing| existing.physical != path.physical);
                self.paths.insert(first.unwrap_or(self.paths.len()), merged);
            } else if let Some(existing) = self
                .paths
                .iter_mut()
                .find(|existing| existing.same_spelling(path))
            {
                existing.after_failed_cd &= path.after_failed_cd;
            } else {
                self.paths.push(path.clone());
            }
        }
        // Widen the finite context abstraction; ordinary operation/evidence
        // budgets still bound the source traversal and block on exhaustion.
        if self.paths.len() > MAX_ALTERNATIVES {
            self.paths.clear();
            self.unknown = true;
            self.unresolved_cd = None;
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
            unresolved_cd: self.unresolved_cd.clone(),
        }
    }

    pub(super) fn set_directories(&mut self, directories: Set) {
        self.cwd_unknown = directories.unknown;
        self.unresolved_cd = directories
            .unknown
            .then_some(directories.unresolved_cd)
            .flatten();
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

    /// The command that follows runs because something failed, so a failed
    /// `cd` is as likely as any other cause.
    pub(super) fn expect_failed_cd(&mut self) {
        self.cwd_paths
            .iter_mut()
            .chain(self.cwd_success.iter_mut().flat_map(|set| &mut set.paths))
            .chain(self.cwd_failure.iter_mut().flat_map(|set| &mut set.paths))
            .for_each(|directory| directory.after_failed_cd = false);
    }

    /// Take out the folders a command need not be checked from because it only
    /// reads and the shell is there only after an unexpected `cd` failure.
    pub(super) fn take_unlikely_folders(&mut self) -> Set {
        if self.cwd_paths.iter().all(|path| path.after_failed_cd) {
            return Set::default();
        }
        let (unlikely, checked) = std::mem::take(&mut self.cwd_paths)
            .into_iter()
            .partition(|path| path.after_failed_cd);
        self.cwd_paths = checked;
        Set {
            paths: unlikely,
            ..Set::default()
        }
    }

    /// Put back what [`Self::take_unlikely_folders`] took, for later commands.
    pub(super) fn restore_folders(&mut self, folders: &Set) {
        let mut directories = self.directories();
        directories.join(folders);
        self.set_directories(directories);
        for outcome in [&mut self.cwd_success, &mut self.cwd_failure]
            .into_iter()
            .flatten()
        {
            outcome.join(folders);
        }
    }

    /// Record the first file-change cause, letting a command, pipeline stage or
    /// unnamed mutation supersede an earlier output-redirection-only cause.
    pub(super) fn record_file_change(&mut self, cause: crate::location::FileChangeCause) {
        crate::location::FileChangeCause::record(&mut self.file_change_cause, cause);
    }

    fn files_unknown(&mut self) {
        self.filesystem_unknown = true;
        self.names_unknown = true;
        self.writes.forget();
        self.edits_only = false;
    }

    /// Invalidate observations for later `cd` targets. The shell remains
    /// bound to its current directory, with the same rename exposure as the
    /// starting directory.
    pub(super) fn filesystem_mutation(&mut self) {
        self.filesystem_mutation_by(None);
    }

    /// As [`Self::filesystem_mutation`], attributing the uncertainty to the
    /// earlier `program` when one is known.
    pub(super) fn filesystem_mutation_by(&mut self, program: Option<&str>) {
        let cause = program.map_or(crate::location::FileChangeCause::Unknown, |program| {
            crate::location::FileChangeCause::EarlierCommand(program.to_owned())
        });
        self.record_file_change(cause.clone());
        crate::location::FileChangeCause::record(&mut self.links_cause, cause);
        self.files_unknown();
        self.links_changed = true;
    }

    /// Another stage of the same pipeline may change files while this one runs.
    pub(super) fn sibling_mutation(&mut self, stage: Option<&str>) {
        let cause = stage.map_or(crate::location::FileChangeCause::Unknown, |stage| {
            crate::location::FileChangeCause::PipelineStage(stage.to_owned())
        });
        self.record_file_change(cause.clone());
        crate::location::FileChangeCause::record(&mut self.links_cause, cause);
        self.files_unknown();
        self.links_changed = true;
    }

    /// A literal sed edit in place that creates nothing: later names observed
    /// absent stay absent, but `cd` targets may have been replaced.
    pub(super) fn in_place_edit(&mut self, program: &str) {
        let only = !self.filesystem_unknown || self.edits_only;
        self.filesystem_mutation_by(Some(program));
        self.edits_only = only;
    }

    /// A literal `mkdir`: later `cd` targets may exist only once it runs, but
    /// no existing path component can have become a link.
    pub(super) fn directory_creation(&mut self, program: &str) {
        self.record_file_change(crate::location::FileChangeCause::EarlierCommand(
            program.to_owned(),
        ));
        self.files_unknown();
        self.directories_created = true;
    }

    /// Opening an output can create a file, but it creates no link and renames
    /// nothing, so an existing `cd` target still names the same folder.
    pub(super) fn output_opening(&mut self) {
        self.record_file_change(crate::location::FileChangeCause::OutputRedirection);
        self.files_unknown();
    }

    /// Open the output at `path`, which adds at most that one name and writes
    /// only that resolved destination when it is a regular file or absent under
    /// an existing directory.
    pub(super) fn output_file(&mut self, path: &Path) {
        self.record_file_change(crate::location::FileChangeCause::OutputRedirection);
        self.filesystem_unknown = true;
        self.edits_only = false;
        if self.names_unknown && self.writes.is_unknown() {
            return;
        }
        let destination = match std::fs::symlink_metadata(path) {
            Ok(metadata) => {
                let file = path.canonicalize().ok().filter(|file| file.is_file());
                // Writing through a dangling or non-file link opens an unverified target.
                self.names_unknown |= file.is_none() && metadata.file_type().is_symlink();
                file
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let resolved = crate::location::resolve_existing(path);
                self.created.insert(resolved.clone());
                Some(resolved).filter(|file| file.parent().is_some_and(Path::is_dir))
            }
            Err(_) => {
                self.names_unknown = true;
                None
            }
        };
        match destination {
            Some(file) => self.writes.insert(file),
            None => self.writes.forget(),
        }
    }

    /// Merge filesystem uncertainty and tracked writes from another branch or
    /// finished subshell into `self`.
    pub(super) fn merge_filesystem_effects(&mut self, other: &Self) {
        self.links_changed |= other.links_changed;
        if let Some(cause) = &other.links_cause {
            crate::location::FileChangeCause::record(&mut self.links_cause, cause.clone());
        }
        self.names_unknown |= other.names_unknown;
        self.created.extend(other.created.iter().cloned());
        self.writes.merge(&other.writes);
        if let Some(cause) = &other.file_change_cause {
            self.record_file_change(cause.clone());
        }
        self.env_program_ran |= other.env_program_ran;
        self.directories_created |= other.directories_created;
    }

    /// What a finished subshell or launch, started from this state, did to the
    /// filesystem.
    pub(super) fn subshell_effects(&mut self, subshell: &Self) {
        if subshell.filesystem_unknown {
            self.filesystem_unknown = true;
            self.edits_only = false;
        }
        self.merge_filesystem_effects(subshell);
    }
}

pub(super) fn has_parent(path: &str) -> bool {
    Path::new(path)
        .components()
        .any(|part| part == Component::ParentDir)
}

/// Whether a `..` follows a folder name, which may be a link.
fn has_inner_parent(path: &Path) -> bool {
    path.components()
        .skip_while(|part| matches!(part, Component::ParentDir | Component::CurDir))
        .any(|part| part == Component::ParentDir)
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

/// The explicit mode and the one operand of a `cd` command.
fn operand<'a>(arguments: &[&'a str]) -> Option<(Option<&'a str>, &'a str)> {
    let (mode, arguments) = match arguments {
        [mode @ ("-L" | "-P"), rest @ ..] => (Some(*mode), rest),
        _ => (None, arguments),
    };
    match arguments {
        ["--", target] => Some((mode, target)),
        [target] if *target != "--" => Some((mode, target)),
        _ => None,
    }
}

pub(super) fn resolve(
    words: &[String],
    state: &State,
    cdpath_empty: bool,
    project: &str,
    observer: &crate::location::directory::Directories,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Target, Error> {
    if state.cwd_unknown || state.links_changed || words.first().is_none_or(|name| name != "cd") {
        return Ok(Target::default());
    }
    let [current] = state.cwd_paths.as_slice() else {
        return Ok(Target::default());
    };
    let arguments: Vec<_> = words[1..].iter().map(String::as_str).collect();
    let Some((mode, submitted)) = operand(&arguments) else {
        return Ok(Target::default());
    };
    let explicit = mode.is_some();
    let physical = mode == Some("-P");
    let Some(target) = target_folder(submitted, current, state.environment_unknown) else {
        return Ok(Target::default());
    };
    let target = target.as_ref();
    if target.is_empty() || target.starts_with('-') || (!explicit && state.environment_unknown) {
        return Ok(Target::default());
    }
    let path = Path::new(target);
    if !physical && target.starts_with("//") {
        return Ok(Target::default());
    }
    let first = path.components().next();
    if !path.is_absolute()
        && !matches!(first, Some(Component::CurDir | Component::ParentDir))
        && (!cdpath_empty || state.environment_unknown)
    {
        return Ok(Target::default());
    }
    let parent = has_parent(target);
    // Windows applies `..` by name, before following a link it comes after.
    if cfg!(windows) && (physical || !explicit) && has_inner_parent(path) {
        return Ok(Target::default());
    }
    let current_logical = (!state.environment_unknown)
        .then_some(current.logical.as_ref())
        .flatten();
    let candidate = if physical {
        Path::new(&current.physical).join(path)
    } else if path.is_absolute() {
        let Some(path) = logical(path) else {
            return Ok(Target::default());
        };
        path
    } else if current_logical.is_some() || parent {
        // Without a recorded spelling the shell can only be using the physical
        // one, unless a link was involved.
        if current_logical.is_none() && (current.aliased || state.environment_unknown) {
            return Ok(Target::default());
        }
        let base = current_logical.unwrap_or(&current.physical);
        let Some(path) = logical(&Path::new(base).join(path)) else {
            return Ok(Target::default());
        };
        path
    } else {
        Path::new(&current.physical).join(path)
    };
    // An earlier `mkdir` may have created the folder as a real directory.
    // Resolve it through its nearest existing ancestor; the redirect or
    // command is then checked against that folder like any other. Not with
    // `..`: when the cleaned logical folder is missing, Bash retries the
    // submitted spelling, which can land in a different physical folder.
    let created = state.directories_created && !parent;
    let Some(destination) = observer.observe(&candidate, created, checkpoint)? else {
        return missing(
            path, &candidate, current, state, project, observer, checkpoint,
        );
    };
    // The host may have inherited `set -P`; reported variables do not prove
    // its shell option state. Without an explicit mode, `..` resolves only
    // where the logical and physical readings name the same folder.
    if parent && !explicit {
        let submitted = Path::new(&current.physical).join(path);
        if observer.observe(&submitted, false, checkpoint)?.as_ref() != Some(&destination) {
            return Ok(Target::default());
        }
    }
    let logical = if physical {
        Some(destination.clone())
    } else if (path.is_absolute() || current_logical.is_some())
        && (explicit || candidate == Path::new(&destination))
    {
        candidate.to_str().map(str::to_owned)
    } else {
        None
    };
    let aliased = logical.is_none()
        && (candidate != Path::new(&destination) || !path.is_absolute() && current.aliased);
    Ok(Target {
        enterable: crate::location::directory::enterable(&destination),
        directory: Some(Directory {
            physical: destination,
            logical,
            previous: current_logical.cloned(),
            aliased,
            after_failed_cd: current.after_failed_cd,
        }),
        missing: None,
    })
}

/// A target that does not exist. Without `..`, a folder it names inside the
/// project is still where `&&` would continue, and policy already covers that
/// folder: the `cd` fails, or something created an ordinary project folder
/// first. An earlier file change in the request leaves the absence unproved.
fn missing(
    path: &Path,
    candidate: &Path,
    current: &Directory,
    state: &State,
    project: &str,
    observer: &crate::location::directory::Directories,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Target, Error> {
    let parent = path.components().any(|part| part == Component::ParentDir);
    // Behind a link or after a name, `..` has a second reading Bash may retry.
    if state.filesystem_unknown || has_inner_parent(path) || parent && current.may_be_linked() {
        return Ok(Target::default());
    }
    let Some(destination) = observer.observe(candidate, true, checkpoint)? else {
        return Ok(Target::default());
    };
    let from_project = if path.is_absolute() || parent {
        None
    } else {
        observer.observe(&Path::new(project).join(path), false, checkpoint)?
    };
    Ok(Target {
        directory: (!parent && Path::new(&destination).starts_with(project)).then(|| Directory {
            aliased: candidate != Path::new(&destination)
                || !path.is_absolute() && current.may_be_linked(),
            physical: destination,
            logical: None,
            previous: None,
            after_failed_cd: current.after_failed_cd,
        }),
        missing: Some(MissingFolder { from_project }),
        enterable: false,
    })
}

/// The literal absolute target of the `cd` that `tree` runs first.
pub(super) fn leading_folder(tree: &Node) -> Option<PathBuf> {
    match tree {
        Node::Sequence { children } => leading_folder(children.first()?),
        Node::Binary { operator, left, .. } if operator == "&&" => leading_folder(left),
        Node::Command {
            words,
            redirections,
            ..
        } if redirections.is_empty() => {
            let words = words
                .iter()
                .map(|word| word.literal.as_deref())
                .collect::<Option<Vec<_>>>()?;
            let ["cd", arguments @ ..] = words.as_slice() else {
                return None;
            };
            let (_, target) = operand(arguments)?;
            let target = if cfg!(windows) {
                windows_target(target)?
            } else {
                Cow::Borrowed(target)
            };
            Some(PathBuf::from(target.as_ref())).filter(|target| target.is_absolute())
        }
        _ => None,
    }
}

pub(super) fn change(state: &mut State, target: Target) {
    let unresolved_cd = if state.cwd_unknown {
        state.unresolved_cd.clone()
    } else {
        let blocker = (target.directory.is_none() && state.links_changed)
            .then(|| {
                state
                    .links_cause
                    .clone()
                    .filter(|cause| cause.program().is_some())
            })
            .flatten();
        Some(super::state::UnresolvedCd { blocker })
    };
    let unknown = || Set {
        paths: vec![],
        unknown: true,
        unresolved_cd: unresolved_cd.clone(),
    };
    let success = target.directory.map_or_else(unknown, |path| Set {
        paths: vec![path],
        ..Set::default()
    });
    let mut failure = if target.missing.is_some() {
        // The `cd` is expected to fail, so what runs anyway needs review.
        unknown()
    } else {
        state.directories()
    };
    for directory in &mut failure.paths {
        directory.previous = None;
        directory.after_failed_cd |= target.enterable;
    }
    let mut changed_failure = success.clone();
    for directory in &mut changed_failure.paths {
        // chdir may have succeeded before updating readonly PWD/OLDPWD failed.
        directory.forget_logical();
        directory.previous = None;
    }
    failure.join(&changed_failure);
    state.cwd_success = Some(success.clone());
    state.cwd_failure = Some(failure.clone());
    failure.join(&success);
    state.set_directories(failure);
}

pub(super) fn unchanged(state: &mut State) {
    // Even a physical no-op may reset logical PWD under inherited -P. Keep
    // physical context, but do not guess which logical spelling survived.
    let mut success = state.directories();
    for directory in &mut success.paths {
        directory.previous = (!state.environment_unknown)
            .then(|| directory.logical.clone())
            .flatten();
        directory.forget_logical();
    }
    let mut failure = success.clone();
    for directory in &mut failure.paths {
        directory.previous = None;
    }
    state.set_directories(failure.clone());
    state.cwd_success = Some(success);
    state.cwd_failure = Some(failure);
}
