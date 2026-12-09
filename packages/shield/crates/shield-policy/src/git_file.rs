//! Linked worktree Git files: a `.git` file whose `gitdir:` line names a
//! worktree's administrative folder in another repository. The folder's
//! `gitdir` back-link must name the same file, so a forged file names nothing.

use std::{
    fs,
    path::{Path, PathBuf},
};

/// The most bytes read from a Git file or a worktree link file.
const MAX_LINK: u64 = 16 * 1024;
/// The most bytes read from a Git configuration file.
const MAX_CONFIG: u64 = 1024 * 1024;

/// The text of the regular file at the canonical `path`, at most `limit`
/// bytes, when `accept` approves its metadata. A path through a link, a FIFO
/// or a device is not read.
pub(crate) fn read(
    path: &Path,
    limit: u64,
    accept: impl FnOnce(&fs::Metadata) -> bool,
) -> Option<String> {
    use std::io::Read;
    if path.canonicalize().ok()? != path {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(
            nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits(),
        );
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit || !accept(&metadata) {
        return None;
    }
    let mut contents = String::new();
    file.take(limit + 1).read_to_string(&mut contents).ok()?;
    (contents.len() as u64 <= limit).then_some(contents)
}

/// The canonical path one line of a Git link file names from `base`: the
/// whole file is the path and trailing line endings.
pub(crate) fn resolve(base: &Path, text: &str) -> Option<PathBuf> {
    let path = text.trim_end_matches(['\r', '\n']);
    (!path.is_empty() && !path.contains(['\r', '\n'])).then_some(())?;
    base.join(path).canonicalize().ok()
}

/// The administrative folder the canonical Git file `gitfile` names, when it
/// holds exactly `gitdir: <path>` and the folder's `gitdir` back-link names
/// `gitfile` again. A relative path resolves from `from`, the folder of the
/// path Git was given: when that path is a link to `gitfile`, Git resolves
/// from the link's folder, not the target's, so resolving from the target
/// would check a different administrative folder than Git uses. `accept`
/// applies extra metadata checks to both files.
pub(crate) fn admin_folder(
    gitfile: &Path,
    from: &Path,
    accept: impl Fn(&fs::Metadata) -> bool,
) -> Option<PathBuf> {
    let text = read(gitfile, MAX_LINK, &accept)?;
    let admin = resolve(from, text.strip_prefix("gitdir: ")?)?;
    if !admin.is_dir() {
        return None;
    }
    let backlink = read(&admin.join("gitdir"), MAX_LINK, accept)?;
    (resolve(&admin, &backlink)? == gitfile).then_some(admin)
}

/// A Git file selected by a path, resolved to the worktree it belongs to.
pub(crate) struct Linked {
    /// The canonical Git file.
    pub(crate) gitfile: PathBuf,
    /// The administrative folder it names, whose back-link names `gitfile`.
    pub(crate) admin: PathBuf,
}

impl Linked {
    /// The Git file the absolute `path` names, after following links, when it
    /// is a regular file whose administrative folder links back to it. Pass
    /// the path as submitted, not canonicalized: its folder decides how Git
    /// resolves a relative `gitdir:`.
    pub(crate) fn resolve(path: &Path) -> Option<Self> {
        let gitfile = path.canonicalize().ok()?;
        let admin = admin_folder(&gitfile, path.parent()?, |_| true)?;
        Some(Self { gitfile, admin })
    }

    /// The work trees Shield accepts for this worktree when `--git-dir` names
    /// its Git file and no `--work-tree` is given: each
    /// [`configured_work_trees`] value. With none, Git uses the current
    /// folder; Shield then also requires the folder holding the Git file, the
    /// worktree the back-link names, so this returns that folder.
    pub(crate) fn work_trees(&self) -> Option<Vec<PathBuf>> {
        let trees = configured_work_trees(&self.admin)?;
        if trees.is_empty() {
            return Some(vec![self.gitfile.parent()?.to_path_buf()]);
        }
        Some(trees)
    }
}

/// Every `core.worktree` the Git folder `git_dir` sets in its
/// `config.worktree` or its common folder's `config`, resolved from
/// `git_dir`; empty when neither sets one. `None` when a link or
/// configuration file cannot be read or uses a form this reader does not
/// follow, such as an include.
pub(crate) fn configured_work_trees(git_dir: &Path) -> Option<Vec<PathBuf>> {
    let common = match optional(&git_dir.join("commondir"), MAX_LINK)? {
        Some(text) => resolve(git_dir, &text)?,
        None => git_dir.to_path_buf(),
    };
    let mut values = Vec::new();
    for file in [git_dir.join("config.worktree"), common.join("config")] {
        if let Some(text) = optional(&file, MAX_CONFIG)? {
            values.extend(core_worktree(&text)?);
        }
    }
    values
        .iter()
        .map(|value| git_dir.join(value).canonicalize().ok())
        .collect()
}

/// The text of a file that may be absent: `Some(None)` when it is absent,
/// `None` when it exists but cannot be read within `limit`.
#[expect(
    clippy::option_option,
    reason = "absent and unreadable differ: an absent link file names nothing, an unreadable one refuses"
)]
pub(crate) fn optional(path: &Path, limit: u64) -> Option<Option<String>> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
        Ok(_) => read(&path.canonicalize().ok()?, limit, |_| true).map(Some),
    }
}

/// Every `core.worktree` value in a Git configuration file, or `None` when the
/// file uses a form that could set one this reader would miss: an include,
/// quoting, escapes, a comment or a continuation in a `core` value, or a
/// header it cannot read.
fn core_worktree(text: &str) -> Option<Vec<String>> {
    let mut core = false;
    let mut values = Vec::new();
    // Git skips a leading UTF-8 byte order mark. Keeping it would hide the
    // first `[core]` header and a `worktree` under it.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for line in text.lines() {
        let mut line = line.trim();
        if line.ends_with('\\') {
            return None;
        }
        if let Some(header) = line.strip_prefix('[') {
            let (name, rest) = header.split_once(']')?;
            let name = name.trim();
            let section = name.split(|c: char| c.is_whitespace() || c == '.').next()?;
            if section.eq_ignore_ascii_case("include") || section.eq_ignore_ascii_case("includeif")
            {
                return None;
            }
            // Only the bare `[core]` section holds `core.worktree`.
            core = name.eq_ignore_ascii_case("core");
            line = rest.trim();
        }
        if !core || line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let (key, value) = line.split_once('=').unwrap_or((line, ""));
        if !key.trim().eq_ignore_ascii_case("worktree") {
            continue;
        }
        let value = value.trim();
        if value.is_empty() || value.contains(['"', '\\', '#', ';']) {
            return None;
        }
        values.push(value.to_owned());
    }
    Some(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_worktree_reads_only_plain_core_values() {
        let read = core_worktree;
        assert_eq!(
            read("[core]\n\tbare = false\n\tworktree = ../../acme\n[gate]\n\tworktree = x\n"),
            Some(vec!["../../acme".to_owned()])
        );
        assert_eq!(
            read("[CORE] Worktree=/srv/acme\n"),
            Some(vec!["/srv/acme".into()])
        );
        assert_eq!(
            read("\u{feff}[core]\n\tworktree = /srv/acme\n"),
            Some(vec!["/srv/acme".into()])
        );
        assert_eq!(read("[core \"sub\"]\n\tworktree = x\n"), Some(vec![]));
        assert_eq!(read("[remote \"origin\"]\n\turl = a#b\n"), Some(vec![]));
        for text in [
            "[include]\n\tpath = other\n",
            "[includeIf \"gitdir:/srv\"]\n\tpath = other\n",
            "[core]\n\tworktree = \"/srv/acme\"\n",
            "[core]\n\tworktree = /srv/acme # comment\n",
            "[core]\n\tworktree\n",
            "[alias]\n\tx = a \\\n[core]\n",
            "[core\n",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
    }

    #[test]
    fn a_git_file_resolves_only_through_a_matching_back_link() {
        let temp = assert_fs::TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let admin = base.join("main/.git/worktrees/feature");
        fs::create_dir_all(&admin).unwrap();
        let checkout = base.join("feature");
        fs::create_dir_all(&checkout).unwrap();
        let gitfile = checkout.join(".git");
        fs::write(&gitfile, "gitdir: ../main/.git/worktrees/feature\n").unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        // No back-link, then one naming another file.
        assert!(Linked::resolve(&gitfile).is_none());
        fs::write(
            admin.join("gitdir"),
            format!("{}\n", base.join("other/.git").display()),
        )
        .unwrap();
        assert!(Linked::resolve(&gitfile).is_none());
        fs::write(admin.join("gitdir"), format!("{}\n", gitfile.display())).unwrap();
        let linked = Linked::resolve(&gitfile).unwrap();
        assert_eq!(linked.admin, admin);
        assert_eq!(
            linked.work_trees().unwrap(),
            std::slice::from_ref(&checkout)
        );
        // A configured work tree replaces the Git file's folder.
        fs::write(
            admin.join("config.worktree"),
            "[core]\n\tworktree = ../../../..\n",
        )
        .unwrap();
        assert_eq!(linked.work_trees().unwrap(), std::slice::from_ref(&base));
        fs::write(base.join("main/.git/config"), "[include]\n\tpath = x\n").unwrap();
        assert!(linked.work_trees().is_none());
        // Extra text is not a Git file.
        fs::write(&gitfile, "gitdir: ../main/.git/worktrees/feature\nmore\n").unwrap();
        assert!(Linked::resolve(&gitfile).is_none());
    }
}
