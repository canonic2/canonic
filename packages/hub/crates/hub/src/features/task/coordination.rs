//! Workspace admission coordinates content through the profile's existing writer.

use crate::features::task;
use crate::workspaces::engine::{Engine, lock};
use crate::workspaces::model::{Action, Registry, RuntimeState, Workspace};
use crate::workspaces::storage;
use crate::workspaces::{Error, Result};
use serde_json::Value;

#[cfg(test)]
pub(crate) type ContentIoHook = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// One workspace's immutable content pointer captured under the registry lock.
/// Callers hold the workspace mutex while loading, preparing and reclaiming bodies.
pub(crate) struct Content {
    pub(crate) root: std::path::PathBuf,
    pub(crate) workspace: Workspace,
    pub(crate) reference: Option<task::storage::Reference>,
    pub(crate) closing: bool,
    #[cfg(test)]
    io_hook: Option<ContentIoHook>,
}

impl Content {
    #[cfg(test)]
    pub(crate) fn io(&self, stage: &str) {
        if let Some(hook) = &self.io_hook {
            hook(stage);
        }
    }

    pub(crate) fn load(&self) -> Result<task::model::Document> {
        #[cfg(test)]
        self.io("load");
        task::storage::load_reference(&self.root, self.reference.as_ref(), &self.workspace)
    }

    pub(crate) fn publish(
        &self,
        engine: &Engine,
        next: &task::model::Document,
    ) -> Result<Option<String>> {
        #[cfg(test)]
        self.io("prepare");
        let reference = task::storage::prepare(&self.root, next, self.reference.as_ref())?;
        {
            let mut store = lock(&engine.store)?;
            if store.state.planning.get(&self.workspace.id) != self.reference.as_ref()
                || !store.state.workspaces.contains_key(&self.workspace.id)
            {
                return Err(Error::new(
                    "task_conflict",
                    "the task changed before publication; read it and retry",
                ));
            }
            for key in reference.bindings.keys() {
                if let Some((workspace, agent)) =
                    store.state.planning.iter().find_map(|(workspace, other)| {
                        (workspace != &self.workspace.id)
                            .then(|| other.bindings.get(key).map(|id| (workspace, id)))
                            .flatten()
                    })
                {
                    let mut error = Error::new(
                        "agent_bound",
                        format!(
                            "this host thread already belongs to agent {agent} of workspace {workspace}"
                        ),
                    );
                    error
                        .context
                        .insert("agent_id".into(), serde_json::json!(agent));
                    error
                        .context
                        .insert("workspace_id".into(), serde_json::json!(workspace));
                    return Err(error);
                }
            }
            // Other workspaces can publish while this body is prepared. Enforce the
            // project-wide limit on active agent requests against the latest
            // pointers; settled history is bounded per workspace by retention.
            let pending = |reference: Option<&task::storage::Reference>| {
                reference
                    .and_then(|r| r.summary["agent_pending"].as_u64())
                    .unwrap_or(0)
            };
            let next = pending(Some(&reference));
            if next > pending(self.reference.as_ref())
                && next
                    + store
                        .state
                        .planning
                        .iter()
                        .filter(|(workspace, _)| *workspace != &self.workspace.id)
                        .map(|(_, reference)| pending(Some(reference)))
                        .sum::<u64>()
                    > 8
            {
                return Err(Error::new(
                    "agent_capacity",
                    "eight agent requests became active in this project before admission",
                ));
            }
            store.update(|state| {
                state
                    .planning
                    .insert(self.workspace.id.clone(), reference.clone());
                Ok(())
            })?;
        }
        #[cfg(test)]
        self.io("reclaim");
        let _ = task::storage::reclaim(&self.root, &self.workspace.id, &reference);
        #[cfg(test)]
        self.io("observation");
        Ok(
            crate::features::agents::observation::retire(&reference, next)
                .err()
                .map(|error| error.code),
        )
    }
}

impl Engine {
    pub(crate) fn workflow_context(
        &self,
        selector: Option<&str>,
        directory: &std::path::Path,
    ) -> Result<Value> {
        let id = workflow_workspace(&self.version().state, selector, directory)?
            .id
            .clone();
        let workspace_lock = self.workspace_lock(&id)?;
        let _workspace = lock(&workspace_lock)?;
        let content = self.content_snapshot(&id)?;
        let document = content.load()?;
        Ok(serde_json::json!({"workspace":content.workspace,"document":document}))
    }

    pub(crate) fn content_snapshot(&self, selector: &str) -> Result<Content> {
        #[cfg(test)]
        let io_hook = lock(&self.content_io_hook)?.clone();
        // The latest committed version, read without the store's lock.
        let version = self.version();
        let store = &*version;
        let workspace = task::storage::selected(&store.state, selector)?.clone();
        Ok(Content {
            root: store.root.clone(),
            reference: store.state.planning.get(&workspace.id).cloned(),
            closing: store
                .state
                .closures
                .get(&workspace.id)
                .is_some_and(crate::workspaces::closure::Record::barrier),
            workspace,
            #[cfg(test)]
            io_hook,
        })
    }

    pub(crate) fn content_read(&self, selector: &str) -> Result<(Content, task::model::Document)> {
        let workspace = self.content_snapshot(selector)?.workspace.id;
        let workspace_lock = self.workspace_lock(&workspace)?;
        let _workspace = lock(&workspace_lock)?;
        let content = self.content_snapshot(&workspace)?;
        let doc = content.load()?;
        Ok((content, doc))
    }

    /// Applies an edit made by this process, recorded with its own origin.
    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn planning(&self, name: &str, input: &task::model::Input) -> Result<Value> {
        self.planning_from(name, input, crate::workspaces::model::Origin::current())
    }

    /// Records an agent report or delivered message with the identity Hub
    /// established. Hosting verifies a report's sender, while a delivery
    /// requires the live foreground owner.
    pub(crate) fn agent_message(
        &self,
        input: &task::model::Input,
        origin: crate::workspaces::model::Origin,
        hosts: impl FnOnce(&Registry, &str) -> Vec<String>,
        owns_delivery: impl FnOnce(&str, &str) -> Result<bool>,
    ) -> Result<Value> {
        let mut input = input.clone();
        {
            let version = self.version();
            let state = &version.state;
            input.workspace = task::storage::selected(state, &input.workspace)?.id.clone();
            crate::features::agents::messages::stamp(
                &mut input,
                |workspace| hosts(state, workspace),
                owns_delivery,
            )?;
        }
        self.planning_from("agent_report", &input, origin)
    }

    /// Applies an edit recorded with the requesting process's `origin`.
    pub(crate) fn planning_from(
        &self,
        name: &str,
        input: &task::model::Input,
        origin: crate::workspaces::model::Origin,
    ) -> Result<Value> {
        self.planning_from_hosts(name, input, origin, |_, _| Vec::new())
    }

    /// Applies an edit recorded with the requesting process's `origin`,
    /// stamping newly added notes with the verified workspace execution that
    /// hosts the caller when one is established.
    pub(crate) fn planning_from_hosts(
        &self,
        name: &str,
        input: &task::model::Input,
        origin: crate::workspaces::model::Origin,
        hosts: impl FnOnce(&Registry, &str) -> Vec<String>,
    ) -> Result<Value> {
        let (workspace_id, author_execution) = {
            let version = self.version();
            let workspace_id = task::storage::selected(&version.state, &input.workspace)?
                .id
                .clone();
            // Observe caller hosting before taking the workspace lock, matching
            // `agent_message` (`.next()` selects the nearest hosting execution).
            let author = (!task::api::read_only(name)
                && !input.preview
                && input.changes.iter().any(|change| change.op == "note_add"))
            .then(|| hosts(&version.state, &workspace_id).into_iter().next())
            .flatten();
            (workspace_id, author)
        };
        let workspace_lock = self.workspace_lock(&workspace_id)?;
        let _workspace = lock(&workspace_lock)?;
        let content = self.content_snapshot(&workspace_id)?;
        let workspace = &content.workspace;
        let document = content.load()?;
        if task::api::read_only(name) {
            return task::read(&document, name, input);
        }
        let origin = origin.as_str();
        let exchange = exchange_import(name, input)?;
        // Messages append without the caller reading the task first.
        let message = (name == "agent_report").then(|| task::model::Input {
            if_revision: Some(document.revision),
            ..input.clone()
        });
        let apply = || {
            if exchange {
                task::import::apply(&document, input, origin)
            } else if let Some(input) = &message {
                task::apply_agent(&document, input, origin)
            } else if name == "plugin_apply" {
                task::apply_plugin(&document, input, origin)
            } else {
                task::apply(&document, input, origin)
            }
        };
        if input.request_id.as_ref().is_some_and(|id| {
            document.retries.iter().any(|r| &r.request_id == id)
                || document.expired_requests.contains(id)
        }) {
            return apply().map(|(_, result)| result);
        }
        let cleanup_pending = workspace.removal.is_some()
            || workspace.state == RuntimeState::Preparing
            || content.closing;
        #[cfg(unix)]
        let cleanup_pending = cleanup_pending
            || crate::workspaces::direct::closing(&content.root, &workspace_id)?.is_some();
        if cleanup_pending {
            return Err(Error::new(
                "cleanup_pending",
                "workspace is preparing, closing or removed; its task remains readable",
            ));
        }
        let pending = {
            let store = lock(&self.store)?;
            store.state.operations.live().map(|(_, op)| op).find(|op| {
                op.workspace_id == workspace_id
                        && !op.phase.terminal()
                        // Running commands do not change workspace ownership.
                        // Their coordinators must be able to persist receipts
                        // while holding the foreground execution owner.
                        && (op.arguments.is_some()
                            || op.cleanup.is_some()
                            || !matches!(op.runtime_command.as_deref(), Some("run_targets" | "target")))
            }).map(|op| serde_json::json!({"operation":op.id,"runtime_command":op.runtime_command,"phase":op.phase,"registration":op.arguments.is_some(),"cleanup":op.cleanup.is_some()}))
        };
        if let Some(pending) = pending {
            let mut error = Error::new(
                "cleanup_pending",
                "workspace has pending registration or cleanup",
            );
            error.context.insert("pending".into(), pending);
            return Err(error);
        }
        let (mut next, mut result) = apply()?;
        if let Some(execution_id) = author_execution {
            let existing: std::collections::BTreeSet<&str> =
                document.notes.iter().map(|note| note.id.as_str()).collect();
            for note in &mut next.notes {
                if !existing.contains(note.id.as_str()) {
                    note.execution_id = Some(execution_id.clone());
                }
            }
        }
        if next != document
            && let Some(error) = content.publish(self, &next)?
        {
            result["cache_error"] = serde_json::json!(error);
        }
        Ok(result)
    }
}

/// Whether a `task_import` carries an exchange document rather than a change
/// list; it carries exactly one of them.
fn exchange_import(name: &str, input: &task::model::Input) -> Result<bool> {
    if name != "task_import" {
        return Ok(false);
    }
    match (input.document.is_some(), input.changes.is_empty()) {
        (true, true) if !input.mode.is_empty() => Ok(true),
        (false, false) if input.mode.is_empty() => Ok(false),
        (true, true) => Err(Error::new(
            "task_invalid",
            "importing a task export needs mode merge or replace",
        )),
        _ => Err(Error::new(
            "task_invalid",
            "task import takes either changes or a document with its mode",
        )),
    }
}

pub(crate) fn workflow_workspace<'a>(
    state: &'a crate::workspaces::model::Registry,
    selector: Option<&str>,
    directory: &std::path::Path,
) -> Result<&'a Workspace> {
    match selector {
        Some(selector) => task::storage::selected(state, selector),
        None => state.workspace_by_id(&crate::workspaces::select_registered(state, directory)?),
    }
}

pub(crate) fn inspect(
    root: &std::path::Path,
    name: &str,
    input: &task::model::Input,
) -> Result<Value> {
    if input.output.is_some() && name != "task_export" {
        return Err(Error::new(
            "task_invalid",
            "--output is only valid for task export",
        ));
    }
    if input.all {
        return project_next(root, input);
    }
    let summary = is_summary(name, input);
    let directory = (summary && input.workspace.is_empty())
        .then(crate::workspaces::project::working_directory)
        .transpose()?;
    let mut state = storage::Store::snapshot(root)?;
    let inferred = directory
        .as_deref()
        .map(|directory| crate::workspaces::select_registered(&state, directory))
        .transpose()?;
    for _ in 0..3 {
        let workspace = match inferred.as_deref() {
            Some(id) => state.workspace_by_id(id)?,
            None => task::storage::selected(&state, &input.workspace)?,
        };
        match task::storage::load(root, &state, workspace) {
            Ok(doc) => {
                if let Some(path) = &input.output {
                    return export_file(&doc, input, path);
                }
                let mut value = task::read(&doc, name, input)?;
                if summary {
                    add_runtime_observation(&mut value, workspace, Some(root))?;
                }
                if name == "task_show" && (summary || input.section.is_empty()) {
                    add_report_links(&mut value, root, &workspace.id);
                }
                return Ok(value);
            }
            Err(error) => {
                let latest = storage::Store::snapshot(root)?;
                if latest.planning.get(&workspace.id) == state.planning.get(&workspace.id) {
                    return Err(error);
                }
                state = latest;
            }
        }
    }
    Err(Error::new(
        "invalid_cursor",
        "the task changed while reading; retry from the current revision",
    ))
}

pub(crate) fn is_summary(name: &str, input: &task::model::Input) -> bool {
    name == "task_show" && input.section == "summary"
}

fn add_report_links(value: &mut Value, root: &std::path::Path, task: &str) {
    let mut links = crate::features::reporting::task_links(root, task);
    // The task can come from a project other than the starting MCP server's.
    if let Some(arguments) = links.get_mut("arguments").and_then(Value::as_object_mut) {
        arguments.insert(
            "project".into(),
            serde_json::json!(crate::workspaces::project::root_of(root)),
        );
    }
    if links["total"] != 0 {
        value["reports"] = links;
    }
}

/// Observe execution state when a project path is supplied and work can run there.
fn add_runtime_observation(
    value: &mut Value,
    workspace: &Workspace,
    live_root: Option<&std::path::Path>,
) -> Result<()> {
    let status = match live_root {
        Some(root) if cfg!(unix) && workspace.removal.is_none() => {
            Some(crate::workspaces::request(
                root,
                Action::WorkspaceRuntime {
                    workspace: workspace.id.clone(),
                },
                false,
            )?)
        }
        _ => None,
    };
    let (state, observation) = match status {
        Some(status) if status["live"] != false => {
            let state = status["state"].as_str().ok_or_else(|| {
                Error::new("protocol_frame", "workspace status lacks runtime state")
            })?;
            let observation = if state == "removed" { "saved" } else { "live" };
            (serde_json::json!(state), observation)
        }
        _ if workspace.removal.is_some() => (serde_json::json!("removed"), "saved"),
        _ => (serde_json::json!(workspace.state), "saved"),
    };
    value["runtime_state"] = state;
    value["runtime_observation"] = serde_json::json!(observation);
    Ok(())
}

/// Optional startup context reads committed state without manager or writer waits.
pub(crate) fn saved_summary(
    project: &crate::workspaces::project::Location,
    directory: &std::path::Path,
) -> Result<(String, u64, Option<String>)> {
    let state = storage::Store::snapshot(&project.state)?;
    let workspace = workflow_workspace(&state, None, directory)?;
    let document = task::storage::load(&project.state, &state, workspace)?;
    // Discovery only needs the binding and a hint. The caller reads current
    // steps, evidence and reports on demand through task_show.
    Ok((workspace.id.clone(), document.revision, document.goal))
}

fn export_file(
    doc: &task::model::Document,
    input: &task::model::Input,
    path: &std::path::Path,
) -> Result<Value> {
    use std::io::Write;
    if input.cursor.is_some() || input.limit.is_some() {
        return Err(Error::new(
            "task_invalid",
            "file export writes one complete revision; omit pagination flags",
        ));
    }
    let text = task::exchange(doc, &input.format)?;
    if input.overwrite {
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && (!meta.is_file() || meta.file_type().is_symlink())
        {
            return Err(Error::new(
                "task_invalid",
                "export destination must be a regular file",
            ));
        }
        // The storage helper flushes the destination's parent directory too;
        // resolve a bare relative filename so that parent is not empty.
        let destination = if path.is_absolute() {
            path.to_path_buf()
        } else {
            crate::workspaces::project::working_directory()?.join(path)
        };
        storage::atomic(&destination, text.as_bytes())?;
    } else {
        let mut options = storage::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(nix::libc::O_NOFOLLOW);
        }
        let mut file = options.open(path)?;
        file.write_all(text.as_bytes())?;
        storage::sync(&file)?;
    }
    Ok(
        serde_json::json!({"workspace_id":doc.workspace_id,"revision":doc.revision,"output":path,"bytes":text.len(),"format":input.format}),
    )
}

fn project_next(root: &std::path::Path, input: &task::model::Input) -> Result<Value> {
    let state = storage::Store::snapshot(root)?;
    let project_id = next_project(&state, input)?;
    project_steps(root, input, &state, &project_id)
}

fn next_project(state: &Registry, input: &task::model::Input) -> Result<String> {
    let project = input
        .project
        .as_ref()
        .ok_or_else(|| {
            Error::new(
                "workspace_selection",
                "select the project for steps across its workspaces",
            )
        })?
        .canonicalize()?;
    let mut projects: Vec<_> = state
        .projects
        .values()
        .filter(|p| p.source.path == project)
        .map(|p| p.id.clone())
        .collect();
    if projects.is_empty() {
        let workspace = crate::workspaces::select_registered(state, &project)?;
        projects.push(state.workspaces[&workspace].project_id.clone());
    }
    if projects.len() != 1 {
        return Err(Error::new(
            "workspace_selection",
            "select exactly one registered source project",
        ));
    }
    Ok(projects.remove(0))
}

fn project_steps(
    root: &std::path::Path,
    input: &task::model::Input,
    state: &Registry,
    project_id: &str,
) -> Result<Value> {
    use canonic_mcp_kit::page::{Builder, Limits, Position, Request};
    let rank = |workspace: &crate::workspaces::model::Workspace| match state
        .planning
        .get(&workspace.id)
        .and_then(|r| r.summary["priority"].as_str())
        .unwrap_or("normal")
    {
        "urgent" => 0,
        "high" => 1,
        "normal" => 2,
        _ => 3,
    };
    let mut workspaces: Vec<_> = state
        .workspaces
        .values()
        .filter(|t| t.removal.is_none() && t.project_id == project_id)
        .collect();
    workspaces
        .sort_by_key(|workspace| (rank(workspace), workspace.created_at, workspace.id.clone()));
    let arguments = super::query::arguments(input);
    let scope = crate::features::pagination::scope("task_step_next_all", project_id)?;
    let start = crate::features::pagination::start(&scope, &arguments)?;
    if start.as_deref().is_some_and(|key| {
        key.len() != 87
            || !matches!(key.first(), Some(b'0'..=b'3'))
            || key
                .get(1..21)
                .is_none_or(|part| !part.iter().all(u8::is_ascii_digit))
            || key.get(53) != Some(&b'/')
            || !matches!(key.get(54), Some(b'0' | b'1'))
            || [key.get(21..53), key.get(55..87)].into_iter().any(|part| {
                part.and_then(|part| std::str::from_utf8(part).ok())
                    .is_none_or(|id| !crate::workspaces::model::valid_id(id))
            })
    }) {
        return Err(canonic_mcp_kit::page::Error::InvalidCursor.into());
    }
    let request = Request::from_cli(
        arguments.cursor.as_deref(),
        arguments.limit,
        Limits::STANDARD,
    )?;
    let mut builder = Builder::new(
        &scope,
        request.limit,
        Limits::STANDARD,
        1024 * 1024,
        "task_show",
    )?;
    let mut more = false;
    for workspace in workspaces {
        let prefix = format!(
            "{}{:020}{}/",
            rank(workspace),
            workspace.created_at,
            workspace.id
        );
        if start.as_ref().is_some_and(|start| {
            start.len() >= prefix.len() && prefix.as_bytes() < &start[..prefix.len()]
        }) {
            continue;
        }
        let document = task::storage::load(root, state, workspace)?;
        for (key, step) in task::query::actionable(&document) {
            let key = format!("{prefix}{key}").into_bytes();
            if start.as_ref().is_some_and(|start| &key <= start) {
                continue;
            }
            if builder.is_full() || !builder.push(
                serde_json::json!({"workspace_id":workspace.id,"address":state.address(workspace),"revision":document.revision,
                    "step":{"id":step.id,"title":step.title,"status":step.status}}),&Position::Keyset(key))? {
                more=true;
                break;
            }
        }
        if more {
            break;
        }
    }
    let page = builder.finish(more);
    Ok(
        serde_json::json!({"project_id":project_id,"steps":page.items,"next_cursor":page.next_cursor}),
    )
}

/// The edit request this process sends, carrying its own origin to the
/// manager that applies it.
pub(crate) fn action(name: String, input: task::model::Input) -> Action {
    Action::Planning {
        name,
        input,
        origin: crate::workspaces::model::Origin::current(),
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::features::task::initial::Initial;
    use crate::features::task::model::{Change, Input};
    use crate::workspaces::{engine::lock, model::id};
    use serde_json::json;
    use std::sync::Arc;

    struct Fixture {
        _temp: assert_fs::TempDir,
        root: std::path::PathBuf,
        project: std::path::PathBuf,
        checkout: std::path::PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = assert_fs::TempDir::new().unwrap();
            let root = temp.path().join("profile");
            let project = temp.path().join("project");
            let checkout = temp.path().join("checkout");
            std::fs::create_dir(&project).unwrap();
            std::fs::create_dir(&checkout).unwrap();
            Self {
                _temp: temp,
                root,
                project,
                checkout,
            }
        }
        fn register(&self) -> (Arc<Engine>, String) {
            let engine = Arc::new(Engine::open(&self.root).unwrap());
            let initial = Initial {
                goal: Some("Ship the API".into()),
                checks: vec!["Verified deployment".into()],
                ..Initial::default()
            };
            let (op, _) = engine
                .reserve_attachment_with_content(
                    "acme".into(),
                    &self.project,
                    &self.checkout,
                    &id().unwrap(),
                    None,
                    Some(initial),
                )
                .unwrap();
            engine.work(&op.id, &op.generation_id, true).unwrap();
            (engine, op.workspace_id)
        }
    }
    fn input(workspace: &str, revision: u64, goal: &str) -> Input {
        Input {
            workspace: workspace.into(),
            if_revision: Some(revision),
            changes: vec![Change {
                op: "update".into(),
                fields: json!({"goal":goal}),
                key: None,
            }],
            ..Input::default()
        }
    }

    #[test]
    fn bodies_saved_with_a_task_work_status_load_and_update_without_it() {
        let fixture = Fixture::new();
        let (engine, id) = fixture.register();
        let mut state = lock(&engine.store).unwrap().state.clone();
        let workspace = state.workspaces[&id].clone();
        let created = task::storage::load(&fixture.root, &state, &workspace).unwrap();
        let mut accepted = input(&id, created.revision, "Draft");
        accepted.request_id = Some("0123456789abcdef0123456789abcdef".into());
        let (current, _) = task::apply(&created, &accepted, "test").unwrap();
        let encoded =
            String::from_utf8(crate::workspaces::storage::encode(&current).unwrap()).unwrap();
        // The body an earlier Hub wrote, with its fields in their saved order
        // and the summary it returned for the accepted request.
        let mut earlier = current.clone();
        earlier.retries[0].outcome["summary"]["work_status"] = json!("complete");
        let saved = String::from_utf8(crate::workspaces::storage::encode(&earlier).unwrap())
            .unwrap()
            .replacen(
                "\"priority\":",
                "\"work_status\":\"complete\",\"result\":\"Verified\",\"reason\":\"\",\"completed_at\":7,\"priority\":",
                1,
            );
        assert_ne!(saved, encoded);
        let mut reference = state.planning[&id].clone();
        reference.digest = crate::interface::hash::digest(saved.as_bytes());
        reference.revision = current.revision;
        reference.summary = task::summary(&current);
        reference.summary["work_status"] = json!("complete");
        let path = reference
            .directory
            .path
            .join(format!("{}.json", reference.digest));
        crate::workspaces::storage::atomic(&path, saved.as_bytes()).unwrap();
        state.planning.insert(id.clone(), reference.clone());

        let loaded = task::storage::load(&fixture.root, &state, &workspace).unwrap();
        assert_eq!(loaded, current);
        let summary = task::storage::summary(&state, &id);
        assert!(summary.get("work_status").is_none());
        assert_eq!(summary["revision"], loaded.revision);

        // Retrying the request accepted before the upgrade replays its outcome
        // without the work status.
        let (_, replayed) = task::apply(&loaded, &accepted, "test").unwrap();
        assert_eq!(replayed["revision"], current.revision);
        assert!(replayed["summary"].get("work_status").is_none());
        assert_eq!(replayed["summary"]["revision"], current.revision);

        let next = task::apply(&loaded, &input(&id, loaded.revision, "Ship it"), "test")
            .unwrap()
            .0;
        let written = task::storage::prepare(&fixture.root, &next, Some(&reference)).unwrap();
        assert!(written.summary.get("work_status").is_none());
        let body = std::fs::read_to_string(
            written
                .directory
                .path
                .join(format!("{}.json", written.digest)),
        )
        .unwrap();
        assert!(!body.contains("work_status"), "{body}");

        // Bytes that no longer match their digest still refuse.
        crate::workspaces::storage::atomic(&path, encoded.as_bytes()).unwrap();
        let error = task::storage::load(&fixture.root, &state, &workspace).unwrap_err();
        assert_eq!(error.code, "corrupt_state");
    }

    #[test]
    fn project_next_builds_a_page_before_reading_later_workspace_bodies() {
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let mut state = lock(&engine.store).unwrap().state.clone();
        let mut selected = state.workspaces.remove(&workspace).unwrap();
        let project = selected.project_id.clone();
        selected.id = format!("{:032x}", 1);
        let mut document = task::model::Document {
            workspace_id: selected.id.clone(),
            ..task::model::Document::default()
        };
        let changes = Input {
            if_revision: Some(0),
            changes: vec![
                Change {
                    op: "step_add".into(),
                    fields: json!({"title":"First"}),
                    key: None,
                },
                Change {
                    op: "step_add".into(),
                    fields: json!({"title":"Second"}),
                    key: None,
                },
            ],
            ..Input::default()
        };
        document = task::apply(&document, &changes, "test").unwrap().0;
        let reference = task::storage::prepare(&fixture.root, &document, None).unwrap();
        state
            .planning
            .insert(selected.id.clone(), reference.clone());
        state
            .workspaces
            .insert(selected.id.clone(), selected.clone());
        let mut later = selected.clone();
        later.id = format!("{:032x}", 2);
        // This body cannot be loaded: reaching it while constructing the first
        // page would fail the read instead of returning the two available keys.
        state.planning.insert(later.id.clone(), reference);
        state.workspaces.insert(later.id.clone(), later.clone());
        let mut input = Input {
            limit: Some(1),
            ..Input::default()
        };
        let first = project_steps(&fixture.root, &input, &state, &project).unwrap();
        assert_eq!(first["steps"].as_array().unwrap().len(), 1);
        input.cursor = first["next_cursor"].as_str().map(str::to_owned);
        state.workspaces.remove(&later.id);
        let last = project_steps(&fixture.root, &input, &state, &project).unwrap();
        assert_eq!(last["steps"].as_array().unwrap().len(), 1);
        assert_ne!(
            first["steps"][0]["step"]["id"],
            last["steps"][0]["step"]["id"]
        );
        assert!(last["next_cursor"].is_null());
    }

    #[test]
    fn dashboard_reads_registered_workspace_content_and_operation_without_launching_services() {
        let mut fixture = Fixture::new();
        fixture.root = fixture.project.join(".hub/local/state");
        let (engine, workspace) = fixture.register();
        let cli = crate::interface::cli::Cli {
            root: fixture.project.clone(),
            root_explicit: true,
            config: None,
            agent_config: None,
            json: true,
            command: crate::interface::cli::Command::Workspace {
                command: crate::interface::cli::WorkspaceCommand::Show {
                    workspace: vec![workspace.clone()],
                    workspaces: Vec::new(),
                },
            },
        };
        let operation = engine
            .content_read(&workspace)
            .unwrap()
            .0
            .workspace
            .operation_id;
        let mut envelope =
            json!({"version":2,"ok":true,"data":{"id":workspace,"operation_id":operation}});
        crate::interface::mcp::apps::augment(&cli, &mut envelope);
        assert_eq!(envelope["data"]["dashboard"]["goal"], "Ship the API");
        assert_eq!(
            envelope["data"]["dashboard"]["arguments"]["workspace"],
            workspace
        );
        assert_eq!(envelope["data"]["dashboard"]["operation"]["ok"], true);
        assert_eq!(
            envelope["data"]["dashboard"]["operation"]["data"]["operation"]["phase"],
            "succeeded"
        );
        assert_eq!(
            engine.content_read(&workspace).unwrap().0.workspace.state,
            crate::workspaces::model::RuntimeState::Stopped
        );
    }

    #[test]
    fn workspace_resources_read_fresh_commits_from_an_independent_writer() {
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let scope =
            crate::interface::mcp::resources::Scope::new(fixture.root.clone(), workspace.clone());
        let uri = format!("hub://workspace/{workspace}/task");
        let read = || {
            let canonic_mcp_kit::stdio::Outcome::ResourceWithCache(result, _) = scope.read(&uri)
            else {
                panic!("task resource");
            };
            let value = serde_json::to_value(result).unwrap();
            serde_json::from_str::<Value>(value["contents"][0]["text"].as_str().unwrap()).unwrap()
        };
        let before = read();
        assert_eq!(before["goal"], "Ship the API");
        // The writer has no relationship to the resource resolver or MCP handler.
        engine
            .planning(
                "task_import",
                &input(
                    &workspace,
                    before["revision"].as_u64().unwrap(),
                    "Ship the revised API",
                ),
            )
            .unwrap();
        let after = read();
        assert_eq!(after["goal"], "Ship the revised API");
        assert!(after["revision"].as_u64() > before["revision"].as_u64());
        assert!(matches!(
            scope.read("hub://workspace/another/task"),
            canonic_mcp_kit::stdio::Outcome::ResourceNotFound(_)
        ));
    }

    #[test]
    fn malformed_plugin_removal_does_not_poison_workspace_admission() {
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        for fields in [json!({"x":1}), json!({"id":null}), json!({"id":42})] {
            let invalid = Input {
                workspace: workspace.clone(),
                if_revision: Some(1),
                changes: vec![Change {
                    op: "plugin_binding_remove".into(),
                    fields,
                    key: None,
                }],
                ..Input::default()
            };
            assert_eq!(
                engine.planning("plugin_apply", &invalid).unwrap_err().code,
                "plugin_binding"
            );
        }
        engine
            .planning("update", &input(&workspace, 1, "Admission remains usable"))
            .unwrap();
    }

    #[test]
    fn workflow_context_uses_manager_state_and_one_content_load() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let loads = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&loads);
        *lock(&engine.content_io_hook).unwrap() = Some(Arc::new(move |stage| {
            if stage == "load" {
                observed.fetch_add(1, Ordering::SeqCst);
            }
        }));
        let action = Action::WorkflowContext {
            workspace: Some(workspace.clone()),
            directory: fixture.checkout.clone(),
        };
        let journal = fixture.root.join("journal.jsonl");
        let before = std::fs::read(&journal).unwrap();
        std::fs::write(&journal, b"not a disk snapshot").unwrap();
        let value = engine.dispatch(action.clone()).unwrap();
        std::fs::write(&journal, before).unwrap();
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        assert_eq!(value["workspace"]["id"], workspace);
        assert_eq!(value["document"]["goal"], "Ship the API");
        let offline = crate::workspaces::inspection::inspect(&fixture.root, &action).unwrap();
        assert_eq!(offline["document"], value["document"]);
    }

    #[test]
    fn content_preparation_does_not_block_the_registry_or_lose_unrelated_commits() {
        use std::{
            sync::{Mutex, mpsc},
            time::Duration,
        };
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let neighbor_checkout = fixture.project.with_file_name("neighbor");
        std::fs::create_dir(&neighbor_checkout).unwrap();
        let (other, _) = engine
            .reserve(
                "neighbor".into(),
                &fixture.project,
                &neighbor_checkout,
                &id().unwrap(),
            )
            .unwrap();
        engine.work(&other.id, &other.generation_id, true).unwrap();
        let (entered, waiting) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let released = Mutex::new(released);
        let weak = Arc::downgrade(&engine);
        *lock(&engine.content_io_hook).unwrap() = Some(Arc::new(move |stage| {
            let engine = weak.upgrade().unwrap();
            assert!(engine.store.try_lock().is_ok(), "store held during {stage}");
            if stage == "prepare" {
                entered.send(()).unwrap();
                released
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
            }
        }));
        let worker_engine = Arc::clone(&engine);
        let worker_workspace = workspace.clone();
        let worker = std::thread::spawn(move || {
            worker_engine.planning(
                "update",
                &input(&worker_workspace, 1, "Prepared outside lock"),
            )
        });
        waiting.recv_timeout(Duration::from_secs(10)).unwrap();
        // New snapshots do not inherit the first request's test rendezvous.
        *lock(&engine.content_io_hook).unwrap() = None;
        let neighbor = engine.planning(
            "update",
            &input(&other.workspace_id, 0, "Independent update"),
        );
        release.send(()).unwrap();
        worker.join().unwrap().unwrap();
        neighbor.unwrap();
        assert_eq!(
            engine.content_read(&workspace).unwrap().1.goal.as_deref(),
            Some("Prepared outside lock")
        );
        assert_eq!(
            engine
                .content_read(&other.workspace_id)
                .unwrap()
                .1
                .goal
                .as_deref(),
            Some("Independent update")
        );
    }

    #[test]
    fn a_stale_prepared_body_cannot_replace_a_newer_committed_pointer() {
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let (captured, doc) = engine.content_read(&workspace).unwrap();
        let (next, _) =
            task::apply(&doc, &input(&workspace, 1, "Stale prepared goal"), "test").unwrap();
        engine
            .planning("update", &input(&workspace, 1, "Newer committed goal"))
            .unwrap();
        assert_eq!(
            captured.publish(&engine, &next).unwrap_err().code,
            "task_conflict"
        );
        assert_eq!(
            engine.content_read(&workspace).unwrap().1.goal.as_deref(),
            Some("Newer committed goal")
        );
    }

    #[test]
    fn committed_content_survives_owner_restart_and_old_body_preparation() {
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let first = inspect(
            &fixture.root,
            "task_show",
            &Input {
                workspace: workspace.clone(),
                ..Input::default()
            },
        )
        .unwrap();
        assert_eq!(first["goal"], "Ship the API");
        assert_eq!(first["revision"], 1);
        engine
            .planning("update", &input(&workspace, 1, "Ship the verified API"))
            .unwrap();
        {
            let store = lock(&engine.store).unwrap();
            let saved = task::storage::selected(&store.state, &workspace).unwrap();
            let mut doc = task::storage::load(&fixture.root, &store.state, saved).unwrap();
            doc.goal = Some("Uncommitted prepared body".into());
            doc.revision += 1;
            task::storage::prepare(&fixture.root, &doc, store.state.planning.get(&workspace))
                .unwrap();
        }
        drop(engine);
        let engine = Engine::open(&fixture.root).unwrap();
        let value = inspect(
            &fixture.root,
            "task_show",
            &Input {
                workspace,
                ..Input::default()
            },
        )
        .unwrap();
        assert_eq!(value["goal"], "Ship the verified API");
        assert_eq!(value["revision"], 2);
        assert!(!fixture.root.join("manager.sock").exists());
        drop(engine);
    }

    #[test]
    fn competing_content_writers_commit_one_revision_without_lost_edits() {
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let handles: Vec<_> = ["First goal", "Second goal"]
            .into_iter()
            .map(|goal| {
                let engine = Arc::clone(&engine);
                let barrier = Arc::clone(&barrier);
                let input = input(&workspace, 1, goal);
                std::thread::spawn(move || {
                    barrier.wait();
                    engine.planning("task_update", &input)
                })
            })
            .collect();
        barrier.wait();
        let results: Vec<_> = handles
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|r| r.as_ref().is_err_and(|e| e.code == "task_conflict"))
                .count(),
            1
        );
        assert_eq!(
            inspect(
                &fixture.root,
                "task_show",
                &Input {
                    workspace,
                    ..Input::default()
                }
            )
            .unwrap()["revision"],
            2
        );
    }

    #[test]
    fn corrupted_committed_body_refuses_without_resetting_the_workspace() {
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let reference = lock(&engine.store).unwrap().state.planning[&workspace].clone();
        let path = reference
            .directory
            .path
            .join(format!("{}.json", reference.digest));
        std::fs::write(&path, "{}").unwrap();
        let error = inspect(
            &fixture.root,
            "task_show",
            &Input {
                workspace: workspace.clone(),
                ..Input::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.code, "corrupt_state");
        // The refusal names the failed check, the file to preserve and the removal recovery route.
        assert_eq!(error.context["check"], "digest", "{error:?}");
        assert_eq!(error.context["expected"], reference.digest.as_str());
        assert_eq!(error.context["workspace_id"], workspace.as_str());
        assert_eq!(error.context["next_actions"][0]["tool"], "workspace_remove");
        assert!(
            error.message.contains(&path.display().to_string()),
            "{error:?}"
        );
        assert_eq!(
            lock(&engine.store).unwrap().state.planning[&workspace],
            reference
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), "{}");
    }

    #[test]
    fn legacy_agent_message_data_is_removed_after_loading_a_saved_task() {
        use task::model::{Direction, History, Message, MessageKind};

        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let (captured, mut legacy) = engine.content_read(&workspace).unwrap();
        let edit_history = legacy.history.clone();
        legacy.revision += 1;
        legacy.history.push(History {
            revision: legacy.revision,
            recorded_at: 1,
            origin: "cli".into(),
            changed_ids: vec!["b".repeat(32)],
            changes: vec![Change {
                op: "agent_message_add".into(),
                fields: json!({"direction":"from_agent","kind":"progress","text":"Expired report"}),
                key: None,
            }],
            before: std::collections::BTreeMap::new(),
        });
        legacy.revision += 1;
        legacy.messages.push(Message {
            id: "c".repeat(32),
            recorded_at: 2,
            revision: legacy.revision,
            direction: Direction::ToAgent,
            kind: MessageKind::Message,
            bytes: 8,
            digest: Some("d".repeat(64)),
            ..Message::default()
        });
        captured.publish(&engine, &legacy).unwrap();

        let (_, loaded) = engine.content_read(&workspace).unwrap();
        assert_eq!(loaded.history, edit_history);
        assert_eq!(loaded.revision, legacy.revision);
        assert_eq!(loaded.messages[0].revision, legacy.revision);
        let page = task::read(
            &loaded,
            "task_show",
            &Input {
                section: "messages".into(),
                ..Input::default()
            },
        )
        .unwrap();
        assert_eq!(page["objects"][0]["bytes"], 8);
        assert!(page["objects"][0].get("digest").is_none());
    }

    #[test]
    fn initial_content_is_reclaimed_when_registration_cannot_publish() {
        let fixture = Fixture::new();
        let engine = Engine::open(&fixture.root).unwrap();
        let journal = fixture.root.join("journal.jsonl");
        std::fs::rename(&journal, fixture.root.join("original-journal.jsonl")).unwrap();
        std::fs::create_dir(&journal).unwrap();
        assert!(
            engine
                .reserve_attachment_with_content(
                    "acme".into(),
                    &fixture.project,
                    &fixture.checkout,
                    &id().unwrap(),
                    None,
                    Some(Initial {
                        goal: Some("Unpublished goal".into()),
                        ..Initial::default()
                    }),
                )
                .is_err()
        );
        let store = lock(&engine.store).unwrap();
        assert!(!store.poisoned, "no publication was attempted");
        assert!(store.state.planning.is_empty());
        assert!(store.state.workspaces.is_empty());
        assert_eq!(
            std::fs::read_dir(fixture.root.join("workspace-content"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn registration_commits_without_writing_the_snapshot_and_keeps_initial_content() {
        let fixture = Fixture::new();
        let engine = Engine::open(&fixture.root).unwrap();
        let snapshot = fixture.root.join("registry.json");
        let saved = fixture.root.join("original-snapshot.json");
        std::fs::rename(&snapshot, &saved).unwrap();
        std::fs::create_dir(&snapshot).unwrap();
        let request = id().unwrap();
        let result = engine.reserve_attachment_with_content(
            "acme".into(),
            &fixture.project,
            &fixture.checkout,
            &request,
            None,
            Some(Initial {
                goal: Some("Ship the API".into()),
                description: Some("Keep the accepted registration context".into()),
                checks: vec!["Verified deployment".into()],
                ..Initial::default()
            }),
        );
        // A commit appends to the journal only; the unwritable snapshot path
        // is not touched until compaction.
        result.unwrap();
        let (workspace, reference) = {
            let store = lock(&engine.store).unwrap();
            assert!(!store.poisoned);
            let operation = &store.state.operations[&request];
            (
                operation.workspace_id.clone(),
                store.state.planning[&operation.workspace_id].clone(),
            )
        };
        let body = reference
            .directory
            .path
            .join(format!("{}.json", reference.digest));
        assert!(
            body.is_file(),
            "journaled initial content must be stored with its registration"
        );
        drop(engine);
        std::fs::remove_dir(&snapshot).unwrap();
        std::fs::rename(saved, &snapshot).unwrap();
        let reopened = Engine::open(&fixture.root).unwrap();
        let (_, content) = reopened.content_read(&workspace).unwrap();
        assert_eq!(content.goal.as_deref(), Some("Ship the API"));
        assert_eq!(
            content.description,
            "Keep the accepted registration context"
        );
        assert_eq!(content.revision, 1);
        assert_eq!(content.checks[0].text, "Verified deployment");
        assert_eq!(
            lock(&reopened.store).unwrap().state.operations[&request].workspace_id,
            workspace
        );
    }

    /// The manager records the origin the requesting process sent, not its own.
    #[test]
    fn manager_records_the_origin_of_the_requesting_process() {
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let request = |revision, goal, origin: Option<&str>| {
            let mut action =
                serde_json::to_value(action("update".into(), input(&workspace, revision, goal)))
                    .unwrap();
            match origin {
                Some(origin) => action["origin"] = json!(origin),
                None => {
                    action.as_object_mut().unwrap().remove("origin");
                }
            }
            serde_json::from_value::<Action>(action).unwrap()
        };
        engine
            .dispatch(request(1, "From an MCP server", Some("mcp")))
            .unwrap();
        // A request without the field is a CLI edit, as before the field.
        engine
            .dispatch(request(2, "From a terminal", None))
            .unwrap();
        let history = engine
            .content_snapshot(&workspace)
            .unwrap()
            .load()
            .unwrap()
            .history;
        let origins: Vec<_> = history[history.len() - 2..]
            .iter()
            .map(|entry| entry.origin.as_str())
            .collect();
        assert_eq!(origins, ["mcp", "cli"]);
    }

    #[test]
    fn initial_context_retry_retains_later_content_and_rejects_changed_initial_intent() {
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        engine
            .planning("update", &input(&workspace, 1, "Updated goal"))
            .unwrap();
        let initial = Initial {
            goal: Some("Ship the API".into()),
            checks: vec!["Verified deployment".into()],
            ..Initial::default()
        };
        let retried = engine
            .reserve_attachment_with_content(
                "acme".into(),
                &fixture.project,
                &fixture.checkout,
                &id().unwrap(),
                None,
                Some(initial.clone()),
            )
            .unwrap();
        assert_eq!(retried.0.workspace_id, workspace);
        assert!(!retried.1);
        let changed = Initial {
            goal: Some("Different initial intent".into()),
            ..initial
        };
        assert_eq!(
            engine
                .reserve_attachment_with_content(
                    "acme".into(),
                    &fixture.project,
                    &fixture.checkout,
                    &id().unwrap(),
                    None,
                    Some(changed)
                )
                .unwrap_err()
                .code,
            "request_conflict"
        );
        // Content prepared for the reused and refused requests is not left behind.
        let folders: Vec<_> = std::fs::read_dir(fixture.root.join("workspace-content"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(folders, std::slice::from_ref(&workspace));
        assert_eq!(
            inspect(
                &fixture.root,
                "task_show",
                &Input {
                    workspace,
                    ..Input::default()
                }
            )
            .unwrap()["goal"],
            "Updated goal"
        );
    }

    #[test]
    fn export_file_is_one_revision_and_refuses_accidental_overwrite() {
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let path = fixture.root.with_file_name("export.json");
        let input = Input {
            workspace,
            output: Some(path.clone()),
            format: "json".into(),
            ..Default::default()
        };
        let value = inspect(&fixture.root, "task_export", &input).unwrap();
        assert_eq!(value["revision"], 1);
        let doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(doc["goal"], "Ship the API");
        assert!(doc.get("history").is_none());
        assert!(inspect(&fixture.root, "task_export", &input).is_err());
        // A reader holding the previous file sees the complete old export,
        // while overwrite publishes a different file containing the new one.
        let mut old_file = std::fs::File::open(&path).unwrap();
        engine
            .planning(
                "update",
                &self::input(&input.workspace, 1, "New export goal"),
            )
            .unwrap();
        inspect(
            &fixture.root,
            "task_export",
            &Input {
                overwrite: true,
                ..input.clone()
            },
        )
        .unwrap();
        let mut old_text = String::new();
        std::io::Read::read_to_string(&mut old_file, &mut old_text).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&old_text).unwrap()["goal"],
            "Ship the API"
        );
        let current: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(current["goal"], "New export goal");
        assert_eq!(current["revision"], 2);
        #[cfg(unix)]
        {
            let link = path.with_file_name("export-link.json");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert_eq!(
                inspect(
                    &fixture.root,
                    "task_export",
                    &Input {
                        output: Some(link.clone()),
                        overwrite: true,
                        ..input
                    }
                )
                .unwrap_err()
                .code,
                "task_invalid"
            );
            assert!(
                std::fs::symlink_metadata(link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap(),
                current
            );
        }
    }

    #[test]
    fn task_note_add_stamps_verified_caller_execution_and_rejects_forged_field() {
        let fixture = Fixture::new();
        let (engine, workspace) = fixture.register();
        let execution = "a".repeat(32);
        let add_note = |revision: u64, text: &str| Input {
            workspace: workspace.clone(),
            if_revision: Some(revision),
            changes: vec![Change {
                op: "note_add".into(),
                fields: serde_json::json!({"text": text}),
                key: None,
            }],
            ..Input::default()
        };
        engine
            .planning_from_hosts(
                "task_note_add",
                &add_note(1, "agent note"),
                crate::workspaces::model::Origin::current(),
                |_, _| vec![execution.clone()],
            )
            .unwrap();
        engine
            .planning_from(
                "task_note_add",
                &add_note(2, "coordinator note"),
                crate::workspaces::model::Origin::current(),
            )
            .unwrap();
        let (_, doc) = engine.content_read(&workspace).unwrap();
        assert_eq!(doc.notes.len(), 2);
        assert_eq!(doc.notes[0].text, "agent note");
        assert_eq!(
            doc.notes[0].execution_id.as_deref(),
            Some(execution.as_str())
        );
        assert_eq!(doc.notes[1].text, "coordinator note");
        assert_eq!(doc.notes[1].execution_id, None);
        // Public callers cannot forge execution_id on note_add.
        let forged = Input {
            workspace,
            if_revision: Some(3),
            changes: vec![Change {
                op: "note_add".into(),
                fields: serde_json::json!({"text": "forged", "execution_id": execution}),
                key: None,
            }],
            ..Input::default()
        };
        assert_eq!(
            engine
                .planning_from(
                    "task_note_add",
                    &forged,
                    crate::workspaces::model::Origin::current(),
                )
                .unwrap_err()
                .code,
            "task_invalid"
        );
    }
}
