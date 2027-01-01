//! Submitted path protection, with cwd evidence and explicit destructive operand roles.
use super::{Path, Value};
use crate::location::{lexical_path, native_name, native_path_within as within, resolve_existing};
use std::path::{Component, PathBuf};

use crate::review::integrations::POLICY_BUNDLES;
mod gate;
mod git;
mod isolated_build;

/// Non-authorizing preparation uses the same Git protected-file footprint as
/// native handoff. A clear answer is provisional; every use checks again.
pub(crate) fn git_scope_check(root: &Path, cwd: &Path, arguments: &[String]) -> &'static str {
    let request = serde_json::json!({"executable":"git","arguments":arguments});
    let guard = Guard {
        cache: None,
        working_files: None,
        project_reads: None,
        wildcards_expanded: false,
    };
    match output_protection(&request, root, cwd, guard).0 {
        Protection::None => "clear_at_preparation",
        Protection::Undetermined => "one_time_approval_required",
        _ => "protected_access_refused",
    }
}

/// Per-operation shell state observed before this operation runs.
#[derive(Clone, Copy)]
pub(super) struct OperationContext {
    pub(super) cwd_known: bool,
    pub(super) filesystem_known: bool,
}

impl OperationContext {
    pub(super) const KNOWN: Self = Self::cwd(true);

    pub(super) const fn cwd(cwd_known: bool) -> Self {
        Self {
            cwd_known,
            filesystem_known: true,
        }
    }

    fn overlaid(self, value: &Value) -> Self {
        Self {
            cwd_known: value["context"]["cwd_known"]
                .as_bool()
                .unwrap_or(self.cwd_known),
            filesystem_known: value["context"]["filesystem_known"]
                .as_bool()
                .unwrap_or(self.filesystem_known),
        }
    }
}

/// The compiled cache location, temporary working folders and approved roots.
#[derive(Clone, Copy)]
pub(super) struct Guard<'a> {
    pub(super) cache: Option<&'a Path>,
    pub(super) working_files: Option<&'a crate::location::WorkingFiles>,
    pub(super) project_reads: Option<&'a ProjectReads<'a>>,
    /// The shell analysis is complete, so it expanded every wildcard and its
    /// operations carry the files each one matches.
    pub(super) wildcards_expanded: bool,
}

impl Guard<'_> {
    pub(super) fn explicit_access(self) -> bool {
        self.project_reads
            .is_some_and(|paths| paths.explicit_access)
    }

    /// Whether the developer excludes any content from reads.
    fn denies_reads(self) -> bool {
        self.project_reads
            .is_some_and(|reads| reads.access.denies_any())
    }
}

impl<'a> Guard<'a> {
    /// The agent's own configuration folders that stay protected: those
    /// outside the approved write roots. One inside them, such as a
    /// `CODEX_HOME` in the project, follows the access lists like any other
    /// project folder.
    fn agent_homes(self) -> impl Iterator<Item = &'a PathBuf> {
        self.working_files
            .into_iter()
            .flat_map(|scope| scope.protected.iter())
            .filter(move |path| !self.project_reads.is_some_and(|reads| reads.writable(path)))
    }
}

/// The shared read rule for one request, plus the native guard's own state.
pub(super) struct ProjectReads<'a> {
    root: &'a Path,
    cwd: &'a Path,
    access: crate::location::ReadAccess<'a>,
    paths: crate::configuration::AccessPaths,
    explicit_access: bool,
    managed: std::cell::OnceCell<crate::agents::hub_workspace::ManagedRoots>,
    writable: std::cell::OnceCell<Vec<PathBuf>>,
    write_exclusions: std::cell::OnceCell<Vec<(PathBuf, PathBuf)>>,
    /// The same invocation occurs in the shell report and its operation.
    /// Inspect its patch once, including when the fixed checks run again.
    patch: Option<git::Patch>,
}

impl<'a> ProjectReads<'a> {
    /// The project alone as the approved read root, with these denials.
    #[cfg(test)]
    pub(super) fn new(root: &'a Path, entries: &[String]) -> Self {
        let mut paths = crate::configuration::AccessPaths::default();
        paths.deny_read = entries.to_vec();
        Self::approved(root, root, paths)
    }

    /// Every read root the developer approved for this request: the project,
    /// its `access_paths` folders and verified Hub sibling checkouts.
    pub(super) fn approved(
        root: &'a Path,
        cwd: &'a Path,
        paths: crate::configuration::AccessPaths,
    ) -> Self {
        Self {
            root,
            cwd,
            access: crate::location::ReadAccess::new(root, cwd, paths.clone()),
            paths,
            explicit_access: false,
            managed: std::cell::OnceCell::new(),
            writable: std::cell::OnceCell::new(),
            write_exclusions: std::cell::OnceCell::new(),
            patch: None,
        }
    }

    pub(super) fn with_explicit_access(mut self, enabled: bool) -> Self {
        self.explicit_access = enabled;
        self
    }

    pub(super) fn with_shell(mut self, shell: &Value) -> Self {
        self.patch = git::Patch::from_shell(shell);
        self
    }

    fn denies(&self, path: &Path, descendants: bool) -> Option<&str> {
        self.access.denied(path, descendants)
    }

    /// Match a verified destination against both spellings of each exclusion.
    fn denies_write(&self, path: &Path) -> Option<&str> {
        let entries = &self.paths.deny_write;
        self.write_exclusions
            .get_or_init(|| {
                entries
                    .iter()
                    .map(|entry| {
                        let declared =
                            crate::configuration::AccessPaths::exclusion_path(self.root, entry);
                        let resolved = resolve_existing(&declared);
                        (declared, resolved)
                    })
                    .collect()
            })
            .iter()
            .zip(entries)
            .find_map(|((declared, resolved), entry)| {
                (within(path, declared) || within(path, resolved)).then_some(entry.as_str())
            })
    }

    /// Whether `path` is inside an approved read root.
    pub(super) fn readable(&self, path: &Path) -> bool {
        self.access.approved(path)
    }

    /// Whether `path`, resolved, is inside an approved write root: the
    /// project, `access_paths.write` folders or verified Hub checkouts.
    fn writable(&self, path: &Path) -> bool {
        let roots = self.writable.get_or_init(|| {
            crate::location::Observer::approved_roots(self.root, self.cwd, &self.paths, false)
                .unwrap_or_default()
        });
        let resolved = resolve_existing(path);
        roots.iter().any(|root| within(&resolved, root))
    }
}

/// How far a request may touch protected state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Protection {
    None,
    /// Reads an agent's own configuration folder outside the approved read
    /// roots, which may hold credentials; the user decides.
    Sensitive,
    /// May write Shield's policy files: from content Shield cannot inspect,
    /// such as a patch or a stash, or from committed content that differs;
    /// the user decides.
    Undetermined,
    /// A relative redirect follows a `cd` whose folder could not be resolved.
    CwdUnresolved,
    Blocked,
    /// The active project excludes this content from reads.
    DeniedRead,
    /// The active project excludes a patch destination from writes.
    DeniedWrite,
    /// Git will read the stash selection from mutable input after handoff.
    UnverifiedStashPaths,
    /// Git records the entire index, whose protected entries were not clear.
    UnverifiedStashIndex,
}

/// What an operation does to the paths it names. Unmodeled commands write.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    /// Literal output arguments are data, not filesystem operands.
    Output,
    Read,
    /// Search operands are checked by the command's own argument parser.
    Search,
    /// Lists names. Pattern and ignore files are inspected as separate reads.
    Listing,
    /// Records paths; may name the .shield folder itself.
    Index,
    /// Git output covers content selected by the parsed Git footprint.
    GitContent,
    /// Ordinary Git diff inspection of tracked files.
    Diff,
    /// Prints names and metadata only, never contents, so an agent's
    /// configuration folder may be named; review state and the cache stay closed.
    Metadata,
    Write,
    /// A modeled Git restoration; policy replacement still requires human review.
    Restore,
}

impl Access {
    fn reads_content(self) -> bool {
        self == Self::Read
    }

    /// Accesses that follow ordinary policy inside the active project.
    fn follows_project_reads(self) -> bool {
        matches!(
            self,
            Self::Read
                | Self::Search
                | Self::Listing
                | Self::GitContent
                | Self::Diff
                | Self::Metadata
        )
    }
}

/// Read-only commands whose only effect on named paths is reading them.
const READERS: &str = "cat head tail wc file diff cmp jq shasum sha256sum md5";
const FIND_ACTIONS: &str = "-exec -execdir -ok -okdir -delete -fprint -fprint0 -fprintf -fls";

/// The strictest protection found, with the submitted path that caused it when
/// one path did.
pub(super) type Finding = (Protection, Option<String>);

#[derive(Default, serde::Serialize)]
pub(super) struct Restorations {
    pub(super) policy_change: bool,
    pub(super) settings_change: bool,
    pub(super) worktrees: std::collections::BTreeSet<String>,
    pub(super) calls: Vec<RestorationCall>,
}

#[derive(serde::Serialize)]
pub(super) struct RestorationCall {
    pub(super) arguments: Vec<String>,
    pub(super) cwd: String,
    pub(super) worktree: String,
}

impl Restorations {
    fn merge(&mut self, other: Self) {
        self.policy_change |= other.policy_change;
        self.settings_change |= other.settings_change;
        self.worktrees.extend(other.worktrees);
        self.calls.extend(other.calls);
    }
}

pub(super) struct Inspection {
    pub(super) finding: Finding,
    pub(super) restorations: Restorations,
}

impl Inspection {
    fn plain(finding: Finding) -> Self {
        Self {
            finding,
            restorations: Restorations::default(),
        }
    }
}

/// These names are private operator storage, including user-wide continuity
/// and registry authority. Project policy-edit permission never opens them.
const PRIVATE_BUNDLE_ENTRIES: &[&str] = &[
    "state",
    "review",
    "cache",
    "reviewed-policies",
    "authority",
    "runtime-incarnation",
    "registry-trust",
    "sdk-read-profiles",
    "sdk-read-contexts",
    "registries.json",
    "registries.state",
    "registries.lease",
    "registries.lock",
    "registries.new",
];

fn state_component(part: &std::ffi::OsStr) -> bool {
    PRIVATE_BUNDLE_ENTRIES
        .iter()
        .any(|name| native_name(part, std::ffi::OsStr::new(name)))
}

use crate::layout::bundle_index;

/// Whether `path` is one of the explicit selection's policy files, or within
/// its bundle's pack cache.
fn explicit_policy(path: &Path) -> Option<bool> {
    crate::layout::explicit_policy_files()
        .into_iter()
        .find(|file| path == file || (file.ends_with("cache") && path.starts_with(file)))
        .map(|file| file.ends_with("cache"))
}

fn user_state_root() -> Option<&'static Path> {
    // A runtime belongs to its starting user. Resolve this fixed owner once,
    // rather than adding filesystem probes for every inspected operand.
    static ROOT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        #[cfg(windows)]
        let base = std::env::var_os("LOCALAPPDATA");
        #[cfg(not(windows))]
        let base = std::env::var_os("HOME");
        base.map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|path| resolve_existing(&path.join(".shield")))
    })
    .as_deref()
}

/// The first of the strictest findings, so a message names the earliest path
/// in the command that caused the block.
fn strictest(findings: impl Iterator<Item = Finding>) -> Finding {
    findings.fold((Protection::None, None), |best, finding| {
        if finding.0 > best.0 { finding } else { best }
    })
}

/// Which protected group a submitted path belongs to, for the agent's message:
/// review state or a cache, the root of an approved working folder, the
/// `.shield` folder or its ignore file, a Shield policy file, or an agent's own
/// configuration folder.
pub(super) fn group(submitted: &str, cwd: &Path, guard: Guard<'_>) -> &'static str {
    let path = resolve_existing(&submitted_path(submitted, cwd));
    if user_state_root().is_some_and(|private| path.starts_with(private)) {
        return "state";
    }
    if guard
        .working_files
        .is_some_and(|scope| scope.roots(false).any(|root| *root == path))
    {
        return "working-root";
    }
    if guard.cache.is_some_and(|cache| path.starts_with(cache)) {
        return "state";
    }
    if let Some(cache) = explicit_policy(&path) {
        return if cache { "state" } else { "policy" };
    }
    let parts: Vec<_> = path.components().map(Component::as_os_str).collect();
    let Some(index) = bundle_index(&parts) else {
        return "settings";
    };
    match parts.get(index + 1) {
        Some(part) if state_component(part) => "state",
        None => "folder",
        Some(part) if native_name(part, std::ffi::OsStr::new(".gitignore")) => "ignore",
        Some(_) => "policy",
    }
}

// This classifies inspected literals; it does not attest unobserved executable effects.
pub(super) fn protection(
    value: &Value,
    root: &Path,
    cwd: &Path,
    guard: Guard<'_>,
    access: Access,
) -> Finding {
    inspect(value, root, cwd, true, guard, access)
}

pub(super) fn inspected(
    value: &Value,
    root: &Path,
    cwd: &Path,
    guard: Guard<'_>,
    access: Access,
) -> Inspection {
    let mut restorations = Restorations::default();
    let guard = Guard {
        wildcards_expanded: value["coverage"]
            .as_str()
            .is_some_and(|coverage| coverage != "partial"),
        ..guard
    };
    let finding = inspect_recorded(
        value,
        root,
        cwd,
        OperationContext::KNOWN,
        guard,
        access,
        &mut restorations,
    );
    Inspection {
        finding,
        restorations,
    }
}

fn access(request: &Value, gate_context: Option<(&Path, &Path)>) -> Access {
    let Some(executable) = request["executable"].as_str() else {
        return Access::Write;
    };
    let leaf = Path::new(executable)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(executable);
    let arguments: Vec<&str> = request["arguments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let listed = |list: &str, word: &str| list.split_whitespace().any(|item| item == word);
    match leaf {
        "node" if crate::location::node_check_file(executable, &arguments).is_some() => {
            Access::Read
        }
        "sh" | "bash" | "zsh"
            if crate::location::shell_check_file(executable, &arguments).is_some() =>
        {
            Access::Read
        }
        // These print their operands or a transformation of them, never files.
        "echo" | "printf" | "dirname" | "basename" => Access::Output,
        "rg" if crate::location::rg_lists_names(&arguments) => Access::Listing,
        "grep" | "egrep" | "fgrep" | "rg" => Access::Search,
        "sed" | "awk" | "sort" | "uniq" | "cut" | "nl" | "comm" | "paste" | "column" | "base64"
            if crate::location::text_read_only(executable, &arguments) =>
        {
            Access::Read
        }
        _ if listed(READERS, leaf) => Access::Read,
        // Path resolution and file-system usage report names and sizes, and
        // changing folder only selects where later commands resolve paths.
        "ls" | "stat" | "realpath" | "readlink" | "df" | "du" | "cd" | "pushd" => Access::Metadata,
        "find" if !arguments.iter().any(|a| listed(FIND_ACTIONS, a)) => Access::Metadata,
        "git" => git::access(&arguments, gate_context),
        _ if crate::location::gate::matches_executable(executable) => {
            gate::access(&arguments, gate_context)
        }
        _ => Access::Write,
    }
}

/// What a command prints beyond the paths it names: a Git invocation's
/// revision paths, patches and searches. Directory searches do not inspect
/// descendants for protected files; explicitly named auxiliary reads still do.
fn output_protection(request: &Value, root: &Path, cwd: &Path, guard: Guard<'_>) -> Finding {
    output_recorded(
        request,
        root,
        cwd,
        OperationContext::KNOWN,
        guard,
        &mut Restorations::default(),
        false,
    )
}

fn output_recorded(
    request: &Value,
    root: &Path,
    cwd: &Path,
    context: OperationContext,
    guard: Guard<'_>,
    restorations: &mut Restorations,
    piped: bool,
) -> Finding {
    let Some(executable) = request["executable"].as_str() else {
        return (Protection::None, None);
    };
    let arguments: Vec<&str> = request["arguments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let leaf = Path::new(executable)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(executable);
    match leaf {
        "git" => {
            let result = git::inspected(&arguments, root, cwd, context, guard);
            restorations.merge(result.restorations);
            result.finding
        }
        _ if native_name(leaf.as_ref(), "gate".as_ref())
            || native_name(leaf.as_ref(), "gate.exe".as_ref()) =>
        {
            let staging = gate::force_staging(&arguments, root, cwd, context.cwd_known, guard);
            if staging.0 == Protection::None
                && crate::location::gate::matches_executable(executable)
            {
                gate::named_paths(&arguments, root, cwd, context.cwd_known, guard)
            } else {
                staging
            }
        }
        "grep" | "egrep" | "fgrep" | "rg" => search_protection(leaf, &arguments, cwd, guard, piped),
        _ => (Protection::None, None),
    }
}

/// Protect explicit auxiliary reads, including attached pattern-file values.
fn search_protection(
    leaf: &str,
    arguments: &[&str],
    cwd: &Path,
    guard: Guard<'_>,
    piped: bool,
) -> Finding {
    let arguments: Vec<_> = arguments.iter().map(|arg| (*arg).to_owned()).collect();
    let (reads, search) = crate::location::search_paths(leaf, &arguments, cwd, piped);
    let auxiliary = reads
        .iter()
        .map(|path| inspect_path(path, cwd, guard, Access::Read));
    let search = match search {
        Some(paths) => strictest(
            paths
                .into_iter()
                .map(|(path, recursive)| denied_target(path, cwd, guard, recursive)),
        ),
        None => unverified_read(guard),
    };
    strictest(auxiliary.chain(std::iter::once(search)))
}

/// An outside-location refusal: the first argument of the refused operation
/// that resolves outside the project, whether it is read or written, and the
/// folder to offer, a directory as itself and a file as its folder.
pub(super) struct Outside {
    pub(super) path: PathBuf,
    pub(super) access: &'static str,
    /// None for `/`, the home folder or a folder holding the project: granting
    /// one of those would open far more than the request needs.
    pub(super) folder: Option<PathBuf>,
}

impl Outside {
    pub(super) fn overlaps_protected_folder(
        &self,
        scope: Option<&crate::location::WorkingFiles>,
    ) -> bool {
        self.folder.as_deref().is_some_and(|folder| {
            let overlaps = |path: &Path| folder.starts_with(path) || path.starts_with(folder);
            scope.is_some_and(|scope| {
                scope
                    .protected
                    .iter()
                    .any(|path| overlaps(path) || overlaps(&resolve_existing(path)))
            })
        })
    }

    pub(super) fn new(path: PathBuf, root: &Path, access: &'static str) -> Self {
        let folder = if path.is_dir() {
            path.as_path()
        } else {
            path.parent().unwrap_or(&path)
        };
        let broad = folder.parent().is_none()
            || root.starts_with(folder)
            || std::env::home_dir().is_some_and(|home| resolve_existing(&home).as_path() == folder);
        Self {
            folder: (!broad).then(|| folder.to_path_buf()),
            path,
            access,
        }
    }
}

pub(super) fn outside(
    operation: &Value,
    root: &Path,
    cwd: &Path,
    unapproved: &dyn Fn(&Path, &str) -> bool,
) -> Option<Outside> {
    let request = &operation["request"];
    let cwd = operation["cwd"].as_str().map_or(cwd, Path::new);
    let access = if matches!(
        access(
            request,
            (operation["context"]["cwd_known"] != false).then_some((root, cwd)),
        ),
        Access::Write | Access::Restore
    ) {
        "write"
    } else {
        "read"
    };
    let root = resolve_existing(root);
    request["arguments"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|s| {
            let value = s.strip_prefix('-').map_or(Some(s), |option| {
                option.split_once('=').map(|(_, value)| value)
            })?;
            let path = resolve_existing(&absolute(value, cwd));
            (!value.is_empty() && !path.starts_with(&root)).then_some(path)
        })
        .find(|path| path.is_absolute() && unapproved(path, access))
        .map(|path| Outside::new(path, &root, access))
}

/// Whether an inspected operation runs the operator's `shield` CLI, by name or
/// through a path that resolves to it, launches a possible copy of its MCP
/// server, or reaches Shield's terminal confirmation through Hub.
pub(super) fn operator_cli(value: &Value, cwd: &Path, guard: Guard<'_>) -> bool {
    operator_route(value, cwd, guard).is_some()
}

/// A recovery category derived from inspected argv, never an allowance. A
/// local Shield build run against verified temporary folders only (see
/// `isolated_build`) has no route and is left to ordinary policy.
pub(super) fn operator_route(value: &Value, cwd: &Path, guard: Guard<'_>) -> Option<&'static str> {
    operator_route_with_env(value, cwd, guard, None)
}

type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<std::ffi::OsString>;

fn operator_route_with_env(
    value: &Value,
    cwd: &Path,
    guard: Guard<'_>,
    inherited_env: Option<EnvLookup<'_>>,
) -> Option<&'static str> {
    let context = OperatorContext {
        root: value,
        guard,
        plain: !resolution_changes(value),
        inherited_env,
    };
    let launch = isolated_build::Launch {
        cwd_known: true,
        operation: None,
        env_override: None,
    };
    route(value, cwd, &context, Some(&launch))
}

/// The whole analyzed request and the guard, shared by every launch in it.
struct OperatorContext<'a> {
    root: &'a Value,
    guard: Guard<'a>,
    /// Nothing in the request changes how a program name resolves.
    plain: bool,
    /// Optional inherited-environment reader for deterministic tests.
    inherited_env: Option<EnvLookup<'a>>,
}

/// Whether `NAME=value` can change which program a later word runs or the code
/// loaded into it. Text that isn't one plain variable counts.
fn assignment_may_select_program(text: &str) -> bool {
    text.split_once('=')
        .filter(|_| crate::shell::assignment(text))
        .is_none_or(|(name, _)| {
            name.to_ascii_uppercase().contains("PATH") || crate::shell::selects_program(name)
        })
}

/// Whether any command in the request can change which program a name runs or
/// the code loaded into it: an assignment such as `PATH=`, alone or as a word
/// of `export`, or a word that names `PATH`, sets a table entry such as
/// `BASH_ALIASES[name]=`, or defines an alias or a function. Only the analyzed
/// commands' own words count, not evaluation details. A word the analyzer
/// can't read isn't here; ordinary policy asks about its command.
fn resolution_changes(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            let words = value["arguments"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(std::iter::once(&value["executable"]))
                .filter_map(Value::as_str);
            value["assignments"].as_array().is_some_and(|assignments| {
                assignments.iter().any(|assignment| {
                    assignment["raw"]
                        .as_str()
                        .is_none_or(assignment_may_select_program)
                })
            }) || words.into_iter().any(|word| {
                word.to_ascii_uppercase().contains("PATH")
                    || word.contains("()")
                    || word.split_once('=').is_some_and(|(name, _)| {
                        name.ends_with(']')
                            || crate::shell::selects_program(name.trim_end_matches('+'))
                    })
                    || ["alias", "function", "set-alias", "new-alias", "hash"]
                        .iter()
                        .any(|name| word.eq_ignore_ascii_case(name))
            }) || fields
                .iter()
                .filter(|(key, _)| key.as_str() != "evaluation")
                .any(|(_, nested)| resolution_changes(nested))
        }
        Value::Array(values) => values.iter().any(resolution_changes),
        _ => false,
    }
}

fn route(
    value: &Value,
    cwd: &Path,
    context: &OperatorContext<'_>,
    launch: Option<&isolated_build::Launch<'_>>,
) -> Option<&'static str> {
    match value {
        Value::Object(fields) => {
            let cwd = fields
                .get("cwd")
                .and_then(Value::as_str)
                .map_or(cwd, Path::new);
            // An analyzed operation carries its own cwd evidence and the
            // literal assignments that launch it.
            let local;
            let launch = if value["request"].is_object() {
                local = isolated_build::Launch {
                    cwd_known: value["context"]["cwd_known"] != false,
                    operation: Some(value),
                    env_override: None,
                };
                Some(&local)
            } else {
                launch
            };
            value["executable"]
                .as_str()
                .and_then(|executable| {
                    // A word the analyzer could not resolve matches no
                    // read-only or Hub form, so it keeps its route.
                    let arguments: Vec<&str> = value["arguments"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|word| word.as_str().unwrap_or(""))
                        .collect();
                    launch_route(executable, &arguments, cwd, 0, context, launch)
                })
                .or_else(|| {
                    fields
                        .iter()
                        .filter(|(key, _)| !["evaluation", "source_units"].contains(&key.as_str()))
                        .find_map(|(_, v)| route(v, cwd, context, launch))
                })
        }
        Value::Array(values) => values.iter().find_map(|v| route(v, cwd, context, launch)),
        _ => None,
    }
}

/// How many `env` launches and Hub forwards one request may stack before
/// Shield stops unwrapping them and inspects every remaining word instead.
const LAUNCH_DEPTH: usize = 16;

/// The recovery route of one literal launch: the operator CLI, a possible
/// copy of its MCP server, or a Hub start that reaches Shield's terminal
/// confirmation. Looks through `env`, Hub's forwarded command and PTY carriers.
/// Only a direct launch in a request that changes no program resolution sees
/// the file that will run. `launch` is `None` where isolation can't be
/// established, such as a Hub-forwarded command.
fn launch_route(
    program: &str,
    arguments: &[&str],
    cwd: &Path,
    depth: usize,
    context: &OperatorContext<'_>,
    launch: Option<&isolated_build::Launch<'_>>,
) -> Option<&'static str> {
    if depth > LAUNCH_DEPTH {
        return carried_route(&[&[program], arguments].concat(), cwd);
    }
    let program_names = program_names(program, cwd);
    let named =
        |test: &dyn Fn(&std::ffi::OsStr) -> bool| program_names.iter().any(|name| test(name));
    if named(&hub_name)
        && let Some(route) = hub_route(arguments, cwd, depth, context)
    {
        return Some(route);
    }
    if named(&operator_name) {
        let route = shield_route(arguments)?;
        let isolated = launch.is_some_and(|launch| {
            isolated_build::allowed(program, arguments, cwd, context, launch)
        });
        return (!isolated).then_some(route);
    }
    if named(&|name| native_name(name, "env".as_ref())) {
        let words = [&["env"], arguments].concat();
        return match crate::shell::literal_launcher_offset(&words) {
            Some(offset) => {
                let inner = launch.and_then(|launch| {
                    let env = launch.resolve_env(context.root)?;
                    Some(isolated_build::Launch {
                        cwd_known: launch.cwd_known,
                        operation: launch.operation,
                        env_override: Some(isolated_build::apply_env_words(
                            &env,
                            &words[1..offset],
                        )?),
                    })
                });
                words[offset..]
                    .split_first()
                    .and_then(|(program, arguments)| {
                        launch_route(program, arguments, cwd, depth + 1, context, inner.as_ref())
                    })
            }
            None => carried_route(arguments, cwd),
        };
    }
    if arguments.windows(2).any(|pair| pair == ["mcp", "serve"])
        && !(depth == 0 && context.plain && other_server(program, cwd))
    {
        return Some(recovery_category(arguments));
    }
    named(&pty_carrier)
        .then(|| carried_route(arguments, cwd))
        .flatten()
}

/// A Hub start that allows Shield Asks, or the command Hub forwards after `--`.
fn hub_route(
    arguments: &[&str],
    cwd: &Path,
    depth: usize,
    context: &OperatorContext<'_>,
) -> Option<&'static str> {
    if allowing_hub_start(arguments.iter().copied()) {
        return Some("hub-shield-confirmation");
    }
    let split = arguments.iter().position(|word| *word == "--")?;
    let (program, forwarded) = arguments[split + 1..].split_first()?;
    hub_subcommand(&mut arguments[..split].iter().copied())
        .is_none_or(|command| matches!(command, "shell" | "exec"))
        .then(|| launch_route(program, forwarded, cwd, depth + 1, context, None))
        .flatten()
}

/// Shield commands that change nothing follow ordinary policy; every other
/// command routes the agent to its reviewed replacement.
fn shield_route(arguments: &[&str]) -> Option<&'static str> {
    (!(version_only(arguments) || help_only(arguments) || read_only(arguments)))
        .then(|| recovery_category(arguments))
}

/// These PTY carriers forward an argv that the shell analyzer sees only as
/// the carrier's own arguments.
fn pty_carrier(name: &std::ffi::OsStr) -> bool {
    ["script", "unbuffer", "winpty", "winpty.exe"]
        .iter()
        .any(|carrier| native_name(name, carrier.as_ref()))
}

/// The route of whatever a carrier may run. Carrier options, `env` chains,
/// nested carriers and shells all sit in front of the carried program, so
/// every word that names Hub or Shield is taken as a launch with the words
/// after it. A word naming Shield never passes unexamined, whatever form
/// the carrier uses.
fn carried_route(arguments: &[&str], cwd: &Path) -> Option<&'static str> {
    let words = carried_words(arguments);
    (0..words.len()).find_map(|index| {
        let names = program_names(words[index], cwd);
        let rest = &words[index + 1..];
        if names.iter().any(|name| hub_name(name)) && allowing_hub_start(rest.iter().copied()) {
            Some("hub-shield-confirmation")
        } else if names.iter().any(|name| operator_name(name)) {
            shield_route(rest)
        } else if rest.starts_with(&["mcp", "serve"]) {
            Some(recovery_category(rest))
        } else {
            None
        }
    })
}

/// A carrier's words, with every argument split at whitespace, shell
/// separators and `=`, so a command string passed through `script -c`,
/// `--command=`, `env -S`, a shell's `-c` or an interpreter is seen word by
/// word. The split only finds candidate programs; it interprets no source.
fn carried_words<'a>(arguments: &[&'a str]) -> Vec<&'a str> {
    arguments
        .iter()
        .flat_map(|word| {
            word.split(|c: char| c.is_ascii_whitespace() || ";&|()`{}<>=".contains(c))
                .map(|word| word.trim_matches(['\'', '"', '$']))
                .filter(|word| !word.is_empty())
        })
        .collect()
}

/// The names a submitted program runs as: its own file name and, for an
/// existing file, the name of the file it resolves to.
fn program_names(program: &str, cwd: &Path) -> Vec<std::ffi::OsString> {
    if program.is_empty() {
        return Vec::new();
    }
    let resolved = submitted_path(program, cwd)
        .canonicalize()
        .ok()
        .filter(|path| path.is_file());
    Path::new(program)
        .file_name()
        .into_iter()
        .chain(resolved.as_deref().and_then(Path::file_name))
        .map(ToOwned::to_owned)
        .collect()
}

/// Products whose own `mcp serve` an agent may start like any program.
const OTHER_SERVERS: &[&str] = &["gate", "hub", "testrun", "workbench"];

/// Whether `program` is another product's server rather than a possible copy
/// of Shield, which could start a separate Shield MCP server whose
/// confirmations the agent would answer itself: a known product name that
/// resolves, by path or `PATH`, to a file whose contents differ from the
/// running Shield executable. Any other program, such as `cargo run`, an
/// unresolved name or a renamed copy, may be Shield.
fn other_server(program: &str, cwd: &Path) -> bool {
    let known = Path::new(program)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| {
            OTHER_SERVERS
                .iter()
                .any(|name| stem.eq_ignore_ascii_case(name))
        });
    known
        && resolve_program(program, cwd).is_some_and(|path| {
            std::env::current_exe()
                .and_then(|shield| same_contents(&path, &shield))
                .is_ok_and(|same| !same)
        })
}

/// The file a program word runs: a path as given, else the first match on
/// `PATH`, with Windows' executable extensions.
fn resolve_program(program: &str, cwd: &Path) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    if Path::new(program).components().count() > 1 {
        let path = submitted_path(program, cwd);
        return path.is_file().then_some(path);
    }
    let extensions: &[&str] = if cfg!(windows) {
        &["", ".exe", ".com", ".cmd", ".bat"]
    } else {
        &[""]
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|folder| folder.is_absolute())
        .flat_map(|folder| {
            extensions
                .iter()
                .map(move |extension| folder.join(format!("{program}{extension}")))
        })
        .find(|path| path.is_file())
}

fn same_contents(left: &Path, right: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    if left.metadata()?.len() != right.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (std::fs::File::open(left)?, std::fs::File::open(right)?);
    let (mut a, mut b) = (vec![0; 65_536], vec![0; 65_536]);
    loop {
        let read = left.read(&mut a)?;
        if read == 0 {
            return Ok(true);
        }
        right.read_exact(&mut b[..read])?;
        if a[..read] != b[..read] {
            return Ok(false);
        }
    }
}

fn hub_name(name: &std::ffi::OsStr) -> bool {
    native_name(name, "hub".as_ref())
        || cfg!(windows)
            && ["hub.exe", "hub.cmd", "hub.bat", "hub.com"]
                .iter()
                .any(|candidate| native_name(name, std::ffi::OsStr::new(candidate)))
}

fn hub_subcommand<'a>(words: &mut impl Iterator<Item = &'a str>) -> Option<&'a str> {
    while let Some(word) = words.next() {
        match word {
            "--project" | "--config" | "--agent-config" | "--workspace" | "-w" => {
                words.next();
            }
            word if word.starts_with('-') => {}
            word => return Some(word),
        }
    }
    None
}

fn allowing_hub_start<'a>(words: impl Iterator<Item = &'a str>) -> bool {
    let mut words = words.take_while(|word| *word != "--");
    if hub_subcommand(&mut words) != Some("agent") || hub_subcommand(&mut words) != Some("start") {
        return false;
    }
    while let Some(word) = words.next() {
        match word {
            "--shield-mode" => {
                if matches!(words.next(), Some("allow-asks" | "allow-all")) {
                    return true;
                }
            }
            "--shield-mode=allow-asks" | "--shield-mode=allow-all" => return true,
            "--model" | "--prompt" | "--prompt-file" | "--host" | "--request-id" | "--project"
            | "--config" | "--agent-config" | "--workspace" | "-w" => {
                words.next();
            }
            _ => {}
        }
    }
    false
}

fn recovery_category(arguments: &[&str]) -> &'static str {
    let mut words = arguments.iter().copied();
    let mut command = words.next();
    while let Some(word) = command {
        if matches!(
            word,
            "--project" | "--debug-log-dir" | "--cache-dir" | "--config"
        ) {
            words.next();
        } else if !matches!(word, "--json" | "--no-debug-log")
            && ![
                "--project=",
                "--debug-log-dir=",
                "--cache-dir=",
                "--config=",
            ]
            .iter()
            .any(|prefix| word.starts_with(prefix))
        {
            break;
        }
        command = words.next();
    }
    match (command, words.next()) {
        (Some("setup"), _) | (Some("mcp"), Some("setup" | "remove")) => "registration",
        (Some("rule" | "pack" | "policy"), _) => "policy",
        _ => "administration",
    }
}

/// Command groups that precede a verb in `shield <noun>... <verb>`.
const OPERATOR_NOUNS: &[&str] = &[
    "docs",
    "grant",
    "history",
    "mcp",
    "mode",
    "pack",
    "policy",
    "policy-draft",
    "registry",
    "request",
    "reviewer",
    "rule",
    "sdk",
    "session",
    "suggestion",
    "token",
];

/// Verbs that only show, check or preview and change nothing.
const OPERATOR_READ_VERBS: &[&str] = &[
    "compare", "doctor", "evaluate", "info", "inspect", "list", "read", "search", "show", "status",
];

/// A Shield command that changes nothing: an inspection verb, or any
/// command's `--dry-run` preview. Agents run these from the shell like any
/// other read-only program; ordinary policy and path guards still decide it.
fn read_only(arguments: &[&str]) -> bool {
    let mut words = arguments.iter().copied();
    if arguments
        .iter()
        .take_while(|word| **word != "--")
        .any(|word| *word == "--dry-run")
    {
        return true;
    }
    let verb = loop {
        match words.next() {
            Some("--project" | "--debug-log-dir" | "--cache-dir" | "--config") => {
                words.next();
            }
            Some(word) if word.starts_with('-') => {}
            Some("__internal") => {
                return matches!(words.next(), Some("validate" | "test-pack"));
            }
            Some(word) if OPERATOR_NOUNS.contains(&word) => {}
            other => break other,
        }
    };
    verb.is_some_and(|verb| OPERATOR_READ_VERBS.contains(&verb))
}

/// Clap prints the top-level version and exits before running Shield.
fn version_only(arguments: &[&str]) -> bool {
    matches!(arguments, ["--version" | "-V"])
}

/// A trailing help flag after plain words cannot select an operator action.
/// Only project selection may precede the command words; ordinary policy and path guards
/// still decide the command and any redirections or neighboring operations.
fn help_only(arguments: &[&str]) -> bool {
    let Some((last, commands)) = arguments.split_last() else {
        return false;
    };
    if !matches!(*last, "--help" | "-h") {
        return false;
    }
    let mut commands = commands.iter();
    while let Some(word) = commands.next() {
        if *word == "--project" {
            if !commands
                .next()
                .is_some_and(|path| !path.is_empty() && !path.starts_with('-'))
            {
                return false;
            }
        } else if !((word.starts_with("--project=") && word.len() > 10)
            || *word == "__internal"
            || (word.starts_with(|c: char| c.is_ascii_lowercase())
                && word.bytes().all(|c| c.is_ascii_lowercase() || c == b'-')))
        {
            return false;
        }
    }
    true
}

fn operator_name(name: &std::ffi::OsStr) -> bool {
    #[cfg(windows)]
    {
        [
            "shield",
            "shield.exe",
            "shield.com",
            "shield.cmd",
            "shield.bat",
        ]
        .iter()
        .any(|expected| native_name(name, std::ffi::OsStr::new(expected)))
    }
    #[cfg(not(windows))]
    {
        name == "shield"
    }
}

/// Operations carry their request; parsed structures carry literal words and
/// redirection roles. Preserve each command's access when inspecting compounds.
fn inspected_access(
    value: &Value,
    fallback: Access,
    gate_context: Option<(&Path, &Path)>,
    guard: Guard<'_>,
) -> Access {
    let input = |operator: &Value| {
        if operator == "<" || operator == "<<" || operator == "<<-" || operator == "<<<" {
            Access::Read
        } else {
            Access::Write
        }
    };
    if value["request"].is_object() {
        access(&value["request"], gate_context)
    } else if value["coverage"] == "redirection" {
        input(&value["redirection"]["operator"])
    } else if let Some(words) = value["words"].as_array() {
        let known: Option<Vec<&str>> = words
            .iter()
            .map(|word| {
                word["literal"]
                    .as_str()
                    .or_else(|| readable_wildcard(word, guard))
            })
            .collect();
        known
            .and_then(|words| {
                let (executable, arguments) = words.split_first()?;
                Some(access(
                    &serde_json::json!({"executable":executable,"arguments":arguments}),
                    gate_context,
                ))
            })
            .unwrap_or(Access::Write)
    } else if value["operator"].is_string() && value.get("target").is_some() {
        input(&value["operator"])
    } else {
        fallback
    }
}

/// An absolute shell wildcard inside a folder the agent may only read, such as
/// its session output, once the analysis expanded it. It classifies the command
/// like an explicit filename there, and the operation carries the real names.
/// Unexpanded, it could be any number of files, which some readers write to.
fn readable_wildcard<'a>(word: &'a Value, guard: Guard<'_>) -> Option<&'a str> {
    let raw = word["raw"].as_str()?;
    let path = Path::new(raw);
    (guard.wildcards_expanded
        && path.is_absolute()
        && raw.contains(['*', '?', '['])
        && !raw.contains(['$', '`', '\'', '"', '\\', '{', '}', '(', ')', '<', '>'])
        && guard.working_files.is_some_and(|scope| {
            scope
                .read
                .iter()
                .any(|root| lexical_path(path).starts_with(root))
        }))
    .then_some(raw)
}

fn inspect(
    value: &Value,
    root: &Path,
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
    access: Access,
) -> Finding {
    inspect_recorded(
        value,
        root,
        cwd,
        OperationContext::cwd(cwd_known),
        guard,
        access,
        &mut Restorations::default(),
    )
}

fn inspect_recorded(
    value: &Value,
    root: &Path,
    cwd: &Path,
    context: OperationContext,
    guard: Guard<'_>,
    access: Access,
    restorations: &mut Restorations,
) -> Finding {
    match value {
        Value::Object(fields) => {
            let cwd = fields
                .get("cwd")
                .and_then(Value::as_str)
                .map_or(cwd, Path::new);
            let context = context.overlaid(value);
            if fields
                .keys()
                .all(|key| ["executable", "arguments", "cwd", "project"].contains(&key.as_str()))
                && let Some(finding) = modeled_request(value, cwd, context.cwd_known, guard)
            {
                return finding;
            }
            if let Some(level) = unchecked(value, root, cwd, context.cwd_known, guard) {
                return (level, None);
            }
            let access = inspected_access(
                value,
                access,
                context.cwd_known.then_some((root, cwd)),
                guard,
            );
            // A shell report's top-level `request` duplicates `operations[0]`
            // without its `context`; inspect the recorded operation instead.
            let has_operations = fields
                .get("operations")
                .and_then(Value::as_array)
                .is_some_and(|operations| !operations.is_empty());
            let (named, output) = if has_operations {
                ((Protection::None, None), (Protection::None, None))
            } else {
                (
                    named_files(&value["request"], cwd, guard),
                    output_recorded(
                        &value["request"],
                        root,
                        cwd,
                        context,
                        guard,
                        restorations,
                        value["stdin"] == "pipe",
                    ),
                )
            };
            let assignments = checked_environment_paths(value, cwd, guard);
            let executable_writes =
                matches!(access, Access::Output | Access::Restore | Access::Listing);
            let has_literal = fields.get("literal").and_then(Value::as_str).is_some();
            strictest(
                [named, output, assignments].into_iter().chain(
                    fields
                        .iter()
                        .filter(|(key, _)| {
                            !skipped_recorded_field(key, has_literal, has_operations)
                        })
                        .map(|(key, v)| {
                            inspect_recorded_field(
                                key,
                                v,
                                root,
                                cwd,
                                context,
                                guard,
                                access,
                                executable_writes,
                                restorations,
                            )
                        }),
                ),
            )
        }
        Value::Array(values) => strictest(
            values
                .iter()
                .map(|v| inspect_recorded(v, root, cwd, context, guard, access, restorations)),
        ),
        Value::String(s) => inspect_path(s, cwd, guard, access),
        _ => (Protection::None, None),
    }
}

fn skipped_recorded_field(key: &str, has_literal: bool, has_operations: bool) -> bool {
    matches!(
        key,
        "evaluation"
            | "source"
            | "source_units"
            | "project"
            | "cwd"
            | "cwd_success"
            | "cwd_failure"
            | "logical_cwd_success"
            | "context"
            | "stdin"
    ) || (has_literal && matches!(key, "raw" | "fragments"))
        || (has_operations && key == "request")
}

#[expect(
    clippy::too_many_arguments,
    reason = "recursing recorded fields with the caller's inspection context"
)]
fn inspect_recorded_field(
    key: &str,
    value: &Value,
    root: &Path,
    cwd: &Path,
    context: OperationContext,
    guard: Guard<'_>,
    access: Access,
    executable_writes: bool,
    restorations: &mut Restorations,
) -> Finding {
    if key == "words"
        && let Some(words) = value.as_array()
        && let Some(finding) = recorded_words_finding(words, cwd, context.cwd_known, guard)
    {
        return finding;
    }
    if executable_writes
        && key == "words"
        && let Some(words) = value.as_array()
    {
        return strictest(words.iter().enumerate().map(|(index, word)| {
            inspect_recorded(
                word,
                root,
                cwd,
                context,
                guard,
                if index == 0 { Access::Write } else { access },
                restorations,
            )
        }));
    }
    let access = if executable_writes && key == "executable" {
        Access::Write
    } else {
        access
    };
    inspect_recorded(value, root, cwd, context, guard, access, restorations)
}

fn recorded_words_finding(
    words: &[Value],
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
) -> Option<Finding> {
    let literals: Option<Vec<_>> = words.iter().map(|word| word["literal"].as_str()).collect();
    let words = literals?;
    let (executable, arguments) = words.split_first()?;
    modeled_paths(executable, arguments, cwd, cwd_known, guard)
}

fn checked_environment_paths(operation: &Value, cwd: &Path, guard: Guard<'_>) -> Finding {
    if !matches!(
        operation["coverage"].as_str(),
        Some("checked-command-environment" | "literal-command-environment" | "code-environment")
    ) {
        return (Protection::None, None);
    }
    // A literal assignment can select a protected path. Inspect its decoded
    // value at the launch cwd because the whole NAME=value word is not a path
    // and the variable's name does not establish read-only access.
    strictest(
        operation["assignments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|word| {
                let (_, value) = word["literal"].as_str()?.split_once('=')?;
                Some(value)
            })
            .map(|path| inspect_path(path, cwd, guard, Access::Write)),
    )
}

fn modeled_request(
    request: &Value,
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
) -> Option<Finding> {
    let executable = request["executable"].as_str()?;
    let arguments: Option<Vec<_>> = request["arguments"]
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect();
    modeled_paths(executable, &arguments?, cwd, cwd_known, guard)
}

/// Commands whose every operand has a known effect.
fn modeled_paths(
    executable: &str,
    arguments: &[&str],
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
) -> Option<Finding> {
    touch_paths(executable, arguments, cwd, cwd_known, guard)
        .or_else(|| mkdir_paths(executable, arguments, cwd, cwd_known, guard))
        .or_else(|| shell_syntax_check_paths(executable, arguments, cwd, cwd_known, guard))
}

fn shell_syntax_check_paths(
    executable: &str,
    arguments: &[&str],
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
) -> Option<Finding> {
    let file = crate::location::shell_check_file_in_cwd(executable, arguments, cwd, cwd_known)?;
    if !cwd_known && !Path::new(file).is_absolute() {
        return Some((Protection::Blocked, None));
    }
    Some(strictest(
        [
            inspect_path(executable, cwd, guard, Access::Write),
            inspect_path(file, cwd, guard, Access::Read),
        ]
        .into_iter(),
    ))
}

fn touch_paths(
    executable: &str,
    arguments: &[&str],
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
) -> Option<Finding> {
    let footprint = crate::location::touch::parse(executable, arguments)?;
    if !footprint.complete {
        return None;
    }
    if !cwd_known
        && footprint
            .reference
            .into_iter()
            .chain(footprint.destinations.iter().copied())
            .any(|path| !Path::new(path).is_absolute())
    {
        return Some((Protection::Blocked, None));
    }
    Some(strictest(
        std::iter::once(inspect_path(executable, cwd, guard, Access::Write))
            .chain(
                footprint
                    .reference
                    .into_iter()
                    .map(|path| inspect_path(path, cwd, guard, Access::Metadata)),
            )
            .chain(
                footprint
                    .destinations
                    .into_iter()
                    .map(|path| inspect_path(path, cwd, guard, Access::Write)),
            ),
    ))
}

/// Creating a folder changes nothing already in it, so an approved working
/// folder can be created, or named again once it exists. Every other guard on
/// writing there still applies.
fn mkdir_paths(
    executable: &str,
    arguments: &[&str],
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
) -> Option<Finding> {
    let footprint = crate::location::mkdir::parse(executable, arguments)?;
    let located = cwd_known
        || footprint
            .destinations
            .iter()
            .all(|path| Path::new(path).is_absolute());
    if !footprint.complete || !located {
        return None;
    }
    Some(strictest(
        std::iter::once(inspect_path(executable, cwd, guard, Access::Write)).chain(
            footprint.destinations.into_iter().map(|path| {
                inspect_operand(path, cwd, |path| {
                    classify_inside(path, guard, Access::Write)
                })
            }),
        ),
    ))
}

/// Files a modeled filter or download names inside a program or option,
/// with their own access; plain arguments are inspected separately.
fn named_files(request: &Value, cwd: &Path, guard: Guard<'_>) -> Finding {
    let Some(executable) = request["executable"].as_str() else {
        return (Protection::None, None);
    };
    let arguments: Vec<&str> = request["arguments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut files = crate::location::text_files(executable, &arguments).unwrap_or_default();
    if let Some(path) = crate::http_client::fetches(executable, &arguments)
        .and_then(|fetches| fetches.into_iter().find_map(|fetch| fetch.output))
    {
        files.push((true, path.to_owned()));
    }
    let named = files.iter().map(|(write, path)| {
        inspect_path(
            path,
            cwd,
            guard,
            if *write { Access::Write } else { Access::Read },
        )
    });
    let reads = guard
        .denies_reads()
        .then(|| crate::location::mixed_read_paths(executable, &arguments, cwd))
        .into_iter()
        .flatten()
        .filter_map(|(path, recursive)| Some(denied_target(path.to_str()?, cwd, guard, recursive)));
    strictest(named.chain(reads))
}

fn inspect_path(s: &str, cwd: &Path, guard: Guard<'_>, access: Access) -> Finding {
    if access == Access::Output {
        return (Protection::None, None);
    }
    // `--option=path` names a path too.
    let value = s
        .strip_prefix('-')
        .and_then(|option| option.split_once('='))
        .map(|(_, value)| value);
    strictest(
        [Some(s), value]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .map(|s| inspect_operand(s, cwd, |path| classify(path, guard, access))),
    )
}

/// The stricter protection of a path as submitted and as its links resolve.
fn inspect_operand(s: &str, cwd: &Path, level: impl Fn(&Path) -> Protection) -> Finding {
    let submitted = level(&absolute(s, cwd));
    let resolved = level(&resolve_existing(&submitted_path(s, cwd)));
    (submitted.max(resolved), Some(s.to_owned()))
}

fn denied_read(path: &Path, guard: Guard<'_>, descendants: bool) -> Finding {
    guard
        .project_reads
        .and_then(|reads| reads.denies(path, descendants))
        .map_or((Protection::None, None), |entry| {
            (Protection::DeniedRead, Some(entry.to_owned()))
        })
}

fn unverified_read(guard: Guard<'_>) -> Finding {
    guard
        .project_reads
        .and_then(|reads| reads.access.first_denied())
        .map_or((Protection::None, None), |entry| {
            (Protection::DeniedRead, Some(entry.to_owned()))
        })
}

pub(super) fn denied_target(
    path: &str,
    cwd: &Path,
    guard: Guard<'_>,
    descendants: bool,
) -> Finding {
    if !guard.denies_reads() {
        return (Protection::None, None);
    }
    strictest(
        [
            absolute(path, cwd),
            resolve_existing(&submitted_path(path, cwd)),
        ]
        .iter()
        .map(|path| denied_read(path, guard, descendants)),
    )
}

/// Search selectors must stay within the explicitly decided root. Ignore
/// filters do not prove that excluded content falls outside the search.
pub(super) fn recursive_read(path: &str, cwd: &Path, guard: Guard<'_>, search: &Value) -> Finding {
    let unbounded = search["globs"].as_array().is_some_and(|globs| {
        globs.iter().filter_map(Value::as_str).any(|glob| {
            glob.split(['{', ','])
                .any(|part| part.trim_start_matches('!').starts_with(['/', '~']))
                || glob.split(['/', '{', '}', ',']).any(|part| part == "..")
        })
    });
    if unbounded {
        (Protection::Blocked, None)
    } else if search["names_only"] != true {
        denied_target(path, cwd, guard, true)
    } else {
        (Protection::None, None)
    }
}

// The shared read rule decides reads inside approved read roots. The fixed
// protections own changes to policy and settings and reads outside them.
fn classify(path: &Path, guard: Guard<'_>, access: Access) -> Protection {
    if matches!(access, Access::Write | Access::Restore)
        && guard
            .working_files
            .is_some_and(|scope| scope.roots(false).any(|root| root == path))
    {
        return Protection::Blocked;
    }
    classify_inside(path, guard, access)
}

/// [`classify`] without the refusal to change a working folder's own root.
fn classify_inside(path: &Path, guard: Guard<'_>, access: Access) -> Protection {
    if access.reads_content()
        && guard
            .project_reads
            .is_some_and(|reads| reads.denies(path, false).is_some())
    {
        return Protection::DeniedRead;
    }
    // Reads inside any approved read root precede every fixed path group,
    // including Shield's own state and the user's Shield folder; only the
    // developer's explicit denials restrict them. Mutating accesses never
    // take this branch. Callers classify the resolved path too, so an alias
    // gains no access its target lacks.
    if access.follows_project_reads()
        && guard
            .project_reads
            .is_some_and(|reads| reads.readable(path))
    {
        return Protection::None;
    }
    if user_state_root().is_some_and(|private| path.starts_with(private)) {
        return Protection::Blocked;
    }
    if guard.explicit_access()
        && (guard.cache.is_some_and(|cache| within(path, cache))
            || (project_runtime_path(path) && !temporary_outside_project(path, guard)))
    {
        return Protection::Blocked;
    }
    // Explicit bundles keep the same direct-write boundary and reviewed Git
    // restoration route as defaults; their caches never open.
    if let Some(cache) = explicit_policy(path) {
        return if cache {
            Protection::Blocked
        } else if guard.explicit_access() {
            Protection::None
        } else if access == Access::Write {
            Protection::Blocked
        } else if access == Access::Restore {
            Protection::Undetermined
        } else {
            Protection::None
        };
    }
    let configuration = configuration_path(path, guard);
    if !configuration && !protected_path(path, guard.cache) {
        return Protection::None;
    }
    if guard.cache.is_some_and(|cache| path.starts_with(cache)) {
        return Protection::Blocked;
    }
    let parts: Vec<_> = path.components().map(Component::as_os_str).collect();
    let Some(index) = bundle_index(&parts) else {
        return agent_home_protection(path, guard, access);
    };
    if temporary_outside_project(path, guard) {
        return Protection::None;
    }
    match parts.get(index + 1) {
        Some(part) if state_component(part) => Protection::Blocked,
        // Naming the folder reaches its state unless Git and listings skip it.
        None if matches!(
            access,
            Access::Listing | Access::Index | Access::GitContent | Access::Metadata | Access::Diff
        ) && path.join(".gitignore").is_file() =>
        {
            Protection::None
        }
        None => Protection::Blocked,
        // The ignore file keeps review state and the cache out of Git.
        Some(part)
            if matches!(access, Access::Write | Access::Restore)
                && native_name(part, std::ffi::OsStr::new(".gitignore")) =>
        {
            Protection::Blocked
        }
        Some(_) if guard.explicit_access() => Protection::None,
        // Arbitrary edits require a proposal; modeled restorations ask once.
        Some(_) if access == Access::Write => Protection::Blocked,
        Some(_) if access == Access::Restore => Protection::Undetermined,
        Some(_) => Protection::None,
    }
}

/// An agent's own configuration folder, which the agent's environment names
/// (such as `CLAUDE_CONFIG_DIR` or `CODEX_HOME`) and which usually lies
/// outside every approved root. Reads inside an approved read root never reach
/// here; a write inside an approved write root follows `access_paths` like any
/// other path.
fn agent_home_protection(path: &Path, guard: Guard<'_>, access: Access) -> Protection {
    // Working-file scopes can protect the entire .codex directory. Only this
    // file follows ordinary policy; callers still check resolved aliases and
    // explicit exclusions before reaching this guard.
    if path
        .file_name()
        .is_some_and(|name| native_name(name, std::ffi::OsStr::new("config.toml")))
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| native_name(name, std::ffi::OsStr::new(".codex")))
    {
        return Protection::None;
    }
    let writes = matches!(access, Access::Write | Access::Restore);
    if guard.working_files.is_some_and(|scope| {
        scope
            .creatable_roots()
            .any(|root| resolve_existing(root) == *root && path.starts_with(root))
            || !writes
                && scope
                    .read
                    .iter()
                    .any(|root| path.starts_with(resolve_existing(root)))
    }) {
        return Protection::None;
    }
    match access {
        Access::Write | Access::Restore
            if guard
                .project_reads
                .is_some_and(|reads| reads.writable(path)) =>
        {
            Protection::None
        }
        Access::Write | Access::Restore => Protection::Blocked,
        Access::Metadata | Access::Diff => Protection::None,
        _ => Protection::Sensitive,
    }
}

fn project_runtime_path(path: &Path) -> bool {
    let parts: Vec<_> = path.components().map(Component::as_os_str).collect();
    bundle_index(&parts).is_some_and(|index| {
        parts
            .get(index + 1)
            .is_some_and(|part| state_component(part))
    }) || explicit_policy(path) == Some(true)
}

/// Bounded SDK reads apply the same read rule as native reads. Outside the
/// approved read roots, private storage and host configuration stay protected.
/// The operand is already canonical.
pub(crate) fn read_allowed(
    path: &Path,
    cache: Option<&Path>,
    root: &Path,
    paths: &crate::configuration::AccessPaths,
    explicit_access: bool,
) -> bool {
    let project_reads =
        ProjectReads::approved(root, root, paths.clone()).with_explicit_access(explicit_access);
    classify(
        path,
        Guard {
            cache,
            working_files: None,
            project_reads: Some(&project_reads),
            wildcards_expanded: false,
        },
        Access::Read,
    ) == Protection::None
}

fn configuration_path(path: &Path, guard: Guard<'_>) -> bool {
    guard.working_files.is_some_and(|scope| {
        scope
            .protected
            .iter()
            .any(|root| path.starts_with(resolve_existing(root)))
    })
}

/// Whether `path` resolves strictly inside a verified temporary write root
/// outside the enrolled project, its managed checkouts, user Shield state,
/// caches, explicit policy files and protected agent configuration roots.
fn temporary_outside_project(path: &Path, guard: Guard<'_>) -> bool {
    let Some(scope) = guard.working_files else {
        return false;
    };
    let Some(reads) = guard.project_reads else {
        return false;
    };
    let resolved = resolve_existing(path);
    if !scope
        .write
        .iter()
        .any(|root| within(&resolved, root) && resolved != *root)
    {
        return false;
    }
    let owner = resolve_existing(reads.root);
    // Keep both the lexical project path and its resolved target protected so
    // an enrolled `.shield` symlinked into temp never loses protection.
    if within(path, reads.root) || within(path, &owner) || within(&resolved, &owner) {
        return false;
    }
    if user_state_root().is_some_and(|private| within(path, private) || within(&resolved, private))
    {
        return false;
    }
    if guard.cache.is_some_and(|cache| {
        let resolved_cache = resolve_existing(cache);
        within(path, cache) || within(path, &resolved_cache) || within(&resolved, &resolved_cache)
    }) {
        return false;
    }
    if explicit_policy(path).is_some() || explicit_policy(&resolved).is_some() {
        return false;
    }
    if configuration_path(path, guard) || configuration_path(&resolved, guard) {
        return false;
    }
    !reads
        .managed
        .get_or_init(|| crate::agents::hub_workspace::ManagedRoots::new(reads.root))
        .paths(Some(&resolved))
        .any(|managed| {
            let resolved_managed = resolve_existing(managed);
            within(path, managed)
                || within(path, &resolved_managed)
                || within(&resolved, &resolved_managed)
        })
}

/// Operations refused before their paths are inspected: a redirect whose
/// target the unknown cwd hides, or a destructive command.
fn unchecked(
    value: &Value,
    root: &Path,
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
) -> Option<Protection> {
    if unresolved_redirect(value) {
        Some(Protection::CwdUnresolved)
    } else {
        destructive(value, root, cwd, cwd_known, guard).then_some(Protection::Blocked)
    }
}

fn unresolved_redirect(value: &Value) -> bool {
    let redirect = &value["redirection"];
    let operator = redirect["operator"].as_str().unwrap_or("");
    let target = redirect["target"]["literal"].as_str();
    let descriptor = [">&", "<&"].contains(&operator)
        && target.is_some_and(|s| s == "-" || s.trim_end_matches('-').parse::<u32>().is_ok());
    value["coverage"] == "redirection"
        && value["context"]["cwd_known"] == false
        && !["<<", "<<-", "<<<"].contains(&operator)
        && !descriptor
        && target.is_none_or(|s| !Path::new(s).is_absolute())
}

fn submitted_path(s: &str, cwd: &Path) -> PathBuf {
    if Path::new(s).is_absolute() {
        PathBuf::from(s)
    } else {
        cwd.join(s)
    }
}

fn absolute(s: &str, cwd: &Path) -> PathBuf {
    lexical_path(&submitted_path(s, cwd))
}

fn protected_path(path: &Path, cache: Option<&Path>) -> bool {
    let parts: Vec<_> = path.components().map(Component::as_os_str).collect();
    cache.is_some_and(|cache| path.starts_with(cache))
        || POLICY_BUNDLES.iter().any(|owned| {
            let owned: Vec<_> = Path::new(owned)
                .components()
                .map(Component::as_os_str)
                .collect();
            parts.windows(owned.len()).any(|window| {
                window
                    .iter()
                    .zip(&owned)
                    .all(|(left, right)| native_name(left, right))
            })
        })
}

#[cfg(test)]
mod portable_policy_guards {
    use super::*;

    /// Grouped and explicit bundles hold policy files like `.shield/`: readable,
    /// never writable even when agent settings are opened, caches closed.
    #[test]
    fn grouped_and_explicit_bundles_are_policy_files_whatever_the_settings_choice() {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        std::fs::create_dir_all(cwd.join("policy")).unwrap();
        std::fs::write(cwd.join("policy/acme.yml"), "schema_version: 1\n").unwrap();
        crate::layout::bind_for_test(
            &cwd.join("policy/acme.yml"),
            crate::layout::Base::Invocation,
        );
        crate::layout::select(&cwd).unwrap();
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        for policy in [
            ".config/shield/config.yml",
            ".config/shield/rules.yml",
            ".config/shield/config.local.yml",
            "policy/acme.yml",
            "policy/shield.lock",
            "policy/config.local.yml",
        ] {
            let path = cwd.join(policy);
            assert_eq!(
                classify(&path, guard, Access::Write),
                Protection::Blocked,
                "{policy}"
            );
            assert_eq!(
                classify(&path, guard, Access::Read),
                Protection::None,
                "{policy}"
            );
        }
        for closed in [
            ".shield/state/state.json",
            ".shield/review/state.json",
            "policy/cache/acme.yml",
        ] {
            assert_eq!(
                classify(&cwd.join(closed), guard, Access::Read),
                Protection::Blocked,
                "{closed}"
            );
        }
        // Other files beside an explicit selection stay ordinary project files.
        assert_eq!(
            classify(&cwd.join("policy/notes.md"), guard, Access::Write),
            Protection::None
        );
        assert_eq!(group(".config/shield/rules.yml", &cwd, guard), "policy");
        assert_eq!(group("policy/acme.yml", &cwd, guard), "policy");
    }

    /// An explicit configuration's rules, local rules and pack artifacts are
    /// policy files wherever it names them, not only at the usual names.
    #[test]
    fn files_an_explicit_configuration_names_are_policy_files() {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        std::fs::create_dir_all(cwd.join("policy")).unwrap();
        std::fs::write(
            cwd.join("policy/acme.yml"),
            "schema_version: 1\nrules: custom.yml\npacks:\n- id: acme/read\n  registry_identity: main\n  version: 1.0.0\n  path: vendor/acme-read.yml\n",
        )
        .unwrap();
        std::fs::write(
            cwd.join("policy/config.local.yml"),
            "schema_version: 1\nrules: personal.yml\n",
        )
        .unwrap();
        crate::layout::bind_for_test(
            &cwd.join("policy/acme.yml"),
            crate::layout::Base::Invocation,
        );
        crate::layout::select(&cwd).unwrap();
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        for policy in [
            "policy/custom.yml",
            "policy/personal.yml",
            "policy/vendor/acme-read.yml",
        ] {
            let path = cwd.join(policy);
            assert_eq!(
                classify(&path, guard, Access::Write),
                Protection::Blocked,
                "{policy}"
            );
            assert!(crate::layout::in_shield_files(&cwd, &path), "{policy}");
            assert_eq!(group(policy, &cwd, guard), "policy");
        }
        assert_eq!(
            classify(&cwd.join("policy/vendor/notes.md"), guard, Access::Write),
            Protection::None
        );
        // A changed reference moves the protection with it.
        std::fs::write(
            cwd.join("policy/acme.yml"),
            "schema_version: 1\nrules: renamed.yml\npacks: []\n",
        )
        .unwrap();
        assert_eq!(
            classify(&cwd.join("policy/renamed.yml"), guard, Access::Write),
            Protection::Blocked
        );
    }

    #[test]
    fn project_reads_precede_fixed_cache_checks_but_keep_denials_and_writes() {
        let folder = assert_fs::TempDir::new().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let excluded = ["plans".to_owned()];
        let cache = root.join("plans");
        let target = cache.join("example.txt");
        for explicit in [false, true] {
            for (denied, expected) in [
                (&[][..], Protection::None),
                (&excluded[..], Protection::DeniedRead),
            ] {
                let reads = ProjectReads::new(&root, denied).with_explicit_access(explicit);
                let guard = Guard {
                    cache: Some(&cache),
                    working_files: None,
                    project_reads: Some(&reads),
                    wildcards_expanded: false,
                };
                assert_eq!(classify(&target, guard, Access::Read), expected);
                assert_eq!(classify(&target, guard, Access::Write), Protection::Blocked);
                assert_eq!(
                    classify(&target, guard, Access::Restore),
                    Protection::Blocked
                );
                assert!(!read_allowed(
                    &target,
                    Some(&cache),
                    &root.join("other-project"),
                    &crate::configuration::AccessPaths::default(),
                    explicit
                ));
            }
        }
    }

    #[test]
    fn every_read_root_reads_shield_state_unless_denied_and_keeps_writes_closed() {
        let folder = assert_fs::TempDir::new().unwrap();
        let parent = folder.path().canonicalize().unwrap();
        let project = parent.join("acme");
        let sibling = parent.join("acme-feature");
        let elsewhere = assert_fs::TempDir::new().unwrap();
        let outside = elsewhere.path().canonicalize().unwrap();
        for checkout in [&project, &sibling] {
            std::fs::create_dir_all(checkout.join(".shield/state")).unwrap();
            std::fs::create_dir_all(checkout.join(".shield/cache")).unwrap();
        }
        let state = sibling.join(".shield/state/history.json");
        let cache = sibling.join(".shield/cache/plan.yml");
        let config = |deny: &[std::path::PathBuf]| -> crate::configuration::AccessPaths {
            serde_json::from_value(serde_json::json!({"read":[parent], "deny_read": deny})).unwrap()
        };
        for explicit in [false, true] {
            let reads = ProjectReads::approved(&project, &project, config(&[]))
                .with_explicit_access(explicit);
            let guard = Guard {
                cache: None,
                working_files: None,
                project_reads: Some(&reads),
                wildcards_expanded: false,
            };
            for target in [&state, &cache] {
                for access in [Access::Read, Access::Search, Access::Listing, Access::Diff] {
                    assert_eq!(
                        classify(target, guard, access),
                        Protection::None,
                        "{target:?}"
                    );
                }
                assert_eq!(classify(target, guard, Access::Write), Protection::Blocked);
            }
            assert_eq!(
                classify(&outside.join(".shield/state/x"), guard, Access::Read),
                Protection::Blocked
            );
            let reads = ProjectReads::approved(
                &project,
                &project,
                config(&[sibling.join(".shield/state")]),
            )
            .with_explicit_access(explicit);
            let guard = Guard {
                project_reads: Some(&reads),
                wildcards_expanded: false,
                ..guard
            };
            assert_eq!(
                classify(&state, guard, Access::Read),
                Protection::DeniedRead
            );
            assert_eq!(classify(&cache, guard, Access::Read), Protection::None);
        }
    }

    #[test]
    fn ripgrep_listing_keeps_executable_path_protected() {
        let project = assert_fs::TempDir::new().unwrap();
        let root = project.path().canonicalize().unwrap();
        let reads = ProjectReads::new(&root, &[]);
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: Some(&reads),
            wildcards_expanded: false,
        };
        let state = ".shield/state";
        let protected_executable = ".shield/state/rg";
        std::fs::create_dir_all(root.join(state)).unwrap();
        std::fs::write(root.join(protected_executable), "Acme").unwrap();

        for (executable, expected) in [
            ("rg", Protection::None),
            (protected_executable, Protection::Blocked),
        ] {
            for request in [
                serde_json::json!({"request":{"executable":executable,"arguments":["--files",state]}}),
                serde_json::json!({"words":[{"literal":executable},{"literal":"--files"},{"literal":state}]}),
            ] {
                assert_eq!(
                    inspect(&request, &root, &root, true, guard, Access::Write).0,
                    expected,
                    "{request}"
                );
            }
        }

        // Only ripgrep's own listing flag selects a listing: `--files` as a
        // pattern value is a content search, which keeps its read access.
        let shield_executable = ".shield/rg";
        std::fs::write(root.join(shield_executable), "Acme").unwrap();
        for (arguments, expected) in [
            (&["-e", "--files", "src"][..], Protection::None),
            (&["--files", "src"][..], Protection::Blocked),
        ] {
            let request = serde_json::json!({"request":{"executable":shield_executable,"arguments":arguments}});
            assert_eq!(
                inspect(&request, &root, &root, true, guard, Access::Write).0,
                expected,
                "{request}"
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn project_reads_follow_an_alias_of_the_root_without_opening_other_paths() {
        let folder = assert_fs::TempDir::new().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let root = folder.join("project");
        let outside = folder.join("outside");
        for project in [&root, &outside] {
            std::fs::create_dir_all(project.join(".shield/state")).unwrap();
            std::fs::write(project.join(".shield/state/state.json"), "Acme").unwrap();
        }
        std::fs::write(root.join("secret.txt"), "Acme").unwrap();
        let alias = folder.join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        std::os::unix::fs::symlink(outside.join(".shield"), root.join("escape")).unwrap();
        let excluded = ["secret.txt".to_owned()];
        let reads = ProjectReads::new(&root, &excluded);
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: Some(&reads),
            wildcards_expanded: false,
        };
        for base in [&root, &alias] {
            for (path, access, expected) in [
                (".shield/state/state.json", Access::Read, Protection::None),
                (
                    ".shield/state/state.json",
                    Access::Write,
                    Protection::Blocked,
                ),
                ("secret.txt", Access::Read, Protection::DeniedRead),
                ("escape/state/state.json", Access::Read, Protection::Blocked),
            ] {
                let path = base.join(path);
                let found = classify(&path, guard, access).max(classify(
                    &resolve_existing(&path),
                    guard,
                    access,
                ));
                assert_eq!(found, expected, "{}", path.display());
            }
        }
        // A relative name that reaches the project from Shield's own folder
        // still names another repository's file.
        let mut relative: PathBuf = std::env::current_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .components()
            .skip(1)
            .map(|_| "..")
            .collect();
        relative.push(root.strip_prefix("/").unwrap());
        relative.push(".shield/state/state.json");
        assert!(relative.is_relative() && relative.is_file());
        assert_eq!(
            classify(&relative, guard, Access::GitContent),
            Protection::Blocked
        );
    }

    #[test]
    #[cfg(unix)]
    fn touch_unknown_cwd_blocks_relative_references_and_destinations_in_request_and_ast() {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        let reference = cwd.join("reference").to_str().unwrap().to_owned();
        let destination = cwd.join("destination").to_str().unwrap().to_owned();
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        for (reference, destination, blocked) in [
            ("relative-reference", destination.as_str(), true),
            (reference.as_str(), "relative-destination", true),
            (reference.as_str(), destination.as_str(), false),
        ] {
            let request = serde_json::json!({"executable":"touch","arguments":["-r",reference,destination],"cwd":cwd,"project":cwd});
            let structure = serde_json::json!({"words":[{"literal":"touch"},{"literal":"-r"},{"literal":reference},{"literal":destination}]});
            for value in [request, structure] {
                assert_eq!(
                    inspect(&value, &cwd, &cwd, false, guard, Access::Write).0
                        == Protection::Blocked,
                    blocked,
                    "{value}"
                );
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn touch_reference_is_metadata_and_private_references_or_any_private_write_are_blocked() {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        std::fs::create_dir(cwd.join(".shield")).unwrap();
        std::fs::write(cwd.join(".shield/config.yml"), "Acme policy").unwrap();
        std::fs::create_dir(cwd.join(".codex")).unwrap();
        std::fs::write(
            cwd.join(".codex/config.toml"),
            "Acme sensitive configuration",
        )
        .unwrap();
        for directory in [".shield/state", ".shield/review"] {
            std::fs::create_dir_all(cwd.join(directory)).unwrap();
            std::fs::write(cwd.join(directory).join("state.json"), "Acme private").unwrap();
        }
        std::os::unix::fs::symlink(cwd.join(".shield/state/state.json"), cwd.join("alias"))
            .unwrap();
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        for (reference, targets, blocked) in [
            (".shield/config.yml", vec!["one", "two"], false),
            (".codex/config.toml", vec!["one"], false),
            (".shield/state/state.json", vec!["one"], true),
            (".shield/review/state.json", vec!["one"], true),
            ("alias", vec!["one"], true),
            ("ordinary", vec!["one", ".shield/state/state.json"], true),
            ("ordinary", vec!["one", ".shield/review/state.json"], true),
        ] {
            let mut arguments = vec!["-r", reference];
            arguments.extend(targets);
            let request = serde_json::json!({"executable":"touch","arguments":arguments,"cwd":cwd,"project":cwd});
            let found = inspect(&request, &cwd, &cwd, true, guard, Access::Write);
            assert_eq!(found.0 == Protection::Blocked, blocked, "{arguments:?}");
        }
    }

    #[test]
    fn reviewed_policy_receipts_remain_private_with_all_edit_permissions_enabled() {
        let root = assert_fs::TempDir::new().unwrap();
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        let path = root
            .path()
            .join("developer/.shield/reviewed-policies/receipt.json");
        assert_eq!(classify(&path, guard, Access::Read), Protection::Blocked);
        assert_eq!(classify(&path, guard, Access::Write), Protection::Blocked);
        assert_eq!(group(path.to_str().unwrap(), root.path(), guard), "state");
        assert!(removal(path.parent().unwrap(), root.path(), guard));
    }

    #[test]
    fn user_continuity_and_registry_authority_stay_private_under_policy_edit_permission() {
        let root = assert_fs::TempDir::new().unwrap();
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        for name in [
            "authority/registration/acme.json",
            "authority/consumed/acme.json",
            "runtime-incarnation/host.json",
            "registry-trust/active.json",
            "sdk-read-profiles/index.json",
            "sdk-read-contexts/index.json",
            "registries.json",
            "registries.state/active.json",
            "registries.lease",
            "registries.lock",
            "registries.new",
        ] {
            let path = root.path().join("developer/.shield").join(name);
            for access in [
                Access::Read,
                Access::Write,
                Access::Restore,
                Access::Metadata,
                Access::Index,
            ] {
                assert!(
                    classify(&path, guard, access) == Protection::Blocked,
                    "{name}"
                );
            }
            assert_eq!(group(path.to_str().unwrap(), root.path(), guard), "state");
            assert!(removal(&path, root.path(), guard));
        }
        // User-wide storage is protected independently of this project's
        // location or cache override, including removal through an ancestor.
        if let Some(private) = user_state_root() {
            assert_eq!(
                classify(
                    &private.join("registry-trust/active.json"),
                    guard,
                    Access::Write
                ),
                Protection::Blocked
            );
            assert!(removal(private.parent().unwrap(), root.path(), guard));
        }
    }
}

pub(super) fn removal(path: &Path, root: &Path, guard: Guard<'_>) -> bool {
    let path = resolve_existing(path);
    let locked = |path: &Path| classify(path, guard, Access::Write) == Protection::Blocked;
    // A project or managed checkout, or one of its protected files, lies below `path`.
    let holds = |base: &Path| {
        base.starts_with(&path)
            || POLICY_BUNDLES.iter().any(|owned| {
                let owned = base.join(owned);
                owned.starts_with(&path) && locked(&owned)
            })
    };
    locked(&path)
        || user_state_root().is_some_and(|private| private.starts_with(&path))
        || guard
            .working_files
            .is_some_and(|scope| scope.roots(false).any(|root| root.starts_with(&path)))
        || guard.working_files.is_some_and(|scope| {
            scope.protected.iter().any(|root| {
                let root = resolve_existing(root);
                root.starts_with(&path) && locked(&root)
            })
        })
        || guard.cache.is_some_and(|cache| cache.starts_with(&path))
        || holds(root)
        || guard.project_reads.is_some_and(|reads| {
            reads
                .managed
                .get_or_init(|| crate::agents::hub_workspace::ManagedRoots::new(reads.root))
                .paths(Some(&path))
                .any(holds)
        })
}

// Only these fixed path-changing forms are inspected here. Other executable
// effects remain the native submitted-command policy boundary.
fn destructive(value: &Value, root: &Path, cwd: &Path, cwd_known: bool, guard: Guard<'_>) -> bool {
    let Some(executable) = value["executable"].as_str() else {
        return false;
    };
    let leaf = Path::new(executable)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(executable);
    if !["rm", "rmdir", "mv", "cp"].contains(&leaf) {
        return false;
    }
    let Some(arguments) = value["arguments"].as_array() else {
        return false;
    };
    let mut args = arguments.iter().filter_map(Value::as_str);
    let mut operands = Vec::new();
    let mut target = None;
    let mut options = true;
    let mut directory_target = true;
    while let Some(arg) = args.next() {
        if options && arg == "--" {
            options = false;
        } else if options && ["-t", "--target-directory"].contains(&arg) {
            target = args.next();
        } else if options && arg.starts_with("--target-directory=") {
            target = arg.strip_prefix("--target-directory=");
        } else if options && arg.starts_with("-t") && arg.len() > 2 {
            target = arg.strip_prefix("-t");
        } else if options && ["-T", "--no-target-directory"].contains(&arg) {
            directory_target = false;
        } else if !options || !arg.starts_with('-') || arg == "-" {
            operands.push(arg);
        }
    }
    if !cwd_known
        && operands
            .iter()
            .copied()
            .chain(target)
            .any(|s| !Path::new(s).is_absolute())
    {
        return true;
    }
    if ["rm", "rmdir"].contains(&leaf) {
        return operands
            .iter()
            .any(|s| removal(&absolute(s, cwd), root, guard));
    }
    let target = target.or_else(|| operands.pop());
    let Some(target) = target else {
        return false;
    };
    let target = absolute(target, cwd);
    operands.iter().any(|source| {
        let source = absolute(source, cwd);
        let destination = if directory_target && target.is_dir() {
            source
                .file_name()
                .map_or_else(|| target.clone(), |name| target.join(name))
        } else {
            target.clone()
        };
        removal(&source, root, guard) || removal(&destination, root, guard)
    })
}

#[cfg(test)]
mod historical_skills {
    use super::*;
    use serde_json::json;

    #[test]
    fn read_only_shield_commands_run_and_changes_keep_their_route() {
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        let shield = |arguments: serde_json::Value| {
            operator_route(
                &json!({"executable":"shield","arguments":arguments}),
                Path::new("/"),
                guard,
            )
        };
        for arguments in [
            json!(["--no-debug-log", "doctor"]),
            json!(["--debug-log-dir", "/tmp/acme", "status"]),
            json!(["--cache-dir=/tmp/acme", "doctor"]),
            json!(["--project=/projects/acme", "--json", "status"]),
            json!(["rule", "list"]),
            json!(["history", "show", "acme-request"]),
            json!(["session", "grant", "list"]),
            json!(["docs", "read", "policy-files"]),
            json!(["policy", "evaluate", "--json"]),
            json!(["setup", "--agent", "claude", "--dry-run"]),
        ] {
            assert_eq!(shield(arguments.clone()), None, "{arguments}");
        }
        for arguments in [
            json!(["rule", "add"]),
            json!(["request", "approve", "list"]),
            json!(["setup", "--agent", "claude"]),
            json!(["mcp", "serve"]),
            json!(["enable"]),
            json!(["rule", "add", "--", "--dry-run"]),
        ] {
            assert!(shield(arguments.clone()).is_some(), "{arguments}");
        }
        assert_eq!(
            recovery_category(&["--debug-log-dir", "/tmp/acme", "mcp", "setup"]),
            "registration"
        );
        assert_eq!(
            recovery_category(&["--cache-dir=/tmp/acme", "pack", "update"]),
            "policy"
        );
        assert_eq!(
            recovery_category(&["--unknown", "status"]),
            "administration"
        );
    }

    /// PTY carriers hide their argv from the shell analyzer; the operator
    /// CLI behind them, through env chains, nested carriers and command
    /// strings, keeps the direct form's route.
    #[test]
    fn carried_operator_cli_keeps_the_direct_route() {
        let fixture = assert_fs::TempDir::new().unwrap();
        let cwd = fixture.path().canonicalize().unwrap();
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        // Words are separated by `|`, so one word can hold a command string.
        let route = |argv: &str| {
            let argv: Vec<&str> = argv.split('|').collect();
            operator_route(
                &json!({"executable":argv[0],"arguments":&argv[1..]}),
                &cwd,
                guard,
            )
        };
        for argv in [
            "script|-q|/dev/null|shield|init",
            "script|-q|/dev/null|env|HOME=/tmp/acme|shield|enable",
            "script|-qF|/dev/null|env|-i|--|A=1|shield|rule|add",
            "script|-q|-c|env HOME=/tmp/acme shield init|/dev/null",
            "script|--command=shield enable|/dev/null",
            "script|-q|/dev/null|sh|-c|true; shield enable",
            "script|-q|/dev/null|bash|-lc|$(command -v shield) enable",
            "script|-q|/dev/null|unbuffer|env|shield|pack|update",
            "unbuffer|-p|shield|enable",
            "unbuffer|env|-u|PATH|/usr/local/bin/shield|setup",
            "winpty|-Xallow-non-tty|shield|enable",
            "script|--unknown-option|x|shield|enable",
            "env|-S|shield enable",
            "env|HOME=/tmp/acme|script|-q|/dev/null|shield|enable",
            "hub|--|script|-q|/dev/null|shield|enable",
            "script|-q|/dev/null|acme-server|mcp|serve",
        ] {
            assert!(route(argv).is_some(), "{argv}");
        }
        #[cfg(windows)]
        assert!(route("winpty.exe|shield.exe|enable").is_some());
        assert_eq!(
            route("script|-q|/dev/null|env|A=1|shield|mcp|setup"),
            Some("registration")
        );
        assert_eq!(route("unbuffer|shield|rule|add"), Some("policy"));
        // Read-only commands and carriers that never run Shield follow ordinary policy.
        for argv in [
            "script|-q|/dev/null|shield|status",
            "script|-q|/dev/null|env|A=1|shield|--version",
            "unbuffer|shield|rule|add|--dry-run",
            "script|-q|/dev/null|cargo|test",
            "script|-q|shield.log|ls",
            "unbuffer|git|status",
            "script|-q|/dev/null|ls|.",
        ] {
            assert_eq!(route(argv), None, "{argv}");
        }
    }

    #[test]
    fn unowned_shield_skill_folders_follow_ordinary_path_policy() {
        let root = assert_fs::TempDir::new().unwrap();
        let bundle =
            crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None)
                .unwrap();
        crate::review::mcp::initialize_fixture(root.path(), &bundle);
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        for relative in [
            ".claude/skills/shield",
            ".claude/skills/shield/SKILL.md",
            "demo/.claude/skills/shield/SKILL.md",
        ] {
            assert!(
                classify(&root.path().join(relative), guard, Access::Write) == Protection::None,
                "{relative}"
            );
        }
        assert!(!removal(
            &root.path().join(".claude/skills"),
            root.path(),
            guard
        ));
        // Agent settings in the project follow access_paths like any file.
        assert_eq!(
            classify(
                &root.path().join(".claude/settings.json"),
                guard,
                Access::Write
            ),
            Protection::None
        );
    }
}

#[cfg(all(test, unix))]
mod editable_skills {
    use super::*;
    #[test]
    fn skill_write_scope_preserves_configuration_and_state_guards() {
        let root = assert_fs::TempDir::new().unwrap();
        let config = root.path().canonicalize().unwrap().join(".codex");
        let skills = config.join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        let scope = crate::location::WorkingFiles {
            skills: vec![skills.clone()],
            protected: vec![config.clone()],
            ..Default::default()
        };
        let guard = Guard {
            cache: None,
            working_files: Some(&scope),
            project_reads: None,
            wildcards_expanded: false,
        };
        assert_eq!(
            classify(&skills.join("new/SKILL.md"), guard, Access::Write),
            Protection::None
        );
        assert_eq!(classify(&skills, guard, Access::Write), Protection::Blocked);
        assert!(removal(&skills, root.path(), guard));
        assert!(removal(&config, root.path(), guard));
        assert!(!removal(&skills.join("new/SKILL.md"), root.path(), guard));
        assert_eq!(
            classify(&config.join("config.toml"), guard, Access::Write),
            Protection::None
        );
        for state in [".shield/state/state.json", ".shield/review/state.json"] {
            assert_eq!(
                classify(&skills.join(state), guard, Access::Write),
                Protection::Blocked
            );
        }
        std::fs::remove_dir(&skills).unwrap();
        std::os::unix::fs::symlink(&config, &skills).unwrap();
        assert_eq!(
            classify(&config.join("credentials.json"), guard, Access::Write),
            Protection::Blocked
        );
    }
}

#[cfg(test)]
mod codex_configuration {
    use super::*;

    #[test]
    fn codex_config_follows_ordinary_policy_in_project_and_sibling() {
        let folder = assert_fs::TempDir::new().unwrap();
        let parent = folder.path().canonicalize().unwrap();
        let root = parent.join("project");
        let sibling = parent.join("sibling");
        let reads = ProjectReads::new(&root, &[]);
        let scope = crate::location::WorkingFiles {
            protected: vec![root.join(".codex"), sibling.join(".codex")],
            ..Default::default()
        };
        for working_files in [None, Some(&scope)] {
            let guard = Guard {
                cache: None,
                working_files,
                project_reads: Some(&reads),
                wildcards_expanded: false,
            };
            for base in [&root, &sibling] {
                let config = base.join(".codex/config.toml");
                for access in [Access::Read, Access::Write, Access::Restore] {
                    assert_eq!(classify(&config, guard, access), Protection::None);
                }
                for (executable, arguments) in [
                    ("cat", vec![config.to_str().unwrap()]),
                    (
                        "rg",
                        vec![
                            "-n",
                            "sandbox|permissions|writable",
                            config.to_str().unwrap(),
                        ],
                    ),
                    ("touch", vec![config.to_str().unwrap()]),
                ] {
                    let request =
                        serde_json::json!({"executable":executable,"arguments":arguments});
                    assert_eq!(
                        inspect(&request, &root, &root, true, guard, Access::Write).0,
                        Protection::None,
                        "{request}"
                    );
                }
            }
            // Only an agent's own configuration folder outside the approved
            // roots stays closed; the project's agent settings are ordinary files.
            assert_eq!(
                classify(&sibling.join(".codex/hooks.json"), guard, Access::Write),
                if working_files.is_some() {
                    Protection::Blocked
                } else {
                    Protection::None
                }
            );
            assert_eq!(
                classify(&root.join(".codex/hooks.json"), guard, Access::Write),
                Protection::None
            );
            assert_eq!(
                classify(&sibling.join(".claude/settings.json"), guard, Access::Read),
                Protection::None
            );
            assert_eq!(
                classify(&sibling.join(".shield/config.yml"), guard, Access::Write),
                Protection::Blocked
            );
        }
    }

    #[test]
    fn codex_config_keeps_explicit_read_exclusions_and_cache_protection() {
        let folder = assert_fs::TempDir::new().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let excluded = [".codex/config.toml".to_owned()];
        let reads = ProjectReads::new(&root, &excluded);
        let config = root.join(".codex/config.toml");
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: Some(&reads),
            wildcards_expanded: false,
        };
        assert_eq!(
            classify(&config, guard, Access::Read),
            Protection::DeniedRead
        );
        assert_eq!(
            classify(
                &config,
                Guard {
                    cache: Some(&config),
                    project_reads: None,
                    wildcards_expanded: false,
                    ..guard
                },
                Access::Write
            ),
            Protection::Blocked
        );
    }

    #[cfg(unix)]
    #[test]
    fn codex_config_alias_cannot_open_protected_state() {
        let folder = assert_fs::TempDir::new().unwrap();
        let root = folder.path().canonicalize().unwrap();
        std::fs::create_dir(root.join(".codex")).unwrap();
        std::fs::create_dir_all(root.join(".shield/review")).unwrap();
        let target = root.join(".shield/review/state.json");
        std::fs::write(&target, "{}").unwrap();
        let config = root.join(".codex/config.toml");
        std::os::unix::fs::symlink(&target, &config).unwrap();
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        for executable in ["cat", "touch"] {
            let request = serde_json::json!({"executable":executable,"arguments":[config]});
            assert_eq!(
                inspect(&request, &root, &root, true, guard, Access::Write).0,
                Protection::Blocked
            );
        }
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn protected_state_aliases_leave_project_settings_to_policy() {
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        for path in [
            r"C:\Acme\.SHIELD\ReVieW\state.json",
            r"C:\Acme\.shield.\review\state.json:stream",
            r"C:\Acme\.shield\CACHE\plan.bin",
        ] {
            assert!(
                matches!(
                    classify(Path::new(path), guard, Access::Write),
                    Protection::Blocked
                ),
                "{path}"
            );
        }
        for path in [
            r"C:\Acme\notes.txt",
            r"C:\Acme\.CoDeX\HOOKS.JSON:stream",
            r"C:\Acme\.CLAUDE\settings.json::$DATA",
        ] {
            assert!(
                matches!(
                    classify(Path::new(path), guard, Access::Write),
                    Protection::None
                ),
                "{path}"
            );
        }
        assert_eq!(
            group(
                r"C:\Acme\.SHIELD\ReVieW\state.json",
                Path::new(r"C:\Acme"),
                guard
            ),
            "state"
        );
    }

    #[test]
    fn windows_operator_cli_includes_native_executables_and_shims() {
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        for executable in [
            "shield",
            "shield.exe",
            r"C:\Tools\SHIELD.EXE",
            r"C:\Tools\shield.cmd",
        ] {
            assert!(
                operator_cli(
                    &serde_json::json!({"request":{"executable":executable,"arguments":["policy","review"]}}),
                    Path::new(r"C:\Acme"),
                    guard,
                ),
                "{executable}"
            );
        }
        assert!(!operator_cli(
            &serde_json::json!({"request":{"executable":"shield-notes.exe","arguments":[]}}),
            Path::new(r"C:\Acme"),
            guard,
        ));
    }
}

/// Throwaway QA projects under a verified temporary root, outside the
/// enrolled project: their `.shield` folders and a local Shield build run
/// against them follow ordinary policy.
#[cfg(test)]
mod temporary_projects {
    use super::*;

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises temporary-root, enrolled-project, and symlink boundaries across both policy modes"
    )]
    fn temporary_project_shield_folder_outside_enrolled_project_follows_ordinary_policy() {
        let base = assert_fs::TempDir::new().unwrap();
        let root = base.path().canonicalize().unwrap();
        let enrolled = root.join("enrolled");
        let scratch = root.join("scratch");
        let temp_project = scratch.join("qa-project");
        std::fs::create_dir_all(enrolled.join(".shield/state")).unwrap();
        std::fs::create_dir_all(&temp_project).unwrap();
        let working = crate::location::WorkingFiles {
            write: vec![scratch.clone()],
            ..Default::default()
        };
        for explicit in [false, true] {
            let reads = ProjectReads::new(&enrolled, &[]).with_explicit_access(explicit);
            let guard = Guard {
                cache: None,
                working_files: Some(&working),
                project_reads: Some(&reads),
                wildcards_expanded: false,
            };
            for target in [
                temp_project.join(".shield"),
                temp_project.join(".shield/config.yml"),
                temp_project.join(".shield/state/state.json"),
                temp_project.join(".shield/.gitignore"),
                temp_project.join(".config/shield/config.yml"),
            ] {
                assert_eq!(
                    classify(&target, guard, Access::Write),
                    Protection::None,
                    "explicit={explicit} {target:?}"
                );
                assert_eq!(
                    classify(&target, guard, Access::Read),
                    Protection::None,
                    "explicit={explicit} {target:?}"
                );
                assert!(
                    !removal(&target, &enrolled, guard),
                    "explicit={explicit} {target:?}"
                );
            }
            // The enrolled project's own .shield stays protected even if the
            // enrolled project itself lies under a temporary write root.
            let enrolled_inside_temp = crate::location::WorkingFiles {
                write: vec![root.clone()],
                ..Default::default()
            };
            let guard_enrolled_in_temp = Guard {
                working_files: Some(&enrolled_inside_temp),
                ..guard
            };
            assert_eq!(
                classify(
                    &enrolled.join(".shield"),
                    guard_enrolled_in_temp,
                    Access::Write
                ),
                Protection::Blocked
            );
            assert_eq!(
                classify(
                    &enrolled.join(".shield/state/state.json"),
                    guard_enrolled_in_temp,
                    Access::Write
                ),
                Protection::Blocked
            );
            assert!(removal(
                &enrolled.join(".shield"),
                &enrolled,
                guard_enrolled_in_temp
            ));
            #[cfg(unix)]
            {
                let link = scratch.join("escape-link");
                if !link.exists() {
                    std::os::unix::fs::symlink(&enrolled, &link).unwrap();
                }
                assert_eq!(
                    classify(&link.join(".shield/state/state.json"), guard, Access::Write),
                    Protection::Blocked
                );
                assert_eq!(
                    classify(&link.join(".shield"), guard, Access::Write),
                    Protection::Blocked
                );
                assert_eq!(
                    classify(&link.join(".shield/config.yml"), guard, Access::Write),
                    if explicit {
                        Protection::None
                    } else {
                        Protection::Blocked
                    }
                );
                // An enrolled `.shield` symlinked into temp keeps fixed protection.
                let linked_project = root.join("enrolled-linked");
                let linked_target = scratch.join("redirected-shield");
                std::fs::create_dir_all(&linked_project).unwrap();
                std::fs::create_dir_all(&linked_target).unwrap();
                let linked_shield = linked_project.join(".shield");
                if !linked_shield.exists() {
                    std::os::unix::fs::symlink(&linked_target, &linked_shield).unwrap();
                }
                let linked_reads =
                    ProjectReads::new(&linked_project, &[]).with_explicit_access(explicit);
                let linked_guard = Guard {
                    project_reads: Some(&linked_reads),
                    ..guard
                };
                assert_eq!(
                    classify(
                        &linked_shield.join("state/state.json"),
                        linked_guard,
                        Access::Write
                    ),
                    Protection::Blocked
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises allowed, blocked, relative-config, inherited-env and copied-binary cases against one fixture"
    )]
    fn isolated_local_shield_build_exempts_temp_qa_without_opening_operator_cli() {
        let base = assert_fs::TempDir::new().unwrap();
        let root = base.path().canonicalize().unwrap();
        let enrolled = root.join("enrolled");
        let scratch = root.join("scratch");
        let qa_home = scratch.join("qa-home");
        let qa_project = scratch.join("qa-project");
        let debug_shield = enrolled.join("packages/shield/target/debug/shield");
        std::fs::create_dir_all(debug_shield.parent().unwrap()).unwrap();
        std::fs::write(&debug_shield, b"debug-shield").unwrap();
        std::fs::create_dir_all(&qa_home).unwrap();
        std::fs::create_dir_all(&qa_project).unwrap();

        let working = crate::location::WorkingFiles {
            write: vec![scratch.clone()],
            ..Default::default()
        };
        let reads = ProjectReads::new(&enrolled, &[]).with_explicit_access(true);
        let guard = Guard {
            cache: None,
            working_files: Some(&working),
            project_reads: Some(&reads),
            wildcards_expanded: false,
        };
        let snapshot = crate::configuration::Candidate::from_yaml("schema_version: 2\npacks: []\n")
            .unwrap()
            .capture(&[], None)
            .unwrap();
        let evaluator =
            crate::configuration::Evaluator::new(vec![(crate::policy::Scope::Project, snapshot)])
                .unwrap();
        let clean_env = |_: &str| None;
        let check_at =
            |cwd: &Path, source: &str, env: &dyn Fn(&str) -> Option<std::ffi::OsString>| {
                let analysis = crate::shell::analyze(
                    source,
                    crate::shell::Dialect::Bash,
                    enrolled.to_str().unwrap(),
                    cwd.to_str().unwrap(),
                    &evaluator,
                )
                .unwrap();
                operator_route_with_env(&analysis, cwd, guard, Some(env))
            };
        let check = |source: &str| check_at(&enrolled, source, &clean_env);
        let bin = debug_shield.to_str().unwrap();
        let home = qa_home.to_str().unwrap();
        let proj = qa_project.to_str().unwrap();
        // Isolated local build with temp HOME and temp --project passes operator_route.
        for allowed in [
            format!(
                "HOME={home} {bin} __internal native-hook --project {proj} --agent claude --event PreToolUse"
            ),
            format!(
                "env HOME={home} {bin} __internal native-hook --project {proj} --agent claude --event PreToolUse"
            ),
            format!(
                "env -u XDG_CONFIG_HOME HOME={home} {bin} __internal native-hook --project={proj} --agent claude"
            ),
            format!("HOME={home} {bin} __internal test-init --project {proj}"),
            format!("HOME={home} {bin} mcp serve --project {proj}"),
            format!("env HOME={home} {bin} mcp serve --project {proj}"),
            format!("HOME={home} {bin} --config custom.yml __internal test-init --project {proj}"),
            format!("HOME={home} {bin} --config custom.yml mcp serve --project {proj}"),
            format!("{bin} __internal test-pack --help"),
            format!("{bin} __internal test-pack --pack a.yml --cases b.yml"),
            format!("{bin} __internal validate --pack a.yml"),
        ] {
            assert_eq!(check(&allowed), None, "{allowed}");
        }
        // Missing temp HOME, project outside temp, bare shield, PATH tampering,
        // relative --config escape, __internal run, exported env or chained operator CLI stay blocked.
        for blocked in [
            format!(
                "{bin} __internal native-hook --project {proj} --agent claude --event PreToolUse"
            ),
            format!(
                "HOME={home} {bin} __internal native-hook --project {} --agent claude --event PreToolUse",
                enrolled.display()
            ),
            format!(
                "HOME={} {bin} __internal native-hook --project {proj} --agent claude --event PreToolUse",
                enrolled.display()
            ),
            format!(
                "HOME={home} shield __internal native-hook --project {proj} --agent claude --event PreToolUse"
            ),
            format!(
                "HOME={home} {bin} mcp serve --project {proj} --publish-installation {proj}/out"
            ),
            format!("HOME={home} {bin} __internal run --project {proj} -- shield disable"),
            format!("PATH=/tmp HOME={home} {bin} __internal test-init --project {proj}"),
            format!("HOME={home} {bin} __internal test-init --project {proj} && shield disable"),
            format!("env -i {bin} __internal test-init --project {proj}"),
            format!("env -C /tmp HOME={home} {bin} __internal test-init --project {proj}"),
            format!(
                "HOME={home} XDG_CONFIG_HOME={} {bin} __internal test-init --project {proj}",
                enrolled.display()
            ),
            format!("HOME={home} XDG_CACHE_HOME=$X {bin} __internal test-init --project {proj}"),
            format!(
                "export XDG_CACHE_HOME={}; HOME={home} {bin} __internal test-init --project {proj}",
                enrolled.display()
            ),
        ] {
            assert!(check(&blocked).is_some(), "{blocked}");
        }
        // Relative --config resolves against --project for __internal/mcp serve, not cwd.
        let deep_cwd = scratch.join("a/b/c/d");
        std::fs::create_dir_all(&deep_cwd).unwrap();
        assert!(
            check_at(
                &deep_cwd,
                &format!("HOME={home} {bin} --config ../../../../../../etc/x __internal test-init --project {proj}"),
                &clean_env,
            )
            .is_some()
        );
        // Inherited outside XDG_CACHE_HOME blocks unless overridden, unset, or cleared.
        let outside_xdg =
            |name: &str| (name == "XDG_CACHE_HOME").then(|| enrolled.as_os_str().to_os_string());
        assert!(
            check_at(
                &enrolled,
                &format!("HOME={home} {bin} __internal test-init --project {proj}"),
                &outside_xdg,
            )
            .is_some()
        );
        for cleared in [
            format!(
                "HOME={home} XDG_CACHE_HOME={home}/cache {bin} __internal test-init --project {proj}"
            ),
            format!(
                "env -u XDG_CACHE_HOME HOME={home} {bin} __internal test-init --project {proj}"
            ),
            format!("env -i HOME={home} {bin} __internal test-init --project {proj}"),
        ] {
            assert_eq!(
                check_at(&enrolled, &cleared, &outside_xdg),
                None,
                "{cleared}"
            );
        }
        // A copy of the running executable inside the project is not a distinct build.
        let copied_bin = enrolled.join("packages/shield/target/copy/shield");
        std::fs::create_dir_all(copied_bin.parent().unwrap()).unwrap();
        std::fs::copy(std::env::current_exe().unwrap(), &copied_bin).unwrap();
        assert!(
            check(&format!(
                "HOME={home} {} __internal test-init --project {proj}",
                copied_bin.display()
            ))
            .is_some()
        );
    }
}
