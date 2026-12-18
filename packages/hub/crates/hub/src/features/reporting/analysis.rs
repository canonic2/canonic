//! Aggregate views over report index rows: project health, grouped metrics,
//! cohort comparison and benchmark scorecards. Each view reads the
//! disposable index once and computes in memory; token statistics cover
//! measured executions only, and every view says what it could not measure.

mod benchmark;
mod compare;

pub(crate) use benchmark::BenchmarkArgs;
pub(super) use benchmark::benchmark;
pub(crate) use compare::CompareArgs;
pub(super) use compare::compare;

use super::{
    Agent, Coverage, ExecutionMetadata, Filters, Metadata, Outcome, Tokens, storage, time,
    tokens::{Normalized, ratio, round},
};
use crate::workspaces::{Error, Result, model};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Fewer measured executions than this make a statistic indicative only.
const LOW_SAMPLE: u64 = 5;
const MAX_DIMENSIONS: usize = 4;

/// What executions can be grouped or split by.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Dimension {
    Agent,
    Model,
    Skill,
    Role,
    Category,
    Outcome,
    Coverage,
    Task,
    Day,
    Week,
}

impl Dimension {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Model => "model",
            Self::Skill => "skill",
            Self::Role => "role",
            Self::Category => "category",
            Self::Outcome => "outcome",
            Self::Coverage => "coverage",
            Self::Task => "task",
            Self::Day => "day",
            Self::Week => "week",
        }
    }
}

/// A metric that orders groups, largest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[value(rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub(crate) enum Metric {
    TotalTokens,
    NonCacheRead,
    Output,
    AvgTokens,
    P95Tokens,
    ElapsedMs,
    P95ElapsedMs,
    Runs,
    CompletionRate,
    CacheHitRate,
}

impl Metric {
    #[expect(
        clippy::cast_precision_loss,
        reason = "Ordering tolerates rounding of counters beyond 2^53"
    )]
    fn of(self, metrics: &Metrics) -> f64 {
        let count = |value: u64| value as f64;
        match self {
            Self::TotalTokens => count(metrics.total_tokens),
            Self::NonCacheRead => count(metrics.non_cache_read_tokens),
            Self::Output => count(metrics.output_tokens),
            Self::AvgTokens => metrics.mean_tokens.unwrap_or(-1.0),
            Self::P95Tokens => metrics.p95_tokens.map_or(-1.0, count),
            Self::ElapsedMs => count(metrics.total_elapsed_ms),
            Self::P95ElapsedMs => metrics.p95_elapsed_ms.map_or(-1.0, count),
            Self::Runs => count(metrics.runs),
            Self::CompletionRate => metrics.completion_rate.unwrap_or(-1.0),
            Self::CacheHitRate => metrics.cache_hit_rate.unwrap_or(-1.0),
        }
    }
}

/// Report filters plus a relative window.
#[derive(Clone, Debug, Default, clap::Args)]
pub(crate) struct Selection {
    #[command(flatten)]
    pub(crate) filters: Filters,
    /// Only reports that started within this long before now, such as 24h, 7d or 30d.
    #[arg(long, value_parser = time::duration, conflicts_with = "since")]
    pub(crate) last: Option<u64>,
}

impl Selection {
    pub(super) fn resolve(&self) -> Result<Filters> {
        let mut filters = self.filters.clone();
        if let Some(last) = self.last {
            if filters.since.is_some() {
                return Err(invalid("Use either last or since"));
            }
            filters.since = Some(model::now().saturating_sub(last));
        }
        Ok(filters)
    }

    /// The selection in a tool call's arguments; filters ignore other fields.
    fn from_json(arguments: &Value) -> Option<Self> {
        Some(Self {
            filters: serde_json::from_value(arguments.clone()).ok()?,
            last: duration(arguments, "last")?,
        })
    }
}

/// An optional duration argument such as `7d`, read like [`optional`].
#[expect(
    clippy::option_option,
    reason = "absent and invalid arguments differ inside Option-returning parsers"
)]
pub(super) fn duration(arguments: &Value, name: &str) -> Option<Option<u64>> {
    optional::<String>(arguments, name)?
        .map(|value| time::duration(&value))
        .transpose()
        .ok()
}

pub(super) fn invalid(message: &str) -> Error {
    Error::new("invalid_arguments", message)
}

/// Grouping dimensions: one to four, each once.
/// Embedded groups follow the 16-item cap; `report export` returns them all.
pub(super) fn check_limit(limit: u8) -> Result<()> {
    if (1..=16).contains(&limit) {
        Ok(())
    } else {
        Err(invalid(
            "Use a limit from 1 to 16; export every group with hub report export --group-by",
        ))
    }
}

pub(super) fn check_dimensions(dimensions: &[Dimension]) -> Result<()> {
    let unique: BTreeSet<_> = dimensions.iter().collect();
    if dimensions.is_empty()
        || dimensions.len() > MAX_DIMENSIONS
        || unique.len() != dimensions.len()
    {
        return Err(invalid("Group by one to four different dimensions"));
    }
    Ok(())
}

/// One execution, as aggregate views see it.
#[derive(Clone, Debug)]
pub(super) struct Sample {
    pub(super) report_id: String,
    pub(super) task_id: String,
    pub(super) report_started_at: u64,
    pub(super) execution_id: String,
    pub(super) parent_execution_id: Option<String>,
    pub(super) started_at: u64,
    pub(super) ended_at: Option<u64>,
    pub(super) elapsed_ms: Option<u64>,
    pub(super) input_wait_ms: Option<u64>,
    pub(super) agent: Agent,
    pub(super) model: Option<String>,
    pub(super) category: Option<String>,
    pub(super) role: Option<String>,
    pub(super) skill: Option<String>,
    pub(super) outcome: Outcome,
    pub(super) coverage: Coverage,
    pub(super) raw: Tokens,
    pub(super) tokens: Normalized,
}

impl Sample {
    fn new(report: &Metadata, row: &ExecutionMetadata) -> Self {
        let evidence = &row.facets.evidence;
        Self {
            report_id: report.id.clone(),
            task_id: report.task_id.clone(),
            report_started_at: report.started_at,
            execution_id: row.id.clone(),
            parent_execution_id: row.parent_execution_id.clone(),
            started_at: row.started_at,
            ended_at: row.ended_at,
            elapsed_ms: row.elapsed_ms,
            input_wait_ms: row.input_wait_ms,
            agent: row.facets.agent,
            model: row.facets.model.clone(),
            category: evidence.category.clone(),
            role: evidence.role.clone(),
            skill: evidence.skill.clone(),
            outcome: row.facets.outcome,
            coverage: row.facets.coverage,
            raw: row.tokens,
            tokens: row.normalized(),
        }
    }

    pub(super) fn measured(&self) -> bool {
        self.coverage != Coverage::Unknown
    }

    /// Elapsed time not spent waiting for relayed input.
    pub(super) fn active_ms(&self) -> Option<u64> {
        self.elapsed_ms
            .map(|elapsed| elapsed.saturating_sub(self.input_wait_ms.unwrap_or(0)))
    }

    pub(super) fn key(&self, dimension: Dimension) -> Option<String> {
        match dimension {
            Dimension::Agent => Some(self.agent.to_string()),
            Dimension::Model => self.model.clone(),
            Dimension::Skill => self.skill.clone(),
            Dimension::Role => self.role.clone(),
            Dimension::Category => self.category.clone(),
            Dimension::Outcome => Some(self.outcome.as_str().into()),
            Dimension::Coverage => Some(self.coverage.as_str().into()),
            Dimension::Task => Some(self.task_id.clone()),
            Dimension::Day => Some(time::day(self.started_at)),
            Dimension::Week => Some(time::week(self.started_at)),
        }
    }

    /// The execution's public row: identifiers, facets, timings and counts.
    pub(super) fn row(&self) -> Value {
        json!({
            "report_id":self.report_id, "task_id":self.task_id,
            "execution_id":self.execution_id, "parent_execution_id":self.parent_execution_id,
            "started_at":self.started_at, "ended_at":self.ended_at,
            "agent":self.agent, "model":self.model, "category":self.category,
            "role":self.role, "skill":self.skill, "outcome":self.outcome,
            "coverage":self.coverage, "elapsed_ms":self.elapsed_ms,
            "input_wait_ms":self.input_wait_ms, "active_ms":self.active_ms(),
            "tokens":self.measured().then(|| self.tokens.view()),
        })
    }
}

/// The matching executions and what the scan could not read.
#[derive(Default)]
pub(super) struct Population {
    pub(super) samples: Vec<Sample>,
    reports: usize,
    omitted_executions: u64,
    unavailable_total: usize,
    unavailable: Vec<Value>,
    truncated: bool,
}

/// Executions whose own facets match `filters`, in reports that match it.
pub(super) fn load(root: &std::path::Path, filters: &Filters) -> Result<Population> {
    let scanned = storage::scan(root, filters)?;
    let mut population = Population {
        unavailable_total: scanned.unavailable_total,
        unavailable: scanned.unavailable,
        truncated: scanned.truncated,
        ..Population::default()
    };
    for report in &scanned.rows {
        population.reports += 1;
        population.omitted_executions += report.omitted_executions;
        population.samples.extend(
            report
                .executions
                .iter()
                .filter(|row| filters.matches_execution(&row.facets))
                .map(|row| Sample::new(report, row)),
        );
    }
    Ok(population)
}

impl Population {
    /// Health of the selection: counts, rates and blind spots.
    fn health(&self, totals: &Metrics) -> Value {
        let tasks: BTreeSet<&str> = self
            .samples
            .iter()
            .map(|row| row.task_id.as_str())
            .collect();
        json!({
            "reports":self.reports, "executions":totals.runs, "tasks":tasks.len(),
            "first_started_at":self.samples.iter().map(|row| row.started_at).min(),
            "last_started_at":self.samples.iter().map(|row| row.started_at).max(),
            "outcomes":{
                "completed":totals.completed, "failed":totals.failed,
                "cancelled":totals.cancelled, "interrupted":totals.interrupted,
                "incomplete":totals.incomplete,
            },
            "coverage":{
                "complete":totals.complete, "partial":totals.partial, "unknown":totals.unknown,
            },
            "completion_rate":totals.completion_rate, "coverage_rate":totals.coverage_rate,
            "unmeasured_unfinished":self.unmeasured_unfinished(),
            "omitted_executions":self.omitted_executions,
            "unavailable_total":self.unavailable_total, "truncated":self.truncated,
        })
    }

    fn unmeasured_unfinished(&self) -> usize {
        self.samples
            .iter()
            .filter(|row| row.outcome != Outcome::Completed && !row.measured())
            .count()
    }

    /// What the selection could not see, as warnings with a code and message.
    pub(super) fn warnings(&self) -> Vec<Value> {
        let mut warnings = Vec::new();
        let mut warn = |code: &str, count: usize, message: String| {
            if count > 0 {
                warnings.push(json!({"code":code,"count":count,"message":message}));
            }
        };
        let blind = self.unmeasured_unfinished();
        warn(
            "unmeasured_unfinished",
            blind,
            format!(
                "{blind} unfinished executions have no token counters; token totals undercount their cost"
            ),
        );
        warn(
            "unavailable",
            self.unavailable_total,
            format!(
                "{} reports are unreadable and left out",
                self.unavailable_total
            ),
        );
        let omitted = usize::try_from(self.omitted_executions).unwrap_or(usize::MAX);
        warn(
            "omitted_executions",
            omitted,
            format!("{omitted} executions past a report's 128-row limit are not counted"),
        );
        warn(
            "truncated",
            usize::from(self.truncated),
            "Only the newest 10000 reports were read; narrow the time window".into(),
        );
        warn(
            "no_matches",
            usize::from(self.samples.is_empty()),
            "No executions match these filters".into(),
        );
        warnings
    }

    /// Fields every aggregate result carries about the scan.
    pub(super) fn describe(&self, result: &mut Value) {
        result["warnings"] = json!(self.warnings());
        if self.unavailable_total > 0 {
            result["unavailable_total"] = json!(self.unavailable_total);
            result["unavailable"] = json!(self.unavailable);
        }
    }
}

/// Counts, rates and distributions for a set of executions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Metrics {
    pub(crate) runs: u64,
    pub(crate) completed: u64,
    pub(crate) failed: u64,
    pub(crate) cancelled: u64,
    pub(crate) interrupted: u64,
    pub(crate) incomplete: u64,
    pub(crate) complete: u64,
    pub(crate) partial: u64,
    pub(crate) unknown: u64,
    pub(crate) completion_rate: Option<f64>,
    /// The share of executions with any token counters.
    pub(crate) coverage_rate: Option<f64>,
    pub(crate) total_tokens: u64,
    /// This group's share of the selection's measured tokens.
    pub(crate) share: Option<f64>,
    pub(crate) mean_tokens: Option<f64>,
    pub(crate) p50_tokens: Option<u64>,
    pub(crate) p95_tokens: Option<u64>,
    pub(crate) non_cache_read_tokens: u64,
    pub(crate) mean_non_cache_read: Option<f64>,
    pub(crate) p50_non_cache_read: Option<u64>,
    pub(crate) p95_non_cache_read: Option<u64>,
    pub(crate) total_input: u64,
    pub(crate) uncached_input: u64,
    pub(crate) cache_read_input: u64,
    pub(crate) cache_write_input: u64,
    pub(crate) output_tokens: u64,
    pub(crate) reasoning_output: u64,
    pub(crate) cache_hit_rate: Option<f64>,
    /// Measured tokens divided by completed executions, so failed and
    /// abandoned attempts count against the work that finished.
    pub(crate) effective_tokens_per_completed: Option<f64>,
    pub(crate) total_elapsed_ms: u64,
    pub(crate) p50_elapsed_ms: Option<u64>,
    pub(crate) p90_elapsed_ms: Option<u64>,
    pub(crate) p95_elapsed_ms: Option<u64>,
    pub(crate) input_wait_ms: u64,
    pub(crate) wait_share: Option<f64>,
    pub(crate) p50_active_ms: Option<u64>,
    pub(crate) p90_active_ms: Option<u64>,
    pub(crate) p95_active_ms: Option<u64>,
    /// Output tokens per second of active (not waiting) time.
    pub(crate) output_tokens_per_second: Option<f64>,
}

#[derive(Default)]
struct Distributions {
    totals: Vec<u64>,
    non_cache_read: Vec<u64>,
    elapsed: Vec<u64>,
    active: Vec<u64>,
    sum: Normalized,
    rate_output: u64,
    rate_ms: u64,
}

impl Metrics {
    pub(super) fn of<'a>(samples: impl IntoIterator<Item = &'a Sample>) -> Self {
        let mut metrics = Self::default();
        let mut seen = Distributions::default();
        for sample in samples {
            metrics.count(sample, &mut seen);
        }
        metrics.finish(seen);
        metrics
    }

    fn count(&mut self, sample: &Sample, seen: &mut Distributions) {
        self.runs += 1;
        *match sample.outcome {
            Outcome::Completed => &mut self.completed,
            Outcome::Failed => &mut self.failed,
            Outcome::Cancelled => &mut self.cancelled,
            Outcome::Interrupted => &mut self.interrupted,
            Outcome::Incomplete => &mut self.incomplete,
        } += 1;
        *match sample.coverage {
            Coverage::Complete => &mut self.complete,
            Coverage::Partial => &mut self.partial,
            Coverage::Unknown => &mut self.unknown,
        } += 1;
        if let Some(elapsed) = sample.elapsed_ms {
            self.total_elapsed_ms = self.total_elapsed_ms.saturating_add(elapsed);
            self.input_wait_ms = self
                .input_wait_ms
                .saturating_add(sample.input_wait_ms.unwrap_or(0));
            seen.elapsed.push(elapsed);
        }
        let active = sample.active_ms();
        seen.active.extend(active);
        if sample.measured() {
            seen.sum.add(&sample.tokens);
            seen.totals.push(sample.tokens.total);
            seen.non_cache_read.push(sample.tokens.non_cache_read());
            if let Some(active) = active.filter(|active| *active > 0) {
                seen.rate_output = seen.rate_output.saturating_add(sample.tokens.output);
                seen.rate_ms = seen.rate_ms.saturating_add(active);
            }
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Throughput is a presentation value; counters stay exact"
    )]
    fn finish(&mut self, mut seen: Distributions) {
        self.completion_rate = ratio(self.completed, self.runs);
        self.coverage_rate = ratio(self.runs - self.unknown, self.runs);
        let sum = seen.sum;
        self.total_tokens = sum.total;
        self.non_cache_read_tokens = sum.non_cache_read();
        self.total_input = sum.total_input;
        self.uncached_input = sum.uncached_input;
        self.cache_read_input = sum.cache_read_input;
        self.cache_write_input = sum.cache_write_input;
        self.output_tokens = sum.output;
        self.reasoning_output = sum.reasoning_output;
        self.cache_hit_rate = sum.cache_hit_rate();
        self.effective_tokens_per_completed = if seen.totals.is_empty() {
            None
        } else {
            ratio(sum.total, self.completed)
        };
        self.wait_share = ratio(self.input_wait_ms, self.total_elapsed_ms);
        self.output_tokens_per_second = (seen.rate_ms > 0)
            .then(|| round(seen.rate_output as f64 * 1_000.0 / seen.rate_ms as f64));
        (self.mean_tokens, self.p50_tokens, self.p95_tokens) = spread(&mut seen.totals);
        (
            self.mean_non_cache_read,
            self.p50_non_cache_read,
            self.p95_non_cache_read,
        ) = spread(&mut seen.non_cache_read);
        seen.elapsed.sort_unstable();
        self.p50_elapsed_ms = percentile(&seen.elapsed, 50);
        self.p90_elapsed_ms = percentile(&seen.elapsed, 90);
        self.p95_elapsed_ms = percentile(&seen.elapsed, 95);
        seen.active.sort_unstable();
        self.p50_active_ms = percentile(&seen.active, 50);
        self.p90_active_ms = percentile(&seen.active, 90);
        self.p95_active_ms = percentile(&seen.active, 95);
    }

    /// Executions with token counters.
    pub(super) fn measured(&self) -> u64 {
        self.runs - self.unknown
    }

    /// A named numeric metric, for deltas and regressions.
    #[expect(
        clippy::cast_precision_loss,
        reason = "Deltas are presentation values; counters stay exact"
    )]
    pub(super) fn value(&self, name: &str) -> Option<f64> {
        let count = |value: u64| Some(value as f64);
        let at = |value: Option<u64>| value.map(|value| value as f64);
        match name {
            "runs" => count(self.runs),
            "completion_rate" => self.completion_rate,
            "coverage_rate" => self.coverage_rate,
            "total_tokens" => count(self.total_tokens),
            "mean_tokens" => self.mean_tokens,
            "p50_tokens" => at(self.p50_tokens),
            "p95_tokens" => at(self.p95_tokens),
            "mean_non_cache_read" => self.mean_non_cache_read,
            "effective_tokens_per_completed" => self.effective_tokens_per_completed,
            "cache_hit_rate" => self.cache_hit_rate,
            "p50_elapsed_ms" => at(self.p50_elapsed_ms),
            "p95_elapsed_ms" => at(self.p95_elapsed_ms),
            "p50_active_ms" => at(self.p50_active_ms),
            "wait_share" => self.wait_share,
            "output_tokens_per_second" => self.output_tokens_per_second,
            _ => None,
        }
    }

    /// The headline fields of a cohort or baseline.
    pub(super) fn brief(&self) -> Value {
        json!({
            "runs":self.runs, "measured":self.measured(),
            "completion_rate":self.completion_rate,
            "mean_tokens":self.mean_tokens, "mean_non_cache_read":self.mean_non_cache_read,
            "effective_tokens_per_completed":self.effective_tokens_per_completed,
            "cache_hit_rate":self.cache_hit_rate, "p50_elapsed_ms":self.p50_elapsed_ms,
            "p95_elapsed_ms":self.p95_elapsed_ms,
        })
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "Means are presentation values; counters stay exact"
)]
fn spread(values: &mut [u64]) -> (Option<f64>, Option<u64>, Option<u64>) {
    values.sort_unstable();
    let sum: u128 = values.iter().map(|value| u128::from(*value)).sum();
    let mean = (!values.is_empty()).then(|| round(sum as f64 / values.len() as f64));
    (mean, percentile(values, 50), percentile(values, 95))
}

/// The nearest-rank percentile of sorted values.
fn percentile(sorted: &[u64], percent: usize) -> Option<u64> {
    let rank = (sorted.len() * percent).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

/// A change from `baseline` to `candidate` in percent of the baseline.
pub(super) fn change_pct(baseline: Option<f64>, candidate: Option<f64>) -> Option<f64> {
    let (baseline, candidate) = (baseline?, candidate?);
    (baseline != 0.0).then(|| round((candidate - baseline) / baseline * 100.0))
}

/// Executions grouped by the values of `dimensions`; a missing value is null.
pub(super) fn group<'a>(
    samples: impl IntoIterator<Item = &'a Sample>,
    dimensions: &[Dimension],
) -> BTreeMap<Vec<Option<String>>, Vec<&'a Sample>> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for sample in samples {
        let key = dimensions
            .iter()
            .map(|dimension| sample.key(*dimension))
            .collect();
        groups.entry(key).or_default().push(sample);
    }
    groups
}

pub(super) fn key_json(dimensions: &[Dimension], key: &[Option<String>]) -> Value {
    dimensions
        .iter()
        .zip(key)
        .map(|(dimension, value)| (dimension.as_str().to_owned(), json!(value)))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// A group key by dimension name, as saved baselines store it.
pub(super) fn key_map(
    dimensions: &[Dimension],
    key: &[Option<String>],
) -> BTreeMap<String, Option<String>> {
    dimensions
        .iter()
        .zip(key)
        .map(|(dimension, value)| (dimension.as_str().to_owned(), value.clone()))
        .collect()
}

/// Metrics per group, with each group's share of measured tokens.
pub(super) fn grouped(
    samples: &[Sample],
    dimensions: &[Dimension],
    total_tokens: u64,
) -> Vec<(Vec<Option<String>>, Metrics)> {
    group(samples, dimensions)
        .into_iter()
        .map(|(key, rows)| {
            let mut metrics = Metrics::of(rows);
            metrics.share = ratio(metrics.total_tokens, total_tokens);
            (key, metrics)
        })
        .collect()
}

/// Largest first by `metric`, then by key for a stable order.
fn order(groups: &mut [(Vec<Option<String>>, Metrics)], metric: Metric) {
    groups.sort_by(|left, right| {
        metric
            .of(&right.1)
            .total_cmp(&metric.of(&left.1))
            .then_with(|| left.0.cmp(&right.0))
    });
}

#[derive(Clone, Debug, clap::Args)]
pub struct SummaryArgs {
    #[command(flatten)]
    pub(crate) selection: Selection,
    /// Group executions by these dimensions, separated by commas.
    #[arg(long, value_enum, value_delimiter = ',', default_value = "agent")]
    pub(crate) group_by: Vec<Dimension>,
    /// Order groups by this metric, largest first.
    #[arg(long, value_enum, default_value_t = Metric::TotalTokens)]
    pub(crate) sort: Metric,
    /// List this many of the executions that used the most tokens.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u8).range(0..=16))]
    pub(crate) top: u8,
    /// Show at most this many groups.
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u8).range(1..=16))]
    pub(crate) limit: u8,
}

impl SummaryArgs {
    pub(crate) fn from_json(arguments: &Value) -> Option<Self> {
        Some(Self {
            selection: Selection::from_json(arguments)?,
            group_by: optional(arguments, "group_by")?.unwrap_or_else(|| vec![Dimension::Agent]),
            sort: optional(arguments, "sort")?.unwrap_or(Metric::TotalTokens),
            top: optional(arguments, "top")?.unwrap_or(5),
            limit: optional(arguments, "limit")?.unwrap_or(16),
        })
    }
}

/// An optional typed argument: `Some(None)` when absent, `None` when invalid.
#[expect(
    clippy::option_option,
    reason = "absent and invalid arguments differ inside Option-returning parsers"
)]
pub(super) fn optional<T: serde::de::DeserializeOwned>(
    arguments: &Value,
    name: &str,
) -> Option<Option<T>> {
    match arguments.get(name) {
        None | Some(Value::Null) => Some(None),
        Some(value) => serde_json::from_value(value.clone()).ok().map(Some),
    }
}

pub(super) fn summary(root: &std::path::Path, args: &SummaryArgs) -> Result<Value> {
    check_dimensions(&args.group_by)?;
    check_limit(args.limit)?;
    if args.top > 16 {
        return Err(invalid("Use top from 0 to 16"));
    }
    let filters = args.selection.resolve()?;
    let population = load(root, &filters)?;
    let totals = Metrics::of(&population.samples);
    let mut groups = grouped(&population.samples, &args.group_by, totals.total_tokens);
    order(&mut groups, args.sort);
    let groups_total = groups.len();
    groups.truncate(usize::from(args.limit));
    let mut top: Vec<&Sample> = population
        .samples
        .iter()
        .filter(|row| row.measured())
        .collect();
    top.sort_by(|left, right| {
        right
            .tokens
            .total
            .cmp(&left.tokens.total)
            .then_with(|| left.execution_id.cmp(&right.execution_id))
    });
    top.truncate(usize::from(args.top));
    let mut result = json!({
        "filters":filters, "group_by":args.group_by, "sort":args.sort,
        "health":population.health(&totals), "totals":totals,
        "groups":groups.iter().map(|(key, metrics)| json!({
            "key":key_json(&args.group_by, key), "metrics":metrics,
        })).collect::<Vec<_>>(),
        "groups_total":groups_total,
        "top":top.iter().map(|row| row.row()).collect::<Vec<_>>(),
    });
    population.describe(&mut result);
    Ok(result)
}

#[cfg(test)]
mod tests;
