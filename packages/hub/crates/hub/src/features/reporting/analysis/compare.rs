//! Head-to-head comparison of two execution cohorts: two values of one facet
//! or two time windows, with deltas, ratios, an optional paired breakdown and
//! warnings when the cohorts cannot support a conclusion.

use super::{
    Dimension, LOW_SAMPLE, Metrics, Sample, Selection, change_pct, duration, group, invalid,
    key_json, load, optional,
};
use crate::{
    features::reporting::{time, tokens::round},
    workspaces::{Result, model},
};
use serde_json::{Value, json};

const BREAKDOWN_ROWS: usize = 16;
/// Coverage rates further apart than this make token comparisons unreliable.
const COVERAGE_GAP: f64 = 0.2;

/// Metrics compared, and whether a lower value is better (`None`: neutral).
const DELTAS: [(&str, Option<bool>); 13] = [
    ("runs", None),
    ("completion_rate", Some(false)),
    ("coverage_rate", Some(false)),
    ("mean_tokens", Some(true)),
    ("p50_tokens", Some(true)),
    ("p95_tokens", Some(true)),
    ("mean_non_cache_read", Some(true)),
    ("effective_tokens_per_completed", Some(true)),
    ("cache_hit_rate", Some(false)),
    ("p50_elapsed_ms", Some(true)),
    ("p95_elapsed_ms", Some(true)),
    ("wait_share", Some(true)),
    ("output_tokens_per_second", Some(false)),
];

/// Report time windows for baseline and candidate cohorts.
#[derive(Clone, Debug, Default, clap::Args)]
pub(crate) struct Windows {
    /// Baseline reports started at or after this time.
    #[arg(long, value_parser = time::instant)]
    pub(crate) baseline_since: Option<u64>,
    /// Baseline reports started before this time.
    #[arg(long, value_parser = time::instant)]
    pub(crate) baseline_before: Option<u64>,
    /// Candidate reports started at or after this time.
    #[arg(long, value_parser = time::instant)]
    pub(crate) candidate_since: Option<u64>,
    /// Candidate reports started before this time.
    #[arg(long, value_parser = time::instant)]
    pub(crate) candidate_before: Option<u64>,
}

impl Windows {
    fn any(&self) -> bool {
        [
            self.baseline_since,
            self.baseline_before,
            self.candidate_since,
            self.candidate_before,
        ]
        .iter()
        .any(Option::is_some)
    }
}

#[derive(Clone, Debug, Default, clap::Args)]
pub struct CompareArgs {
    #[command(flatten)]
    pub(crate) selection: Selection,
    /// Compare two values of agent, model, skill, role or category, such as `--by agent claude codex`.
    #[arg(long, num_args = 3, value_names = ["DIMENSION", "BASELINE", "CANDIDATE"])]
    pub(crate) by: Vec<String>,
    /// Compare the latest window, such as 7d, with the window just before it.
    #[arg(long, value_parser = time::duration, conflicts_with = "by")]
    pub(crate) window: Option<u64>,
    #[command(flatten)]
    pub(crate) windows: Windows,
    /// Pair the cohorts within each value of this dimension.
    #[arg(long, value_enum)]
    pub(crate) breakdown: Option<Dimension>,
}

impl CompareArgs {
    pub(crate) fn from_json(arguments: &Value) -> Option<Self> {
        let time = |name: &str| optional::<u64>(arguments, name);
        Some(Self {
            selection: Selection::from_json(arguments)?,
            by: optional(arguments, "by")?.unwrap_or_default(),
            window: duration(arguments, "window")?,
            windows: Windows {
                baseline_since: time("baseline_since")?,
                baseline_before: time("baseline_before")?,
                candidate_since: time("candidate_since")?,
                candidate_before: time("candidate_before")?,
            },
            breakdown: optional(arguments, "breakdown")?,
        })
    }

    fn split(&self) -> Result<Split> {
        let facets = [
            Dimension::Agent,
            Dimension::Model,
            Dimension::Skill,
            Dimension::Role,
            Dimension::Category,
        ];
        let modes = usize::from(!self.by.is_empty())
            + usize::from(self.window.is_some())
            + usize::from(self.windows.any());
        if modes != 1 {
            return Err(invalid(
                "Choose one split: by, window, or baseline and candidate times",
            ));
        }
        if let [dimension, baseline, candidate] = self.by.as_slice() {
            let dimension = facets
                .into_iter()
                .find(|facet| facet.as_str() == dimension)
                .ok_or_else(|| invalid("Compare by agent, model, skill, role or category"))?;
            if baseline == candidate {
                return Err(invalid("Compare two different values"));
            }
            return Ok(Split::Facet {
                dimension,
                baseline: baseline.clone(),
                candidate: candidate.clone(),
            });
        }
        if !self.by.is_empty() {
            return Err(invalid("by takes a dimension and two values"));
        }
        if let Some(window) = self.window {
            let now = model::now();
            let start = now.saturating_sub(window);
            return Ok(Split::Time {
                baseline: (Some(start.saturating_sub(window)), Some(start)),
                candidate: (Some(start), None),
            });
        }
        let windows = &self.windows;
        let baseline = (windows.baseline_since, windows.baseline_before);
        let candidate = (windows.candidate_since, windows.candidate_before);
        for (since, before) in [baseline, candidate] {
            if since.is_none() && before.is_none() {
                return Err(invalid(
                    "Give both the baseline and the candidate a time bound",
                ));
            }
            if since
                .zip(before)
                .is_some_and(|(since, before)| since >= before)
            {
                return Err(invalid("A window's since must precede its before"));
            }
        }
        if overlap(baseline, candidate) {
            return Err(invalid(
                "The baseline and candidate windows overlap; end one where the other starts",
            ));
        }
        Ok(Split::Time {
            baseline,
            candidate,
        })
    }
}

type Window = (Option<u64>, Option<u64>);

/// Whether two half-open `[since, before)` windows share a second; a missing
/// bound is unbounded on that side.
pub(super) fn overlap(a: Window, b: Window) -> bool {
    let starts_before = |(since, _): Window, (_, before): Window| {
        before.is_none_or(|before| since.unwrap_or(0) < before)
    };
    starts_before(a, b) && starts_before(b, a)
}

enum Split {
    Facet {
        dimension: Dimension,
        baseline: String,
        candidate: String,
    },
    Time {
        baseline: Window,
        candidate: Window,
    },
}

impl Split {
    /// Whether `sample` belongs to the candidate cohort, or else the baseline.
    fn contains(&self, sample: &Sample, candidate: bool) -> bool {
        match self {
            Self::Facet {
                dimension,
                baseline,
                candidate: other,
            } => sample.key(*dimension).as_ref() == Some(if candidate { other } else { baseline }),
            Self::Time {
                baseline,
                candidate: other,
            } => within(
                if candidate { *other } else { *baseline },
                sample.report_started_at,
            ),
        }
    }

    fn describe(&self) -> (Value, Value, Value) {
        match self {
            Self::Facet {
                dimension,
                baseline,
                candidate,
            } => (
                json!({"mode":"facet","dimension":dimension}),
                json!({"label":baseline}),
                json!({"label":candidate}),
            ),
            Self::Time {
                baseline,
                candidate,
            } => (
                json!({"mode":"time"}),
                json!({"since":baseline.0,"before":baseline.1}),
                json!({"since":candidate.0,"before":candidate.1}),
            ),
        }
    }
}

fn within((since, before): Window, at: u64) -> bool {
    since.is_none_or(|since| at >= since) && before.is_none_or(|before| at < before)
}

pub(in crate::features::reporting) fn compare(
    root: &std::path::Path,
    args: &CompareArgs,
) -> Result<Value> {
    let split = args.split()?;
    let mut filters = args.selection.resolve()?;
    if let Split::Time {
        baseline,
        candidate,
    } = &split
    {
        if filters.since.is_some() || filters.before.is_some() {
            return Err(invalid(
                "A time comparison sets its own windows; leave out since, before and last",
            ));
        }
        // Read only the union of both windows.
        filters.since = baseline.0.zip(candidate.0).map(|(a, b)| a.min(b));
        filters.before = baseline.1.zip(candidate.1).map(|(a, b)| a.max(b));
    }
    if let (Some(breakdown), Split::Facet { dimension, .. }) = (args.breakdown, &split)
        && breakdown == *dimension
    {
        return Err(invalid(
            "Break down by a different dimension than the split",
        ));
    }
    let population = load(root, &filters)?;
    let cohort = |candidate: bool| -> Vec<&Sample> {
        population
            .samples
            .iter()
            .filter(|row| split.contains(row, candidate))
            .collect()
    };
    let (baseline, candidate) = (cohort(false), cohort(true));
    let (base, cand) = (
        Metrics::of(baseline.iter().copied()),
        Metrics::of(candidate.iter().copied()),
    );
    let (mode, mut baseline_view, mut candidate_view) = split.describe();
    baseline_view["metrics"] = json!(base);
    candidate_view["metrics"] = json!(cand);
    let mut result = json!({
        "split":mode, "filters":filters, "baseline":baseline_view, "candidate":candidate_view,
        "deltas":deltas(&base, &cand), "ratios":ratios(&base, &cand),
    });
    if let Some(dimension) = args.breakdown {
        result["breakdown"] = breakdown(dimension, &baseline, &candidate);
    }
    population.describe(&mut result);
    let warnings = result["warnings"].as_array_mut().expect("warnings array");
    warnings.extend(cohort_warnings(&base, &cand));
    Ok(result)
}

fn deltas(baseline: &Metrics, candidate: &Metrics) -> Vec<Value> {
    DELTAS
        .iter()
        .map(|(name, lower_is_better)| {
            let (before, after) = (baseline.value(name), candidate.value(name));
            let delta = before
                .zip(after)
                .map(|(before, after)| round(after - before));
            let better = lower_is_better.zip(delta).map(|(lower, delta)| {
                if delta == 0.0 {
                    "equal"
                } else if (delta < 0.0) == lower {
                    "candidate"
                } else {
                    "baseline"
                }
            });
            json!({
                "metric":name, "baseline":before, "candidate":after, "delta":delta,
                "delta_pct":change_pct(before, after), "better":better,
            })
        })
        .collect()
}

/// Baseline over candidate for one metric: above 1 means the candidate is
/// cheaper or faster.
fn ratio(baseline: &Metrics, candidate: &Metrics, name: &str) -> Option<f64> {
    baseline
        .value(name)
        .zip(candidate.value(name))
        .filter(|(_, candidate)| *candidate > 0.0)
        .map(|(baseline, candidate)| round(baseline / candidate))
}

fn ratios(baseline: &Metrics, candidate: &Metrics) -> Value {
    let over = |name: &str| ratio(baseline, candidate, name);
    json!({
        "token_efficiency":over("mean_tokens"),
        "non_cache_read_efficiency":over("mean_non_cache_read"),
        "effective_token_efficiency":over("effective_tokens_per_completed"),
        "speedup_p50":over("p50_elapsed_ms"),
        "speedup_p95":over("p95_elapsed_ms"),
    })
}

fn cohort_warnings(baseline: &Metrics, candidate: &Metrics) -> Vec<Value> {
    let mut warnings = Vec::new();
    for (side, metrics) in [("baseline", baseline), ("candidate", candidate)] {
        if metrics.runs == 0 {
            warnings.push(json!({"code":"empty_cohort","side":side,
                "message":format!("The {side} cohort has no executions")}));
        } else if metrics.measured() < LOW_SAMPLE {
            warnings.push(json!({"code":"low_sample","side":side,
                "message":format!("The {side} cohort has {} measured executions; treat token differences as indicative", metrics.measured())}));
        }
    }
    if let (Some(before), Some(after)) = (baseline.coverage_rate, candidate.coverage_rate)
        && (before - after).abs() > COVERAGE_GAP
    {
        warnings.push(json!({"code":"coverage_asymmetry",
            "message":format!("Token coverage differs ({:.0}% vs {:.0}%); unmeasured runs bias token comparisons", before * 100.0, after * 100.0)}));
    }
    warnings
}

/// The cohorts paired within each value of `dimension` both contain.
fn breakdown(dimension: Dimension, baseline: &[&Sample], candidate: &[&Sample]) -> Value {
    let dimensions = [dimension];
    let baseline = group(baseline.iter().copied(), &dimensions);
    let candidate = group(candidate.iter().copied(), &dimensions);
    let mut rows: Vec<(u64, Value)> = baseline
        .iter()
        .filter_map(|(key, rows)| {
            let others = candidate.get(key)?;
            let (before, after) = (
                Metrics::of(rows.iter().copied()),
                Metrics::of(others.iter().copied()),
            );
            let speedup = ratio(&before, &after, "p50_elapsed_ms");
            Some((
                before.runs + after.runs,
                json!({
                    "key":key_json(&dimensions, key), "baseline":before.brief(),
                    "candidate":after.brief(),
                    "token_delta_pct":change_pct(before.mean_tokens, after.mean_tokens),
                    "speedup_p50":speedup,
                }),
            ))
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.0));
    let total = rows.len();
    let unpaired = baseline.len() + candidate.len() - 2 * total;
    json!({
        "dimension":dimension,
        "rows":rows.into_iter().take(BREAKDOWN_ROWS).map(|(_, row)| row).collect::<Vec<_>>(),
        "rows_total":total, "unpaired":unpaired,
    })
}
