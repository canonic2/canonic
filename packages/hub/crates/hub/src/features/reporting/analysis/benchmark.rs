//! Benchmark scorecards: efficiency, latency and reliability per group, with
//! an optional baseline (a saved scorecard file or a time window) and
//! regression thresholds that give each group a pass, warn or fail verdict.

use super::{
    Dimension, LOW_SAMPLE, Metrics, Selection, change_pct, check_dimensions, grouped, invalid,
    key_json, key_map, load, optional,
};
use crate::{
    features::reporting::{Filters, time},
    workspaces::{Error, Result, model},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::Read as _,
    path::{Path, PathBuf},
};

const BASELINE_KIND: &str = "hub.report.benchmark";
const BASELINE_VERSION: u32 = 1;
const MAX_BASELINE_BYTES: u64 = 8 * 1024 * 1024;
/// Groups with token counters on fewer than half their runs warn.
const MIN_COVERAGE: f64 = 0.5;

#[derive(Clone, Debug, clap::Args)]
pub struct BenchmarkArgs {
    #[command(flatten)]
    pub(crate) selection: Selection,
    /// Score groups by these dimensions, separated by commas.
    #[arg(long, value_enum, value_delimiter = ',', default_value = "agent,model")]
    pub(crate) group_by: Vec<Dimension>,
    /// Write this scorecard to a file that a later --baseline reads.
    #[arg(long, value_name = "PATH")]
    pub(crate) save_baseline: Option<PathBuf>,
    /// Compare with a scorecard written by --save-baseline.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["baseline_since", "baseline_before"])]
    pub(crate) baseline: Option<PathBuf>,
    /// Use reports started at or after this time as the baseline.
    #[arg(long, value_parser = time::instant)]
    pub(crate) baseline_since: Option<u64>,
    /// Use reports started before this time as the baseline.
    #[arg(long, value_parser = time::instant)]
    pub(crate) baseline_before: Option<u64>,
    /// Fail a group whose mean tokens per run rose by more than this percentage.
    #[arg(long, value_name = "PERCENT")]
    pub(crate) max_token_regression_pct: Option<f64>,
    /// Fail a group whose median elapsed time rose by more than this percentage.
    #[arg(long, value_name = "PERCENT")]
    pub(crate) max_latency_regression_pct: Option<f64>,
    /// Fail a group whose completion rate is below this fraction, such as 0.9.
    #[arg(long, value_name = "FRACTION")]
    pub(crate) min_completion_rate: Option<f64>,
    /// Exit with status 1 when a group fails a threshold.
    #[arg(long)]
    pub(crate) check: bool,
    /// Show at most this many groups; checks cover every group.
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u8).range(1..=16))]
    pub(crate) limit: u8,
}

impl BenchmarkArgs {
    /// MCP reads no files and sets no exit status: no baseline file and no check.
    pub(crate) fn from_json(arguments: &Value) -> Option<Self> {
        Some(Self {
            selection: Selection::from_json(arguments)?,
            group_by: optional(arguments, "group_by")?
                .unwrap_or_else(|| vec![Dimension::Agent, Dimension::Model]),
            save_baseline: None,
            baseline: None,
            baseline_since: optional(arguments, "baseline_since")?,
            baseline_before: optional(arguments, "baseline_before")?,
            max_token_regression_pct: optional(arguments, "max_token_regression_pct")?,
            max_latency_regression_pct: optional(arguments, "max_latency_regression_pct")?,
            min_completion_rate: optional(arguments, "min_completion_rate")?,
            check: false,
            limit: optional(arguments, "limit")?.unwrap_or(16),
        })
    }

    fn thresholds(&self) -> Result<Value> {
        let percent =
            |value: Option<f64>| value.is_none_or(|value| value.is_finite() && value >= 0.0);
        if !percent(self.max_token_regression_pct)
            || !percent(self.max_latency_regression_pct)
            || self
                .min_completion_rate
                .is_some_and(|rate| !(0.0..=1.0).contains(&rate))
        {
            return Err(invalid(
                "Regression limits are percentages of zero or more; the completion rate is a fraction from 0 to 1",
            ));
        }
        if self.baseline.is_none()
            && self.baseline_since.is_none()
            && self.baseline_before.is_none()
            && (self.max_token_regression_pct.is_some()
                || self.max_latency_regression_pct.is_some())
        {
            return Err(invalid("Regression limits need a baseline file or window"));
        }
        let given = self.max_token_regression_pct.is_some()
            || self.max_latency_regression_pct.is_some()
            || self.min_completion_rate.is_some();
        if self.check && !given {
            return Err(invalid(
                "check needs a threshold: max_token_regression_pct, max_latency_regression_pct or min_completion_rate",
            ));
        }
        Ok(if given {
            json!({
                "max_token_regression_pct":self.max_token_regression_pct,
                "max_latency_regression_pct":self.max_latency_regression_pct,
                "min_completion_rate":self.min_completion_rate,
            })
        } else {
            Value::Null
        })
    }
}

type Key = BTreeMap<String, Option<String>>;

/// A saved scorecard, the input of a later `--baseline`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Baseline {
    version: u32,
    kind: String,
    created_at: u64,
    group_by: Vec<Dimension>,
    filters: Filters,
    groups: Vec<BaselineGroup>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BaselineGroup {
    key: Key,
    metrics: Metrics,
}

fn baseline_error(code: &str, message: &str, path: &Path) -> Error {
    let mut error = Error::new(code, message);
    error
        .context
        .insert("path".into(), json!(path.display().to_string()));
    error
}

fn read_baseline(path: &Path, group_by: &[Dimension]) -> Result<Baseline> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_BASELINE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| {
            baseline_error(
                "report_baseline_unreadable",
                "Cannot read the baseline file",
                path,
            )
        })?;
    let baseline: Baseline = serde_json::from_slice(&bytes)
        .ok()
        .filter(|_| bytes.len() as u64 <= MAX_BASELINE_BYTES)
        .filter(|baseline: &Baseline| baseline.kind == BASELINE_KIND)
        .ok_or_else(|| {
            baseline_error(
                "report_baseline_invalid",
                "The file is not a Hub benchmark baseline; write one with hub report benchmark --save-baseline",
                path,
            )
        })?;
    if baseline.version != BASELINE_VERSION {
        let mut error = baseline_error(
            "report_baseline_version",
            "Save the baseline again with this Hub version",
            path,
        );
        error
            .context
            .insert("observed_version".into(), json!(baseline.version));
        return Err(error);
    }
    if baseline.group_by != group_by {
        let mut error = baseline_error(
            "report_baseline_mismatch",
            "Group by the same dimensions as the baseline",
            path,
        );
        error
            .context
            .insert("baseline_group_by".into(), json!(baseline.group_by));
        return Err(error);
    }
    Ok(baseline)
}

struct Scored {
    key: Value,
    metrics: Metrics,
    baseline: Option<Metrics>,
    token_regression_pct: Option<f64>,
    latency_regression_pct: Option<f64>,
    reasons: Vec<Value>,
    verdict: &'static str,
}

fn score(
    args: &BenchmarkArgs,
    key: Value,
    metrics: Metrics,
    baseline: Option<Metrics>,
    compared: bool,
) -> Scored {
    let pair = |name: &str| {
        baseline
            .as_ref()
            .and_then(|before| before.value(name))
            .zip(metrics.value(name))
    };
    let (tokens, elapsed) = (pair("mean_tokens"), pair("p50_elapsed_ms"));
    let change = |pair: Option<(f64, f64)>| {
        pair.and_then(|(before, after)| change_pct(Some(before), Some(after)))
    };
    let (token, latency) = (change(tokens), change(elapsed));
    let mut fails = Vec::new();
    let mut warns = Vec::new();
    for (code, what, limit, pair) in [
        (
            "token_regression",
            "Mean tokens",
            args.max_token_regression_pct,
            tokens,
        ),
        (
            "latency_regression",
            "Median elapsed time",
            args.max_latency_regression_pct,
            elapsed,
        ),
    ] {
        let Some((limit, (before, after))) = limit.zip(pair) else {
            continue;
        };
        // A rise from zero exceeds every percentage limit.
        let message = if before == 0.0 {
            (after > 0.0).then(|| format!("{what} rose from 0, above {limit}%"))
        } else {
            change_pct(Some(before), Some(after))
                .filter(|change| *change > limit)
                .map(|change| format!("{what} rose {change:.1}%, above {limit}%"))
        };
        if let Some(message) = message {
            fails.push(json!({"code":code,"message":message}));
        }
    }
    if let Some((minimum, rate)) = args.min_completion_rate.zip(metrics.completion_rate)
        && rate < minimum
    {
        fails.push(json!({"code":"completion_rate","message":format!("Completion rate {:.1}% is below {:.1}%", rate * 100.0, minimum * 100.0)}));
    }
    if metrics.measured() < LOW_SAMPLE {
        warns.push(json!({"code":"low_sample","message":format!("{} measured executions", metrics.measured())}));
    }
    if metrics
        .coverage_rate
        .is_some_and(|rate| rate < MIN_COVERAGE)
    {
        warns.push(json!({"code":"low_coverage","message":"Fewer than half the executions have token counters"}));
    }
    if compared && baseline.is_none() {
        warns.push(
            json!({"code":"new_group","message":"The baseline has no executions in this group"}),
        );
    }
    let verdict = if !fails.is_empty() {
        "fail"
    } else if !warns.is_empty() {
        "warn"
    } else {
        "pass"
    };
    fails.extend(warns);
    Scored {
        key,
        metrics,
        baseline,
        token_regression_pct: token,
        latency_regression_pct: latency,
        reasons: fails,
        verdict,
    }
}

/// The baseline groups and a description of where they came from.
fn baseline_groups(
    root: &Path,
    args: &BenchmarkArgs,
    filters: &Filters,
) -> Result<Option<(BTreeMap<Key, Metrics>, Value)>> {
    if let Some(path) = &args.baseline {
        let baseline = read_baseline(path, &args.group_by)?;
        let source = json!({"source":"file","path":path.display().to_string(),
            "created_at":baseline.created_at,"filters":baseline.filters});
        let groups = baseline
            .groups
            .into_iter()
            .map(|group| (group.key, group.metrics))
            .collect();
        return Ok(Some((groups, source)));
    }
    if args.baseline_since.is_none() && args.baseline_before.is_none() {
        return Ok(None);
    }
    let bounds = (args.baseline_since, args.baseline_before);
    if bounds
        .0
        .zip(bounds.1)
        .is_some_and(|(since, before)| since >= before)
    {
        return Err(invalid(
            "The baseline window's since must precede its before",
        ));
    }
    if super::compare::overlap(bounds, (filters.since, filters.before)) {
        return Err(invalid(
            "The baseline window overlaps the runs being scored; set since, before or last so they don't share runs",
        ));
    }
    let window = Filters {
        since: args.baseline_since,
        before: args.baseline_before,
        ..filters.clone()
    };
    let population = load(root, &window)?;
    let groups = grouped(&population.samples, &args.group_by, 0)
        .into_iter()
        .map(|(key, metrics)| (key_map(&args.group_by, &key), metrics))
        .collect();
    let source = json!({"source":"window","since":args.baseline_since,
        "before":args.baseline_before,"warnings":population.warnings()});
    Ok(Some((groups, source)))
}

pub(in crate::features::reporting) fn benchmark(
    root: &Path,
    args: &BenchmarkArgs,
) -> Result<Value> {
    check_dimensions(&args.group_by)?;
    super::check_limit(args.limit)?;
    let thresholds = args.thresholds()?;
    let filters = args.selection.resolve()?;
    let baseline = baseline_groups(root, args, &filters)?;
    let population = load(root, &filters)?;
    let totals = Metrics::of(&population.samples);
    let groups = grouped(&population.samples, &args.group_by, totals.total_tokens);
    if let Some(path) = &args.save_baseline {
        save(path, args, &filters, &groups)?;
    }
    let (mut before, source) = baseline.map_or((None, Value::Null), |(groups, source)| {
        (Some(groups), source)
    });
    let compared = before.is_some();
    let mut scored: Vec<Scored> = groups
        .into_iter()
        .map(|(key, metrics)| {
            let previous = before
                .as_mut()
                .and_then(|groups| groups.remove(&key_map(&args.group_by, &key)));
            score(
                args,
                key_json(&args.group_by, &key),
                metrics,
                previous,
                compared,
            )
        })
        .collect();
    // Failures first, then the heaviest groups.
    scored.sort_by(|left, right| {
        (right.verdict == "fail")
            .cmp(&(left.verdict == "fail"))
            .then_with(|| right.metrics.total_tokens.cmp(&left.metrics.total_tokens))
    });
    let failures = scored
        .iter()
        .filter(|group| group.verdict == "fail")
        .count();
    let groups_total = scored.len();
    let mut result = json!({
        "filters":filters, "group_by":args.group_by, "baseline":source,
        "totals":totals, "health":population.health(&totals),
        "groups":scored.iter().take(usize::from(args.limit)).map(|group| json!({
            "key":group.key, "metrics":group.metrics,
            "baseline":group.baseline.as_ref().map(Metrics::brief),
            "token_regression_pct":group.token_regression_pct,
            "latency_regression_pct":group.latency_regression_pct,
            "verdict":group.verdict, "reasons":group.reasons,
        })).collect::<Vec<_>>(),
        "groups_total":groups_total,
        "missing_from_candidate":before.map_or(0, |groups| groups.len()),
        "saved_baseline":args.save_baseline.as_ref().map(|path| path.display().to_string()),
    });
    if !thresholds.is_null() {
        result["check"] = json!({
            "enforced":args.check, "passed":failures == 0, "failures":failures,
            "thresholds":thresholds,
        });
    }
    population.describe(&mut result);
    Ok(result)
}

fn save(
    path: &Path,
    args: &BenchmarkArgs,
    filters: &Filters,
    groups: &[(Vec<Option<String>>, Metrics)],
) -> Result<()> {
    let baseline = Baseline {
        version: BASELINE_VERSION,
        kind: BASELINE_KIND.into(),
        created_at: model::now(),
        group_by: args.group_by.clone(),
        filters: filters.clone(),
        groups: groups
            .iter()
            .map(|(key, metrics)| BaselineGroup {
                key: key_map(&args.group_by, key),
                metrics: metrics.clone(),
            })
            .collect(),
    };
    let mut bytes = serde_json::to_vec_pretty(&baseline)?;
    bytes.push(b'\n');
    std::fs::write(path, bytes).map_err(|_| {
        baseline_error(
            "report_baseline_unwritable",
            "Cannot write the baseline file",
            path,
        )
    })
}
