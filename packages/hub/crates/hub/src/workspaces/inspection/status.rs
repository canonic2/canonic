//! `hub status`: the project and the caller's place in it, from recorded state.
//!
//! It starts no manager, runs no Git and probes no tools. The caller context
//! keeps directory selection apart from the workspace and execution hosting
//! this process; the reported workspace is the one containing the current
//! directory, otherwise the one hosting this process. A running manager
//! answers from the state it holds; otherwise one committed snapshot is read.

use crate::features::task::storage::Reference;
use crate::workspaces::model::{Action, Registry, Workspace};
use crate::workspaces::project::Location;
use crate::workspaces::{Result, storage};
use serde_json::{Value, json};
use std::path::Path;

/// Agents listed for one workspace; the rest are counted.
const AGENTS: usize = 16;

pub(crate) fn inspect(cli: &crate::interface::cli::Cli, project: &Location) -> Result<Value> {
    let root = &project.state;
    let (mut context, state, manager) = context(root)?;
    // A manager's reply carries the workspace it selected from its own state;
    // the project is reported once, below.
    let answered = context.as_object_mut().and_then(|object| {
        object.remove("project");
        object.remove("workspace")
    });
    let workspace = match (answered, &state) {
        (Some(workspace), None) => workspace,
        (_, Some(state)) => selected(root, state, &context).map_or(Value::Null, |s| s.finish(root)),
        (None, None) => Value::Null,
    };
    let mut result = json!({
        "project":{"root":project.root,"selected_by":selected_by(cli, project)},
        "manager":{"state":manager},
        "caller":context,
        "workspace":workspace,
        "agent_configuration":crate::integrations::agent_config::commands::status(cli),
    });
    storage::assessment::decorate(root, &mut result)?;
    super::super::pagination::workspace_preview(&mut result["workspace"]);
    Ok(result)
}

#[cfg(unix)]
fn context(root: &Path) -> Result<(Value, Option<Registry>, &'static str)> {
    let reading = crate::workspaces::closure::caller::context_reading(root)?;
    Ok((reading.context, reading.state, reading.manager))
}

/// Without native caller observation, hosting stays unknown.
#[cfg(not(unix))]
fn context(root: &Path) -> Result<(Value, Option<Registry>, &'static str)> {
    let state = if root.join("format.json").exists() {
        storage::Store::snapshot(root)?
    } else {
        Registry::default()
    };
    let cwd = std::env::current_dir()
        .and_then(|path| path.canonicalize())
        .ok();
    let directory: Vec<_> = cwd
        .as_deref()
        .and_then(|here| crate::workspaces::select_registered(&state, here).ok())
        .map(|id| json!({"workspace_id":id}))
        .into_iter()
        .collect();
    Ok((
        json!({"cwd":cwd,"directory_workspaces":directory,"hosting":[],"evidence":"unknown","subject":"this_process"}),
        Some(state),
        "unknown",
    ))
}

/// How discovery found the project: `--project`, a workspace link or the
/// current directory.
fn selected_by(cli: &crate::interface::cli::Cli, project: &Location) -> &'static str {
    if cli.root_explicit {
        "project_option"
    } else if project.linked_checkout.is_some() {
        "workspace_link"
    } else {
        "current_directory"
    }
}

/// The workspace containing the current directory, otherwise the one hosting
/// this process; nested executions of one workspace host it once. Ambiguity
/// selects nothing.
fn selection(context: &Value) -> Option<(String, &'static str)> {
    let one = |items: &Value| {
        let workspaces: std::collections::BTreeSet<_> = items
            .as_array()?
            .iter()
            .filter_map(|item| item["workspace_id"].as_str())
            .collect();
        match workspaces.into_iter().collect::<Vec<_>>().as_slice() {
            [only] => Some((*only).to_owned()),
            _ => None,
        }
    };
    one(&context["directory_workspaces"])
        .map(|id| (id, "directory"))
        .or_else(|| one(&context["hosting"]).map(|id| (id, "hosting")))
}

/// The selected workspace's recorded view, taken from `state` (under the
/// manager's lock when it answers), before its task is read.
pub(crate) struct Selected {
    view: Value,
    task: Option<(Workspace, Option<Reference>)>,
}

/// The workspace `context` selects in `state`, with its identity, runtime and
/// processes; [`Selected::finish`] adds its task summary and agents.
pub(crate) fn selected(root: &Path, state: &Registry, context: &Value) -> Option<Selected> {
    let (id, source) = selection(context)?;
    let view = match super::inspect_state(
        root,
        state,
        &Action::Status {
            workspace: id.clone(),
        },
    ) {
        Ok(view) => view,
        Err(error) => {
            return Some(Selected {
                view: json!({"id":id,"selected_by":source,"error":{"code":error.code,"message":error.message}}),
                task: None,
            });
        }
    };
    let mut result = json!({
        "id":view["id"],"name":view["name"],"address":view["address"],"selected_by":source,
        "checkout":view["checkout"]["path"],"state":view["state"],"processes":view["executions"],"processes_total":view["executions_total"],"processes_tool":"process_list",
    });
    for field in ["diagnostics", "removing"] {
        if let Some(value) = view.get(field) {
            result[field] = value.clone();
        }
    }
    Some(Selected {
        view: result,
        task: state
            .workspaces
            .get(&id)
            .map(|workspace| (workspace.clone(), state.planning.get(&id).cloned())),
    })
}

impl Selected {
    /// Reads the task outside any lock and adds its summary and agents; a
    /// failed read is reported in place.
    pub(crate) fn finish(mut self, root: &Path) -> Value {
        let Some((workspace, reference)) = self.task else {
            return self.view;
        };
        let read =
            crate::features::task::storage::load_reference(root, reference.as_ref(), &workspace)
                .and_then(|document| {
                    let input = crate::features::task::model::Input {
                        section: "summary".into(),
                        ..Default::default()
                    };
                    Ok((
                        crate::features::task::read(&document, "task_show", &input)?,
                        listed(&document),
                    ))
                });
        let (task, agents) = read.unwrap_or_else(|error| {
            let failure = json!({"error":{"code":error.code,"message":error.message}});
            (failure.clone(), failure)
        });
        self.view["task"] = task;
        self.view["agents"] = agents;
        self.view
    }
}

/// The agents working in `workspace`, from the agent records beside its task,
/// read outside any lock from the reference its caller captured.
pub(crate) fn agents(root: &Path, workspace: &Workspace, reference: Option<&Reference>) -> Value {
    match crate::features::task::storage::load_reference(root, reference, workspace) {
        Ok(document) => listed(&document),
        Err(error) => json!({"error":{"code":error.code,"message":error.message}}),
    }
}

fn listed(document: &crate::features::task::model::Document) -> Value {
    let mut agents: Vec<_> = document.agents.values().collect();
    agents.sort_by_key(|agent| std::cmp::Reverse(agent.updated_at));
    let items: Vec<_> = agents
        .iter()
        .take(AGENTS)
        .map(|agent| {
            json!({"id":agent.id,"kind":agent.kind,"host":agent.host,"state":agent.state,
                "verification":agent.verification,"updated_at":agent.updated_at})
        })
        .collect();
    json!({"items":items,"total":agents.len(),"list_tool":"agent_list"})
}

#[cfg(test)]
mod tests {
    use crate::features::agents::model::{Agent, State, Verification};
    use crate::features::task::model::Document;
    use crate::workspaces::model::{Binding, Identity};

    fn agent(id: usize, updated_at: u64) -> Agent {
        Agent {
            id: format!("{id:032x}"),
            workspace_id: "a".repeat(32),
            kind: "codex".into(),
            host: Some("acme-host".into()),
            host_id: "host".into(),
            thread_id: format!("thread-{id}"),
            session_id: None,
            checkout: Binding {
                path: "../acme".into(),
                identity: Identity::default(),
            },
            model: None,
            state: State::Active,
            verification: Verification::Verified,
            operation_sequence: 0,
            started_at: 0,
            updated_at,
        }
    }

    #[test]
    fn agents_summary_lists_the_latest_records_and_counts_the_rest() {
        let mut document = Document::default();
        for id in 0..super::AGENTS + 2 {
            let agent = agent(id, id as u64);
            document.agents.insert(agent.id.clone(), agent);
        }
        let summary = super::listed(&document);
        let items = summary["items"].as_array().unwrap();
        assert_eq!(items.len(), super::AGENTS);
        assert_eq!(items[0]["updated_at"], super::AGENTS + 1);
        assert_eq!(items[0]["kind"], "codex");
        assert_eq!(items[0]["state"], "active");
        assert_eq!(items[0]["verification"], "verified");
        assert_eq!(summary["total"], super::AGENTS + 2);
        assert_eq!(summary["list_tool"], "agent_list");
        assert_eq!(
            super::listed(&Document::default())["items"],
            serde_json::json!([])
        );
    }
}
