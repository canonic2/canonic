//! Pin immutable Git inputs for an agent. The caller selects the repository,
//! executable, process restrictions, templates and byte limits.
pub mod files;

use std::io::{self, ErrorKind};

/// Execute a read-only Git argument vector in one approved repository.
/// Use a direct child, disable lazy fetching, restrict Git helpers, limit time
/// and stop reading at the supplied byte budget. Return `Ok(None)` only
/// for a quiet revision lookup that reports absence (exit 1).
pub type ReadGit<'a> = dyn FnMut(&[&str], usize) -> io::Result<Option<Vec<u8>>> + 'a;

/// Two commit identities and the original target.
/// Treat repository names and contents as private.
#[derive(Clone, Eq, PartialEq)]
pub struct Review {
    target: String,
    remote: Option<String>,
    base: String,
    head: String,
}

/// Raw evidence for a host-selected writer. Contents are untrusted.
pub struct Context {
    /// Commit IDs and subjects, newest first, each field NUL-terminated.
    pub commits: Vec<u8>,
    /// Changed paths, NUL-terminated. Renames are represented as delete/add.
    pub paths: Vec<u8>,
    /// Patch relative to the merge base. No external diff or text conversion.
    pub patch: Vec<u8>,
    /// First approved regular template in the target commit, if present.
    pub template: Option<Template>,
}

/// One approved path and its contents in the pinned base.
pub struct Template {
    pub path: String,
    pub bytes: Vec<u8>,
}

pub(super) fn valid_oid(id: &str) -> bool {
    matches!(id.len(), 40 | 64)
        && id.bytes().all(|b| b.is_ascii_hexdigit())
        && !id.bytes().all(|b| b == b'0')
}

pub(super) fn revision(git: &mut ReadGit<'_>, name: &str) -> io::Result<Option<String>> {
    let query = format!("{name}^{{commit}}");
    let Some(bytes) = git(
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &query,
        ],
        66,
    )?
    else {
        return Ok(None);
    };
    if bytes.len() > 66 {
        return Err(ErrorKind::InvalidData.into());
    }
    let line = std::str::from_utf8(&bytes).map_err(|_| ErrorKind::InvalidData)?;
    let id = line.strip_suffix('\n').unwrap_or(line);
    if !valid_oid(id) {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(Some(id.to_owned()))
}

pub(super) fn check_ref(git: &mut ReadGit<'_>, name: &str) -> io::Result<()> {
    if name.len() > 4096
        || name.chars().any(char::is_control)
        || !matches!(git(&["check-ref-format", name], 1)?, Some(bytes) if bytes.is_empty())
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(())
}

impl Review {
    /// Resolve an explicit ref as supplied. For a branch, prefer its
    /// selected remote-tracking ref, then the exact local branch, then
    /// Git's short-name lookup. Pin HEAD once for every subsequent read.
    ///
    /// # Errors
    /// Rejects invalid names, missing commits, malformed replies and
    /// transport failures. Only confirmed absence advances the search.
    pub fn pin(git: &mut ReadGit<'_>, target: &str, remote: Option<&str>) -> io::Result<Self> {
        if target.starts_with('-')
            || target.is_empty()
            || target.len() > 4096
            || remote.is_some_and(|r| r.is_empty() || r.len() > 4096)
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut candidates = Vec::with_capacity(3);
        if !target.starts_with("refs/") {
            if let Some(remote) = remote {
                candidates.push(format!("refs/remotes/{remote}/{target}"));
            }
            candidates.push(format!("refs/heads/{target}"));
        }
        candidates.push(target.to_owned());
        for candidate in candidates.iter().filter(|name| name.starts_with("refs/")) {
            check_ref(git, candidate)?;
        }
        for reference in candidates {
            if let Some(base) = revision(git, &reference)? {
                let head = revision(git, "HEAD")?.ok_or(ErrorKind::NotFound)?;
                return Ok(Self {
                    target: target.into(),
                    remote: remote.map(str::to_owned),
                    base,
                    head,
                });
            }
        }
        Err(ErrorKind::NotFound.into())
    }

    /// The requested destination, independent of the local name resolution.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Immutable base and tip for binding a draft and its review.
    #[must_use]
    pub fn commits(&self) -> (&str, &str) {
        (&self.base, &self.head)
    }

    /// Check for changes before requesting approval or submitting a draft.
    /// The host still owns publication and any conditional write.
    ///
    /// # Errors
    /// Propagates the same errors as [`Self::pin`].
    pub fn current(&self, git: &mut ReadGit<'_>) -> io::Result<bool> {
        Ok(Self::pin(git, &self.target, self.remote.as_deref())? == *self)
    }

    /// Read commit summaries, names and the patch from the pinned range,
    /// plus the first existing file in a host-supplied template order.
    /// Pass up to 32 paths or an empty list to skip templates. The aggregate byte
    /// allowance includes tree metadata. No partial evidence is returned.
    ///
    /// # Errors
    /// Refuses invalid paths, non-file templates, missing objects,
    /// over-budget output, or a failed Git read.
    pub fn context(
        &self,
        git: &mut ReadGit<'_>,
        templates: &[&str],
        mut budget: usize,
    ) -> io::Result<Context> {
        if templates.len() > 32 || templates.iter().any(|path| !template_path(path)) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut read = |args: &[&str]| -> io::Result<Vec<u8>> {
            let bytes = git(args, budget)?.ok_or(ErrorKind::NotFound)?;
            budget = budget
                .checked_sub(bytes.len())
                .ok_or(ErrorKind::FileTooLarge)?;
            Ok(bytes)
        };
        let mut template = None;
        for &path in templates {
            let entry = read(&[
                "--literal-pathspecs",
                "ls-tree",
                "--full-tree",
                "-z",
                &self.base,
                "--",
                path,
            ])?;
            if entry.is_empty() {
                continue;
            }
            let id = template_blob(&entry, path)?;
            let bytes = read(&["cat-file", "blob", id])?;
            template = Some(Template {
                path: path.into(),
                bytes,
            });
            break;
        }
        let commits = read(&[
            "log",
            "-z",
            "--no-color",
            "--no-decorate",
            "--no-notes",
            "--no-show-signature",
            "--format=%H%x00%s",
            &format!("{}..{}", self.base, self.head),
            "--",
        ])?;
        let range = format!("{}...{}", self.base, self.head);
        let paths = read(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-relative",
            "--name-only",
            "-z",
            &range,
            "--",
        ])?;
        let patch = read(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-relative",
            "--no-color",
            &range,
            "--",
        ])?;
        Ok(Context {
            commits,
            paths,
            patch,
            template,
        })
    }
}

fn template_path(path: &str) -> bool {
    path.len() <= 4096
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn template_blob<'a>(entry: &'a [u8], path: &str) -> io::Result<&'a str> {
    let (header, found) = std::str::from_utf8(entry)
        .ok()
        .and_then(|s| s.strip_suffix('\0'))
        .and_then(|s| s.split_once('\t'))
        .ok_or(ErrorKind::InvalidData)?;
    let id = header
        .strip_prefix("100644 blob ")
        .or_else(|| header.strip_prefix("100755 blob "))
        .ok_or(ErrorKind::InvalidData)?;
    if found != path || !valid_oid(id) {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(id)
}
