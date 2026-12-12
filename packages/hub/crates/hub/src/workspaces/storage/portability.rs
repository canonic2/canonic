//! Project-relative registry locations. Persisted state names folders by path
//! only: locations inside the project relative to it, sibling folders beside
//! it as `../name`, and nothing records a native identity. Opaque payloads and
//! frozen plans retain their original bytes.

#[cfg(unix)]
use super::{Entry, Format, VERSION};
use super::{Error, Path, PathBuf, Registry, Result};
use crate::execution::process::model::Plan;
use crate::workspaces::model::Binding;
use std::{path::Component, sync::Arc};

pub(super) type NodePlans = crate::workspaces::model::Records<Arc<Plan>>;

/// Convert locations to their portable form and drop runtime identities for
/// durable storage.
pub(super) fn stored(project: &Path, mut stored: Registry) -> Registry {
    store_paths(project, &mut stored);
    // A project path that is not Unicode keeps its node plans absolute.
    let _ = node_plans(&mut stored, project, true);
    stored
}

pub(super) fn store_paths(project: &Path, state: &mut Registry) {
    visit(
        state,
        &mut |path| {
            *path = portable(project, path);
            Ok(())
        },
        true,
    )
    .expect("relativizing typed paths cannot fail");
}

/// Placeholders a frozen document records in place of the project root and
/// of a checkout outside it. Paths and environment values cannot hold NUL.
const PROJECT: &str = "\u{0}project\u{0}";
const CHECKOUT: &str = "\u{0}checkout\u{0}";

/// Rewrites a frozen document (a launch plan or generation receipt) for
/// storage: every occurrence of the checkout outside the project and of the
/// project root, including inside environment values, becomes a placeholder,
/// and recorded folder identities are dropped. `checkout_field` names the
/// object holding the checkout binding, which records its portable path.
pub(crate) fn freeze(
    value: &mut serde_json::Value,
    project: &Path,
    checkout: Option<&Path>,
) -> Result<()> {
    let project_text = text(project)?;
    let checkout_text = checkout
        .filter(|checkout| !checkout.starts_with(project))
        .map(text)
        .transpose()?;
    strings(value, &mut |item| {
        let item = checkout_text
            .as_deref()
            .and_then(|from| replace_path(item, from, CHECKOUT))
            .unwrap_or_else(|| item.to_owned());
        replace_path(&item, &project_text, PROJECT).unwrap_or(item)
    });
    if let Some(checkout) = checkout {
        value["checkout"]["path"] = serde_json::json!(portable(project, checkout));
    }
    Ok(())
}

/// Resolves a document [`freeze`] wrote against the current project root. A
/// checkout far from the project keeps its absolute path, which replaces its
/// placeholder. A document holding no placeholder is unchanged, so thawing a
/// resolved document is harmless.
pub(crate) fn thaw(value: &mut serde_json::Value, project: &Path) -> Result<()> {
    let checkout = match value["checkout"]["path"].as_str() {
        Some(recorded) if Path::new(recorded).is_relative() => {
            if !admissible(Path::new(recorded)) {
                return Err(escapes());
            }
            let checkout = join(project, Path::new(recorded));
            value["checkout"]["path"] = serde_json::json!(checkout);
            checkout.to_str().map(str::to_owned)
        }
        Some(recorded) => Some(recorded.to_owned()),
        None => None,
    };
    let project_text = project.to_str();
    let mut unresolved = false;
    strings(value, &mut |item| {
        let mut item = item.to_owned();
        for (placeholder, path) in [(PROJECT, project_text), (CHECKOUT, checkout.as_deref())] {
            if item.contains(placeholder) {
                match path {
                    Some(path) => item = item.replace(placeholder, path),
                    None => unresolved = true,
                }
            }
        }
        item
    });
    if unresolved {
        return Err(Error::new(
            "path_encoding",
            "a stored plan names a project or checkout path that is not Unicode",
        ));
    }
    Ok(())
}

fn text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::new("path_encoding", "project path is not Unicode"))
}

/// Rewrites every string; drops `identity` beside `path` in bindings.
fn strings(value: &mut serde_json::Value, map: &mut impl FnMut(&str) -> String) {
    match value {
        serde_json::Value::String(item) => *item = map(item),
        serde_json::Value::Array(items) => {
            for item in items {
                strings(item, map);
            }
        }
        serde_json::Value::Object(object) => {
            if object.len() == 2 && object.contains_key("path") {
                object.remove("identity");
            }
            for item in object.values_mut() {
                strings(item, map);
            }
        }
        _ => {}
    }
}

/// `text` with each whole-path occurrence of `from` replaced by `to`: the
/// match starts the string or follows a separator, and ends the string or
/// precedes one, so `/work/acme` never matches inside `/work/acme-2`.
fn replace_path(text: &str, from: &str, to: &str) -> Option<String> {
    let name = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '/');
    if from.is_empty() {
        return None;
    }
    let mut result = String::new();
    let mut copied = 0;
    for (index, _) in text.match_indices(from) {
        if index < copied {
            continue;
        }
        let before = text[..index].chars().next_back();
        let after = text[index + from.len()..].chars().next();
        if before.is_none_or(|c| !name(c)) && after.is_none_or(|c| c == '/' || !name(c)) {
            result.push_str(&text[copied..index]);
            result.push_str(to);
            copied = index + from.len();
        }
    }
    (copied > 0).then(|| {
        result.push_str(&text[copied..]);
        result
    })
}

/// `path` relative to `project` when it is inside the project or beside it,
/// below the project's parent folder; otherwise the external path itself.
pub(crate) fn portable(project: &Path, path: &Path) -> PathBuf {
    if path.is_relative() {
        return path.to_owned();
    }
    if let Ok(relative) = path.strip_prefix(project) {
        return if relative.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            relative.to_owned()
        };
    }
    match project.parent() {
        Some(parent)
            if parent.parent().is_some()
                && path.starts_with(parent)
                && path != parent
                && path
                    .components()
                    .all(|part| !matches!(part, Component::ParentDir | Component::CurDir)) =>
        {
            crate::workspaces::project::relative(project, path).unwrap_or_else(|| path.to_owned())
        }
        _ => path.to_owned(),
    }
}

/// Lend `plans` as the stored node plans without copying retained registry
/// data; both maps are swapped back afterwards.
/// Restore resolved locations even when encoding or durable publication fails.
pub(super) fn with_stored<T>(
    project: &Path,
    state: &mut Registry,
    plans: &mut NodePlans,
    use_stored: impl FnOnce(&Registry) -> Result<T>,
) -> Result<T> {
    validate(state)?;
    store_paths(project, state);
    std::mem::swap(&mut state.node_plans, plans);
    let result = use_stored(state);
    std::mem::swap(&mut state.node_plans, plans);
    resolve_paths(project, state)?;
    result
}

/// A stored relative location: `.`, a path inside the project, or one
/// leading `..` followed by a sibling folder's path.
fn admissible(path: &Path) -> bool {
    let mut parts = path.components().peekable();
    if parts.peek().is_none() {
        return false;
    }
    if parts.peek() == Some(&Component::ParentDir) {
        parts.next();
        if parts.peek().is_none() {
            return false;
        }
    }
    let rest: Vec<_> = parts.collect();
    rest == [Component::CurDir] || rest.iter().all(|part| matches!(part, Component::Normal(_)))
}

fn escapes() -> Error {
    Error::new(
        "corrupt_state",
        "relative registry location is neither inside the project nor beside it",
    )
}

/// Resolve only typed location fields against the current project root.
/// Literal command text and external paths are untouched.
pub(super) fn resolve(project: &Path, state: &mut Registry) -> Result<()> {
    resolve_paths(project, state)?;
    node_plans(state, project, false)
}

pub(super) fn resolve_paths(project: &Path, state: &mut Registry) -> Result<()> {
    visit(
        state,
        &mut |path| {
            if path.is_relative() {
                if !admissible(path) {
                    return Err(escapes());
                }
                *path = join(project, path);
            }
            Ok(())
        },
        false,
    )
}

/// `project` joined with an admissible relative location, lexically.
pub(crate) fn join(project: &Path, relative: &Path) -> PathBuf {
    let mut path = project.to_owned();
    for part in relative.components() {
        match part {
            Component::ParentDir => {
                path.pop();
            }
            Component::Normal(name) => path.push(name),
            _ => {}
        }
    }
    path
}

/// Reject malformed relative locations before a writer appends any durable
/// journal entry.
pub(super) fn validate(state: &mut Registry) -> Result<()> {
    visit(
        state,
        &mut |path| {
            if path.is_relative() && !admissible(path) {
                return Err(escapes());
            }
            Ok(())
        },
        false,
    )
}

/// Inspection adapts typed locations in memory without publishing state.
pub(super) fn view(root: &Path, state: &mut Registry) -> Result<()> {
    let root = root.canonicalize()?;
    let project = super::super::project::root_of(&root);
    let old = (state.version == 8)
        .then(|| {
            state
                .projects
                .values()
                .next()
                .map(|p| p.source.path.clone())
        })
        .flatten();
    if let Some(old) = old {
        *state = stored(&old, state.clone());
    }
    resolve(project, state)
}

/// Converts format 8 or 9 state, called under the writer lease after complete
/// checksum validation: the registry keeps every record, stores paths in
/// their portable form, drops native identities, and the format header drops
/// the state folder's identity. Returns whether anything was converted.
/// Earlier operations retired as `copied_instance` remain failed history.
#[cfg(unix)]
pub(super) fn migrate(root: &Path, format: &mut Format, entry: &mut Entry) -> Result<bool> {
    if format.version == VERSION {
        return Ok(false);
    }
    let previous = entry.digest.clone();
    let mut state = entry.state.clone();
    view(root, &mut state)?;
    let project = super::super::project::root_of(root);
    state.version = VERSION;
    state.sequence = state
        .sequence
        .checked_add(1)
        .ok_or_else(|| Error::new("state_limit", "sequence exhausted"))?;
    let mut state = stored(project, state);
    // Settled work leaves the registry for its workspace's history before
    // the converted record set is staged.
    crate::workspaces::removal::retention::archive_for_migration(&mut state, root);
    validate(&mut state)?;
    super::check_rewrite(&state, &state)?;
    entry.version = VERSION;
    entry.previous = previous;
    entry.digest = super::digest(&format.root_id, &entry.previous, &state)?;
    entry.state = state;
    format.version = VERSION;
    format.identity = None;
    Ok(true)
}

/// Rewrites the links of live workspaces outside the project in their
/// relative form after a conversion. A link Hub may not write, or one naming
/// another workspace, stays as it is; discovery still follows it.
#[cfg(unix)]
pub(super) fn relink(root: &Path, root_id: &str, state: &Registry) {
    let location = crate::workspaces::project::Location {
        root: super::super::project::root_of(root).to_owned(),
        state: root.to_owned(),
        linked_checkout: None,
    };
    for workspace in state.workspaces.values() {
        if workspace.removal.is_some()
            || workspace.checkout.path.starts_with(&location.root)
            || !crate::workspaces::project::link_owner(&workspace.checkout.path)
                .is_ok_and(|owner| owner == Some((root_id.to_owned(), workspace.id.clone())))
        {
            continue;
        }
        if let Err(error) = crate::workspaces::project::link(
            &workspace.checkout.path,
            &location,
            root_id,
            &workspace.id,
        ) {
            eprintln!(
                "hub: the link in {} keeps its earlier form: {error}",
                workspace.checkout.path.display()
            );
        }
    }
}

fn binding(
    value: &mut Binding,
    map: &mut dyn FnMut(&mut PathBuf) -> Result<()>,
    clear: bool,
) -> Result<()> {
    if clear {
        value.stored();
    }
    map(&mut value.path)
}

/// Visit every typed location; with `clear` (storing), also drop runtime
/// identities. Storing leaves host port-lease folders where they are.
fn visit(
    state: &mut Registry,
    map: &mut impl FnMut(&mut PathBuf) -> Result<()>,
    clear: bool,
) -> Result<()> {
    // Locations are in no index entry, so the indexes stay as they are.
    state
        .projects
        .try_for_each_mut_keeping_index(|project| project.locations(map, clear))?;
    state
        .workspaces
        .try_for_each_mut_keeping_index(|workspace| workspace.locations(map, clear))?;
    state
        .operations
        .try_for_each_mut_keeping_index(|operation| operation.locations(map, clear))?;
    state
        .planning
        .try_for_each_mut_keeping_index(|reference| reference.locations(map, clear))?;
    state
        .runs
        .try_for_each_mut_keeping_index(|run| run.locations(map, clear))
}

/// A registry record whose stored form can differ from its resolved form.
pub(super) trait Stored: Clone {
    /// Visit this record's typed locations; see [`visit`].
    fn locations(
        &mut self,
        _map: &mut dyn FnMut(&mut PathBuf) -> Result<()>,
        _clear: bool,
    ) -> Result<()> {
        Ok(())
    }

    /// This record as a reader of its stored form holds it: locations
    /// resolved from their portable form, without runtime identities.
    fn committed(&self, project: &Path) -> Result<Self> {
        let mut record = self.stored(project)?;
        record.locations(
            &mut |path| {
                if path.is_relative() {
                    *path = join(project, path);
                }
                Ok(())
            },
            false,
        )?;
        Ok(record)
    }

    /// This record as storage writes it: portable locations, no runtime
    /// identities, every relative location admissible.
    fn stored(&self, project: &Path) -> Result<Self> {
        let mut record = self.clone();
        record.locations(
            &mut |path| {
                *path = portable(project, path);
                Ok(())
            },
            true,
        )?;
        record.locations(
            &mut |path| {
                if path.is_relative() && !admissible(path) {
                    return Err(escapes());
                }
                Ok(())
            },
            false,
        )?;
        Ok(record)
    }
}

impl Stored for String {}
impl Stored for u64 {}
impl Stored for Vec<String> {}
impl Stored for Vec<crate::workspaces::model::ExecutionHost> {}
impl Stored for crate::execution::graph::Execution {}
impl Stored for crate::execution::graph::Instance {}
impl Stored for crate::workspaces::manager::control::Record {}
impl Stored for crate::workspaces::closure::Record {}
impl Stored for crate::workspaces::model::HistoryRef {}

impl Stored for crate::workspaces::model::Project {
    fn locations(
        &mut self,
        map: &mut dyn FnMut(&mut PathBuf) -> Result<()>,
        clear: bool,
    ) -> Result<()> {
        binding(&mut self.source, map, clear)
    }
}

impl Stored for crate::features::task::storage::Reference {
    fn locations(
        &mut self,
        map: &mut dyn FnMut(&mut PathBuf) -> Result<()>,
        clear: bool,
    ) -> Result<()> {
        binding(&mut self.directory, map, clear)
    }
}

impl Stored for crate::workspaces::model::Workspace {
    fn locations(
        &mut self,
        map: &mut dyn FnMut(&mut PathBuf) -> Result<()>,
        clear: bool,
    ) -> Result<()> {
        let workspace = self;
        binding(&mut workspace.checkout, map, clear)?;
        if clear && let Some(receipt) = &mut workspace.data_receipt {
            *receipt = crate::workspaces::model::Identity::default();
        }
        if let Some(directory) = &mut workspace.git_directory {
            binding(directory, map, clear)?;
        }
        if let Some(receipt) = &mut workspace.git_receipt {
            for directory in [
                &mut receipt.directory,
                &mut receipt.administration,
                &mut receipt.common,
            ] {
                binding(directory, map, clear)?;
            }
        }
        if let Some(receipt) = &mut workspace.gate_receipt {
            if clear {
                receipt.clear_identities();
            }
            receipt.map_locations(map)?;
        }
        for directory in workspace.paths.values_mut() {
            binding(directory, map, clear)?;
        }
        Ok(())
    }
}

impl Stored for crate::workspaces::model::Operation {
    fn locations(
        &mut self,
        map: &mut dyn FnMut(&mut PathBuf) -> Result<()>,
        clear: bool,
    ) -> Result<()> {
        let operation = self;
        if let Some(arguments) = &mut operation.arguments {
            if let Some(selection) = &mut arguments.selection {
                map(&mut selection.request.caller)?;
                binding(&mut selection.copy_source, map, clear)?;
            }
            binding(&mut arguments.project, map, clear)?;
            binding(&mut arguments.checkout, map, clear)?;
            if let Some(intent) = &mut arguments.git {
                for directory in [
                    &mut intent.request_source,
                    &mut intent.source,
                    &mut intent.common,
                    &mut intent.parent,
                ] {
                    binding(directory, map, clear)?;
                }
                map(&mut intent.destination)?;
            }
            if let Some(intent) = &mut arguments.gate {
                binding(&mut intent.source, map, clear)?;
                if let Some(parent) = &mut intent.parent {
                    binding(parent, map, clear)?;
                }
                map(&mut intent.destination)?;
            }
        }
        if let Some(inventory) = operation
            .cleanup
            .as_mut()
            .and_then(|cleanup| cleanup.inventory.as_mut())
        {
            map(inventory)?;
        }
        Ok(())
    }
}

impl Stored for crate::execution::process::model::Run {
    fn locations(
        &mut self,
        map: &mut dyn FnMut(&mut PathBuf) -> Result<()>,
        clear: bool,
    ) -> Result<()> {
        let run = self;
        map(&mut run.plan_path)?;
        if let Some(receipt) = &mut run.storage {
            for directory in [&mut receipt.root, &mut receipt.data, &mut receipt.directory]
                .into_iter()
                .chain(receipt.services.values_mut())
                .chain(receipt.paths.values_mut())
            {
                binding(directory, map, clear)?;
            }
        }
        // Host port leases belong to the user, not the project's folder
        // group: storing keeps their absolute path even beside the project.
        // Reading still resolves a relative one an earlier write stored.
        for lease in run.ports.values_mut() {
            if clear {
                lease.directory.stored();
            } else {
                map(&mut lease.directory.path)?;
            }
        }
        Ok(())
    }
}

/// The stored form of one node plan the writer has not stored before.
pub(super) fn stored_plan(project: &Path, plan: &Arc<Plan>) -> Arc<Plan> {
    let mut stored = Arc::clone(plan);
    // Keep absolute plans on non-Unicode projects, as in `stored`.
    let _ = convert_plan(&mut stored, project, true);
    stored
}

/// The resolved form of a stored node plan, as the registry holds it.
pub(super) fn resolved_plan(project: &Path, plan: &Arc<Plan>) -> Result<Arc<Plan>> {
    let mut resolved = Arc::clone(plan);
    convert_plan(&mut resolved, project, false)?;
    Ok(resolved)
}

/// Node plans held in the registry use the same stored form as plan files.
/// A plan with a relative checkout is already frozen. A far checkout stays
/// absolute in both forms; freezing it again finds nothing to replace, and
/// thawing a resolved plan changes nothing, so loading always thaws.
fn node_plans(state: &mut Registry, project: &Path, store: bool) -> Result<()> {
    state
        .node_plans
        .try_for_each_mut_keeping_index(|plan| convert_plan(plan, project, store))
}

fn convert_plan(plan: &mut Arc<Plan>, project: &Path, store: bool) -> Result<()> {
    if store && plan.checkout.path.is_relative() {
        return Ok(());
    }
    let mut value = serde_json::to_value(plan.as_ref())?;
    if store {
        freeze(&mut value, project, Some(&plan.checkout.path))?;
    } else {
        thaw(&mut value, project)?;
    }
    *plan = Arc::new(serde_json::from_value(value)?);
    Ok(())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::workspaces::model::{Identity, Project};

    fn project_record(path: &str) -> Project {
        Project {
            id: "1".repeat(32),
            source: Binding {
                path: PathBuf::from(path),
                identity: Identity {
                    device: 1,
                    inode: 2,
                    volume: None,
                    birth: None,
                },
            },
            label: Some("original".into()),
        }
    }

    #[test]
    fn portable_encoding_borrows_retained_payloads_and_restores_paths_after_failure() {
        let mut state = Registry::default();
        for index in 0..100 {
            let id = format!("{index:032x}");
            let mut record = project_record("/projects/acme");
            record.id.clone_from(&id);
            record.label = Some("retained history".repeat(100));
            state.projects.insert(id, record);
        }
        let label = |state: &Registry| {
            state
                .projects
                .values()
                .next()
                .unwrap()
                .label
                .as_ref()
                .unwrap()
                .as_ptr()
        };
        let pointer = label(&state);
        let result: Result<()> = with_stored(
            Path::new("/projects/acme"),
            &mut state,
            &mut NodePlans::new(),
            |stored| {
                assert_eq!(label(stored), pointer);
                assert!(
                    stored
                        .projects
                        .values()
                        .all(|p| p.source.path == Path::new(".") && p.source.identity.is_unset())
                );
                Err(Error::new("injected_failure", "encoding failed"))
            },
        );
        assert_eq!(result.unwrap_err().code, "injected_failure");
        assert!(
            state
                .projects
                .values()
                .all(|p| p.source.path == Path::new("/projects/acme"))
        );
        assert_eq!(label(&state), pointer);
    }

    #[test]
    fn stored_locations_are_relative_inside_and_beside_the_project_only() {
        let project = Path::new("/work/acme");
        assert_eq!(portable(project, project), Path::new("."));
        assert_eq!(
            portable(project, Path::new("/work/acme/.gate/worktrees/a")),
            Path::new(".gate/worktrees/a")
        );
        assert_eq!(
            portable(project, Path::new("/work/acme-feature")),
            Path::new("../acme-feature")
        );
        assert_eq!(
            portable(project, Path::new("/work/group/acme-feature")),
            Path::new("../group/acme-feature")
        );
        // An external folder is not part of the folder group; it stays where it is.
        assert_eq!(
            portable(project, Path::new("/Volumes/scratch/acme")),
            Path::new("/Volumes/scratch/acme")
        );
        assert_eq!(portable(project, Path::new("/work")), Path::new("/work"));
        assert_eq!(
            portable(Path::new("/acme"), Path::new("/other")),
            Path::new("/other")
        );
    }

    #[test]
    fn portable_locations_resolve_in_the_new_project_without_rewriting_payloads() {
        let mut state = Registry::default();
        state
            .projects
            .insert("1".repeat(32), project_record("/projects/original"));
        let mut workspace_paths = Registry::default();
        workspace_paths
            .projects
            .insert("2".repeat(32), project_record("/projects/original-feature"));
        let mut portable = stored(Path::new("/projects/original"), state);
        let record = portable.projects.values().next().unwrap();
        assert_eq!(record.source.path, Path::new("."));
        assert!(record.source.identity.is_unset());
        resolve(Path::new("/elsewhere/moved"), &mut portable).unwrap();
        let record = portable.projects.values().next().unwrap();
        assert_eq!(record.source.path, Path::new("/elsewhere/moved"));
        assert_eq!(record.label.as_deref(), Some("original"));
        let mut sibling = stored(Path::new("/projects/original"), workspace_paths);
        assert_eq!(
            sibling.projects.values().next().unwrap().source.path,
            Path::new("../original-feature")
        );
        resolve(Path::new("/elsewhere/moved"), &mut sibling).unwrap();
        assert_eq!(
            sibling.projects.values().next().unwrap().source.path,
            Path::new("/elsewhere/original-feature")
        );
        for invalid in ["../..", "a/../b", "../../acme", ".."] {
            portable.projects.first_mut().unwrap().source.path = PathBuf::from(invalid);
            assert_eq!(
                resolve(Path::new("/elsewhere/moved"), &mut portable)
                    .unwrap_err()
                    .code,
                "corrupt_state",
                "{invalid}"
            );
        }
    }

    /// Gate never moves a combined worktree an earlier release nested in
    /// `.gate/workspaces` or `.gate/tasks`; its guide removes and recreates
    /// it. A recorded checkout there keeps its path whether it is still in
    /// place or a different worktree now occupies the same name under
    /// `.gate/worktrees`, so Hub never adopts or deletes that other checkout.
    #[test]
    fn a_writer_keeps_checkouts_under_earlier_gate_containers() {
        for (version, occupied) in [(9, false), (9, true), (VERSION, false), (VERSION, true)] {
            let (_temp, project, _) = project();
            let root = project.join(crate::workspaces::project::STATE);
            let older = project.join(".gate/workspaces/review");
            let current = project.join(".gate/worktrees/review");
            std::fs::create_dir_all(&older).unwrap();
            if occupied {
                std::fs::create_dir_all(&current).unwrap();
            }
            let engine = crate::workspaces::engine::Engine::open(&root).unwrap();
            let (operation, _) = engine
                .reserve(
                    "review".into(),
                    &project,
                    &older,
                    &crate::workspaces::model::id().unwrap(),
                )
                .unwrap();
            drop(engine);
            let workspace = operation.workspace_id;
            if version == 9 {
                legacy(&root, 9, false);
            }
            let case = format!("format {version}, occupied {occupied}");
            let marker = std::fs::read(root.join("format.json")).unwrap();
            let mut store = super::super::Store::open(&root).unwrap();
            assert_eq!(store.state.version, VERSION);
            assert_eq!(
                store.state.workspaces[&workspace].checkout.path, older,
                "{case}"
            );
            // Current state is not rewritten merely for naming an older container.
            if version == VERSION {
                assert_eq!(
                    std::fs::read(root.join("format.json")).unwrap(),
                    marker,
                    "{case}"
                );
            }
            // A later write keeps the recorded location.
            let mut state = store.state.clone();
            state.projects.first_mut().unwrap().label = Some("after".into());
            store.commit(state).unwrap();
            drop(store);
            let state = super::super::Store::snapshot(&root).unwrap();
            assert_eq!(state.workspaces[&workspace].checkout.path, older, "{case}");
            assert_eq!(
                state.projects.values().next().unwrap().label.as_deref(),
                Some("after")
            );
            assert_eq!(current.is_dir(), occupied, "{case}");
        }
    }

    /// A plan whose one service runs in `checkout` and names `project`.
    fn plan(project: &Path, checkout: &Path) -> crate::execution::process::model::Plan {
        use crate::execution::process::model::{Command, Plan, Service};
        use std::collections::BTreeMap;
        let command = Command {
            executable: crate::execution::process::plan::executable_receipt(Path::new("/bin/sh"))
                .unwrap(),
            arguments: vec![format!("{}/tool", checkout.display())],
            cwd: Binding {
                path: checkout.join("app"),
                identity: Identity::default(),
            },
            environment: [("DATA".to_owned(), format!("{}/data", project.display()))].into(),
            program: None,
            sandbox: None,
        };
        Plan {
            version: 1,
            secrets: None,
            root_id: "1".repeat(32),
            workspace_id: "2".repeat(32),
            generation_id: "3".repeat(32),
            checkout: Binding {
                path: checkout.to_owned(),
                identity: Identity::default(),
            },
            services: [(
                "app".to_owned(),
                Service {
                    borrowed: false,
                    maintenance: None,
                    hooks: BTreeMap::new(),
                    hook_sandbox: None,
                    routes: BTreeMap::new(),
                    compose: None,
                    command,
                    job: true,
                    follow_process_groups: false,
                    allow_unverified_listener: false,
                    docker_listener: None,
                    dependencies: BTreeMap::new(),
                    probe: None,
                    deadline_ms: 1,
                    ports: Vec::new(),
                    route: None,
                    terminal: None,
                },
            )]
            .into(),
            ports: BTreeMap::new(),
            inputs: None,
        }
    }

    #[test]
    fn a_checkout_far_from_the_project_resolves_in_stored_plans() {
        use crate::execution::process::model::Plan;
        for (project, checkout, moved) in [
            ("/work/acme", "/Volumes/scratch/acme", "/elsewhere/acme"),
            ("/acme", "/acme-feature", "/moved"),
            ("/work/acme", "/work/acme-feature", "/elsewhere/acme"),
        ] {
            let (project, checkout, moved) =
                (Path::new(project), Path::new(checkout), Path::new(moved));
            let original = plan(project, checkout);
            let mut value = serde_json::to_value(&original).unwrap();
            freeze(&mut value, project, Some(checkout)).unwrap();
            let text = value.to_string();
            assert!(!text.contains(&format!("{}/", project.display())), "{text}");
            thaw(&mut value, moved).unwrap();
            let recorded = portable(project, checkout);
            let expected_checkout = if recorded.is_relative() {
                join(moved, &recorded)
            } else {
                recorded
            };
            let expected = plan(moved, &expected_checkout);
            assert_eq!(serde_json::from_value::<Plan>(value).unwrap(), expected);
            // Registry node plans take the same round trip.
            let mut state = Registry::default();
            state
                .node_plans
                .insert("3".repeat(32), Arc::new(original.clone()));
            let mut state = stored(project, state);
            resolve(moved, &mut state).unwrap();
            assert_eq!(*state.node_plans[&"3".repeat(32)], expected);
            // Freezing and resolving again leaves the plan as it is.
            let mut state = stored(moved, state);
            resolve(moved, &mut state).unwrap();
            assert_eq!(*state.node_plans[&"3".repeat(32)], expected);
        }
    }

    #[test]
    fn host_port_leases_keep_their_location_beside_a_project() {
        let lease = |directory: &str| {
            serde_json::json!({"name":"web","service":"app","address":"127.0.0.1",
                "port":3000,"fixed":true,"token":"t","root_id":"1".repeat(32),
                "workspace_id":"2".repeat(32),"generation_id":"3".repeat(32),
                "directory":{"path":directory}})
        };
        let run: crate::execution::process::model::Run =
            serde_json::from_value(serde_json::json!({
            "id":"3".repeat(32),"workspace_id":"2".repeat(32),"operation_id":"4".repeat(32),
            "manager_id":"m","plan_path":"/tmp/acme/plan.json","plan_digest":"d",
            "inputs_digest":"d","environment_digest":"d","environment_keys":[],
            "state":"stopped","stop_requested":false,"services":{},"failure":null,
            "cleanup_errors":[],"storage":null,
            "ports":{"web":lease("/tmp/canonic-hub-ports-501")}}))
            .unwrap();
        let mut state = Registry::default();
        state.runs.insert(run.id.clone(), run);
        let mut state = stored(Path::new("/tmp/acme"), state);
        let lease_path = |state: &Registry| {
            state.runs.values().next().unwrap().ports["web"]
                .directory
                .path
                .clone()
        };
        assert_eq!(lease_path(&state), Path::new("/tmp/canonic-hub-ports-501"));
        resolve(Path::new("/elsewhere/acme"), &mut state).unwrap();
        assert_eq!(lease_path(&state), Path::new("/tmp/canonic-hub-ports-501"));
        // A relative lease an earlier write stored still resolves when read.
        state
            .runs
            .first_mut()
            .unwrap()
            .ports
            .get_mut("web")
            .unwrap()
            .directory
            .path = PathBuf::from("../canonic-hub-ports-501");
        resolve(Path::new("/tmp/acme"), &mut state).unwrap();
        assert_eq!(lease_path(&state), Path::new("/tmp/canonic-hub-ports-501"));
    }

    fn project() -> (tempfile::TempDir, PathBuf, String) {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().canonicalize().unwrap().join("original");
        std::fs::create_dir(&project).unwrap();
        let root = project.join(crate::workspaces::project::STATE);
        let engine = crate::workspaces::engine::Engine::open(&root).unwrap();
        let (operation, _) = engine
            .reserve(
                "main".into(),
                &project,
                &project,
                &crate::workspaces::model::id().unwrap(),
            )
            .unwrap();
        engine
            .work(&operation.id, &operation.generation_id, false)
            .unwrap();
        drop(engine);
        let mut store = super::super::Store::open(&root).unwrap();
        let doc = crate::features::task::model::Document {
            workspace_id: operation.workspace_id.clone(),
            goal: Some("Keep the task across checkouts".into()),
            description: "Literal reference: /projects/original".into(),
            ..Default::default()
        };
        let reference = crate::features::task::storage::prepare(&root, &doc, None).unwrap();
        let mut state = store.state.clone();
        state
            .planning
            .insert(operation.workspace_id.clone(), reference);
        store.commit(state).unwrap();
        (temp, project, operation.workspace_id)
    }

    #[test]
    fn portable_locations_allow_a_stopped_move_and_a_new_commit_without_repair() {
        let (temp, original, workspace) = project();
        let moved = temp.path().canonicalize().unwrap().join("moved");
        std::fs::rename(&original, &moved).unwrap();
        let root = moved.join(crate::workspaces::project::STATE);
        let mut store = super::super::Store::open(&root).unwrap();
        assert_eq!(store.state.workspaces[&workspace].checkout.path, moved);
        let mut state = store.state.clone();
        state.projects.first_mut().unwrap().label = Some("portable".into());
        store.commit(state).unwrap();
        drop(store);
        let state = super::super::Store::snapshot(&root).unwrap();
        assert_eq!(
            state.projects.values().next().unwrap().label.as_deref(),
            Some("portable")
        );
        assert_eq!(state.workspaces[&workspace].checkout.path, moved);
        let doc =
            crate::features::task::storage::load(&root, &state, &state.workspaces[&workspace])
                .unwrap();
        assert_eq!(doc.goal.as_deref(), Some("Keep the task across checkouts"));
        assert_eq!(doc.description, "Literal reference: /projects/original");
        let bytes = std::fs::read_to_string(root.join("registry.json")).unwrap();
        assert!(!bytes.contains(original.to_str().unwrap()));
        assert!(!bytes.contains(moved.to_str().unwrap()));
    }

    fn copy_directory(from: &Path, to: &Path) {
        std::fs::create_dir(to).unwrap();
        std::fs::set_permissions(to, std::fs::metadata(from).unwrap().permissions()).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let destination = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_directory(&entry.path(), &destination);
            } else {
                std::fs::copy(entry.path(), destination).unwrap();
            }
        }
    }

    #[test]
    fn a_copied_project_is_the_same_state_and_writes_without_touching_the_original() {
        let (temp, original, workspace) = project();
        let source_root = original.join(crate::workspaces::project::STATE);
        let before = std::fs::read(source_root.join("format.json")).unwrap();
        let copied = temp.path().canonicalize().unwrap().join("copy");
        copy_directory(&original, &copied);
        let root = copied.join(crate::workspaces::project::STATE);
        let store = super::super::Store::open(&root).unwrap();
        // A copy is its files: no conversion, retirement or new record set.
        let format: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("format.json")).unwrap()).unwrap();
        assert_eq!(
            format,
            serde_json::from_slice::<serde_json::Value>(&before).unwrap()
        );
        assert_eq!(store.state.workspaces[&workspace].checkout.path, copied);
        let mut state = store.state.clone();
        drop(store);
        let mut store = super::super::Store::open(&root).unwrap();
        state.projects.first_mut().unwrap().label = Some("copy".into());
        store.commit(state).unwrap();
        drop(store);
        assert_eq!(
            std::fs::read(source_root.join("format.json")).unwrap(),
            before
        );
        let source = super::super::Store::snapshot(&source_root).unwrap();
        assert_eq!(source.projects.values().next().unwrap().label, None);
        let copy = super::super::Store::snapshot(&root).unwrap();
        let doc = crate::features::task::storage::load(&root, &copy, &copy.workspaces[&workspace])
            .unwrap();
        assert_eq!(doc.goal.as_deref(), Some("Keep the task across checkouts"));
    }

    #[test]
    fn a_copied_project_resumes_its_own_pending_operation() {
        let (temp, original, _) = project();
        let source_root = original.join(crate::workspaces::project::STATE);
        let checkout = original.join("pending");
        std::fs::create_dir(&checkout).unwrap();
        let engine = crate::workspaces::engine::Engine::open(&source_root).unwrap();
        let (operation, _) = engine
            .reserve(
                "pending".into(),
                &original,
                &checkout,
                &crate::workspaces::model::id().unwrap(),
            )
            .unwrap();
        drop(engine);
        let before = super::super::Store::snapshot(&source_root).unwrap();
        let copied = temp.path().canonicalize().unwrap().join("copy");
        copy_directory(&original, &copied);
        let engine = crate::workspaces::engine::Engine::open(
            &copied.join(crate::workspaces::project::STATE),
        )
        .unwrap();
        engine
            .work(&operation.id, &operation.generation_id, true)
            .unwrap();
        drop(engine);
        assert_eq!(super::super::Store::snapshot(&source_root).unwrap(), before);
        assert!(copied.join("pending").exists());
        assert!(!checkout.join(".hub").exists());
    }

    fn legacy(root: &Path, version: u32, identities: bool) {
        let mut state = super::super::Store::snapshot(root).unwrap();
        state.version = version;
        let project = super::super::super::project::root_of(root).to_owned();
        if version == 8 {
            state = {
                let mut absolute = stored(&project, state);
                resolve(&project, &mut absolute).unwrap();
                absolute
            };
        } else {
            state = stored(&project, state);
        }
        if identities {
            // Earlier formats recorded a native identity in every binding.
            fn add(value: &mut serde_json::Value) {
                match value {
                    serde_json::Value::Object(object) => {
                        if object.len() == 1 && object.contains_key("path") {
                            object.insert(
                                "identity".into(),
                                serde_json::json!({"device":7,"inode":11,"volume":(vec![3_u8; 16])}),
                            );
                        }
                        object.values_mut().for_each(add);
                    }
                    serde_json::Value::Array(items) => items.iter_mut().for_each(add),
                    _ => {}
                }
            }
            let mut value = serde_json::to_value(&state).unwrap();
            add(&mut value);
            state = serde_json::from_value(value).unwrap();
            state.workspaces.for_each_mut(|workspace| {
                workspace.data_receipt = workspace.data_receipt.as_ref().map(|_| Identity {
                    device: 7,
                    inode: 12,
                    volume: Some([3; 16]),
                    birth: None,
                });
            });
        }
        let root_id = super::super::root_id(root).unwrap();
        let entry = super::super::Entry {
            version,
            root_id: root_id.clone(),
            previous: String::new(),
            digest: super::super::digest_version(version, &root_id, "", &state).unwrap(),
            state,
        };
        let mut journal = super::super::encode(&serde_json::json!({
            "version":version, "root_id":root_id, "previous":"", "sequence":entry.state.sequence,
            "digest":entry.digest, "changes":[{"action":"set","path":[],"value":entry.state}]
        }))
        .unwrap();
        journal.push(b'\n');
        super::super::atomic(
            &root.join("registry.json"),
            &super::super::encode(&entry).unwrap(),
        )
        .unwrap();
        super::super::atomic(&root.join("journal.jsonl"), &journal).unwrap();
        super::super::atomic(
            &root.join("format.json"),
            &super::super::encode(&serde_json::json!({
                "version":version, "root_id":root_id,
                "identity":{"device":7,"inode":10,"volume":(vec![3_u8; 16])}
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn earlier_formats_convert_after_a_move_and_drop_every_identity() {
        for version in [8, 9] {
            let (temp, original, workspace) = project();
            legacy(
                &original.join(crate::workspaces::project::STATE),
                version,
                true,
            );
            let moved = temp.path().canonicalize().unwrap().join("legacy moved");
            std::fs::rename(&original, &moved).unwrap();
            let root = moved.join(crate::workspaces::project::STATE);
            let before = std::fs::read(root.join("registry.json")).unwrap();
            let view = super::super::Store::snapshot(&root).unwrap();
            assert_eq!(view.workspaces[&workspace].checkout.path, moved);
            assert_eq!(std::fs::read(root.join("registry.json")).unwrap(), before);
            let store = super::super::Store::open(&root).unwrap();
            assert_eq!(store.state.version, VERSION);
            assert_eq!(store.state.workspaces[&workspace].checkout.path, moved);
            drop(store);
            let format = super::super::format_at(&root).unwrap();
            assert_eq!(format.version, VERSION);
            assert!(format.identity.is_none());
            let (registry, journal) = format.files().unwrap();
            for file in [registry, journal, "format.json"] {
                let text = std::fs::read_to_string(root.join(file)).unwrap();
                assert!(!text.contains("\"inode\":1"), "{file}: {text}");
                assert!(!text.contains(moved.to_str().unwrap()), "{file}");
                assert!(!text.contains(original.to_str().unwrap()), "{file}");
            }
            let doc = crate::features::task::storage::load(
                &root,
                &super::super::Store::snapshot(&root).unwrap(),
                &super::super::Store::snapshot(&root).unwrap().workspaces[&workspace],
            )
            .unwrap();
            assert_eq!(doc.goal.as_deref(), Some("Keep the task across checkouts"));
            let marker = std::fs::read(root.join("format.json")).unwrap();
            drop(super::super::Store::open(&root).unwrap());
            assert_eq!(std::fs::read(root.join("format.json")).unwrap(), marker);
        }
    }

    #[test]
    fn portable_locations_resume_each_checkpoint_publication_boundary() {
        for boundary in 1..=6 {
            let (_temp, original, workspace) = project();
            let root = original.join(crate::workspaces::project::STATE);
            legacy(&root, 9, true);
            super::super::CHECKPOINT_STOP.set(boundary);
            assert_eq!(
                super::super::Store::open(&root).err().unwrap().code,
                "injected_interruption"
            );
            let state = super::super::Store::snapshot(&root).unwrap();
            assert!(state.workspaces.contains_key(&workspace));
            let store = super::super::Store::open(&root).unwrap();
            assert_eq!(store.state.version, VERSION);
            let doc = crate::features::task::storage::load(
                &root,
                &store.state,
                &store.state.workspaces[&workspace],
            )
            .unwrap();
            assert_eq!(doc.goal.as_deref(), Some("Keep the task across checkouts"));
            drop(store);
            assert_eq!(
                std::fs::read_dir(root.join("state-sets")).unwrap().count(),
                1
            );
        }
    }

    #[test]
    fn portable_locations_keep_a_writer_exclusive_after_a_rename() {
        let (temp, original, _) = project();
        let owner =
            super::super::Store::open(&original.join(crate::workspaces::project::STATE)).unwrap();
        let moved = temp.path().canonicalize().unwrap().join("moved");
        std::fs::rename(&original, &moved).unwrap();
        let root = moved.join(crate::workspaces::project::STATE);
        assert_eq!(
            super::super::Store::open(&root).err().unwrap().code,
            "project_busy"
        );
        assert!(
            !super::super::Store::snapshot(&root)
                .unwrap()
                .workspaces
                .is_empty()
        );
        drop(owner);
        drop(super::super::Store::open(&root).unwrap());
    }
}
