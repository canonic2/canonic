//! Match explicit access exclusions to observed filesystem effects.

use super::{Descendants, Observer, Target, lexical_path, native_path_within};
use crate::policy::resolution::normalized::Input;
use serde::Serialize;
use serde_json::json;
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

/// Reason codes of a request an access exclusion denies.
pub const EXCLUSION_CODES: [&str; 2] = ["project-read-denied", "project-write-denied"];

pub(crate) struct Exclusion<'a> {
    pub(crate) code: &'static str,
    pub(crate) field: &'static str,
    pub(crate) entry: &'a str,
    pub(crate) target: Cow<'a, Path>,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum ScopeEvidence {
    Within { effects: Vec<ScopedEffect> },
    Outside { path: PathBuf, access: &'static str },
    Unknown,
}

#[derive(Serialize)]
pub(crate) struct ScopedEffect {
    path: PathBuf,
    access: &'static str,
    root: PathBuf,
}

impl Observer {
    pub(crate) fn project_scope(&self) -> Option<ScopeEvidence> {
        if !matches!(self.input, Input::Argv { .. } | Input::File { .. }) {
            return None;
        }
        let targets = self.targets.get_or_init(|| self.collect());
        let mut complete =
            targets.complete && !targets.items.is_empty() && !self.filesystem_unknown();
        // Legacy policy grants only proven project reads by default. A read
        // operand of a mutation must never grant the mutation itself.
        if !self.explicit_access
            && (!complete
                || targets
                    .items
                    .iter()
                    .any(|target| !matches!(target.action, "read" | "metadata")))
        {
            return None;
        }
        let mut effects = Vec::with_capacity(targets.items.len());
        for target in &targets.items {
            let (access, union) = match target.action {
                "read" if !self.metadata_only(target) => ("read", "read"),
                "read" | "metadata" => ("metadata", "read"),
                "write" | "remove" => ("write", "write"),
                _ => {
                    complete = false;
                    continue;
                }
            };
            // Resolve the union for this effect's path, so only the Hub
            // worktrees that could hold it are verified. Without a target,
            // every listed worktree's binding would be checked on each
            // request, and enough of them would exhaust the observation
            // budget for a target inside the project.
            let Some(path) = self.observed(&target.path, target.follow) else {
                complete = false;
                continue;
            };
            let reference = if self.explicit_access {
                json!({"root":union})
            } else {
                // An absolute reference selects only this project, without
                // adding an outside write root the command works in.
                json!({"root":"absolute","path":self.project})
            };
            let Some(roots) = self.reference(&reference, true, false, Some(&path)) else {
                complete = false;
                continue;
            };
            #[cfg(unix)]
            if access == "write" {
                use std::os::unix::fs::MetadataExt;
                if path
                    .symlink_metadata()
                    .is_ok_and(|metadata| metadata.is_file() && metadata.nlink() > 1)
                {
                    complete = false;
                }
            }
            let Some(root) = roots
                .iter()
                .filter(|root| {
                    if root.file_grant {
                        path == root.path
                    } else {
                        native_path_within(&path, &root.path)
                    }
                })
                .max_by_key(|root| root.path.components().count())
            else {
                return self
                    .explicit_access
                    .then_some(ScopeEvidence::Outside { path, access });
            };
            effects.push(ScopedEffect {
                path,
                access,
                root: root.path.clone(),
            });
        }
        if complete && self.ensure_budget().is_ok() {
            Some(ScopeEvidence::Within { effects })
        } else {
            self.explicit_access.then_some(ScopeEvidence::Unknown)
        }
    }

    pub(crate) fn excluded_access(&self) -> Option<Exclusion<'_>> {
        let paths = &self.access_paths;
        if paths.deny_read.is_empty() && paths.deny_write.is_empty() {
            return None;
        }
        let targets = self.targets.get_or_init(|| self.collect());
        if let Some(found) = targets.items.iter().find_map(|target| {
            let [read_denied, write_denied] = EXCLUSION_CODES;
            let (code, field, entries) = match target.action {
                "write" | "remove" => (write_denied, "deny_write", &paths.deny_write),
                "read" if !self.metadata_only(target) => {
                    (read_denied, "deny_read", &paths.deny_read)
                }
                _ => return None,
            };
            let entry = self.matching_exclusion(target, entries)?;
            Some(Exclusion {
                code,
                field,
                entry,
                target: Cow::Borrowed(&target.path),
            })
        }) {
            return Some(found);
        }
        let write_denied = EXCLUSION_CODES[1];
        self.fast_import_writes.borrow().iter().find_map(|path| {
            let target = Target {
                action: "write",
                role: "destination",
                path: path.clone(),
                recursive: false,
                descendants: Descendants::All,
                follow: true,
            };
            let entry = self.matching_exclusion(&target, &paths.deny_write)?;
            Some(Exclusion {
                code: write_denied,
                field: "deny_write",
                entry,
                target: Cow::Owned(path.clone()),
            })
        })
    }

    fn matching_exclusion<'a>(&self, target: &Target, entries: &'a [String]) -> Option<&'a str> {
        if entries.is_empty() {
            return None;
        }
        let lexical = lexical_path(&target.path);
        let resolved_target = self.observed(&target.path, target.follow);
        let contains = |path: &Path, excluded: &Path| {
            native_path_within(path, excluded)
                || target.recursive && native_path_within(excluded, path)
        };
        entries.iter().find_map(|entry| {
            let excluded = crate::configuration::AccessPaths::exclusion_path(&self.project, entry);
            let resolved_exclusion = self.observed(&excluded, true);
            let reaches = contains(&lexical, &excluded)
                || resolved_target.as_deref().is_some_and(|path| {
                    contains(path, &excluded)
                        || resolved_exclusion.as_deref().is_some_and(|excluded| {
                            contains(path, excluded) || self.same_entry(path, excluded) == Ok(true)
                        })
                })
                || resolved_exclusion
                    .as_deref()
                    .is_some_and(|path| contains(&lexical, path));
            reaches.then_some(entry.as_str())
        })
    }

    fn metadata_only(&self, target: &Target) -> bool {
        match &self.input {
            Input::Argv {
                executable,
                arguments,
                ..
            } => {
                match Path::new(executable)
                    .file_name()
                    .and_then(|name| name.to_str())
                {
                    Some("ls" | "stat") => true,
                    // Non-recursive `find` targets are reference-file timestamp
                    // tests (always stat-only); recursive start points are
                    // metadata-only only when the whole walk is a modeled listing.
                    Some("find") => {
                        !target.recursive
                            || self.targets.get_or_init(|| self.collect()).find_access
                                == super::FindAccess::Listing
                    }
                    Some("rg") => super::rg_lists_names(
                        &arguments.iter().map(String::as_str).collect::<Vec<_>>(),
                    ),
                    Some("touch") => target.role == "source",
                    _ => false,
                }
            }
            Input::File { .. } => self
                .working_files
                .as_ref()
                .is_some_and(|files| files.file_search == super::FileSearch::NamesOnly),
            _ => false,
        }
    }
}
