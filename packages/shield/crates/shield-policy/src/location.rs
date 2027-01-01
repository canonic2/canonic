//! Request-scoped filesystem observations for explicit resource predicates.
//! Policy passes this observer explicitly; no observation authorizes execution.
use crate::policy::{
    Error,
    resolution::normalized::Input,
    rules::{VERIFIED_MAIN_CHECKOUT, patterns::Provider, selectors},
};
use serde_json::Value;
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

pub(crate) mod directory;
pub(crate) mod find;
pub mod gate;
mod git;
pub(crate) mod glob;
pub use git::{noop_editor as git_noop_editor, restore_operands as git_restore_operands};
mod inspect;
pub mod mkdir;
mod node;
mod policy_paths;
mod shell_check;
pub use policy_paths::EXCLUSION_CODES;
pub(crate) use policy_paths::{Exclusion, ScopeEvidence};
mod supabase;
mod tar;
mod targets;
pub(crate) use targets::find_launch_action;
pub use targets::rg_lists_names;
pub use targets::search_paths;
mod text;
pub(crate) use text::{
    creates_no_names as text_creates_no_names, read_sources as text_read_sources,
};
pub mod touch;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::entry as windows_entry_identity;
mod read_access;
pub use read_access::{ReadAccess, resolve_existing};
mod session_temp;
mod working_files;
mod writers;
pub use working_files::{FileChangeCause, FileSearch, StdinSource, WorkingFiles};

const MAX_EXECUTABLE_BYTES: u64 = 512 * 1024 * 1024;

/// Whether `executable` names the bare `tool` or an installation in a standard
/// system bin folder or `home_subpath` beneath the user's home directory.
fn installed_tool(executable: &str, tool: &str, home_subpath: &str) -> bool {
    executable == tool
        || ["/usr/bin/", "/usr/local/bin/", "/opt/homebrew/bin/"]
            .iter()
            .any(|prefix| {
                executable
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest == tool)
            })
        || std::env::home_dir().is_some_and(|home| Path::new(executable) == home.join(home_subpath))
}

/// Computes the BLAKE3 digest of a canonical regular executable inside `project`.
/// Never follows a redirected build path or reads more than 512 MiB.
#[must_use]
pub fn executable_blake3_digest(executable: &str, project: &Path) -> Option<blake3::Hash> {
    use std::io::Read as _;
    let path = Path::new(executable);
    let root = project.canonicalize().ok()?;
    if !path.is_absolute() || !path.starts_with(&root) || path.canonicalize().ok()? != path {
        return None;
    }
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_EXECUTABLE_BYTES {
        return None;
    }
    let mut file = fs::File::open(path).ok()?.take(MAX_EXECUTABLE_BYTES + 1);
    let mut hash = blake3::Hasher::new();
    let bytes = std::io::copy(&mut file, &mut hash).ok()?;
    (bytes == metadata.len()).then(|| hash.finalize())
}

fn hidden(path: &Path) -> bool {
    path.components().any(
        |part| matches!(part, Component::Normal(name) if name.as_encoded_bytes().starts_with(b".")),
    )
}

/// Whether a selector directory option, such as `git --git-dir`, may name
/// `path` from the working folder `base`: every folder Git reads repository
/// data from, after following links, a `commondir` and `objects/info/alternates`
/// entries, must be inside `base` and outside Shield's own files in `project`.
///
/// `path` names that folder itself, or a linked worktree's Git file. A Git file
/// passes only when it is inside `base`, its administrative folder links back
/// to it, and every work tree Git can choose for it is `base`. Its repository
/// folders may then also lie in the main checkout that `verifies(project,
/// main)` confirms holds `project` as a Hub workspace, outside that checkout's
/// Shield files and the request's protected roots in `scope`.
pub(crate) fn selector_within(
    base: &Path,
    path: &Path,
    project: &Path,
    scope: Option<&WorkingFiles>,
    verifies: &dyn Fn(&Path, &Path) -> bool,
) -> bool {
    // An earlier operation in the same request may change these files before
    // Git reads them, so their current state proves nothing.
    if scope.is_some_and(|scope| scope.filesystem_unknown) {
        return false;
    }
    let Ok(base) = base.canonicalize() else {
        return false;
    };
    let project = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    let inside = |folder: &Path| {
        folder.starts_with(&base) && !crate::layout::in_shield_files(&project, folder)
    };
    if !path.canonicalize().is_ok_and(|resolved| resolved.is_file()) {
        // Git uses a folder's configured `core.worktree` when no
        // `--work-tree` is given, so one naming another folder would let the
        // plain decision cover writes there.
        return repository_folders_within(path, inside)
            && path.canonicalize().is_ok_and(|folder| {
                crate::git_file::configured_work_trees(&folder)
                    .is_some_and(|trees| trees.iter().all(|tree| *tree == base))
            });
    }
    let Some(linked) = crate::git_file::Linked::resolve(path) else {
        return false;
    };
    if !inside(&linked.gitfile)
        || linked
            .work_trees()
            .is_none_or(|trees| trees.iter().any(|tree| *tree != base))
    {
        return false;
    }
    // Hub's record is read only when a folder lies outside the working folder.
    let main = OnceCell::new();
    repository_folders_within(&linked.admin, |folder| {
        inside(folder)
            || main
                .get_or_init(|| verified_main(&linked.admin, &project, scope, verifies))
                .as_ref()
                .is_some_and(|main: &VerifiedMain| main.holds(folder))
    })
}

/// A Hub-verified main checkout that a linked worktree's repository folders
/// may lie in, with the request's protected roots they must stay out of.
struct VerifiedMain {
    path: PathBuf,
    protected: Vec<PathBuf>,
}

impl VerifiedMain {
    /// Whether the resolved `folder` is in the checkout, outside its Shield
    /// files and the protected roots.
    fn holds(&self, folder: &Path) -> bool {
        folder.starts_with(&self.path)
            && !crate::layout::in_shield_files(&self.path, folder)
            && !self.protected.iter().any(|root| folder.starts_with(root))
    }
}

/// `path` as evidence names it: relative to `cwd` when inside it, with the
/// same separators on every platform.
fn reported(path: &Path, cwd: &Path) -> Option<String> {
    let whole = path.to_str()?;
    Some(crate::layout::inside(cwd, path).unwrap_or_else(|| whole.to_owned()))
}

/// Whether a predicate's `match` selector accepts `path` relative to one of
/// `roots` or, when given, relative to an accepted root (such as a verified
/// Hub main checkout or verified session temporary folder).
fn path_matches(
    selector: &Value,
    roots: &[ReferenceRoot],
    accepted: Option<&Path>,
    path: &Path,
    patterns: &dyn Provider,
) -> Result<bool, Error> {
    let normalized = |relative: &Path| {
        relative
            .to_str()
            .map(|relative| relative.replace(std::path::MAIN_SEPARATOR, "/"))
    };
    for root in roots {
        let Some(relative) = root.relative(path).and_then(normalized) else {
            continue;
        };
        if selectors::matches(selector, &relative, patterns)? {
            return Ok(true);
        }
        // Baseline's nonempty path selector excludes directory roots.
        // A single-file grant can satisfy it using the file's own name.
        if root.file_grant
            && let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str)
            && selectors::matches(selector, name, patterns)?
        {
            return Ok(true);
        }
    }
    match accepted.and_then(|root| path.strip_prefix(root).ok().and_then(normalized)) {
        Some(relative) => selectors::matches(selector, &relative, patterns),
        None => Ok(false),
    }
}

/// The main checkout holding the worktree administrative folder `admin` in
/// its `.git` or a Gate entry's `.gate/repos/<id>/.git`, when `verifies`
/// confirms `project` is one of its Hub workspaces. `scope` supplies the
/// request's protected roots.
fn verified_main(
    admin: &Path,
    project: &Path,
    scope: Option<&WorkingFiles>,
    verifies: &dyn Fn(&Path, &Path) -> bool,
) -> Option<VerifiedMain> {
    let worktrees = admin.parent()?;
    if worktrees.file_name()? != "worktrees" {
        return None;
    }
    let common = worktrees.parent()?;
    if common.file_name()? != ".git" {
        return None;
    }
    let plain = common.parent()?;
    let gate = plain
        .parent()
        .filter(|repos| repos.file_name().is_some_and(|name| name == "repos"))
        .and_then(Path::parent)
        .filter(|gate| gate.file_name().is_some_and(|name| name == ".gate"))
        .and_then(Path::parent);
    [Some(plain), gate]
        .into_iter()
        .flatten()
        .find(|main| *main != project && verifies(project, main))
        .map(|main| VerifiedMain {
            path: main.to_path_buf(),
            protected: protected_roots(scope),
        })
}

/// Whether the folder `path` and every folder Git reads repository data from
/// through it are existing folders that `allowed` accepts after following
/// links. Git reads objects and refs through `commondir` and alternates as well
/// as through the named folder, so checking the folder alone would let
/// `--git-dir` select repository data elsewhere.
/// Whether `dir` has a valid Git `HEAD` and concrete object/ref storage
/// (either directly or through `commondir`).
fn valid_git_repository(dir: &Path) -> bool {
    let head = dir.join("HEAD");
    if !fs::metadata(&head).is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 4096) {
        return false;
    }
    let Ok(raw) = fs::read_to_string(&head) else {
        return false;
    };
    let line = raw.trim_end_matches(['\r', '\n']);
    let valid_head = line
        .strip_prefix("ref: ")
        .is_some_and(|reference| !reference.is_empty() && !reference.chars().any(char::is_control))
        || matches!(line.len(), 40 | 64) && line.bytes().all(|b| b.is_ascii_hexdigit());
    if !valid_head {
        return false;
    }
    let has_storage =
        |folder: &Path| folder.join("objects").is_dir() && folder.join("refs").is_dir();
    if has_storage(dir) {
        return true;
    }
    matches!(
        crate::git_file::optional(&dir.join("commondir"), MAX_LINK_BYTES),
        Some(Some(text)) if crate::git_file::resolve(dir, &text).is_some_and(|common| has_storage(&common))
    )
}

fn repository_folders_within(path: &Path, mut allowed: impl FnMut(&Path) -> bool) -> bool {
    /// Folders one check follows, bounding `commondir` and alternates chains.
    const MAX_FOLDERS: usize = 16;
    let mut pending = vec![RepositoryFolder::Git(path.to_path_buf())];
    let mut followed = 0;
    while let Some(folder) = pending.pop() {
        followed += 1;
        let (RepositoryFolder::Git(path) | RepositoryFolder::Objects(path)) = &folder;
        // Check each folder before reading its link files, so nothing outside
        // the accepted folders is read.
        if followed > MAX_FOLDERS
            || !path
                .canonicalize()
                .is_ok_and(|resolved| resolved.is_dir() && allowed(&resolved))
        {
            return false;
        }
        match folder {
            RepositoryFolder::Git(folder) => {
                let objects = folder.join("objects");
                if objects.symlink_metadata().is_ok() {
                    pending.push(RepositoryFolder::Objects(objects));
                }
                // Git reads `commondir` as one path, trimming only trailing
                // line endings, so an embedded newline is part of the name.
                match crate::git_file::optional(&folder.join("commondir"), MAX_LINK_BYTES) {
                    Some(None) => {}
                    Some(Some(text)) => {
                        let Some(common) = crate::git_file::resolve(&folder, &text) else {
                            return false;
                        };
                        pending.push(RepositoryFolder::Git(common));
                    }
                    None => return false,
                }
            }
            RepositoryFolder::Objects(objects) => {
                let Some(alternates) = alternates(&objects.join("info/alternates")) else {
                    return false;
                };
                pending.extend(
                    alternates
                        .iter()
                        .map(|line| RepositoryFolder::Objects(objects.join(line))),
                );
            }
        }
    }
    true
}

/// A folder Git reads repository data from: a Git folder, whose `commondir`
/// names another one, or an object folder, whose `info/alternates` lists more.
enum RepositoryFolder {
    Git(PathBuf),
    Objects(PathBuf),
}

/// The most bytes read from a `commondir` or `info/alternates` file.
const MAX_LINK_BYTES: u64 = 64 * 1024;

/// The entries of an `objects/info/alternates` file, relative to the folder
/// holding it: none when it is absent. `None` when it cannot be read within
/// the bound, through a regular file, or holds a quoted entry. Git keeps an
/// unquoted line exactly, spaces and carriage returns included, and decodes a
/// line starting with `"`. Trimming or keeping the quotes would check a
/// different folder than Git reads.
fn alternates(file: &Path) -> Option<Vec<String>> {
    let text = crate::git_file::optional(file, MAX_LINK_BYTES)?.unwrap_or_default();
    let mut entries = Vec::new();
    for line in text.split('\n') {
        if line.starts_with('"') {
            return None;
        }
        if !line.is_empty() && !line.starts_with('#') {
            entries.push(line.to_owned());
        }
    }
    Some(entries)
}

/// The approved root a command outside the project works in, which
/// project-scoped predicates treat as part of the command's project.
///
/// `None` when `cwd` is inside the project, or not inside an existing write
/// root from `paths.write` or a Hub workspace checkout that `managed` verifies
/// for the project. Read roots, request-scoped temporary roots and unverified
/// folders never qualify. A root that holds the project, lies inside it, or
/// overlaps Shield's own files or a request-protected root grants no command
/// location. Of nested roots holding `cwd`, the innermost is used.
///
/// `managed` is read only when `cwd` is outside the project; pass a request's
/// cell to share its Hub registry read.
#[must_use]
pub fn command_root(
    project: &Path,
    cwd: &Path,
    paths: &crate::configuration::AccessPaths,
    scope: Option<&WorkingFiles>,
    managed: &OnceCell<crate::hub_workspace::ManagedRoots>,
) -> Option<PathBuf> {
    let roots = CommandRoots::new(project, paths, scope, managed)?;
    let cwd = cwd.canonicalize().ok().filter(|cwd| cwd.is_dir())?;
    roots.holding(&cwd)
}

/// The roots that qualify as command locations, resolved once so several
/// folders can be checked against them.
pub struct CommandRoots<'a> {
    project: PathBuf,
    protected: Vec<PathBuf>,
    roots: Vec<PathBuf>,
    managed: &'a OnceCell<crate::hub_workspace::ManagedRoots>,
}

impl<'a> CommandRoots<'a> {
    #[must_use]
    pub fn new(
        project: &Path,
        paths: &crate::configuration::AccessPaths,
        scope: Option<&WorkingFiles>,
        managed: &'a OnceCell<crate::hub_workspace::ManagedRoots>,
    ) -> Option<Self> {
        let project = project.canonicalize().ok()?;
        let mut roots = Self {
            project,
            protected: protected_roots(scope),
            roots: Vec::new(),
            managed,
        };
        roots.roots = paths
            .write
            .iter()
            // Resolve like `Observer::reference`: the relative `.` names the
            // project, which is never a command location. Canonicalizing it
            // alone would resolve against Shield's own working folder.
            .filter_map(|root| roots.project.join(root).canonicalize().ok())
            .filter(|root| root.is_dir() && roots.qualifies(root))
            .collect();
        Some(roots)
    }

    /// A resolved root separate from the project and from protected roots.
    fn qualifies(&self, root: &Path) -> bool {
        !self.project.starts_with(root)
            && !root.starts_with(&self.project)
            // Shield's explicit policy files are among the protected roots.
            && !self
                .protected
                .iter()
                .any(|path| path.starts_with(root) || root.starts_with(path))
    }

    /// The innermost qualifying root holding the resolved `folder`, which is
    /// outside the project.
    #[must_use]
    pub fn holding(&self, folder: &Path) -> Option<PathBuf> {
        if folder.starts_with(&self.project) {
            return None;
        }
        // Hub's record is optional: without a readable, valid one, or off
        // Unix, it lists no checkout. Only verified checkouts holding
        // `folder` are listed, and only from this project's record, so a
        // cell initialized for another project lends it nothing.
        let managed = self
            .managed
            .get_or_init(|| crate::hub_workspace::ManagedRoots::new(&self.project))
            .holding(&self.project, folder)
            .filter(|root| self.qualifies(root));
        self.roots
            .iter()
            .map(PathBuf::as_path)
            .chain(managed)
            .filter(|root| folder.starts_with(root))
            .max_by_key(|root| root.components().count())
            .map(Path::to_path_buf)
    }
}

/// Request-protected roots and Shield's policy files, resolved where they exist.
fn protected_roots(scope: Option<&WorkingFiles>) -> Vec<PathBuf> {
    scope
        .into_iter()
        .flat_map(|scope| &scope.protected)
        .chain(&crate::layout::explicit_policy_files())
        .map(|path| path.canonicalize().unwrap_or_else(|_| path.clone()))
        .collect()
}

/// Compare protected entry names using the native filename interpretation.
#[must_use]
pub fn native_name(left: &std::ffi::OsStr, right: &std::ffi::OsStr) -> bool {
    #[cfg(windows)]
    {
        let (Some(left), Some(right)) = (left.to_str(), right.to_str()) else {
            return left == right;
        };
        // An alternate stream still belongs to the protected base file. Win32
        // also accepts case aliases and trailing dots/spaces in ordinary paths.
        let base = |text: &str| {
            text.split(':')
                .next()
                .unwrap_or(text)
                .trim_end_matches(['.', ' '])
                .to_uppercase()
        };
        base(left) == base(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

/// Compare containment using native filename aliases, without filesystem I/O.
#[must_use]
pub fn native_path_within(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut parts = path.components();
        root.components().all(|root_part| {
            parts
                .next()
                .is_some_and(|part| native_name(part.as_os_str(), root_part.as_os_str()))
        })
    }
    #[cfg(not(windows))]
    {
        path.starts_with(root)
    }
}

/// Collapse lexical components alongside separate physical path observations.
#[must_use]
pub fn lexical_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            _ => normalized.push(part.as_os_str()),
        }
    }
    normalized
}

/// The single source file read by a supported Node syntax check.
#[must_use]
pub fn node_check_file<'a>(executable: &str, arguments: &[&'a str]) -> Option<&'a str> {
    node::check_file(executable, arguments)
}

/// The single script file read by a supported POSIX/Bash/Zsh `-n` syntax check.
#[must_use]
pub fn shell_check_file<'a>(executable: &str, arguments: &[&'a str]) -> Option<&'a str> {
    shell_check::check_file(executable, arguments)
}

/// As [`shell_check_file`], requiring a slashless filename to exist in `cwd`
/// under stable filesystem observations so the shell cannot search `PATH`.
#[must_use]
pub fn shell_check_file_in_cwd<'a>(
    executable: &str,
    arguments: &[&'a str],
    cwd: &Path,
    stable: bool,
) -> Option<&'a str> {
    shell_check::check_file_in_cwd(executable, arguments, cwd, stable)
}

pub(crate) use shell_check::{is_shell_name, script_file as shell_script_file, stdin_path};

/// Whether the submitted fixed text-filter syntax has only read effects.
/// Every file a modeled text filter names, with whether it writes it, such as
/// sed's in-place inputs and the files its script writes or reads.
#[must_use]
pub fn text_files(executable: &str, arguments: &[&str]) -> Option<Vec<(bool, String)>> {
    text::files(
        executable,
        &arguments
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>(),
    )
}

/// Whether a configuration or credentials file that the client loads by
/// default exists in the home folder. Any entry counts, including a dangling link.
pub(crate) fn http_client_config(
    home: &Path,
    client: crate::http_client::Client,
    netrc: bool,
) -> bool {
    let names: &[&str] = match client {
        crate::http_client::Client::Curl => &[".curlrc", ".config/.curlrc", ".config/curlrc"],
        // A command named wget can also be GNU Wget2.
        crate::http_client::Client::Wget => &[".wgetrc", ".config/wget/wget2rc", ".wget2rc"],
    };
    names
        .iter()
        .chain(netrc.then_some(&".netrc"))
        .any(|name| fs::symlink_metadata(home.join(name)).is_ok())
}

#[must_use]
pub fn text_read_only(executable: &str, arguments: &[&str]) -> bool {
    text::read_only(
        executable,
        &arguments
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>(),
    )
}

/// Whether a command that only reads, lists, searches, checks or prints leaves
/// every file in place, so later commands see the files that exist now. `None`
/// arguments are unknown.
pub(crate) fn inspects_only(executable: &str, arguments: Option<&[String]>) -> bool {
    targets::inspects_only(executable, arguments)
}

pub(crate) use targets::{UnknownPattern, grep_unknown_patterns, system_leaf};

/// Source paths of modeled operations that can both read and write files.
#[must_use]
pub fn mixed_read_paths(executable: &str, arguments: &[&str], cwd: &Path) -> Vec<(PathBuf, bool)> {
    let owned: Vec<_> = arguments.iter().map(|arg| (*arg).to_owned()).collect();
    let targets = text::collect(executable, &owned, cwd, false, false, false).or_else(|| {
        let leaf = Path::new(executable).file_name()?.to_str()?;
        matches!(leaf, "cp" | "ln")
            .then(|| targets::argv(executable, &owned, cwd, false, false, false))
    });
    let mut paths: Vec<_> = targets
        .into_iter()
        .flat_map(|targets| targets.items)
        .filter(|target| target.action == "read")
        .map(|target| (target.path, target.recursive))
        .collect();
    if let Some(run) = shell_check::script_file(executable, arguments) {
        paths.push((cwd.join(run.file), false));
    }
    paths
}

#[cfg(any(unix, windows))]
type EntryIdentity = Result<Option<(u64, u64)>, ()>;

/// Rooted POSIX/MSYS paths and drive-relative Windows paths need a shell's
/// mount/drive context. Do not turn them into a different native file.
fn native_operand(path: &Path) -> bool {
    !cfg!(windows)
        || path.is_absolute()
        || (!path.has_root()
            && !matches!(
                path.components().next(),
                Some(std::path::Component::Prefix(_))
            ))
}

fn join_operand(cwd: &Path, value: impl AsRef<Path>, complete: &mut bool) -> PathBuf {
    let path = value.as_ref();
    *complete &= native_operand(path);
    cwd.join(path)
}

#[derive(Clone)]
struct Target {
    action: &'static str,
    role: &'static str,
    path: PathBuf,
    recursive: bool,
    descendants: Descendants,
    follow: bool,
}

/// The program a request starts, or the marker file above it. `follow` resolves
/// a link in the final name.
fn executable_target(path: PathBuf, follow: bool) -> Target {
    Target {
        action: "read",
        role: "executable",
        path,
        recursive: false,
        descendants: Descendants::All,
        follow,
    }
}

enum PathCheckFailure {
    Unavailable(&'static str),
    Mismatch(&'static str),
}

impl PathCheckFailure {
    fn code(self) -> &'static str {
        match self {
            Self::Unavailable(_) => "evidence_unavailable",
            Self::Mismatch(code) => code,
        }
    }
}
/// Which descendants of a recursive target its operation can reach.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Descendants {
    /// Every path below the target, including paths created later.
    All,
    /// Only descendants without a hidden name component.
    Visible,
    /// Only entries that exist now, as in a walk that lists without creating.
    Present,
}
/// Whether a `find` invocation is a modeled metadata-only listing.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum FindAccess {
    #[default]
    Other,
    Listing,
}

#[derive(Default)]
struct Targets {
    items: Vec<Target>,
    complete: bool,
    /// A complete model's operation reads its standard input and no file
    /// besides `items`, so no file target is missing when `items` is empty.
    reads_input: bool,
    /// A fixed stream transformer proves the complete read/write footprint,
    /// including the absence of either action when it uses a standard stream.
    exhaustive_actions: bool,
    /// Cached `find` listing classification, reused across target checks
    /// without reparsing its arguments for each path.
    find_access: FindAccess,
    /// Failed search observations, bounded by operands and without raw OS errors.
    unavailable: Vec<(PathBuf, &'static str)>,
    /// The first option or test that left the model incomplete, when known.
    unmodeled: Option<String>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ReferenceRoot {
    path: PathBuf,
    file_grant: bool,
}

impl From<PathBuf> for ReferenceRoot {
    fn from(path: PathBuf) -> Self {
        Self {
            path,
            file_grant: false,
        }
    }
}

impl ReferenceRoot {
    fn relative<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        if self.file_grant && self.path != path {
            return None;
        }
        path.strip_prefix(&self.path).ok()
    }
}

fn outside_evidence(
    target: &Target,
    path: &Path,
    relation: &str,
    reference: &Value,
    roots: &[ReferenceRoot],
    predicate: &Value,
) -> Value {
    use crate::agent_message::{LOCATION_PATH_BYTES, LOCATION_ROOT_BYTES, display_location_path};
    let root = reference["root"].as_str().unwrap_or_default();
    let roots = (roots.len() <= 2)
        .then(|| {
            roots
                .iter()
                .map(|root| display_location_path(root.path.to_str()?, LOCATION_ROOT_BYTES))
                .collect::<Option<Vec<_>>>()
        })
        .flatten();
    // Added folder access cannot establish a relative selector or the absence
    // of excluded paths under the new root.
    let access = if predicate.get("match").is_some()
        || predicate["exclude"]
            .as_array()
            .is_some_and(|paths| !paths.is_empty())
    {
        None
    } else {
        match (relation, root, reference["path"].as_str().unwrap_or(".")) {
            ("within", "read", ".") if target.action == "read" => Some("read"),
            ("within", "write", ".") if target.action != "read" => Some("write"),
            _ => None,
        }
    };
    serde_json::json!({
        "path":path.to_str().and_then(|path| display_location_path(path, LOCATION_PATH_BYTES)),
        "relation":relation,"root":root,"roots":roots,"folder_access":access
    })
}

pub struct Observer {
    input: Input,
    project: PathBuf,
    cwd: PathBuf,
    launch_cwd: Option<PathBuf>,
    submitted_argv: Option<(String, Vec<String>)>,
    executable: Option<PathBuf>,
    access_paths: crate::configuration::AccessPaths,
    explicit_access: bool,
    working_files: Option<WorkingFiles>,
    command_root: OnceCell<Option<PathBuf>>,
    managed_roots: OnceCell<crate::hub_workspace::ManagedRoots>,
    gate_mcp: bool,
    verified_gate_main: OnceCell<bool>,
    cache: RefCell<BTreeMap<(PathBuf, bool), Option<PathBuf>>>,
    directories: RefCell<BTreeMap<PathBuf, Option<bool>>>,
    #[cfg(any(unix, windows))]
    entries: RefCell<BTreeMap<PathBuf, EntryIdentity>>,
    targets: OnceCell<Targets>,
    fast_import_writes: RefCell<Vec<PathBuf>>,
    executable_blake3: OnceCell<Option<blake3::Hash>>,
    location_evidence: RefCell<Option<Value>>,
    output_overlap: Cell<bool>,
    observations: Cell<usize>,
    unverified: Cell<bool>,
}
impl Observer {
    #[must_use]
    pub fn readable_roots(
        project: &Path,
        cwd: &Path,
        paths: &crate::configuration::AccessPaths,
    ) -> Option<Vec<PathBuf>> {
        Self::approved_roots(project, cwd, paths, true)
    }

    #[must_use]
    pub fn approved_roots(
        project: &Path,
        cwd: &Path,
        paths: &crate::configuration::AccessPaths,
        read: bool,
    ) -> Option<Vec<PathBuf>> {
        let input = Input::File {
            action: "read".into(),
            sources: vec![],
            destination: None,
            recursive: false,
            original_input: serde_json::json!({}),
        };
        let roots = Self::new(&input, project.to_str()?, cwd.to_str()?, None)
            .with_access_paths(paths)
            .reference(
                &serde_json::json!({"root":if read { "read" } else { "write" }}),
                true,
                false,
                None,
            )?;
        Some(roots.into_iter().map(|root| root.path).collect())
    }

    pub(crate) fn new(input: &Input, project: &str, cwd: &str, executable: Option<&str>) -> Self {
        Self {
            input: input.clone(),
            project: project.into(),
            cwd: cwd.into(),
            launch_cwd: None,
            submitted_argv: None,
            executable: executable.map(PathBuf::from),
            access_paths: crate::configuration::AccessPaths::default(),
            explicit_access: false,
            working_files: None,
            command_root: OnceCell::new(),
            managed_roots: OnceCell::new(),
            gate_mcp: false,
            verified_gate_main: OnceCell::new(),
            cache: RefCell::new(BTreeMap::new()),
            directories: RefCell::new(BTreeMap::new()),
            #[cfg(any(unix, windows))]
            entries: RefCell::new(BTreeMap::new()),
            targets: OnceCell::new(),
            fast_import_writes: RefCell::new(Vec::new()),
            executable_blake3: OnceCell::new(),
            location_evidence: RefCell::default(),
            output_overlap: Cell::new(false),
            observations: Cell::new(0),
            unverified: Cell::new(false),
        }
    }
    pub(crate) fn with_access_paths(mut self, paths: &crate::configuration::AccessPaths) -> Self {
        self.access_paths = paths.clone();
        self
    }

    pub(crate) fn with_explicit_access(mut self, explicit: bool) -> Self {
        self.explicit_access = explicit;
        self
    }

    pub(crate) fn with_working_files(mut self, scope: Option<&WorkingFiles>) -> Self {
        self.working_files = scope.cloned();
        self
    }

    pub(crate) fn with_gate_mcp(mut self, matched: bool) -> Self {
        self.gate_mcp = matched;
        self
    }

    pub(crate) fn with_submitted_request(
        mut self,
        submitted: Option<&crate::policy::Request>,
    ) -> Self {
        if let Some(request) = submitted {
            self.launch_cwd = Some(PathBuf::from(&request.cwd));
            self.submitted_argv = Some((request.executable.clone(), request.arguments.clone()));
        }
        self
    }

    /// The project, then the approved write root or verified Hub workspace
    /// checkout a command works in, if any. File, web and MCP requests keep
    /// the project alone: their decisions must not depend on the folder a
    /// shell last changed to.
    fn project_roots(&self) -> impl Iterator<Item = &Path> {
        let root = self.command_root.get_or_init(|| {
            if !matches!(self.input, Input::Argv { .. }) {
                return None;
            }
            command_root(
                &self.project,
                &self.cwd,
                &self.access_paths,
                self.working_files.as_ref(),
                &self.managed_roots,
            )
        });
        std::iter::once(self.project.as_path()).chain(root.as_deref())
    }

    fn observed(&self, path: &Path, follow: bool) -> Option<PathBuf> {
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        };
        let key = (path.clone(), follow);
        if let Some(value) = self.cache.borrow().get(&key) {
            return value.clone();
        }
        let value = resolve(&path, follow, &mut 0, &self.observations);
        if value.is_none() {
            self.unverified.set(true);
        }
        self.cache.borrow_mut().insert(key, value.clone());
        value
    }
    fn reference(
        &self,
        reference: &Value,
        follow: bool,
        include_missing: bool,
        target: Option<&Path>,
    ) -> Option<Vec<ReferenceRoot>> {
        let suffix = reference["path"].as_str().unwrap_or(".");
        let mut paths = match reference["root"].as_str()? {
            "absolute" => vec![PathBuf::from(reference["path"].as_str()?).into()],
            // Both the project and the write root the command works in, so
            // `within` covers that root and exclusions keep the project's own.
            "project" => {
                let mut roots = Vec::new();
                for (index, root) in self.project_roots().enumerate() {
                    let path = root.join(suffix);
                    // Agents can create links in a write root. A reference
                    // that leaves it would carry a project rule to folders
                    // outside both approved locations, so it is unknown, as
                    // for request-scoped roots below.
                    if index > 0 && !self.observed(&path, follow)?.starts_with(root) {
                        self.unverified.set(true);
                        return None;
                    }
                    roots.push(path.into());
                }
                roots
            }
            "read" | "write" => {
                let read = reference["root"] == "read";
                // Every policy contract includes the project, verified Hub
                // worktrees and the agent's working files; `access_paths`
                // adds to them, and exclusions still take precedence.
                let mut roots = vec![self.project.join(suffix).into()];
                let managed = self
                    .managed_roots
                    .get_or_init(|| crate::hub_workspace::ManagedRoots::new(&self.project));
                for root in managed.paths(target) {
                    let path = self.observed(&root.join(suffix), follow)?;
                    if !path.starts_with(root) {
                        self.unverified.set(true);
                        return None;
                    }
                    roots.push(path.into());
                }
                if let Some(scope) = &self.working_files {
                    for root in scope.roots(read) {
                        let creatable = scope.creatable_roots().any(|r| r == root);
                        roots.push(self.working_root(root, suffix, follow, creatable)?);
                    }
                }
                let additional = self
                    .access_paths
                    .write
                    .iter()
                    .chain(self.access_paths.read.iter().filter(|_| read));
                for path in additional {
                    // Missing roots grant no containment, but their exclusions
                    // still protect future entries reached through another root.
                    // Other observation failures keep the whole union unknown.
                    let base = self.observed(&self.project.join(path), true)?;
                    match self.present(&base) {
                        Ok(false) if include_missing => roots.push(base.join(suffix).into()),
                        Ok(false) => {}
                        Ok(true) => {
                            if self.directory(&base)? {
                                roots.push(base.join(suffix).into());
                            } else if Path::new(suffix) == Path::new(".") {
                                // An explicit file grant contributes the file itself,
                                // never fictional children such as file/.git.
                                roots.push(ReferenceRoot {
                                    path: base,
                                    file_grant: true,
                                });
                            }
                        }
                        _ => {
                            self.unverified.set(true);
                            return None;
                        }
                    }
                }
                roots
            }
            "session_temp" => self.verified_session_temp_roots(suffix, follow)?,
            _ => return None,
        };
        // Verify all configured roots before testing their union. An existing
        // root that cannot be observed cannot prove the complement or silently
        // weaken an exclusion.
        for path in &mut paths {
            path.path = self.observed(&path.path, follow)?;
        }
        paths.sort();
        paths.dedup();
        Some(paths)
    }
    fn directory(&self, path: &Path) -> Option<bool> {
        if let Some(directory) = self.directories.borrow().get(path) {
            return *directory;
        }
        self.observations
            .set(self.observations.get().saturating_add(1));
        let directory = (self.observations.get() <= 8192)
            .then(|| fs::metadata(path).ok().map(|metadata| metadata.is_dir()))
            .flatten();
        if directory.is_none() {
            self.unverified.set(true);
        }
        self.directories.borrow_mut().insert(path.into(), directory);
        directory
    }
    pub(crate) fn executable(&self, reference: &Value) -> Option<&'static str> {
        let path = self.executable.clone().or_else(|| match &self.input {
            Input::Argv { executable, .. } if executable.contains(std::path::MAIN_SEPARATOR) => {
                self.observed(Path::new(executable), true)
            }
            _ => None,
        });
        let Some(path) = path else {
            self.unverified.set(true);
            return Some("evidence_unavailable");
        };
        let Some(expected) = self.reference(reference, true, false, Some(&path)) else {
            return Some("evidence_unavailable");
        };
        if !fs::metadata(&path).is_ok_and(|m| m.is_file()) {
            self.unverified.set(true);
            return Some("evidence_unavailable");
        }
        (!expected.iter().any(|root| root.path == path)).then_some("predicate_mismatch")
    }

    fn executable_location(
        &self,
        predicate: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        let unavailable = Ok(Some("evidence_unavailable"));
        let Input::Argv { executable, .. } = &self.input else {
            return unavailable;
        };
        let raw = Path::new(executable);
        if !executable.contains(std::path::is_separator) || !native_operand(raw) {
            return Ok(Some("executable_not_explicit"));
        }
        if self.filesystem_unknown() {
            return unavailable;
        }
        let absolute = self.launch_cwd.as_deref().unwrap_or(&self.cwd).join(raw);
        let Some((path, metadata)) = self.existing_entry(&absolute) else {
            return unavailable;
        };
        if !metadata.is_file() {
            return Ok(Some("executable_not_regular"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                return Ok(Some("executable_not_executable"));
            }
        }
        if !cfg!(unix) {
            return unavailable;
        }
        let policy = &predicate["path"];
        let protected = self.protected_exclusions(true);
        let (path, follow) = if predicate["resolve"] == "folder" {
            let Some(entry) = self.observed(&absolute, false) else {
                return unavailable;
            };
            // The entry may link to a program elsewhere, as a virtual
            // environment's interpreter does, but neither may be excluded. The
            // location check below leaves links unresolved, including those
            // `exclude` names, so it can't decide this.
            for path in [&path, &entry] {
                if let Some(code) = self.executable_exclusion(path, policy, &protected) {
                    return Ok(Some(code));
                }
            }
            (entry, false)
        } else {
            (path, true)
        };
        if let Some(code) =
            self.executable_entry_location(path.clone(), follow, policy, &protected, patterns)?
        {
            return Ok(Some(code));
        }
        let Some(marker) = predicate.get("marker") else {
            return Ok(None);
        };
        let levels = marker["levels_above"].as_u64().ok_or(Error::Syntax)?;
        let levels = usize::try_from(levels).map_err(|_| Error::Syntax)?;
        let Some(ancestor) = path.ancestors().nth(levels) else {
            return Ok(Some("marker_outside"));
        };
        let file = marker["file"].as_str().ok_or(Error::Syntax)?;
        let Some((marker_path, metadata)) = self.existing_entry(&ancestor.join(file)) else {
            return unavailable;
        };
        if !metadata.is_file() {
            return Ok(Some("marker_not_regular"));
        }
        let mut marker_policy = policy.clone();
        marker_policy
            .as_object_mut()
            .ok_or(Error::Syntax)?
            .remove("match");
        self.executable_entry_location(marker_path, true, &marker_policy, &protected, patterns)
    }

    fn existing_entry(&self, path: &Path) -> Option<(PathBuf, fs::Metadata)> {
        self.observations
            .set(self.observations.get().saturating_add(2));
        if !path.is_absolute() || self.observations.get() > 8192 {
            return None;
        }
        let path = path.canonicalize().ok()?;
        let metadata = fs::metadata(&path).ok()?;
        Some((path, metadata))
    }

    fn protected_exclusions(&self, include_git: bool) -> Vec<PathBuf> {
        let project_files = self.project_roots().flat_map(|root| {
            [
                Some(crate::layout::SHIELD),
                Some(crate::layout::GROUPED_BUNDLE),
                include_git.then_some(".git"),
            ]
            .into_iter()
            .flatten()
            .map(move |name| root.join(name))
        });
        let request_files = self.working_files.iter().flat_map(|scope| &scope.protected);
        project_files
            .chain(request_files.cloned())
            .chain(crate::layout::explicit_policy_files())
            .collect()
    }

    fn is_protected_entry(&self, path: &Path, exclusions: &[PathBuf]) -> Option<&'static str> {
        for excluded in exclusions {
            match self.held_by(path, excluded, false) {
                Ok(true) => return Some("location_excluded"),
                Ok(false) => {}
                Err(()) => return Some("evidence_unavailable"),
            }
        }
        None
    }

    fn walk_repository_folders(
        start: &Path,
        mut check: impl FnMut(&Path) -> Result<Option<&'static str>, Error>,
    ) -> Result<Option<&'static str>, Error> {
        // The first failure: a mismatch code or an error, which ends the walk.
        let mut failure = None;
        let within = repository_folders_within(start, |folder| match check(folder) {
            Ok(None) => true,
            outcome => {
                failure = Some(outcome);
                false
            }
        });
        match failure {
            Some(outcome) => outcome,
            None if within => Ok(None),
            None => Ok(Some("evidence_unavailable")),
        }
    }

    fn resolve_git_repository_entry(
        &self,
        submitted: &Path,
        check_folder: &impl Fn(&Path) -> Result<Option<&'static str>, Error>,
    ) -> Result<Result<PathBuf, &'static str>, Error> {
        let Some(resolved) = self.observed(submitted, true) else {
            return Ok(Err("evidence_unavailable"));
        };
        if fs::metadata(&resolved).is_ok_and(|metadata| metadata.is_file()) {
            let Some(linked) = crate::git_file::Linked::resolve(submitted) else {
                return Ok(Err("evidence_unavailable"));
            };
            if let Some(code) = check_folder(&linked.gitfile)? {
                return Ok(Err(code));
            }
            if !valid_git_repository(&linked.admin) {
                return Ok(Err("evidence_unavailable"));
            }
            Ok(Ok(linked.admin))
        } else if valid_git_repository(&resolved) {
            Ok(Ok(resolved))
        } else {
            Ok(Err("evidence_unavailable"))
        }
    }

    fn executable_entry_location(
        &self,
        path: PathBuf,
        follow: bool,
        predicate: &Value,
        protected: &[PathBuf],
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        if let Some(code) = self.is_protected_entry(&path, protected) {
            return Ok(Some(code));
        }
        self.path(predicate, &executable_target(path, follow), patterns)
    }

    /// Why the protected paths or the predicate's `exclude` list refuse `path`,
    /// wherever it is.
    fn executable_exclusion(
        &self,
        path: &Path,
        predicate: &Value,
        protected: &[PathBuf],
    ) -> Option<&'static str> {
        self.is_protected_entry(path, protected).or_else(|| {
            self.check_path_exclusions(path, &executable_target(path.into(), true), predicate)
                .map(PathCheckFailure::code)
        })
    }
    pub(crate) fn cwd(
        &self,
        predicate: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        let Some(path) = self.observed(&self.cwd, true) else {
            return Ok(Some("evidence_unavailable"));
        };
        // A folder that does not exist is checked where it would be created: the
        // command runs there only once something has made it.
        if !path.is_dir() && self.present(&path) != Ok(false) {
            self.unverified.set(true);
            return Ok(Some("evidence_unavailable"));
        }
        self.path(
            predicate,
            &Target {
                action: "read",
                role: "cwd",
                path,
                recursive: false,
                descendants: Descendants::All,
                follow: true,
            },
            patterns,
        )
    }
    fn path(
        &self,
        predicate: &Value,
        target: &Target,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Ok(self
            .check_path(predicate, target, patterns, None, false)?
            .map(PathCheckFailure::code))
    }

    fn check_path(
        &self,
        predicate: &Value,
        target: &Target,
        patterns: &dyn Provider,
        git_dir_main: Option<&VerifiedMain>,
        accept_session_temp: bool,
    ) -> Result<Option<PathCheckFailure>, Error> {
        use PathCheckFailure::{Mismatch, Unavailable};
        let Some(path) = self.observed(&target.path, target.follow) else {
            return Ok(Some(Unavailable("target_unresolved")));
        };
        let (kind, reference) = ["exact", "within", "outside", "reaches"]
            .iter()
            .find_map(|key| predicate.get(*key).map(|v| (*key, v)))
            .ok_or(Error::Syntax)?;
        let Some(roots) = self.reference(
            reference,
            !matches!(kind, "exact" | "reaches") || target.follow,
            kind == "reaches",
            Some(&path),
        ) else {
            return Ok(Some(Unavailable("roots_unverified")));
        };
        let direct_inside = roots.iter().any(|root| root.relative(&path).is_some());
        // Admission allows `accept: verified_session_temp` only on a bare
        // `within: {root: project}` predicate.
        let session_root = if accept_session_temp && !direct_inside {
            match self.accepted_session_root(&path) {
                Ok(root) => root,
                Err(()) => return Ok(Some(Unavailable("roots_unverified"))),
            }
        } else {
            None
        };
        let in_session_temp = session_root.is_some()
            || direct_inside && reference["root"] == "session_temp" && kind != "reaches";
        let excluded = in_session_temp
            && match self.session_temp_protected(&path, target.recursive) {
                Ok(excluded) => excluded,
                Err(()) => return Ok(Some(Unavailable("exclusion_identity_unverified"))),
            };
        let inside = !excluded && (direct_inside || session_root.is_some())
            || (target.role == "gate-mcp-project"
                && matches!(kind, "within" | "outside")
                && reference["root"] == "read"
                && reference["path"].as_str().unwrap_or(".") == "."
                && *self.verified_gate_main.get_or_init(|| {
                    crate::hub_workspace::ManagedRoots::verifies_gate_main(&self.project, &path)
                }))
            || git_dir_main.is_some_and(|main| {
                matches!(kind, "within" | "outside")
                    && matches!(reference["root"].as_str(), Some("read" | "project"))
                    && reference["path"].as_str().unwrap_or(".") == "."
                    && main.holds(&path)
            });
        let matched = match kind {
            "exact" => !excluded && roots.iter().any(|root| root.path == path),
            "within" => inside,
            "outside" => !inside,
            "reaches" => {
                inside
                    || roots.iter().any(|root| {
                        target.recursive && root.path.starts_with(&path)
                            || self.same_entry(&path, &root.path) == Ok(true)
                    })
            }
            _ => false,
        };
        if !matched {
            if excluded && matches!(kind, "within" | "exact") {
                return Ok(Some(Mismatch("location_excluded")));
            }
            if let Some(evidence) = self.location_evidence.borrow_mut().as_mut() {
                *evidence = outside_evidence(target, &path, kind, reference, &roots, predicate);
            }
            return Ok(Some(Mismatch("location_outside")));
        }
        if let Some(failure) = self.check_path_exclusions(&path, target, predicate) {
            return Ok(Some(failure));
        }
        if let Some(selector) = predicate.get("match") {
            // A repository folder accepted only through the verified main
            // checkout matches relative to that checkout, as it would from a
            // root. A folder an ordinary root holds keeps that root's match.
            let extra = git_dir_main
                .filter(|main| kind == "within" && main.holds(&path) && !direct_inside)
                .map(|main| main.path.as_path())
                .or(session_root.as_deref());
            if !path_matches(selector, &roots, extra, &path, patterns)? {
                return Ok(Some(Mismatch("predicate_mismatch")));
            }
        }
        Ok(None)
    }

    fn check_path_exclusions(
        &self,
        path: &Path,
        target: &Target,
        predicate: &Value,
    ) -> Option<PathCheckFailure> {
        use PathCheckFailure::{Mismatch, Unavailable};
        for reference in predicate["exclude"].as_array().into_iter().flatten() {
            let Some(exclusions) = self.reference(reference, target.follow, true, Some(path))
            else {
                return Some(Unavailable("exclusions_unverified"));
            };
            for ReferenceRoot { path: excluded, .. } in exclusions {
                let reached = target.recursive
                    && excluded.starts_with(path)
                    && match target.descendants {
                        Descendants::All => true,
                        Descendants::Visible => !excluded.strip_prefix(path).is_ok_and(|relative| {
                            relative.components().any(|part| matches!(part, Component::Normal(name) if name.as_encoded_bytes().starts_with(b".")))
                        }),
                        // Only what exists now counts, also when an earlier
                        // operation in the request could create an excluded path:
                        // the walk reads no file through a link it meets, and an
                        // operation bringing in outside content is decided on its own.
                        Descendants::Present => match self.present(&excluded) {
                            Ok(present) => present,
                            Err(()) => return Some(Unavailable("exclusions_unverified")),
                        },
                    };
                if path.starts_with(&excluded) || reached {
                    return Some(Mismatch("location_excluded"));
                }
                match self.same_entry(path, &excluded) {
                    Ok(true) => return Some(Mismatch("location_excluded")),
                    Err(()) => return Some(Unavailable("exclusion_identity_unverified")),
                    Ok(false) => {}
                }
            }
        }
        None
    }
    fn present(&self, path: &Path) -> Result<bool, ()> {
        #[cfg(any(unix, windows))]
        {
            Ok(self.entry(path)?.is_some())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(())
        }
    }
    fn same_entry(&self, a: &Path, b: &Path) -> Result<bool, ()> {
        #[cfg(any(unix, windows))]
        {
            let (a, b) = (self.entry(a)?, self.entry(b)?);
            Ok(a.is_some() && a == b)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (a, b);
            Ok(false)
        }
    }
    #[cfg(any(unix, windows))]
    fn entry(&self, path: &Path) -> EntryIdentity {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if let Some(identity) = self.entries.borrow().get(path) {
            return *identity;
        }
        self.observations
            .set(self.observations.get().saturating_add(1));
        let identity = if self.observations.get() > 8192 {
            Err(())
        } else {
            #[cfg(unix)]
            let observed =
                fs::symlink_metadata(path).map(|metadata| (metadata.dev(), metadata.ino()));
            #[cfg(windows)]
            let observed = windows::entry(path);
            match observed {
                Ok(identity) => Ok(Some(identity)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(_) => Err(()),
            }
        };
        if identity.is_err() {
            self.unverified.set(true);
        }
        self.entries
            .borrow_mut()
            .insert(path.to_path_buf(), identity);
        identity
    }
    pub(crate) fn predicate(
        &self,
        key: &str,
        predicate: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        let targets = self.targets.get_or_init(|| self.collect());
        if !targets.complete || (targets.items.is_empty() && !targets.reads_input) {
            self.unverified.set(true);
        }
        if key == "targets" {
            let predicates: Vec<_> = predicate
                .as_array()
                .map_or_else(|| vec![predicate], |v| v.iter().collect());
            for item in predicates {
                let action = item["action"].as_str().ok_or(Error::Syntax)?;
                // Every file such a request reads is within any bound.
                if targets.complete
                    && ((targets.reads_input && targets.items.is_empty())
                        || (targets.exhaustive_actions
                            && !targets.items.iter().any(|t| t.action == action)))
                    && item.get("all").is_some()
                {
                    continue;
                }
                if let Some(failure) = self.quantified(
                    item,
                    targets.items.iter().filter(|t| t.action == action),
                    targets.complete,
                    patterns,
                )? {
                    return Ok(Some(failure));
                }
            }
            Ok(None)
        } else if key == "sources" {
            self.quantified(
                predicate,
                targets.items.iter().filter(|t| t.role == "source"),
                targets.complete,
                patterns,
            )
        } else {
            let destinations: Vec<_> = targets
                .items
                .iter()
                .filter(|t| t.role == "destination" || t.role == "replacement")
                .collect();
            if !targets.complete || destinations.is_empty() {
                return Ok(Some("evidence_unavailable"));
            }
            for destination in destinations {
                if let Some(failure) = self.path(predicate, destination, patterns)? {
                    return Ok(Some(failure));
                }
            }
            Ok(None)
        }
    }
    fn quantified<'a>(
        &self,
        predicate: &Value,
        items: impl Iterator<Item = &'a Target>,
        complete: bool,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        let all = predicate.get("all").is_some();
        let selector = predicate
            .get(if all { "all" } else { "any" })
            .ok_or(Error::Syntax)?;
        let items: Vec<_> = items.collect();
        if items.is_empty() {
            return Ok(Some("evidence_unavailable"));
        }
        let mut unknown = !complete;
        let mut failure = None;
        for item in items {
            match self.path(selector, item, patterns)? {
                None if !all => return Ok(None),
                Some("evidence_unavailable") => unknown = true,
                Some(code) => failure = Some(code),
                _ => {}
            }
        }
        if all && failure.is_some() {
            return Ok(failure);
        }
        if unknown {
            return Ok(Some("evidence_unavailable"));
        }
        Ok(if all {
            None
        } else {
            Some("predicate_mismatch")
        })
    }
    /// An earlier or concurrent shell operation may have changed the tree.
    fn filesystem_unknown(&self) -> bool {
        self.working_files
            .as_ref()
            .is_some_and(|scope| scope.filesystem_unknown)
    }

    /// Canonical destinations of literal output redirections when every file
    /// change in scope is accounted for by them.
    fn known_written_files(&self) -> Option<&[PathBuf]> {
        self.working_files
            .as_ref()
            .filter(|scope| scope.filesystem_unknown)
            .and_then(|scope| scope.written_files.as_deref())
    }

    /// Whether an already canonicalized existing regular file `input` is
    /// provably disjoint from every literal output destination in `written`.
    fn disjoint_from_written(&self, input: &Path, written: &[PathBuf]) -> bool {
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (input, written);
            return false;
        }
        #[cfg(any(unix, windows))]
        {
            written
                .iter()
                .all(|path| path != input && self.same_entry(input, path) == Ok(false))
        }
    }

    /// Whether a relative operand missing here exists in another folder the
    /// command may run in, so the uncertain folder explains the absence.
    fn in_other_folder(&self, path: &Path) -> bool {
        let Input::Argv { arguments, .. } = &self.input else {
            return false;
        };
        let Ok(relative) = path.strip_prefix(&self.cwd) else {
            return false;
        };
        // An option can carry the path in the same word, as in `--file=/path`.
        let absolute = path.to_str().is_none_or(|path| {
            arguments.iter().any(|argument| {
                argument == path || argument.starts_with('-') && argument.ends_with(path)
            })
        });
        // This only explains a decision, so it spends none of its observations.
        !absolute
            && self.working_files.as_ref().is_some_and(|scope| {
                scope
                    .other_folders
                    .iter()
                    .any(|folder| folder.join(relative).exists())
            })
    }

    fn collect(&self) -> Targets {
        let alone = self
            .working_files
            .as_ref()
            .is_some_and(|scope| scope.sole_operation);
        let stable = !self.filesystem_unknown();
        let absences_hold = self
            .working_files
            .as_ref()
            .is_none_or(|scope| !scope.repeated && (stable || scope.absences_hold));
        let piped = self.piped();
        crate::location::gate::targets(&self.input, &self.project, &self.cwd)
            .or_else(|| supabase::migration_new(self, stable))
            .or_else(|| {
                piped
                    .then(|| targets::piped_rg(&self.input, &self.cwd, stable))
                    .flatten()
            })
            .unwrap_or_else(|| {
                targets::collect(&self.input, &self.cwd, alone, stable, absences_hold)
            })
    }

    fn piped(&self) -> bool {
        self.working_files
            .as_ref()
            .is_some_and(|scope| scope.stdin.is_pipe())
    }

    pub(crate) fn ensure_budget(&self) -> Result<(), Error> {
        if self.observations.get() > 8192 {
            Err(Error::Limit)
        } else {
            Ok(())
        }
    }
    pub(crate) fn complete(&self) -> bool {
        !self.unverified.get()
    }

    pub(crate) fn coverage(&self, predicates: &[&Value]) -> bool {
        let targets = self.targets.get_or_init(|| self.collect());
        targets.complete
            && (targets.reads_input || !targets.items.is_empty())
            && targets.items.iter().all(|item| {
                predicates.iter().any(|p| {
                    let selected = &p["targets"];
                    std::iter::once(selected)
                        .chain(selected.as_array().into_iter().flatten())
                        .any(|t| t["action"] == item.action && t.get("all").is_some())
                })
            })
    }
}

impl crate::policy::rules::resources::Resources for Observer {
    fn begin_location_check(&self) {
        self.location_evidence.replace(Some(Value::Null));
        self.output_overlap.set(false);
    }

    fn finish_location_check(&self) -> Option<Value> {
        self.location_evidence
            .take()
            .filter(|value| !value.is_null())
    }

    fn field_path(
        &self,
        pointer: Option<&str>,
        path: &str,
        selection: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        let predicate = &selection["path"];
        let recursive = selection["recursive"] == true;
        let explicit = Path::new(path);
        // A pack opts a rule in with `accept: verified_main_checkout`. Shield
        // keeps accepting `rebase` and fast-forward-only `merge` until the
        // published Gate pack declares the opt-in for them.
        if self.gate_mcp
            && pointer == Some("/project")
            && !recursive
            && explicit.is_absolute()
            && (selection["accept"] == VERIFIED_MAIN_CHECKOUT
                || matches!(&self.input, Input::Mcp { tool, arguments, .. }
                    if tool == "rebase" || tool == "merge" && arguments["ff_only"] == true))
            && self.observed(explicit, true).as_deref() == Some(explicit)
        {
            // The reverse relationship applies only to this explicit directory
            // field. Keep the ordinary scope predicate and its exclusions.
            return self.path(
                predicate,
                &Target {
                    action: "read",
                    role: "gate-mcp-project",
                    path: explicit.to_owned(),
                    recursive: false,
                    descendants: Descendants::All,
                    follow: true,
                },
                patterns,
            );
        }
        if selection["relative_to"] == "project" && !explicit.is_absolute() {
            if path.is_empty() || path == "-" || path.contains('\0') {
                return Ok(Some("evidence_unavailable"));
            }
            let path = self.project.join(path);
            let Some(path) = path.to_str() else {
                return Ok(Some("evidence_unavailable"));
            };
            let options = crate::policy::rules::resources::ArgumentPathOptions {
                recursive,
                ..Default::default()
            };
            return self.argument_path(path, predicate, options, patterns);
        }
        self.argument_path(
            path,
            predicate,
            crate::policy::rules::resources::ArgumentPathOptions {
                recursive,
                ..Default::default()
            },
            patterns,
        )
    }
    fn predicate_evidence(&self, key: &str) -> Option<Value> {
        if key == "argument_paths" {
            return self
                .output_overlap
                .get()
                .then(|| serde_json::json!({"output_overlap": true}));
        }
        if !matches!(key, "targets" | "sources") {
            return None;
        }
        let targets = self.targets.get_or_init(|| self.collect());
        // ENOENT alone cannot distinguish an absent operand from a dangling
        // ancestor link. A verified absence is a checked target unless the
        // model refused it because another shell operation may create the
        // path; skip it otherwise so it cannot hide a later error.
        let resource = targets.unavailable.iter().find_map(|(path, code)| {
            let code = match *code {
                "not_found" | "edit_input_absent" if self.observed(path, true).is_none() => {
                    "unresolved"
                }
                "not_found" if !targets.complete && self.filesystem_unknown() => {
                    if self.in_other_folder(path) {
                        "folder_uncertain"
                    } else {
                        "absence_unverified"
                    }
                }
                "not_found" => return None,
                code => code,
            };
            Some((path, code))
        });
        if let Some((path, code)) = resource {
            let path = reported(path, &self.cwd)?;
            let mut item = serde_json::Map::new();
            item.insert("path".into(), path.into());
            item.insert("code".into(), code.into());
            if code == "absence_unverified"
                && let Some(cause) = self
                    .working_files
                    .as_ref()
                    .and_then(|scope| scope.file_change_cause.as_ref())
            {
                match cause {
                    FileChangeCause::EarlierCommand(_) => {
                        if let Some(program) = cause.program() {
                            item.insert("blocker_kind".into(), "earlier_command".into());
                            item.insert("blocker".into(), program.into());
                        }
                    }
                    FileChangeCause::PipelineStage(_) => {
                        if let Some(program) = cause.program() {
                            item.insert("blocker_kind".into(), "pipeline_stage".into());
                            item.insert("blocker".into(), program.into());
                        }
                    }
                    FileChangeCause::OutputRedirection => {
                        item.insert("blocker_kind".into(), "output_redirection".into());
                    }
                    FileChangeCause::Unknown => {}
                }
            }
            let evidence = serde_json::json!({"resource": Value::Object(item)});
            return crate::json::fits(&evidence, 1024).then_some(evidence);
        }
        if targets.complete {
            return None;
        }
        // No operand explains the gap: name the word the model does not cover
        // and the stage's piped input instead.
        let mut evidence = serde_json::Map::new();
        if let Some(word) = &targets.unmodeled {
            evidence.insert("unmodeled".into(), word.as_str().into());
        }
        if self.piped() {
            evidence.insert("stdin".into(), "pipe".into());
        }
        (!evidence.is_empty()).then_some(Value::Object(evidence))
    }

    fn unavailable_file_evidence(
        &self,
        key: &str,
        predicate: &Value,
        patterns: &dyn Provider,
    ) -> Option<Value> {
        let targets = self.targets.get_or_init(|| self.collect());
        if !targets.complete {
            return None;
        }
        // The original predicate already observed these paths. Reuse its
        // request-local observations to identify which check failed.
        let unavailable = |selector: &Value, target: &Target| match self
            .check_path(selector, target, patterns, None, false)
            .ok()?
        {
            Some(PathCheckFailure::Unavailable(code)) => Some(code),
            _ => None,
        };
        let quantified = |item: &Value, target: &Target| {
            unavailable(item.get("all").or_else(|| item.get("any"))?, target)
        };
        let (target, code) = targets.items.iter().find_map(|target| {
            let code = match key {
                "targets" => predicate
                    .as_array()
                    .map_or_else(|| std::slice::from_ref(predicate), Vec::as_slice)
                    .iter()
                    .filter(|item| item["action"] == target.action)
                    .find_map(|item| quantified(item, target)),
                "sources" if target.role == "source" => quantified(predicate, target),
                "destination" if target.role == "destination" || target.role == "replacement" => {
                    unavailable(predicate, target)
                }
                _ => None,
            }?;
            Some((target, code))
        })?;
        let path = reported(&target.path, &self.cwd)?;
        let evidence = serde_json::json!({"resource":{"kind":"file","path":path,"code":code}});
        crate::json::fits(&evidence, 1024).then_some(evidence)
    }

    fn argument_path(
        &self,
        path: &str,
        predicate: &Value,
        options: crate::policy::rules::resources::ArgumentPathOptions,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        if path.is_empty() || path == "-" || path.contains('\0') {
            return Ok(Some("evidence_unavailable"));
        }
        let written = self.known_written_files();
        if options.existing_file && self.filesystem_unknown() && written.is_none() {
            return Ok(Some("evidence_unavailable"));
        }
        let Some(path) = self.observed(Path::new(path), true) else {
            return Ok(Some("evidence_unavailable"));
        };
        if options.existing_file {
            if !fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                return Ok(Some("evidence_unavailable"));
            }
            if let Some(written) = written
                && !self.disjoint_from_written(&path, written)
            {
                self.output_overlap.set(true);
                return Ok(Some("evidence_unavailable"));
            }
        }
        Ok(self
            .check_path(
                predicate,
                &Target {
                    action: "read",
                    role: "argument",
                    path,
                    recursive: options.recursive,
                    descendants: Descendants::All,
                    follow: true,
                },
                patterns,
                None,
                options.accept_session_temp,
            )?
            .map(PathCheckFailure::code))
    }
    fn git_dir_argument(
        &self,
        path: &str,
        predicate: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        // An earlier operation in the same request may change the Git file or
        // its links before Git reads them.
        if path.is_empty() || path == "-" || path.contains('\0') || self.filesystem_unknown() {
            return Ok(Some("evidence_unavailable"));
        }
        // Git resolves a relative `gitdir:` from the submitted path's folder.
        let submitted = self.cwd.join(path);
        let Some(path) = self.observed(Path::new(path), true) else {
            return Ok(Some("evidence_unavailable"));
        };
        let check = |folder: &Path, main: Option<&VerifiedMain>| {
            self.check_path(
                predicate,
                &Target {
                    action: "read",
                    role: "git-dir",
                    path: folder.to_owned(),
                    recursive: false,
                    descendants: Descendants::All,
                    follow: true,
                },
                patterns,
                main,
                false,
            )
            .map(|failure| failure.map(PathCheckFailure::code))
        };
        let (start, main) = if fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
            let Some(linked) = crate::git_file::Linked::resolve(&submitted) else {
                return Ok(Some("evidence_unavailable"));
            };
            if let Some(code) = check(&linked.gitfile, None)? {
                return Ok(Some(code));
            }
            let project = self
                .project
                .canonicalize()
                .unwrap_or_else(|_| self.project.clone());
            let main = verified_main(
                &linked.admin,
                &project,
                self.working_files.as_ref(),
                &crate::hub_workspace::ManagedRoots::verifies_workspace,
            );
            (linked.admin, main)
        } else {
            (path, None)
        };
        Self::walk_repository_folders(&start, |folder| check(folder, main.as_ref()))
    }
    fn submitted_argv(&self) -> Option<(&str, &[String])> {
        self.submitted_argv
            .as_ref()
            .map(|(executable, arguments)| (executable.as_str(), arguments.as_slice()))
    }
    fn git_fast_import_destination(
        &self,
        dirs: &[&str],
        git_dir: Option<&str>,
        predicate: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        if self.filesystem_unknown() {
            return Ok(Some("evidence_unavailable"));
        }
        let exclusions = self.protected_exclusions(false);
        let check_folder = |folder: &Path| -> Result<Option<&'static str>, Error> {
            self.fast_import_writes.borrow_mut().push(folder.to_owned());
            let parts: Vec<_> = folder.components().map(Component::as_os_str).collect();
            let in_bundle = parts.iter().enumerate().any(|(index, part)| {
                native_name(part, std::ffi::OsStr::new(crate::layout::SHIELD))
                    || index > 0
                        && native_name(part, std::ffi::OsStr::new("shield"))
                        && native_name(parts[index - 1], std::ffi::OsStr::new(".config"))
            });
            if in_bundle {
                return Ok(Some("location_excluded"));
            }
            if let Some(code) = self.is_protected_entry(folder, &exclusions) {
                return Ok(Some(code));
            }
            self.path(
                predicate,
                &Target {
                    action: "write",
                    role: "destination",
                    path: folder.to_owned(),
                    recursive: false,
                    descendants: Descendants::All,
                    follow: true,
                },
                patterns,
            )
        };

        // Resolve chained `-C` switches from the submitted launch cwd.
        let mut base = self.launch_cwd.clone().unwrap_or_else(|| self.cwd.clone());
        for dir in dirs {
            if dir.is_empty() || dir.contains('\0') {
                return Ok(Some("evidence_unavailable"));
            }
            let Some(resolved) = self.observed(&base.join(dir), true) else {
                return Ok(Some("evidence_unavailable"));
            };
            if self.directory(&resolved) != Some(true) {
                return Ok(Some("evidence_unavailable"));
            }
            base = resolved;
        }
        let Some(base) = self.observed(&base, true) else {
            return Ok(Some("evidence_unavailable"));
        };
        if self.directory(&base) != Some(true) {
            return Ok(Some("evidence_unavailable"));
        }

        // Locate the concrete Git repository directory without walking up
        // parent directories. Check `.git` before inferring a bare layout so a
        // worktree containing tracked `HEAD` and `objects/` cannot hide `.git`.
        let repo_dir = if let Some(explicit) = git_dir {
            if explicit.is_empty() || explicit.contains('\0') {
                return Ok(Some("evidence_unavailable"));
            }
            match self.resolve_git_repository_entry(&base.join(explicit), &check_folder)? {
                Ok(dir) => dir,
                Err(code) => return Ok(Some(code)),
            }
        } else {
            if let Some(code) = check_folder(&base)? {
                return Ok(Some(code));
            }
            let dot_git = base.join(".git");
            if dot_git.symlink_metadata().is_ok() {
                match self.resolve_git_repository_entry(&dot_git, &check_folder)? {
                    Ok(dir) => dir,
                    Err(code) => return Ok(Some(code)),
                }
            } else if valid_git_repository(&base) {
                base
            } else {
                return Ok(Some("evidence_unavailable"));
            }
        };

        Self::walk_repository_folders(&repo_dir, check_folder)
    }
    fn chains_argument_directory(&self, name: &str) -> bool {
        let Input::Argv { executable, .. } = &self.input else {
            return false;
        };
        let Some(leaf) = Path::new(executable).file_name() else {
            return false;
        };
        // GNU Make applies both spellings to the same ordered list.
        (name == "-C" || name.starts_with("--di") && "--directory".starts_with(name))
            && ["make", "gmake", "make.exe", "gmake.exe", "mingw32-make.exe"]
                .iter()
                .any(|make| native_name(leaf, (*make).as_ref()))
    }
    fn command_environment_path(
        &self,
        path: &str,
        launch_cwd: &str,
        predicate: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        if path.is_empty() || path == "-" || self.filesystem_unknown() {
            return Ok(Some("evidence_unavailable"));
        }
        let absolute = Path::new(launch_cwd).join(path);
        let Some(absolute) = absolute.to_str() else {
            return Ok(Some("evidence_unavailable"));
        };
        self.argument_path(
            absolute,
            predicate,
            crate::policy::rules::resources::ArgumentPathOptions::default(),
            patterns,
        )
    }
    fn executable(&self, reference: &Value) -> Option<&'static str> {
        Self::executable(self, reference)
    }
    fn executable_location(
        &self,
        predicate: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Self::executable_location(self, predicate, patterns)
    }
    fn executable_blake3(&self, expected: &str) -> Option<&'static str> {
        if self.filesystem_unknown() {
            return Some("evidence_unavailable");
        }
        let Input::Argv { executable, .. } = &self.input else {
            return Some("evidence_unavailable");
        };
        let Ok(expected) = blake3::Hash::from_hex(expected) else {
            return Some("predicate_mismatch");
        };
        let Some(actual) = *self
            .executable_blake3
            .get_or_init(|| executable_blake3_digest(executable, &self.project))
        else {
            return Some("evidence_unavailable");
        };
        (actual != expected).then_some("predicate_mismatch")
    }
    fn project_file(
        &self,
        raw: &str,
        predicate: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        let raw = Path::new(raw);
        let absolute = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            let Some(cwd) = self.observed(&self.cwd, true) else {
                return Ok(Some("evidence_unavailable"));
            };
            cwd.join(raw)
        };
        let lexical = absolute.components().collect::<PathBuf>();
        let Some(path) = self.observed(&lexical, true) else {
            return Ok(Some("evidence_unavailable"));
        };
        let mut inside = false;
        for root in self.project_roots() {
            let Some(root) = self.observed(root, true) else {
                return Ok(Some("evidence_unavailable"));
            };
            inside |= path.starts_with(root);
        }
        if !inside || lexical != path {
            return Ok(Some("location_outside"));
        }
        if !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_file()) {
            return Ok(Some("evidence_unavailable"));
        }
        self.path(
            predicate,
            &Target {
                action: "read",
                role: "argument",
                path,
                recursive: false,
                descendants: Descendants::All,
                follow: true,
            },
            patterns,
        )
    }
    fn cwd(
        &self,
        predicate: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Self::cwd(self, predicate, patterns)
    }
    fn predicate(
        &self,
        key: &str,
        predicate: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Self::predicate(self, key, predicate, patterns)
    }
    fn coverage(&self, predicates: &[&Value]) -> bool {
        Self::coverage(self, predicates)
    }
    fn ensure_budget(&self) -> Result<(), Error> {
        Self::ensure_budget(self)
    }
}

// Follow each existing parent before processing '..'. New suffixes remain
// anchored to their last observed ancestor; failures never become lexical proof.
fn resolve(
    path: &Path,
    follow_leaf: bool,
    links: &mut usize,
    observations: &Cell<usize>,
) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let components: Vec<_> = path.components().collect();
    let mut result = PathBuf::new();
    for (index, component) in components.iter().enumerate() {
        observations.set(observations.get().saturating_add(1));
        if observations.get() > 8192 {
            return None;
        }
        match component {
            Component::Prefix(_) | Component::RootDir => result.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            Component::Normal(part) => {
                result.push(part);
                match fs::symlink_metadata(&result) {
                    Ok(metadata)
                        if metadata.file_type().is_symlink()
                            && (follow_leaf || index + 1 < components.len()) =>
                    {
                        *links += 1;
                        if *links > 40 {
                            return None;
                        }
                        let target = fs::read_link(&result).ok()?;
                        let target = if target.is_absolute() {
                            target
                        } else {
                            result.parent()?.join(target)
                        };
                        result = resolve(&target, true, links, observations)?;
                        // A dangling link is not a verified new destination.
                        fs::symlink_metadata(&result).ok()?;
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
        }
    }
    match fs::symlink_metadata(&result) {
        Ok(metadata) if !follow_leaf && metadata.file_type().is_symlink() => Some(
            fs::canonicalize(result.parent()?)
                .ok()?
                .join(result.file_name()?),
        ),
        Ok(_) => fs::canonicalize(result).ok(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut ancestor = result.as_path();
            while fs::symlink_metadata(ancestor).is_err() {
                ancestor = ancestor.parent()?;
            }
            Some(
                fs::canonicalize(ancestor)
                    .ok()?
                    .join(result.strip_prefix(ancestor).ok()?),
            )
        }
        Err(_) => None,
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    #[test]
    #[cfg(unix)]
    fn ripgrep_unresolved_links_are_not_reported_as_missing_operands() {
        use serde_json::json;
        use std::os::unix::fs::symlink;
        let root = assert_fs::TempDir::new().unwrap();
        symlink("absent", root.path().join("dangling")).unwrap();
        symlink("loop", root.path().join("loop")).unwrap();
        for operand in ["dangling", "dangling/child", "loop"] {
            for missing_first in [false, true] {
                let mut arguments = vec!["--files".into()];
                if missing_first {
                    arguments.push("missing".into());
                }
                arguments.push(operand.into());
                let input = crate::policy::resolution::normalized::Input::Argv {
                    executable: "rg".into(),
                    arguments,
                    original_input: json!({}),
                };
                let path = root.path().to_str().unwrap();
                let observer = crate::location::Observer::new(&input, path, path, None);
                let evidence = crate::policy::rules::resources::Resources::predicate_evidence(
                    &observer, "targets",
                )
                .unwrap();
                assert_eq!(
                    evidence["resource"]["code"], "unresolved",
                    "{operand}: {evidence}"
                );
                assert_eq!(evidence["resource"]["path"], operand);
            }
        }
    }

    use super::*;
    use crate::policy::rules::resources::Resources;

    fn git_input(args: &[&str]) -> Input {
        Input::Argv {
            executable: "git".into(),
            arguments: args.iter().map(|word| (*word).into()).collect(),
            original_input: serde_json::json!({}),
        }
    }

    #[test]
    fn git_output_collects_each_relative_destination_after_one_pager_option() {
        let cwd = crate::test_support::absolute("/acme/worktree");
        let cwd = Path::new(cwd.as_ref());
        for pager in ["--no-pager", "-P"] {
            let input = git_input(&[
                pager,
                "diff",
                "HEAD",
                "--output",
                "review.diff",
                "--output=details.diff",
                "--",
                "README.md",
            ]);
            let targets = targets::collect(&input, cwd, true, true, false);
            assert!(targets.complete, "{pager}");
            assert_eq!(targets.items.len(), 2, "{pager}");
            for (target, name) in targets.items.iter().zip(["review.diff", "details.diff"]) {
                assert_eq!(target.action, "write");
                assert_eq!(target.path, cwd.join(name));
            }
        }
    }

    #[test]
    fn git_output_reads_past_a_noop_editor_setting_only() {
        let cwd = crate::test_support::absolute("/acme/worktree");
        let cwd = Path::new(cwd.as_ref());
        for leading in [
            &["-c", "core.editor=true"][..],
            &["-c", "sequence.editor=:"],
            &["--no-pager", "-c", "core.editor=:"],
        ] {
            let mut args = leading.to_vec();
            args.extend(["diff", "HEAD", "--output=review.diff"]);
            let targets = targets::collect(&git_input(&args), cwd, true, true, false);
            assert!(targets.complete, "{args:?}");
            assert_eq!(targets.items.len(), 1, "{args:?}");
            assert_eq!(targets.items[0].path, cwd.join("review.diff"));
        }
        // Settings that run a program or change what Git reads, a second
        // setting, and other orders stay unverified.
        for leading in [
            &["-c", "core.editor=vim"][..],
            &["-c", "core.editor=TRUE"],
            &["-c", "core.pager=helper"],
            &["-c", "core.editor=true", "-c", "core.editor=true"],
            &["-c", "core.editor=true", "--no-pager"],
        ] {
            let mut args = leading.to_vec();
            args.extend(["diff", "HEAD", "--output=review.diff"]);
            let targets = targets::collect(&git_input(&args), cwd, true, true, false);
            assert!(!targets.complete, "{args:?}");
        }
    }

    #[test]
    fn git_output_uses_option_arity_to_distinguish_a_prefix_from_a_destination() {
        let cwd = crate::test_support::absolute("/acme/worktree");
        let cwd = Path::new(cwd.as_ref());
        for prefix in [
            &["--line-prefix", "--output=../label.diff"][..],
            &["--line-prefix=--output=../label.diff"][..],
        ] {
            let mut args = vec!["diff", "HEAD"];
            args.extend_from_slice(prefix);
            args.push("--output=review.diff");
            let targets = targets::collect(&git_input(&args), cwd, true, true, false);
            assert!(targets.complete, "{args:?}");
            assert_eq!(targets.items.len(), 1, "{args:?}");
            assert_eq!(targets.items[0].path, cwd.join("review.diff"));
        }
    }

    #[test]
    fn git_output_leaves_ambiguous_or_unstable_invocations_unverified() {
        let cwd = crate::test_support::absolute("/acme/worktree");
        let cwd = Path::new(cwd.as_ref());
        for (args, stable) in [
            (&["diff", "--output"][..], true),
            (&["diff", "--output", "--"][..], true),
            (&["diff", "--output="][..], true),
            (&["log", "--", "--output=review.diff"][..], true),
            (&["log", "--grep", "--", "--output=review.diff"][..], true),
            // Git log can consume the apparent separator in its first option pass.
            (
                &["log", "--decorate-refs", "--", "--output=review.diff"][..],
                true,
            ),
            (
                &["diff", "--output=first.diff", "--", "--output=review.diff"][..],
                true,
            ),
            (
                &["-P", "--no-pager", "diff", "--output=review.diff"][..],
                true,
            ),
            (
                &["diff", "--future-option", "--output=review.diff"][..],
                true,
            ),
            (
                &["diff", "--decorate-refs", "--output=review.diff"][..],
                true,
            ),
            (&["diff", "--output=review.diff"][..], false),
        ] {
            let targets = targets::collect(&git_input(args), cwd, true, stable, false);
            assert!(!targets.complete, "{args:?}, stable={stable}");
        }
    }

    #[test]
    fn git_diff_output_needs_one_operand_that_cannot_be_a_file() {
        let root = assert_fs::TempDir::new().unwrap();
        std::fs::write(root.join("README.md"), "acme").unwrap();
        std::fs::write(root.join("NOTES.md"), "acme").unwrap();
        let complete =
            |args: &[&str]| targets::collect(&git_input(args), &root, true, true, false).complete;
        // A revision with an existing or `:/` pathspec cannot be a direct
        // comparison: Git refuses it before reading when one file is missing.
        for args in [
            &[
                "diff",
                "HEAD~1...HEAD",
                "--output=review.diff",
                "--unified=3",
                "--",
                ":/packages/acme",
                ":/README.md",
            ][..],
            &["diff", "main", "--output=review.diff", "--", "README.md"],
            &["diff", "README.md", "main", "--output", "review.diff"],
            &["diff", "main", "feature", "--output=review.diff"],
            // The output already exists, so opening it creates nothing.
            &["diff", "README.md", "main", "--output=NOTES.md"],
        ] {
            assert!(complete(args), "{args:?}");
        }
        for args in [
            // Both operands can open as files.
            &["diff", "README.md", "NOTES.md", "--output=review.diff"][..],
            &["diff", ":/README.md", "NOTES.md", "--output=review.diff"],
            // Opening the output creates the operand Git then checks.
            &["diff", "review.diff", "README.md", "--output=review.diff"],
            &["diff", "Review.DIFF", "README.md", "--output=review.diff"],
            &[
                "diff",
                "alias/review.diff",
                "README.md",
                "--output=review.diff",
            ],
            &["diff", "README.md", "main", "--output=revi\u{0435}w.diff"],
        ] {
            assert!(!complete(args), "{args:?}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("target.diff", root.join("link.diff")).unwrap();
            assert!(!complete(&[
                "diff",
                "main",
                "README.md",
                "--output=link.diff"
            ]));
        }
    }

    #[test]
    fn git_output_requires_a_destination_for_write_evidence() {
        let cwd = crate::test_support::absolute("/acme/worktree");
        let input = git_input(&["diff", "HEAD"]);
        let observer = Observer::new(&input, &cwd, &cwd, None);
        let requirement = serde_json::json!({
            "targets": {"action": "write", "all": {"within": {"root": "write"}}}
        });
        assert!(!observer.coverage(&[&requirement]));
        assert!(observer.targets.get().unwrap().items.is_empty());
    }

    #[test]
    fn ripgrep_missing_operand_evidence_reuses_observations_and_retains_target() {
        let root = assert_fs::TempDir::new().unwrap();
        let input = Input::Argv {
            executable: "rg".into(),
            arguments: vec!["--files".into(), ".agents".into()],
            original_input: serde_json::json!({}),
        };
        let path = root.path().to_str().unwrap();
        let request = Observer::new(&input, path, path, None);
        assert!(request.predicate_evidence("targets").is_none());
        let observations = request.observations.get();
        assert!(observations > 0);
        for _ in 0..100 {
            assert!(request.predicate_evidence("sources").is_none());
        }
        assert_eq!(request.observations.get(), observations);
        let targets = request.targets.get().unwrap();
        assert!(targets.complete);
        assert_eq!(targets.items.len(), 1);
        assert_eq!(targets.items[0].path, root.path().join(".agents"));
        assert!(targets.items[0].recursive);
        assert!(request.predicate_evidence("destination").is_none());

        // A new request sees the corrected operand, without retaining the old
        // absence or turning a diagnostic observation into lasting authority.
        fs::create_dir(root.path().join(".agents")).unwrap();
        let request = Observer::new(&input, path, path, None);
        assert!(request.predicate_evidence("targets").is_none());
        assert!(request.targets.get().unwrap().complete);
    }

    fn argv(executable: &str, args: &[&str]) -> Input {
        Input::Argv {
            executable: executable.into(),
            arguments: args.iter().map(|word| (*word).into()).collect(),
            original_input: serde_json::json!({}),
        }
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn incomplete_searches_name_the_first_word_outside_the_model() {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().to_str().unwrap();
        let piped = WorkingFiles {
            stdin: StdinSource::Pipe,
            ..WorkingFiles::default()
        };
        let evidence = |input: &Input, scope: Option<&WorkingFiles>| {
            Observer::new(input, cwd, cwd, None)
                .with_working_files(scope)
                .predicate_evidence("targets")
        };
        for (executable, args, word) in [
            ("rg", &["-nL", "Acme", "."][..], "-L"),
            ("rg", &["--follow", "-z", "Acme"], "--follow"),
            ("rg", &["--pre=acme-tool", "Acme"], "--pre"),
            ("rg", &["--include=*.rs", "Acme"], "--include"),
            ("rg", &["Acme", "-"], "-"),
            ("find", &[".", "-newermt", "2026-12-13 00:00"], "-newermt"),
            ("find", &[".", "-newerct", "2026-12-13 00:00"], "-newerct"),
            ("find", &[".", "-newertm", "ref"], "-newertm"),
            ("find", &[".", "-name", "x", "-delete"], "-delete"),
            ("find", &[".", "-newer", "ref", "-delete"], "-delete"),
        ] {
            assert_eq!(
                evidence(&argv(executable, args), None),
                Some(serde_json::json!({"unmodeled":word})),
                "{executable} {args:?}"
            );
        }
        assert_eq!(evidence(&argv("rg", &["-e"]), None), None);
        assert_eq!(
            evidence(&argv("rg", &["-L", "Acme"]), Some(&piped)),
            Some(serde_json::json!({"unmodeled":"-L","stdin":"pipe"}))
        );
        assert_eq!(evidence(&argv("rg", &["Acme"]), Some(&piped)), None);
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn find_reference_file_tests_add_nonrecursive_read_targets() {
        let cwd = crate::test_support::absolute("/acme/project");
        let cwd = Path::new(cwd.as_ref());
        let targets = targets::collect(
            &argv(
                "find",
                &["src", "-newer", "ref.txt", "-newerma", "other.txt"],
            ),
            cwd,
            true,
            true,
            false,
        );
        assert!(targets.complete);
        assert!(targets.find_access == FindAccess::Listing);
        assert_eq!(
            targets
                .items
                .iter()
                .map(|t| (t.action, t.recursive, t.path.clone()))
                .collect::<Vec<_>>(),
            [
                ("read", true, cwd.join("src")),
                ("read", false, cwd.join("ref.txt")),
                ("read", false, cwd.join("other.txt")),
            ]
        );
    }

    #[test]
    fn grep_and_nl_model_missing_and_directory_operands_as_bounded_reads() {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        fs::create_dir(cwd.join("docs")).unwrap();
        fs::write(cwd.join("README.md"), "Acme").unwrap();
        let shape = |input: &Input, stable: bool| {
            let targets = targets::collect(input, &cwd, false, stable, false);
            let items = targets
                .items
                .iter()
                .map(|t| (t.path.strip_prefix(&cwd).unwrap().to_owned(), t.recursive))
                .collect::<Vec<_>>();
            (targets.complete, items)
        };
        let path = |name: &str| PathBuf::from(name);
        // grep checks a directory as the walk an ambient GREP_OPTIONS=-r would
        // make; nl opens it without reading entries.
        assert_eq!(
            shape(&argv("grep", &["-ln", "Acme", "docs", "README.md"]), true),
            (true, vec![(path("docs"), true), (path("README.md"), false)])
        );
        assert_eq!(
            shape(&argv("nl", &["-ba", "docs"]), true),
            (true, vec![(path("docs"), false)])
        );
        // A recursive search keeps a missing root's possible descendants.
        assert_eq!(
            shape(&argv("grep", &["-rln", "Acme", "docs", "missing"]), true),
            (true, vec![(path("docs"), true), (path("missing"), true)])
        );
        assert_eq!(
            shape(&argv("nl", &["-ba", "missing/file.md"]), true),
            (true, vec![(path("missing/file.md"), false)])
        );
        // An earlier shell operation may create the missing path.
        for input in [
            argv("grep", &["-n", "Acme", "README.md", "missing"]),
            argv("nl", &["-ba", "missing"]),
        ] {
            assert!(!shape(&input, false).0);
        }
        // Other filters still read a directory operand's contents differently.
        assert!(!shape(&argv("diff", &["docs", "README.md"]), true).0);
    }

    #[test]
    fn unverified_absence_names_the_operand_only_after_filesystem_changes() {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        fs::write(cwd.join("README.md"), "Acme").unwrap();
        let cwd_text = cwd.to_str().unwrap();
        let input = argv("grep", &["-n", "Acme", "README.md", "docs/missing.md"]);
        let stable = Observer::new(&input, cwd_text, cwd_text, None);
        assert!(stable.predicate_evidence("sources").is_none());
        let changed = WorkingFiles {
            filesystem_unknown: true,
            ..WorkingFiles::default()
        };
        let request =
            Observer::new(&input, cwd_text, cwd_text, None).with_working_files(Some(&changed));
        assert_eq!(
            request.predicate_evidence("sources").unwrap(),
            serde_json::json!({"resource":{"path":"docs/missing.md","code":"absence_unverified"}})
        );
        // The same operand in another folder the command may run in is the cause.
        let other = assert_fs::TempDir::new().unwrap();
        let other = other.path().canonicalize().unwrap();
        let elsewhere = WorkingFiles {
            filesystem_unknown: true,
            other_folders: vec![other.clone()],
            ..WorkingFiles::default()
        };
        let code = |input: &Input| {
            Observer::new(input, cwd_text, cwd_text, None)
                .with_working_files(Some(&elsewhere))
                .predicate_evidence("sources")
                .unwrap()["resource"]["code"]
                .clone()
        };
        assert_eq!(code(&input), "absence_unverified");
        fs::create_dir(other.join("docs")).unwrap();
        fs::write(other.join("docs/missing.md"), "Acme").unwrap();
        assert_eq!(code(&input), "folder_uncertain");
        let absolute = cwd.join("docs/missing.md");
        let absolute = absolute.to_str().unwrap();
        let attached = format!("--file={absolute}");
        for input in [
            argv("grep", &["-n", "Acme", absolute]),
            argv("rg", &[&attached, "."]),
        ] {
            assert_eq!(code(&input), "absence_unverified");
        }
        fs::create_dir(cwd.join("docs")).unwrap();
        for (input, code) in [
            (argv("nl", &["-ba", "docs"]), None),
            (argv("sort", &["docs"]), Some("directory")),
            (
                argv("sed", &["-i.bak", "s/a/b/", "missing.txt"]),
                Some("edit_input_absent"),
            ),
        ] {
            let request = Observer::new(&input, cwd_text, cwd_text, None);
            assert_eq!(
                request
                    .predicate_evidence("targets")
                    .map(|evidence| evidence["resource"]["code"].clone()),
                code.map(|code| serde_json::json!(code))
            );
        }
    }

    fn observer(root: &Path) -> Observer {
        let root_text = root.to_str().expect("UTF-8 temporary fixture path");
        Observer::new(
            &Input::File {
                action: "read".into(),
                sources: vec!["target".into()],
                destination: None,
                recursive: false,
                original_input: serde_json::json!({}),
            },
            root_text,
            root_text,
            None,
        )
    }

    #[test]
    fn repeated_alias_checks_share_observations_only_inside_one_request() {
        let root = assert_fs::TempDir::new().unwrap();
        let target = root.path().join("target");
        let excluded = root.path().join("excluded");
        fs::write(&target, "Acme").unwrap();
        fs::hard_link(&target, &excluded).unwrap();
        let request = observer(root.path());
        for _ in 0..1000 {
            assert_eq!(request.same_entry(&target, &excluded), Ok(true));
        }
        assert_eq!(request.observations.get(), 2);
        fs::remove_file(&excluded).unwrap();
        fs::write(&excluded, "Acme replacement").unwrap();
        assert_eq!(request.same_entry(&target, &excluded), Ok(true));
        assert_eq!(
            observer(root.path()).same_entry(&target, &excluded),
            Ok(false)
        );
    }

    #[test]
    fn only_a_separate_approved_write_root_becomes_a_command_location() {
        let fixture = assert_fs::TempDir::new().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        let project = parent.join("project");
        let write = parent.join("acme-registry");
        let nested = write.join("packs");
        let read = parent.join("reference");
        let other = parent.join("other");
        for folder in [&project, &nested, &read, &other] {
            fs::create_dir_all(folder).unwrap();
        }
        let text = |path: &Path| path.to_str().unwrap().to_owned();
        let paths = |write: &[&Path]| crate::configuration::AccessPaths {
            read: vec![text(&read)],
            write: write.iter().map(|path| text(path)).collect(),
            deny_read: vec![],
            deny_write: vec![],
        };
        let command_root = |project: &Path,
                            cwd: &Path,
                            paths: &crate::configuration::AccessPaths,
                            scope: Option<&WorkingFiles>| {
            super::command_root(project, cwd, paths, scope, &OnceCell::new())
        };
        let approved = paths(&[&write, &nested]);
        assert_eq!(
            command_root(&project, &write, &approved, None),
            Some(write.clone())
        );
        // The innermost root holding the folder wins.
        assert_eq!(
            command_root(&project, &nested, &approved, None),
            Some(nested.clone())
        );
        for cwd in [&project, &read, &other] {
            assert_eq!(
                command_root(&project, cwd, &approved, None),
                None,
                "{cwd:?}"
            );
        }
        // A root holding the project, or a protected folder, is no location.
        assert_eq!(
            command_root(&project, &other, &paths(&[&parent]), None),
            None
        );
        let scope = WorkingFiles {
            protected: vec![nested.clone()],
            ..Default::default()
        };
        assert_eq!(
            command_root(&project, &nested, &paths(&[&write]), Some(&scope)),
            None
        );
        // `.` names the project, never the folder Shield itself runs in.
        let shield_cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert!(!shield_cwd.starts_with(&project));
        let dot = crate::configuration::AccessPaths {
            write: vec![".".into()],
            ..Default::default()
        };
        assert_eq!(command_root(&project, &shield_cwd, &dot, None), None);
    }

    #[cfg(unix)]
    mod git_dir;
    mod session_temp;

    /// A pattern provider for predicates that use no text selectors.
    struct NoPatterns;

    impl Provider for NoPatterns {
        fn matches(&self, _: &str, _: &str) -> Result<bool, Error> {
            Ok(false)
        }
        fn work(&self, _: &str, _: &str) -> Result<usize, Error> {
            Ok(0)
        }
    }

    #[cfg(unix)]
    #[test]
    fn reaches_distinguishes_a_symlink_entry_from_its_referent() {
        let temp = assert_fs::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::write(root.join("record.txt"), "example").unwrap();
        fs::write(root.join("replacement.txt"), "updated").unwrap();
        std::os::unix::fs::symlink("record.txt", root.join("record-link")).unwrap();
        let root = root.to_str().unwrap();
        let predicate = |action: &str, path: &str| serde_json::json!({"action": action, "any": {"reaches": {"root": "project", "path": path}}});
        let remove = Input::Argv {
            executable: "rm".into(),
            arguments: vec!["record-link".into()],
            original_input: serde_json::json!({}),
        };
        let remove = Observer::new(&remove, root, root, None);
        assert_eq!(
            remove
                .predicate("targets", &predicate("remove", "record-link"), &NoPatterns)
                .unwrap(),
            None
        );
        assert!(
            remove
                .predicate("targets", &predicate("remove", "record.txt"), &NoPatterns)
                .unwrap()
                .is_some()
        );
        let edit = Input::Argv {
            executable: "cp".into(),
            arguments: vec!["replacement.txt".into(), "record-link".into()],
            original_input: serde_json::json!({}),
        };
        let edit = Observer::new(&edit, root, root, None);
        assert_eq!(
            edit.predicate("targets", &predicate("write", "record.txt"), &NoPatterns)
                .unwrap(),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn find_with_an_action_is_not_classified_as_a_metadata_listing() {
        let temp = assert_fs::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("record.txt"), "example").unwrap();
        let root = root.to_str().unwrap();
        let paths = crate::configuration::AccessPaths {
            deny_read: vec!["record.txt".into()],
            ..Default::default()
        };
        for (args, excluded, complete) in [
            (&[".", "-print"][..], false, true),
            (&["src", "-newer", "record.txt"], false, true),
            // A timestamp test leaves the walk incomplete, while the sibling
            // reference remains a stat-only timestamp lookup.
            (
                &["src", "-newer", "record.txt", "-newermt", "2026-12-13"],
                false,
                false,
            ),
            (
                &[".", "-type", "f", "-exec", "wc", "-l", "{}", "+"][..],
                true,
                false,
            ),
        ] {
            let input = Input::Argv {
                executable: "find".into(),
                arguments: args.iter().map(|arg| (*arg).into()).collect(),
                original_input: serde_json::json!({}),
            };
            let request = Observer::new(&input, root, root, None).with_access_paths(&paths);
            assert_eq!(request.excluded_access().is_some(), excluded, "{args:?}");
            assert_eq!(
                request.targets.get().unwrap().complete,
                complete,
                "{args:?}"
            );
        }
    }

    #[test]
    fn project_predicates_cover_the_write_root_and_keep_project_exclusions() {
        let fixture = assert_fs::TempDir::new().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        let project = parent.join("project");
        let write = parent.join("acme-registry");
        for folder in [project.join(".shield"), write.join(".shield")] {
            fs::create_dir_all(folder).unwrap();
        }
        let paths = crate::configuration::AccessPaths {
            read: vec![],
            write: vec![write.to_str().unwrap().to_owned()],
            deny_read: vec![],
            deny_write: vec![],
        };
        let at = |cwd: &Path, operand: &Path| {
            let input = Input::Argv {
                executable: "cat".into(),
                arguments: vec![operand.to_str().unwrap().into()],
                original_input: serde_json::json!({}),
            };
            Observer::new(
                &input,
                project.to_str().unwrap(),
                cwd.to_str().unwrap(),
                None,
            )
            .with_access_paths(&paths)
        };
        let within = serde_json::json!({"within":{"root":"project"}});
        let excluding = serde_json::json!({"within":{"root":"project"},
            "exclude":[{"root":"project","path":".shield"}]});
        let patterns = NoPatterns;
        let cwd =
            |observer: &Observer, predicate: &Value| observer.cwd(predicate, &patterns).unwrap();
        assert_eq!(cwd(&at(&write, &write), &within), None);
        // The project's own exclusions still apply from the write root.
        let request = at(&write, &project.join(".shield"));
        assert_eq!(
            request
                .argument_path(
                    project.join(".shield").to_str().unwrap(),
                    &excluding,
                    crate::policy::rules::resources::ArgumentPathOptions::default(),
                    &patterns,
                )
                .unwrap(),
            Some("location_excluded")
        );
        // A file request keeps the project alone, wherever a shell last was.
        let file = Observer::new(
            &Input::File {
                action: "read".into(),
                sources: vec![],
                destination: None,
                recursive: false,
                original_input: serde_json::json!({}),
            },
            project.to_str().unwrap(),
            write.to_str().unwrap(),
            None,
        )
        .with_access_paths(&paths);
        assert_eq!(cwd(&file, &within), Some("location_outside"));
        // Without the write root, the folder stays outside the project.
        let unapproved = Observer::new(
            &Input::Argv {
                executable: "cat".into(),
                arguments: vec![],
                original_input: serde_json::json!({}),
            },
            project.to_str().unwrap(),
            write.to_str().unwrap(),
            None,
        );
        assert_eq!(cwd(&unapproved, &within), Some("location_outside"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_write_root_cannot_carry_a_project_reference_outside() {
        let fixture = assert_fs::TempDir::new().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        let project = parent.join("project");
        let write = parent.join("acme-registry");
        let outside = parent.join("outside");
        for folder in [project.join("build"), write.clone(), outside.clone()] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(outside.join("report.txt"), "Acme").unwrap();
        std::os::unix::fs::symlink(&outside, write.join("build")).unwrap();
        let paths = crate::configuration::AccessPaths {
            read: vec![],
            write: vec![write.to_str().unwrap().to_owned()],
            deny_read: vec![],
            deny_write: vec![],
        };
        let target = outside.join("report.txt");
        let input = Input::Argv {
            executable: "cat".into(),
            arguments: vec![target.to_str().unwrap().into()],
            original_input: serde_json::json!({}),
        };
        let observer = Observer::new(
            &input,
            project.to_str().unwrap(),
            write.to_str().unwrap(),
            None,
        )
        .with_access_paths(&paths);
        let build = serde_json::json!({"within":{"root":"project","path":"build"}});
        let decision = observer
            .argument_path(
                target.to_str().unwrap(),
                &build,
                crate::policy::rules::resources::ArgumentPathOptions::default(),
                &NoPatterns,
            )
            .unwrap();
        assert_ne!(
            decision, None,
            "a linked folder outside both roots met `within`"
        );
    }

    #[cfg(unix)]
    #[test]
    fn project_predicates_cover_a_verified_hub_workspace_only() {
        use crate::hub_workspace::fixtures::{checkout as hub_checkout, register, write_private};
        use std::os::unix::fs::PermissionsExt;
        if !crate::test_support::isolated_home(concat!(
            module_path!(),
            "::project_predicates_cover_a_verified_hub_workspace_only"
        )) {
            return;
        }
        let home = std::env::home_dir().unwrap().canonicalize().unwrap();
        let fixture = assert_fs::TempDir::new().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        let project = parent.join("acme");
        let checkout = parent.join("acme-feature");
        let sibling = parent.join("acme-other");
        let other_project = parent.join("globex");
        for folder in [project.join(".git"), other_project.join(".git")] {
            fs::create_dir_all(folder).unwrap();
        }
        let entry = hub_checkout(&project, &checkout);
        // A sibling with its own link file that Hub's record never lists.
        let unlisted = hub_checkout(&project, &sibling);
        let nested = checkout.join("packages/hub");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(sibling.join("packages")).unwrap();

        let within = serde_json::json!({"within":{"root":"project"}});
        let input = Input::Argv {
            executable: "cargo".into(),
            arguments: vec!["xtask".into(), "install".into()],
            original_input: serde_json::json!({}),
        };
        let at = |cwd: &Path| {
            Observer::new(
                &input,
                project.to_str().unwrap(),
                cwd.to_str().unwrap(),
                None,
            )
            .cwd(&within, &NoPatterns)
            .unwrap()
        };
        let none = crate::configuration::AccessPaths::default();
        let root = |cwd: &Path, scope: Option<&WorkingFiles>| {
            command_root(&project, cwd, &none, scope, &OnceCell::new())
        };
        let outside = Some("location_outside");

        // Without Hub's record, nothing changes and no error surfaces.
        assert_eq!(at(&checkout), outside);
        assert_eq!(root(&checkout, None), None);

        let registry = register(&home, &project, &[&entry]);
        assert_eq!(at(&checkout), None);
        assert_eq!(at(&nested), None);
        assert_eq!(root(&nested, None), Some(checkout.clone()));
        assert_eq!(at(&project), None);
        // A cell read for one project lends its checkouts to no other.
        let shared = OnceCell::new();
        assert_eq!(
            command_root(&project, &checkout, &none, None, &shared),
            Some(checkout.clone())
        );
        assert_eq!(
            command_root(&other_project, &checkout, &none, None, &shared),
            None
        );
        // A sibling Hub does not list stays outside, link file or not.
        assert_eq!(at(&sibling), outside);
        assert_eq!(at(&sibling.join("packages")), outside);
        // A request-protected folder inside the checkout keeps it out.
        let scope = WorkingFiles {
            protected: vec![checkout.join(".shield")],
            ..Default::default()
        };
        assert_eq!(root(&checkout, Some(&scope)), None);

        // A record others can read, an invalid one, or a listed checkout
        // whose binding no longer matches, vouches for nothing.
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(at(&checkout), outside);
        write_private(&registry, &serde_json::json!({"version":1}));
        assert_eq!(at(&checkout), outside);
        let mut stale = unlisted;
        stale["checkout"] = serde_json::json!(checkout);
        register(&home, &project, &[&stale]);
        assert_eq!(at(&checkout), outside);
    }

    #[test]
    fn alias_observation_budget_exhaustion_is_unknown_and_fails_evaluation_budget() {
        let root = assert_fs::TempDir::new().unwrap();
        let request = observer(root.path());
        request.observations.set(8192);
        assert_eq!(request.same_entry(root.path(), root.path()), Err(()));
        assert!(!request.complete());
        assert!(matches!(request.ensure_budget(), Err(Error::Limit)));
    }
}
