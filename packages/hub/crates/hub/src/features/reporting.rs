//! Project-local foreground agent reports. The report ID is independent of
//! task revisions and the lifetime of the originating workspace.

mod analysis;
mod export;
mod storage;
#[cfg(test)]
mod tests;
pub(crate) mod time;
mod tokens;

use crate::{
    features::{
        configuration::{self, model::Reporting},
        pagination,
    },
    workspaces::{Error, Result, model, project},
};
pub(crate) use analysis::{BenchmarkArgs, CompareArgs, SummaryArgs};
pub(crate) use export::ExportArgs;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};
use tokens::Normalized;

#[cfg(target_os = "macos")]
pub(crate) use storage::Measurement;
pub(crate) use storage::{delete, list, prune, show, task_links};

const VERSION: u32 = 1;
const MAX_EXECUTIONS: usize = 128;
pub(crate) const LABEL_PATTERN: &str = "^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$";
pub(crate) const MODEL_PATTERN: &str = "^[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}$";

#[derive(Clone, Debug, Default, PartialEq, Eq, clap::Args, Serialize, Deserialize)]
#[serde(default)]
pub struct Filters {
    /// Earliest report start, inclusive: Unix seconds, a UTC date or an RFC 3339 time.
    #[arg(long, value_parser = time::instant)]
    pub(crate) since: Option<u64>,
    /// Latest report start, exclusive: Unix seconds, a UTC date or an RFC 3339 time.
    #[arg(long, value_parser = time::instant)]
    pub(crate) before: Option<u64>,
    /// Task ID (the workspace ID).
    #[arg(long)]
    pub(crate) task: Option<String>,
    /// Work category recorded on an execution.
    #[arg(long)]
    pub(crate) category: Option<String>,
    /// Role recorded on an execution.
    #[arg(long)]
    pub(crate) role: Option<String>,
    /// Skill recorded on an execution.
    #[arg(long)]
    pub(crate) skill: Option<String>,
    /// Agent kind recorded on an execution.
    #[arg(long, value_parser = agent_parser())]
    pub(crate) agent: Option<Agent>,
    /// Model observed on an execution.
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Outcome of a matching execution.
    #[arg(long)]
    pub(crate) outcome: Option<Outcome>,
    /// Token coverage of a matching execution.
    #[arg(long)]
    pub(crate) coverage: Option<Coverage>,
}

/// Canonical agent identifier backed by `canonic_agent_kit::SURFACES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Agent(&'static str);

impl Agent {
    pub(crate) const CODEX: Self = Self::known("codex");
    pub(crate) const CLAUDE: Self = Self::known("claude");
    pub(crate) const GEMINI: Self = Self::known("gemini");
    pub(crate) const AGY: Self = Self::known("agy");
    pub(crate) const COPILOT_CLI: Self = Self::known("copilot-cli");
    pub(crate) const OPENCODE: Self = Self::known("opencode");

    const fn known(id: &'static str) -> Self {
        let mut index = 0;
        while index < canonic_agent_kit::SURFACES.len() {
            let candidate = canonic_agent_kit::SURFACES[index].id;
            if candidate.len() == id.len() {
                let mut byte = 0;
                let mut same = true;
                while byte < candidate.len() {
                    if candidate.as_bytes()[byte] != id.as_bytes()[byte] {
                        same = false;
                        break;
                    }
                    byte += 1;
                }
                if same {
                    return Self(candidate);
                }
            }
            index += 1;
        }
        panic!("unknown reporting agent ID")
    }

    pub(crate) fn from_id(value: &str) -> Option<Self> {
        canonic_agent_kit::surface(value).map(|surface| Self(surface.id))
    }

    pub(crate) fn ids() -> impl Iterator<Item = &'static str> {
        canonic_agent_kit::SURFACES.iter().map(|surface| surface.id)
    }
}

impl std::fmt::Display for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::str::FromStr for Agent {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Self::from_id(value).ok_or_else(|| {
            format!(
                "unknown agent '{value}'; expected one of {}",
                canonic_agent_kit::SURFACES
                    .iter()
                    .map(|surface| surface.id)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    }
}

impl Serialize for Agent {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0)
    }
}

impl<'de> Deserialize<'de> for Agent {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_id(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown reporting agent '{raw}'")))
    }
}

fn agent_parser() -> clap::builder::ValueParser {
    use clap::builder::{PossibleValuesParser, TypedValueParser as _};
    clap::builder::ValueParser::new(
        PossibleValuesParser::new(Agent::ids())
            .map(|value| Agent::from_id(&value).expect("surface parser only yields known IDs")),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Incomplete,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

impl Outcome {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Incomplete => "incomplete",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Coverage {
    Unknown,
    Partial,
    Complete,
}

impl Coverage {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Partial => "partial",
            Self::Complete => "complete",
        }
    }

    /// The coverage of several executions together: complete only when every
    /// one is complete and none was omitted, unknown only when none is measured.
    fn combined(rows: impl Iterator<Item = Self>, omitted: u64) -> Self {
        let (mut complete, mut unknown, mut total) = (0, 0, 0);
        for row in rows {
            total += 1;
            match row {
                Self::Complete => complete += 1,
                Self::Unknown => unknown += 1,
                Self::Partial => {}
            }
        }
        if unknown == total {
            Self::Unknown
        } else if complete == total && omitted == 0 {
            Self::Complete
        } else {
            Self::Partial
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Evidence {
    #[serde(skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skill: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<String>,
}

impl Evidence {
    fn valid_labels(&self) -> bool {
        [&self.category, &self.role, &self.skill]
            .into_iter()
            .flatten()
            .all(|value| label(value))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tokens {
    pub(crate) input: Option<u64>,
    pub(crate) output: Option<u64>,
    pub(crate) cache_read_input: Option<u64>,
    pub(crate) cache_write_input: Option<u64>,
    pub(crate) reasoning_output: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Facets {
    evidence: Evidence,
    agent: Agent,
    model: Option<String>,
    outcome: Outcome,
    coverage: Coverage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Execution {
    id: String,
    workspace_id: String,
    parent_execution_id: Option<String>,
    started_at: u64,
    ended_at: Option<u64>,
    elapsed_ms: Option<u64>,
    input_wait_ms: Option<u64>,
    tokens: Tokens,
    facets: Facets,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    version: u32,
    id: String,
    task_id: String,
    workspace_id: String,
    #[serde(default, skip_serializing_if = "zero")]
    omitted_executions: u64,
    executions: Vec<Execution>,
}

/// The disposable index row of one report: everything list, summary,
/// compare, benchmark and export read, so they never reopen the canonical record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    id: String,
    task_id: String,
    started_at: u64,
    last_activity: u64,
    wall_elapsed_ms: Option<u64>,
    omitted_executions: u64,
    executions: Vec<ExecutionMetadata>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutionMetadata {
    id: String,
    parent_execution_id: Option<String>,
    started_at: u64,
    ended_at: Option<u64>,
    elapsed_ms: Option<u64>,
    input_wait_ms: Option<u64>,
    tokens: Tokens,
    facets: Facets,
}

impl ExecutionMetadata {
    fn normalized(&self) -> Normalized {
        Normalized::from_raw(self.facets.agent, self.tokens)
    }
}

impl Report {
    fn metadata(&self) -> Metadata {
        Metadata {
            id: self.id.clone(),
            task_id: self.task_id.clone(),
            started_at: self.executions[0].started_at,
            last_activity: self
                .executions
                .iter()
                .map(|execution| execution.ended_at.unwrap_or(execution.started_at))
                .max()
                .expect("report has a root execution"),
            wall_elapsed_ms: self.executions[0].elapsed_ms,
            omitted_executions: self.omitted_executions,
            executions: self
                .executions
                .iter()
                .map(|execution| ExecutionMetadata {
                    id: execution.id.clone(),
                    parent_execution_id: execution.parent_execution_id.clone(),
                    started_at: execution.started_at,
                    ended_at: execution.ended_at,
                    elapsed_ms: execution.elapsed_ms,
                    input_wait_ms: execution.input_wait_ms,
                    tokens: execution.tokens,
                    facets: execution.facets.clone(),
                })
                .collect(),
        }
    }
}

impl Metadata {
    fn view(&self) -> Value {
        let root = &self.executions[0];
        let outcome = overall_outcome(
            self.executions.iter().map(|row| row.facets.outcome),
            self.omitted_executions,
        );
        let coverage = Coverage::combined(
            self.executions.iter().map(|row| row.facets.coverage),
            self.omitted_executions,
        );
        let mut tokens = Normalized::default();
        for row in self
            .executions
            .iter()
            .filter(|row| row.facets.coverage != Coverage::Unknown)
        {
            tokens.add(&row.normalized());
        }
        let evidence = &root.facets.evidence;
        json!({
            "id":self.id, "task_id":self.task_id, "workspace_id":self.task_id,
            "started_at":self.started_at, "outcome":outcome, "agent":root.facets.agent,
            "execution_count":self.executions.len(), "omitted_executions":self.omitted_executions,
            "wall_elapsed_ms":self.wall_elapsed_ms, "coverage":coverage,
            "model":root.facets.model, "category":evidence.category, "role":evidence.role,
            "skill":evidence.skill,
            "tokens":(coverage != Coverage::Unknown).then(|| json!({
                "total":tokens.total, "non_cache_read":tokens.non_cache_read(),
                "output":tokens.output, "cache_hit_rate":tokens.cache_hit_rate(),
            })),
        })
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde's skip_serializing_if predicate takes a reference"
)]
fn zero(value: &u64) -> bool {
    *value == 0
}

fn overall_outcome(mut outcomes: impl Iterator<Item = Outcome>, omitted: u64) -> Outcome {
    let root = outcomes.next().expect("report has a root execution");
    if omitted > 0
        || root == Outcome::Incomplete
        || outcomes.any(|outcome| outcome == Outcome::Incomplete)
    {
        Outcome::Incomplete
    } else {
        root
    }
}

pub(crate) fn label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// Observed model IDs may include a provider prefix such as `provider/model`.
pub(crate) fn model_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.contains("..")
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}

fn id(value: &str) -> Result<()> {
    if model::valid_id(value) {
        Ok(())
    } else {
        Err(Error::new(
            "invalid_arguments",
            "Expected a 32-character lowercase hexadecimal ID",
        ))
    }
}

impl Filters {
    fn validate(&self) -> Result<()> {
        if let Some(task) = &self.task {
            id(task)?;
        }
        if self
            .since
            .zip(self.before)
            .is_some_and(|(since, before)| since >= before)
        {
            return Err(Error::new("invalid_arguments", "since must precede before"));
        }
        for value in [&self.category, &self.role, &self.skill]
            .into_iter()
            .flatten()
        {
            if !label(value) {
                return Err(Error::new(
                    "invalid_arguments",
                    "Expected an identifier of up to 64 letters, digits, periods, underscores or hyphens",
                ));
            }
        }
        if let Some(model) = &self.model
            && !model_label(model)
        {
            return Err(Error::new(
                "invalid_arguments",
                "Expected a model identifier of up to 128 letters, digits, periods, colons, slashes, underscores or hyphens",
            ));
        }
        Ok(())
    }

    fn matches(&self, record: &Metadata) -> bool {
        self.task
            .as_ref()
            .is_none_or(|task| *task == record.task_id)
            && self.since.is_none_or(|since| record.started_at >= since)
            && self.before.is_none_or(|before| record.started_at < before)
            && record
                .executions
                .iter()
                .any(|row| self.matches_execution(&row.facets))
    }

    fn matches_execution(&self, row: &Facets) -> bool {
        self.category
            .as_ref()
            .is_none_or(|category| Some(category) == row.evidence.category.as_ref())
            && self
                .role
                .as_ref()
                .is_none_or(|role| Some(role) == row.evidence.role.as_ref())
            && self
                .skill
                .as_ref()
                .is_none_or(|skill| Some(skill) == row.evidence.skill.as_ref())
            && self.agent.is_none_or(|agent| row.agent == agent)
            && self
                .model
                .as_ref()
                .is_none_or(|model| Some(model) == row.model.as_ref())
            && self.outcome.is_none_or(|outcome| row.outcome == outcome)
            && self
                .coverage
                .is_none_or(|coverage| row.coverage == coverage)
    }
}

pub(crate) fn settings(root: &Path) -> Result<Reporting> {
    let project = project::root_of(root);
    if !configuration::location::present(project) {
        return Ok(Reporting::default());
    }
    let config = configuration::load(project, &BTreeMap::default())
        .map_err(|error| Error::new("reporting_config", error.to_string()))?;
    Ok(config.recipe.reporting.clone().unwrap_or_default())
}

#[derive(Clone, Debug, clap::Subcommand)]
pub enum Command {
    /// List foreground agent reports across this project.
    List {
        #[command(flatten)]
        filters: Filters,
        #[command(flatten)]
        page: pagination::Arguments,
    },
    /// Show one or more foreground agent reports.
    Show {
        #[arg(required = true, num_args = 1.., value_name = "ID")]
        ids: Vec<String>,
    },
    /// Summarize project health, token use and time by agent, model, skill or time.
    Summary(SummaryArgs),
    /// Compare two cohorts of executions: two agents, models or skills, or two time windows.
    Compare(CompareArgs),
    /// Score efficiency, latency and reliability per group, optionally against a baseline.
    Benchmark(BenchmarkArgs),
    /// Write matching executions or grouped rows as CSV, JSON Lines or Markdown.
    Export(ExportArgs),
    /// Delete one or more saved reports. Pass --yes to perform the deletion.
    Delete {
        #[arg(required = true, num_args = 1.., value_name = "ID")]
        ids: Vec<String>,
        #[arg(long)]
        yes: bool,
    },
    /// Preview or apply the project's maximum report age.
    Prune {
        #[arg(long)]
        yes: bool,
    },
}

impl Command {
    pub(crate) fn run(&self, root: &Path) -> Result<Value> {
        match self {
            Self::List { filters, page } => list(root, filters, page),
            Self::Show { ids } => {
                crate::interface::batch::validate_items(ids, "report")?;
                if ids.len() == 1 {
                    return show(root, &ids[0]);
                }
                for report_id in ids {
                    id(report_id)?;
                }
                let outcomes =
                    crate::interface::batch::parallel_map(None, ids.clone(), |report_id| {
                        let result = show(root, &report_id);
                        crate::interface::batch::ItemOutcome::from_workspace_result(
                            report_id, result,
                        )
                    });
                Ok(crate::interface::batch::envelope(outcomes))
            }
            Self::Summary(args) => analysis::summary(root, args),
            Self::Compare(args) => analysis::compare(root, args),
            Self::Benchmark(args) => analysis::benchmark(root, args),
            Self::Export(args) => export::run(root, args),
            Self::Delete { ids, yes } => {
                crate::interface::batch::validate_items(ids, "report")?;
                if ids.len() == 1 {
                    return delete(root, &ids[0], *yes);
                }
                // Preflight every report before deleting any.
                let mut previews = Vec::with_capacity(ids.len());
                for report_id in ids {
                    id(report_id)?;
                    previews.push(delete(root, report_id, false)?);
                }
                if !*yes {
                    let outcomes = ids
                        .iter()
                        .cloned()
                        .zip(previews)
                        .map(|(report_id, data)| {
                            crate::interface::batch::ItemOutcome::success(report_id, data)
                        })
                        .collect();
                    return Ok(crate::interface::batch::envelope(outcomes));
                }
                let outcomes =
                    crate::interface::batch::parallel_map(None, ids.clone(), |report_id| {
                        let result = delete(root, &report_id, true);
                        crate::interface::batch::ItemOutcome::from_workspace_result(
                            report_id, result,
                        )
                    });
                Ok(crate::interface::batch::envelope(outcomes))
            }
            Self::Prune { yes } => prune(root, *yes),
        }
    }
}
