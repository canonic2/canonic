//! Bounded, byte-preserving file statistics for a pinned review.
//! Grouping and disclosure belong to the host. No classifier affects
//! the original patch or excludes files from the review.

use super::{Context, ReadGit, Review};
use std::{
    collections::BTreeMap,
    io::{self, ErrorKind},
};

impl Context {
    /// Paths in Git order, without NUL delimiters. Preserve literal leading
    /// and trailing whitespace, tabs, newlines and non-UTF-8 bytes.
    pub fn files(&self) -> impl Iterator<Item = &[u8]> {
        self.paths
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Totals {
    pub files: u64,
    pub binary: u64,
    pub additions: u64,
    pub deletions: u64,
}

/// One raw Git path and its line counts. Binary files have no line counts.
#[derive(Clone, Copy)]
pub struct File<'a> {
    pub path: &'a [u8],
    pub lines: Option<(u64, u64)>,
}

fn invalid() -> io::Error {
    ErrorKind::InvalidData.into()
}

fn count(field: &[u8]) -> io::Result<u64> {
    if !field.iter().all(u8::is_ascii_digit) {
        return Err(invalid());
    }
    std::str::from_utf8(field)
        .map_err(|_| invalid())?
        .parse()
        .map_err(|_| invalid())
}

fn parse(record: &[u8]) -> io::Result<File<'_>> {
    let mut fields = record.splitn(3, |byte| *byte == b'\t');
    let added = fields.next().ok_or_else(invalid)?;
    let removed = fields.next().ok_or_else(invalid)?;
    let path = fields
        .next()
        .filter(|path| !path.is_empty())
        .ok_or_else(invalid)?;
    let lines = if added == b"-" && removed == b"-" {
        None
    } else {
        Some((count(added)?, count(removed)?))
    };
    Ok(File { path, lines })
}

/// Private, validated `--numstat -z` output. No decoding of file names.
pub struct Statistics(Vec<u8>);

impl Review {
    /// Read the same immutable merge-base range as [`Review::context`].
    /// Renames contribute separate additions and deletions. Honor the
    /// reader's restrictions and revalidate the review before publishing.
    ///
    /// # Errors
    /// Rejects incomplete records, excessive output or a failed read.
    pub fn statistics(&self, git: &mut ReadGit<'_>, budget: usize) -> io::Result<Statistics> {
        let data = git(
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--no-relative",
                "--numstat",
                "-z",
                &format!("{}...{}", self.base, self.head),
                "--",
            ],
            budget,
        )?
        .ok_or(ErrorKind::NotFound)?;
        if data.len() > budget {
            return Err(ErrorKind::FileTooLarge.into());
        }
        if !data.is_empty() {
            let complete = data.strip_suffix(&[0]).ok_or_else(invalid)?;
            for record in complete.split(|byte| *byte == 0) {
                parse(record)?;
            }
        }
        Ok(Statistics(data))
    }
}

impl Statistics {
    /// Iterate without allocating a second copy of each path.
    ///
    /// # Panics
    /// Only if the internal validated-record invariant is broken. The
    /// constructor checks every record and exposes no mutable bytes.
    pub fn files(&self) -> impl Iterator<Item = File<'_>> {
        self.0
            .split(|byte| *byte == 0)
            .filter(|record| !record.is_empty())
            .map(|record| {
                parse(record).expect("review statistics were validated before construction")
            })
    }

    /// Count files and changed lines with an application-supplied grouping
    /// function. Use [`t3`] to opt in to common review categories.
    ///
    /// # Errors
    /// Rejects a total that cannot be represented as a 64-bit count.
    pub fn group<K: Ord>(
        &self,
        mut classify: impl FnMut(&[u8]) -> K,
    ) -> io::Result<BTreeMap<K, Totals>> {
        let mut groups = BTreeMap::<K, Totals>::new();
        for file in self.files() {
            let total = groups.entry(classify(file.path)).or_default();
            total.files += 1;
            if let Some((added, removed)) = file.lines {
                total.additions = total.additions.checked_add(added).ok_or_else(invalid)?;
                total.deletions = total.deletions.checked_add(removed).ok_or_else(invalid)?;
            } else {
                total.binary += 1;
            }
        }
        Ok(groups)
    }
}
