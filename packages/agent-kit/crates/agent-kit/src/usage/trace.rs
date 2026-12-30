//! Local latency reports over authorized, finite trace windows. The host
//! selects files, translates private span names into report keys and retains
//! any originals needed for local investigation. Nothing is sent or logged.

mod source;
pub use source::{Alert, Level};

use std::{cmp::Reverse, collections::BTreeMap, time::Duration};

use super::percentile;

/// A position in an input the caller can reopen. Lines start at one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Location {
    pub source: usize,
    pub line: usize,
}

/// One observed operation. A failure and an interruption can both be true.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub end_unix_ns: i128,
    pub duration: Duration,
    pub failed: bool,
    pub interrupted: bool,
}

/// A local pointer for a host that is authorized to inspect a record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Occurrence<K> {
    pub operation: K,
    pub span: Span,
    pub location: Location,
}

/// Latency and outcomes for one operation over the whole observed window.
#[derive(Debug)]
pub struct Metrics<K> {
    pub operation: K,
    pub count: usize,
    pub per_minute: Option<f64>,
    pub p50: Duration,
    pub p90: Duration,
    pub max: Duration,
    pub failures: usize,
    pub interruptions: usize,
}

/// All admitted operations, busiest first. Use a slice to limit display.
/// Source errors leave preceding complete records available for reporting.
#[derive(Debug)]
pub struct Report<K> {
    pub counts: Counts,
    pub first_end_unix_ns: Option<i128>,
    pub last_end_unix_ns: Option<i128>,
    pub operations: Vec<Metrics<K>>,
    pub slowest: Vec<Occurrence<K>>,
    pub latest_failures: Vec<Occurrence<K>>,
    pub log_levels: BTreeMap<Level, usize>,
    pub latest_alerts: Vec<Alert<K>>,
}

/// Counts distinguish bad records, filtered records and incomplete scans.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub recorded: usize,
    pub malformed: usize,
    pub oversized: usize,
    pub excluded: usize,
    pub over_capacity: usize,
    pub missing_sources: usize,
    pub read_errors: usize,
    pub slow: usize,
    pub failed: usize,
    pub interrupted: usize,
}

/// Budgets apply across the whole report, including rotated inputs.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub since_unix_ns: Option<i128>,
    pub slow: Duration,
    /// Retain exact percentiles for at most this many admitted spans.
    pub capacity: usize,
    /// Maximum number of locations in each detail list.
    pub details: usize,
}

#[derive(Default)]
struct Group {
    durations: Vec<Duration>,
    failures: usize,
    interruptions: usize,
}

/// One report in progress. Only the operation keys chosen by the caller,
/// time measurements, counts and input positions survive ingestion.
pub struct Collector<K> {
    window: Window,
    report: Report<K>,
    groups: BTreeMap<K, Group>,
}

fn retain<T, R: Ord>(items: &mut Vec<T>, limit: usize, item: T, key: impl Fn(&T) -> R) {
    let rank = key(&item);
    let index = items.partition_point(|other| key(other) <= rank);
    if index < limit {
        if items.len() == limit {
            items.pop();
        }
        items.insert(index, item);
    }
}

impl<K: Clone + Ord> Collector<K> {
    #[must_use]
    pub fn new(window: Window) -> Self {
        Self {
            window,
            report: Report {
                counts: Counts::default(),
                first_end_unix_ns: None,
                last_end_unix_ns: None,
                operations: Vec::new(),
                slowest: Vec::new(),
                latest_failures: Vec::new(),
                log_levels: BTreeMap::new(),
                latest_alerts: Vec::new(),
            },
            groups: BTreeMap::new(),
        }
    }

    /// Include an application measurement, using the same cutoff and
    /// capacity as trace input. Equal timestamps are included.
    pub fn record(&mut self, operation: K, span: Span, location: Location) {
        self.admit(operation, span, location);
    }

    fn admit(&mut self, operation: K, span: Span, location: Location) -> bool {
        let end = span.end_unix_ns;
        let report = &mut self.report;
        let counts = &mut report.counts;
        if self.window.since_unix_ns.is_some_and(|cutoff| end < cutoff) {
            counts.excluded += 1;
            return false;
        }
        if counts.recorded >= self.window.capacity {
            counts.over_capacity += 1;
            return false;
        }

        counts.recorded += 1;
        counts.failed += usize::from(span.failed);
        counts.interrupted += usize::from(span.interrupted);
        counts.slow += usize::from(span.duration >= self.window.slow);
        report.first_end_unix_ns = Some(end.min(report.first_end_unix_ns.unwrap_or(end)));
        report.last_end_unix_ns = Some(end.max(report.last_end_unix_ns.unwrap_or(end)));
        let group = self.groups.entry(operation.clone()).or_default();
        group.durations.push(span.duration);
        group.failures += usize::from(span.failed);
        group.interruptions += usize::from(span.interrupted);

        let item = Occurrence {
            operation,
            span,
            location,
        };
        let limit = self.window.details;
        if span.failed {
            retain(&mut report.latest_failures, limit, item.clone(), |v| {
                Reverse(v.span.end_unix_ns)
            });
        }
        retain(&mut report.slowest, limit, item, |v| {
            Reverse(v.span.duration)
        });
        true
    }

    /// Compute rates across the first and last admitted end times. A
    /// single instant provides no denominator, even with several spans.
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "Only display rates use floating point. Timestamps stay exact."
    )]
    pub fn finish(mut self) -> Report<K> {
        let report = &mut self.report;
        let minutes = report
            .last_end_unix_ns
            .zip(report.first_end_unix_ns)
            .filter(|(last, first)| last > first)
            .map(|(last, first)| last.abs_diff(first) as f64 / 60_000_000_000.0);
        for (operation, mut group) in self.groups {
            let values = &mut group.durations;
            values.sort_unstable();
            let (Some(p50), Some(p90), Some(&max)) = (
                percentile(values, 50),
                percentile(values, 90),
                values.last(),
            ) else {
                continue;
            };
            let count = values.len();
            report.operations.push(Metrics {
                operation,
                count,
                per_minute: minutes.map(|m| count as f64 / m),
                p50,
                p90,
                max,
                failures: group.failures,
                interruptions: group.interruptions,
            });
        }
        report.operations.sort_by_key(|v| Reverse(v.count));
        self.report
    }
}
