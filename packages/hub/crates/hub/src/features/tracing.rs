//! Private, payload-free agent activity retained independently of workspaces.

#[cfg(target_os = "macos")]
mod claude;
#[cfg(target_os = "macos")]
mod codex;
#[cfg(unix)]
pub(crate) mod host_thread;
#[cfg(any(target_os = "macos", test))]
mod native_hooks;
#[cfg(target_os = "macos")]
mod native_sessions;
mod query;
mod storage;

pub(crate) use query::{Command, Filters};

use crate::{
    features::{
        configuration::{self, model::Tracing},
        reporting::{Coverage, Outcome, Tokens, label},
    },
    workspaces::{Error, Result, model, project},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[cfg(target_os = "macos")]
pub(crate) use native_hooks::{Host, observe};
#[cfg(target_os = "macos")]
pub(crate) use storage::{Capture, Launch, terminal_identity};

const VERSION: u32 = 2;
const MAX_TAGS: usize = 16;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(try_from = "BTreeMap<String, String>")]
pub(crate) struct Tags(BTreeMap<String, String>);

impl Tags {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn from_json(value: &serde_json::Value) -> Result<Self> {
        value.get("tags").map_or_else(
            || Ok(Self::default()),
            |tags| {
                serde_json::from_value(tags.clone()).map_err(|_| {
                    Error::new(
                        "invalid_arguments",
                        "Trace tags require up to 16 short identifier keys and values",
                    )
                })
            },
        )
    }

    pub(crate) fn from_flags(flags: &[String]) -> Result<Self> {
        let mut tags = BTreeMap::new();
        for flag in flags {
            let (key, value) = flag
                .split_once('=')
                .ok_or_else(|| Error::new("invalid_arguments", "Use KEY=VALUE for a trace tag"))?;
            if tags.insert(key.to_owned(), value.to_owned()).is_some() {
                return Err(Error::new(
                    "invalid_arguments",
                    "A trace tag key may only be supplied once",
                ));
            }
        }
        Self::try_from(tags).map_err(|message| Error::new("invalid_arguments", message))
    }

    #[cfg(any(target_os = "macos", test))]
    fn with_fallbacks(
        mut self,
        inherited: Option<&Self>,
        defaults: Option<&Self>,
    ) -> (Self, usize) {
        let mut omitted = std::collections::BTreeSet::new();
        for (key, value) in inherited
            .into_iter()
            .chain(defaults)
            .flat_map(|tags| &tags.0)
        {
            if self.0.contains_key(key) {
                continue;
            }
            if self.0.len() == MAX_TAGS {
                omitted.insert(key);
            } else {
                self.0.insert(key.clone(), value.clone());
            }
        }
        (self, omitted.len())
    }
}

impl TryFrom<BTreeMap<String, String>> for Tags {
    type Error = &'static str;

    fn try_from(values: BTreeMap<String, String>) -> std::result::Result<Self, Self::Error> {
        if values.len() > MAX_TAGS || !values.iter().all(|(key, value)| label(key) && label(value))
        {
            return Err("Trace tags require at most 16 keys with short identifier keys and values");
        }
        Ok(Self(values))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Session,
    Turn,
    Request,
    Skill,
    Subagent,
    McpTool,
    Measurement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MeasurementSource {
    ClaudeMessageUsage,
    CodexEstimatedThreadUsage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Granularity {
    Request,
    Session,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Measurement {
    source: MeasurementSource,
    granularity: Granularity,
    estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    producer: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    HubTerminal,
    HubRelay,
    HostThread,
    Native,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Span {
    version: u32,
    id: String,
    trace_id: String,
    parent_span_id: Option<String>,
    owner_span_id: Option<String>,
    project_id: String,
    workspace_id: String,
    task_id: String,
    kind: Kind,
    source: Source,
    agent: String,
    started_at: u64,
    ended_at: Option<u64>,
    elapsed_ms: Option<u64>,
    outcome: Outcome,
    tags: Tags,
    requested_model: Option<String>,
    observed_model: Option<String>,
    skill: Option<String>,
    agent_type: Option<String>,
    server: Option<String>,
    tool: Option<String>,
    tokens: Tokens,
    token_coverage: Coverage,
    activity_coverage: Coverage,
    dropped_observations: u64,
    #[serde(default)]
    omitted_tags: usize,
    #[serde(default)]
    stop_observed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    measurement: Option<Measurement>,
}

impl Span {
    /// An unlinked, unmeasured session that starts its own trace.
    #[cfg(any(unix, test))]
    fn session(id: String, project: String, workspace: &str, agent: &str, source: Source) -> Self {
        Self {
            version: VERSION,
            trace_id: id.clone(),
            id,
            parent_span_id: None,
            owner_span_id: None,
            project_id: project,
            workspace_id: workspace.to_owned(),
            task_id: workspace.to_owned(),
            kind: Kind::Session,
            source,
            agent: agent.to_owned(),
            started_at: model::now(),
            ended_at: None,
            elapsed_ms: None,
            outcome: Outcome::Incomplete,
            tags: Tags::default(),
            requested_model: None,
            observed_model: None,
            skill: None,
            agent_type: None,
            server: None,
            tool: None,
            tokens: Tokens::default(),
            token_coverage: Coverage::Unknown,
            activity_coverage: Coverage::Unknown,
            dropped_observations: 0,
            omitted_tags: 0,
            stop_observed: false,
            measurement: None,
        }
    }

    /// An unmeasured span directly below this one, in its trace and with its tags.
    #[cfg(any(unix, test))]
    fn child(&self, id: String, kind: Kind) -> Self {
        Self {
            trace_id: self.trace_id.clone(),
            parent_span_id: Some(self.id.clone()),
            kind,
            tags: self.tags.clone(),
            ..Self::session(
                id,
                self.project_id.clone(),
                &self.workspace_id,
                &self.agent,
                self.source,
            )
        }
    }

    fn valid(&self, id: &str) -> bool {
        self.id == id
            && [&self.parent_span_id, &self.owner_span_id]
                .into_iter()
                .flatten()
                .all(|link| link != id && model::valid_id(link))
            && [
                &self.trace_id,
                &self.project_id,
                &self.workspace_id,
                &self.task_id,
            ]
            .into_iter()
            .all(|id| model::valid_id(id))
    }

    #[cfg(any(unix, test))]
    fn finish(&mut self, outcome: Outcome, elapsed: std::time::Duration) {
        self.outcome = outcome;
        self.ended_at = Some(model::now());
        self.elapsed_ms = Some(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
    }
}

/// A stable span ID for work identified by `identity`.
#[cfg(any(unix, test))]
fn derived_id(identity: &str) -> String {
    crate::interface::hash::digest(identity.as_bytes())[..32].to_owned()
}

fn settings(root: &Path) -> Result<Tracing> {
    let project = project::root_of(root);
    if !configuration::location::present(project) {
        return Ok(Tracing::default());
    }
    let config = configuration::load(project, &BTreeMap::default()).map_err(|_| {
        Error::new(
            "trace_config",
            "Hub could not read the project trace settings",
        )
    })?;
    Ok(config.recipe.tracing.clone().unwrap_or_default())
}

#[cfg(any(unix, test))]
fn model_id(value: Option<&str>) -> Option<String> {
    value
        .filter(|value| crate::features::reporting::model_label(value))
        .map(str::to_owned)
}
