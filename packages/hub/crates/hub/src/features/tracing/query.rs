use super::{
    Source, Span, Tags, settings,
    storage::{Store, validate_id},
};
use crate::{
    features::{pagination, reporting::Outcome},
    workspaces::{Error, Result, model, storage},
};
use canonic_mcp_kit::page::{Builder, Casing, Limits, Position};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

const SCAN: usize = 128;
const DIAGNOSTIC_LIMIT: usize = 16;

#[derive(Clone, Debug, Default, clap::Args, Deserialize, Serialize)]
#[serde(default)]
pub struct Filters {
    /// Start at or after this Unix second.
    #[arg(long)]
    since: Option<u64>,
    /// Start before this Unix second.
    #[arg(long)]
    before: Option<u64>,
    /// Registered project ID.
    #[arg(long = "project-id")]
    project_id: Option<String>,
    /// Workspace ID.
    #[arg(long = "workspace-id")]
    workspace_id: Option<String>,
    /// Task ID.
    #[arg(long)]
    task: Option<String>,
    /// Observed model ID.
    #[arg(long)]
    model: Option<String>,
    /// Observed skill name.
    #[arg(long)]
    skill: Option<String>,
    /// Observed MCP server name.
    #[arg(long)]
    server: Option<String>,
    /// Observed MCP tool name.
    #[arg(long)]
    tool: Option<String>,
    /// Outcome of a span.
    #[arg(long)]
    outcome: Option<Outcome>,
    #[serde(skip)]
    #[arg(long = "tag", value_name = "KEY=VALUE")]
    tag_flags: Vec<String>,
    #[arg(skip)]
    tags: Tags,
}

impl Filters {
    fn prepared(&self) -> Result<Self> {
        let mut filters = self.clone();
        if !filters.tag_flags.is_empty() {
            filters.tags = crate::features::tracing::tags_from_flags(&filters.tag_flags)?;
        }
        for id in [&filters.project_id, &filters.workspace_id, &filters.task]
            .into_iter()
            .flatten()
        {
            validate_id(id)?;
        }
        Ok(filters)
    }

    fn matches(&self, span: &Span) -> bool {
        let optional = |filter: &Option<String>, value: Option<&str>| {
            filter.as_deref().is_none_or(|filter| Some(filter) == value)
        };
        self.since.is_none_or(|since| span.started_at >= since)
            && self.before.is_none_or(|before| span.started_at < before)
            && optional(&self.project_id, Some(&span.project_id))
            && optional(&self.workspace_id, Some(&span.workspace_id))
            && optional(&self.task, Some(&span.task_id))
            && optional(&self.model, span.observed_model.as_deref())
            && optional(&self.skill, span.skill.as_deref())
            && optional(&self.server, span.server.as_deref())
            && optional(&self.tool, span.tool.as_deref())
            && self.outcome.is_none_or(|outcome| span.outcome == outcome)
            && self
                .tags
                .as_map()
                .iter()
                .all(|(key, value)| span.tags.as_map().get(key) == Some(value))
    }
}

#[derive(Clone, Debug, clap::Subcommand)]
pub enum Command {
    /// List retained spans across workspaces.
    List {
        #[command(flatten)]
        filters: Box<Filters>,
        #[command(flatten)]
        page: pagination::Arguments,
        /// Search registered local projects.
        #[arg(long)]
        all_projects: bool,
    },
    /// Show a trace and its direct edges, or read one span by ID.
    Show {
        id: String,
        /// Read a single span instead of the trace containing it.
        #[arg(long)]
        span: bool,
        #[command(flatten)]
        page: pagination::Arguments,
        /// Search registered local projects.
        #[arg(long)]
        all_projects: bool,
    },
    /// Preview or apply retention to inactive records.
    Prune {
        /// Apply the configured age limit.
        #[arg(long)]
        yes: bool,
    },
}

impl Command {
    pub(crate) fn all_projects(&self) -> bool {
        match self {
            Self::List { all_projects, .. } | Self::Show { all_projects, .. } => *all_projects,
            Self::Prune { .. } => false,
        }
    }

    pub(crate) fn run(&self, root: Option<&Path>) -> Result<Value> {
        match self {
            Self::List { filters, page, .. } => list(root, &filters.prepared()?, page, None),
            Self::Show { id, span, page, .. } => {
                validate_id(id)?;
                if *span {
                    return show_span(root, id);
                }
                let mut result = list(root, &Filters::default(), page, Some(id))?;
                result["trace_id"] = json!(id);
                Ok(result)
            }
            Self::Prune { yes } => {
                let root =
                    root.ok_or_else(|| Error::new("trace_project", "Select a project to prune"))?;
                let days = settings(root)?.max_age_days.ok_or_else(|| {
                    Error::new(
                        "trace_retention",
                        "Set tracing.max_age_days in the project configuration before pruning",
                    )
                })?;
                let cutoff = model::now().saturating_sub(u64::from(days.get()) * 86_400);
                let count =
                    Store::open(root, false)?.map_or(Ok(0), |store| store.prune(cutoff, *yes))?;
                Ok(json!({"eligible":count,"applied":yes}))
            }
        }
    }
}

/// What inspection could not read. The total also counts omitted items.
#[derive(Default)]
struct Unavailable {
    items: Vec<Value>,
    total: usize,
}

impl Unavailable {
    fn push(&mut self, item: Value) {
        self.total += 1;
        if self.items.len() < DIAGNOSTIC_LIMIT {
            self.items.push(item);
        }
    }
}

#[derive(Default)]
struct Projects {
    stores: BTreeMap<String, Store>,
    unavailable: Unavailable,
}

impl Projects {
    fn load(root: Option<&Path>, project_id: Option<&str>) -> Result<Self> {
        let mut result = Self::default();
        if let Some(root) = root {
            if let Some(store) = Store::open(root, false)? {
                let project = storage::root_id(root)?;
                if project_id.is_none_or(|selected| selected == project) {
                    result.stores.insert(project, store);
                }
            }
            return Ok(result);
        }
        #[cfg(unix)]
        {
            for (id, path) in crate::workspaces::checkouts::registered_projects()? {
                if project_id.is_some_and(|selected| selected != id) {
                    continue;
                }
                let store = storage::root_id(&path).and_then(|current| {
                    if current != id {
                        return Err(Error::new(
                            "trace_project_identity",
                            "The registered project has moved or changed",
                        ));
                    }
                    Store::open(&path, false)
                });
                match store {
                    Ok(Some(store)) => {
                        result.stores.entry(id).or_insert(store);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        result
                            .unavailable
                            .push(json!({"project_id":id, "code":error.code}));
                    }
                }
            }
            Ok(result)
        }
        #[cfg(not(unix))]
        Err(Error::new(
            "trace_projects",
            "Hub-wide trace inspection needs a local project registry",
        ))
    }

    fn diagnostics(&self, result: &mut Value) {
        result["unavailable_projects"] = json!(self.unavailable.items);
        result["unavailable_projects_total"] = json!(self.unavailable.total);
    }

    fn traces(&mut self, trace: Option<&str>) -> BTreeMap<String, String> {
        let mut resolved = BTreeMap::new();
        if let Some(trace) = trace {
            // A bad alias has the same per-project isolation as a bad store;
            // it must not hide readable results from the remaining projects.
            self.stores
                .retain(|project, store| match store.resolve_trace(trace) {
                    Ok(trace) => {
                        resolved.insert(project.clone(), trace);
                        true
                    }
                    Err(error) => {
                        self.unavailable
                            .push(json!({"project_id":project,"code":error.code}));
                        false
                    }
                });
        }
        resolved
    }

    fn read(&self, project: &str, id: &str) -> Result<Option<Span>> {
        let Some(store) = self.stores.get(project) else {
            return Ok(None);
        };
        let Some(mut span) = store.read(id)? else {
            return Ok(None);
        };
        if span.project_id != project {
            return Err(Error::new(
                "trace_project_identity",
                "A trace span belongs to another project",
            ));
        }
        // External native sessions never acquired Hub lifetime leases. A missing
        // lease cannot establish interruption for their unresolved descendants.
        let managed = match span.source {
            Source::HostThread => false,
            Source::Native => span.owner_span_id.as_deref().is_some_and(|owner| {
                store.read(owner).is_ok_and(|owner| {
                    owner.is_some_and(|owner| {
                        matches!(owner.source, Source::HubTerminal | Source::HubRelay)
                    })
                })
            }),
            Source::HubTerminal | Source::HubRelay => true,
        };
        if span.outcome == Outcome::Incomplete
            && managed
            && !span.stop_observed
            && !store.active(span.owner_span_id.as_deref().unwrap_or(id))?
        {
            span.outcome = Outcome::Interrupted;
        }
        Ok(Some(span))
    }

    fn view(&self, span: &Span) -> Result<Value> {
        let mut value = serde_json::to_value(span)?;
        value["parent_status"] = json!(match span.parent_span_id.as_deref() {
            None => "unlinked",
            Some(parent)
                if self
                    .stores
                    .values()
                    .any(|store| store.read(parent).is_ok_and(|candidate| {
                        candidate.is_some_and(|row| row.trace_id == span.trace_id)
                    })) =>
                "linked",
            Some(_) => "unavailable",
        });
        Ok(value)
    }
}

fn list(
    root: Option<&Path>,
    filters: &Filters,
    page: &pagination::Arguments,
    trace: Option<&str>,
) -> Result<Value> {
    let scope = pagination::scope("trace_list", &(root, filters, trace))?;
    let cursor = pagination::start(&scope, page)?;
    let cursor = cursor
        .as_deref()
        .map(|key| {
            std::str::from_utf8(key)
                .ok()
                .and_then(|key| key.split_at_checked(32))
                .filter(|(project, id)| model::valid_id(project) && model::valid_id(id))
                .ok_or(canonic_mcp_kit::page::Error::InvalidCursor)
        })
        .transpose()?;
    let mut projects = Projects::load(root, filters.project_id.as_deref())?;
    let traces = projects.traces(trace);
    let mut candidates = Vec::new();
    for (project, store) in &projects.stores {
        if cursor.is_some_and(|(previous, _)| previous > project.as_str()) {
            continue;
        }
        let seek = cursor
            .filter(|(previous, _)| *previous == project)
            .map(|(_, span)| span);
        candidates.extend(
            store
                .candidates(seek, SCAN + 1 - candidates.len())?
                .into_iter()
                .map(|id| (project, id)),
        );
        if candidates.len() > SCAN {
            break;
        }
    }
    let read_tool = if trace.is_some() {
        "trace_show"
    } else {
        "trace_list"
    };
    let mut builder = Builder::new(
        &scope,
        Limits::STANDARD.limit(page.limit)?,
        Limits::STANDARD,
        1024 * 1024,
        read_tool,
    )?;
    let mut unavailable = Unavailable::default();
    let mut examined = 0;
    let mut last = None;
    for (project, id) in candidates.iter().take(SCAN) {
        if builder.is_full() {
            break;
        }
        let key = Position::Keyset(format!("{project}{id}").into_bytes());
        match projects.read(project, id) {
            Ok(Some(span))
                if traces
                    .get(*project)
                    .is_none_or(|trace| trace == &span.trace_id)
                    && filters.matches(&span) =>
            {
                if !builder.push(projects.view(&span)?, &key)? {
                    break;
                }
            }
            Ok(_) => {}
            Err(error) => {
                unavailable.push(json!({"project_id":project,"span_id":id,"code":error.code}));
            }
        }
        last = Some(key);
        examined += 1;
    }
    let more = examined < candidates.len();
    let mut result = builder.finish(more).render(Casing::Snake);
    if more && let Some(key) = last {
        result["next_cursor"] = json!(scope.encode(&key)?);
    }
    projects.diagnostics(&mut result);
    result["unavailable_spans"] = json!(unavailable.items);
    result["unavailable_spans_total"] = json!(unavailable.total);
    Ok(result)
}

fn show_span(root: Option<&Path>, id: &str) -> Result<Value> {
    let projects = Projects::load(root, None)?;
    for project in projects.stores.keys() {
        if let Some(span) = projects.read(project, id)? {
            let mut result = projects.view(&span)?;
            projects.diagnostics(&mut result);
            return Ok(result);
        }
    }
    let mut error = Error::new("trace_missing", "No accessible project contains this span");
    error.context.insert(
        "unavailable_projects_total".into(),
        json!(projects.unavailable.total),
    );
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unleased_native_descendants_keep_unknown_outcomes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        storage::directory(&root).unwrap();
        let store = Store::open(&root, true).unwrap().unwrap();
        let owner = Span::session(
            "a".repeat(32),
            "b".repeat(32),
            &"c".repeat(32),
            "codex",
            Source::Native,
        );
        let mut child = owner.child("d".repeat(32), super::super::Kind::Subagent);
        child.owner_span_id = Some(owner.id.clone());
        store.write(&owner).unwrap();
        store.write(&child).unwrap();
        let projects = Projects {
            stores: BTreeMap::from([(owner.project_id.clone(), store)]),
            ..Projects::default()
        };
        assert_eq!(
            projects
                .read(&owner.project_id, &child.id)
                .unwrap()
                .unwrap()
                .outcome,
            Outcome::Incomplete
        );
    }

    #[test]
    fn unavailable_alias_is_a_project_diagnostic_instead_of_aborting_the_query() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        storage::directory(&root).unwrap();
        storage::atomic(
            &root.join("format.json"),
            &storage::encode(&json!({"version":storage::STATE_VERSION,"root_id":"b".repeat(32)}))
                .unwrap(),
        )
        .unwrap();
        let trace = "a".repeat(32);
        {
            let store = Store::open(&root, true).unwrap().unwrap();
            store.write_index("trace-alias", &trace, &42).unwrap();
        }
        let result = list(
            Some(&root),
            &Filters::default(),
            &pagination::Arguments::default(),
            Some(&trace),
        )
        .unwrap();
        assert_eq!(result["unavailable_projects_total"], 1);
        assert_eq!(result["items"], json!([]));
    }
}
