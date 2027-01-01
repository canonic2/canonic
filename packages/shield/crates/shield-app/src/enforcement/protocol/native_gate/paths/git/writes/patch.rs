//! A saved patch is evidence only for a standalone invocation. A shell list,
//! pipeline or redirect could replace it before Git opens it.
use super::{Finding, Protection, Target, blocked_path, none, query, undetermined};
use crate::location::resolve_existing;
use serde_json::Value;
use std::cell::OnceCell;
use std::path::{Path, PathBuf};

const MAX_FILES: usize = 256;
const MAX_PATH_BYTES: usize = 4096;

pub(in crate::enforcement::protocol::native_gate::paths) struct Patch {
    reports: OnceCell<(PathBuf, [Option<String>; 2])>,
}

impl Patch {
    pub(in crate::enforcement::protocol::native_gate::paths) fn from_shell(
        shell: &Value,
    ) -> Option<Self> {
        if shell["coverage"] != "single-literal-invocation" {
            return None;
        }
        let [operation] = shell["operations"].as_array()?.as_slice() else {
            return None;
        };
        (operation["coverage"] == "literal-argv"
            && operation["context"]["cwd_known"] == true
            && operation["context"]["filesystem_known"] != false
            && shell["request"]["executable"] == "git")
            .then(|| Self {
                reports: OnceCell::new(),
            })
    }
}

/// None leaves the command to the usual Git option checks.
pub(super) fn inspect(target: &Target, rest: &[&str]) -> Option<Finding> {
    let file = match rest {
        [file] if !file.starts_with('-') => *file,
        ["--", file] if *file != "-" => *file,
        _ => return None,
    };
    let reads = target.reach.guard.project_reads?;
    let inspection = reads.patch.as_ref()?;
    let supplied = target.base.join(file);
    let path = supplied.canonicalize().ok()?;
    if let Some(entry) = reads
        .denies(&supplied, false)
        .or_else(|| reads.denies(&path, false))
    {
        return Some((Protection::DeniedRead, Some(entry.to_owned())));
    }
    // Git filters patches by the current subdirectory. Only inspect
    // from the root, where the report describes the whole patch.
    if !supplied.symlink_metadata().ok()?.is_file()
        || !(reads.readable(&path)
            || super::super::super::temporary_outside_project(&path, target.reach.guard))
        || target.worktree() != Some(target.base.as_path())
    {
        return Some(undetermined());
    }
    let (source, reports) = inspection
        .reports
        .get_or_init(|| (path.clone(), query::patch_reports(&target.base, &path)));
    if source != &path {
        return Some(undetermined());
    }
    let (mut files, forward) = destinations(reports[0].as_deref());
    let (mut old, reverse) = destinations(reports[1].as_deref());
    // Git reverses the order of the sections as well as swapping the names.
    old.reverse();
    let complete = forward && reverse && files == old;
    if files != old {
        files.extend(old);
    }
    // A known refusal still decides a patch with other unsupported sections.
    let known = super::super::strictest(files.into_iter().map(|file| {
        let path = target.base.join(file);
        if let Some(protected) = target.covered_path(&path) {
            return blocked_path(Some(protected));
        }
        let resolved = resolve_existing(&path);
        if let Some(entry) = reads
            .denies_write(&path)
            .or_else(|| reads.denies_write(&resolved))
        {
            return (Protection::DeniedWrite, Some(entry.to_owned()));
        }
        if let Some(entry) = reads.denies(&path, false) {
            return (Protection::DeniedRead, Some(entry.to_owned()));
        }
        if resolved != path || !reads.writable(&path) || !ordinary_file(&path) {
            return undetermined();
        }
        none()
    }));
    Some(if complete || known.0 > Protection::Undetermined {
        known
    } else {
        undetermined()
    })
}

/// A missing destination may be created. A dangling link is an existing
/// directory entry even when canonicalization cannot resolve it.
fn ordinary_file(path: &Path) -> bool {
    for ancestor in path.ancestors() {
        match ancestor.symlink_metadata() {
            Ok(meta) if ancestor == path => return meta.is_file(),
            Ok(meta) => return meta.is_dir(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    false
}

/// Ordinary text edits, additions and deletions only. NUL separates the
/// numeric records even for names that need quoting in the summary.
fn destinations(report: Option<&str>) -> (Vec<&str>, bool) {
    let Some((records, summary)) = report.and_then(|text| text.rsplit_once('\0')) else {
        return (Vec::new(), false);
    };
    let mut complete = summary.lines().all(|line| {
        [" create mode ", " delete mode "].iter().any(|prefix| {
            line.strip_prefix(prefix)
                .is_some_and(|mode| mode.starts_with("100644 ") || mode.starts_with("100755 "))
        })
    });
    let mut files = Vec::new();
    for (index, record) in records.split('\0').enumerate() {
        if index == MAX_FILES {
            return (files, false);
        }
        let mut fields = record.splitn(3, '\t');
        for count in fields.by_ref().take(2) {
            complete &= count.parse::<u64>().is_ok();
        }
        if let Some(file) = fields.next()
            && file.len() <= MAX_PATH_BYTES
            && super::literal_relative(file)
        {
            files.push(file);
        } else {
            complete = false;
        }
    }
    (files, complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_oversized_and_ambiguous_patch_reports_require_review() {
        for report in [
            "1\t0\tsrc/file\0X",
            "1\t0\tsrc/file\x001\t0\tsrc/other",
            "1\t0\t../file\0",
            "1\t0\t/absolute\0",
            "-\t-\tbinary\0",
        ] {
            assert!(!destinations(Some(report)).1, "{report:?}");
        }
        assert!(!destinations(Some(&"1\t0\tfile\0".repeat(MAX_FILES + 1))).1);
    }
}
