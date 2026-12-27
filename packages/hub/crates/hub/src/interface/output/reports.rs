//! Human views of run reports: aligned tables with compact units (`3.52M`,
//! `94.4%`, `33.7s`), an execution tree for `report show`, delta highlights
//! for `report compare` and verdict badges for `report benchmark`.

use super::{Role, Style, detail, text};
use crate::features::reporting::{Command, time};
use serde_json::Value;
use std::fmt::Write as _;

/// The view of a `hub report` result and its exit status.
pub(super) fn render(command: &Command, data: &Value, style: Style) -> (String, u8) {
    let body = match command {
        Command::List { .. } => list(data, style),
        Command::Show { .. } => show(data, style),
        Command::Summary(_) => summary(data, style),
        Command::Compare(_) => compare(data, style),
        Command::Benchmark(_) => benchmark(data, style),
        Command::Export(_) => export(data, style),
        Command::Delete { .. } => delete(data),
        Command::Prune { .. } => prune(data),
    };
    (body.trim_end().to_owned(), status(data))
}

/// A failed enforced benchmark check exits with status 1.
pub(crate) fn status(data: &Value) -> u8 {
    u8::from(data["check"]["enforced"] == true && data["check"]["passed"] == false)
}

/// `812`, `8.12K`, `81.2K`, `3.52M`, `1.20B`: three significant digits.
fn count(value: u64) -> String {
    #[expect(
        clippy::cast_precision_loss,
        reason = "Compact units show three significant digits"
    )]
    let scaled = |divisor: f64, unit: &str| {
        let value = value as f64 / divisor;
        if value >= 100.0 {
            format!("{value:.0}{unit}")
        } else if value >= 10.0 {
            format!("{value:.1}{unit}")
        } else {
            format!("{value:.2}{unit}")
        }
    };
    match value {
        0..1_000 => value.to_string(),
        1_000..999_500 => scaled(1e3, "K"),
        999_500..999_500_000 => scaled(1e6, "M"),
        _ => scaled(1e9, "B"),
    }
}

/// `850ms`, `33.7s`, `15.6m`, `2.3h`.
fn duration(ms: u64) -> String {
    #[expect(
        clippy::cast_precision_loss,
        reason = "Compact durations show one decimal place"
    )]
    let ms = ms as f64;
    if ms < 1_000.0 {
        format!("{ms:.0}ms")
    } else if ms < 60_000.0 {
        format!("{:.1}s", ms / 1_000.0)
    } else if ms < 3_600_000.0 {
        format!("{:.1}m", ms / 60_000.0)
    } else {
        format!("{:.1}h", ms / 3_600_000.0)
    }
}

/// `94.4%` for a fraction.
fn percent(rate: f64) -> String {
    format!("{:.1}%", rate * 100.0)
}

const NONE: &str = "-";

fn tokens(value: &Value) -> String {
    value.as_u64().map_or_else(|| NONE.into(), count)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Means show as rounded whole tokens"
)]
fn mean(value: &Value) -> String {
    value
        .as_f64()
        .map_or_else(|| NONE.into(), |mean| count(mean.round() as u64))
}

fn ms(value: &Value) -> String {
    value.as_u64().map_or_else(|| NONE.into(), duration)
}

fn rate(value: &Value) -> String {
    value.as_f64().map_or_else(|| NONE.into(), percent)
}

fn label(value: &Value) -> String {
    value.as_str().map_or_else(|| NONE.into(), str::to_owned)
}

fn signed_percent(value: &Value) -> String {
    value
        .as_f64()
        .map_or_else(|| NONE.into(), |change| format!("{change:+.1}%"))
}

/// A table with a bold header and right-aligned numeric columns.
struct Table {
    headers: Vec<String>,
    right: Vec<bool>,
    rows: Vec<Vec<(String, Option<Role>)>>,
}

impl Table {
    /// Columns are `(header, right_aligned)`.
    fn new(columns: &[(&str, bool)]) -> Self {
        Self {
            headers: columns.iter().map(|(name, _)| (*name).to_owned()).collect(),
            right: columns.iter().map(|(_, right)| *right).collect(),
            rows: Vec::new(),
        }
    }

    fn row(&mut self, cells: Vec<(String, Option<Role>)>) {
        self.rows.push(cells);
    }

    fn render(&self, out: &mut String, style: Style) {
        let mut widths: Vec<usize> = self
            .headers
            .iter()
            .map(|header| header.chars().count())
            .collect();
        for row in &self.rows {
            for (index, (cell, _)) in row.iter().enumerate() {
                widths[index] = widths[index].max(cell.chars().count());
            }
        }
        let line = |cells: Vec<(String, Option<Role>)>| {
            let mut line = String::from(" ");
            for (index, (cell, role)) in cells.into_iter().enumerate() {
                let pad = " ".repeat(widths[index] - cell.chars().count());
                let painted = role.map_or_else(|| cell.clone(), |role| style.paint(role, &cell));
                line.push(' ');
                if self.right[index] {
                    line.push_str(&pad);
                    line.push_str(&painted);
                } else {
                    line.push_str(&painted);
                    line.push_str(&pad);
                }
                line.push(' ');
            }
            line.trim_end().to_owned()
        };
        let header = self
            .headers
            .iter()
            .map(|header| (header.clone(), Some(Role::Muted)))
            .collect();
        let _ = writeln!(out, "{}", line(header));
        for row in &self.rows {
            let _ = writeln!(out, "{}", line(row.clone()));
        }
    }
}

fn heading(out: &mut String, title: &str, style: Style) {
    let _ = writeln!(out, "\n{}", style.paint(Role::Heading, title));
}

fn warnings(out: &mut String, data: &Value, style: Style) {
    let mark = if style.unicode { "⚠" } else { "!" };
    let mut unreadable = false;
    for warning in data["warnings"].as_array().into_iter().flatten() {
        if warning["code"] == "no_matches" {
            continue;
        }
        unreadable |= warning["code"] == "unavailable";
        let _ = writeln!(
            out,
            "{} {}",
            style.paint(Role::Warning, mark),
            text(&warning["message"])
        );
    }
    if let Some(total) = data["unavailable_total"].as_u64().filter(|_| !unreadable) {
        let _ = writeln!(
            out,
            "{} {total} unreadable reports; inspect them with hub report show ID",
            style.paint(Role::Warning, mark)
        );
    }
}

fn list(data: &Value, style: Style) -> String {
    let items = data["items"].as_array().map_or(&[][..], Vec::as_slice);
    let mut out = String::new();
    if items.is_empty() {
        out.push_str("No reports match.\n");
    } else {
        let mut table = Table::new(&[
            ("STARTED", false),
            ("AGENT", false),
            ("MODEL", false),
            ("SKILL", false),
            ("OUTCOME", false),
            ("COVERAGE", false),
            ("RUNS", true),
            ("TIME", true),
            ("TOKENS", true),
            ("NON-CACHE", true),
            ("ID", false),
        ]);
        for item in items {
            table.row(vec![
                (
                    item["started_at"]
                        .as_u64()
                        .map_or_else(|| NONE.into(), time::minute),
                    None,
                ),
                (label(&item["agent"]), None),
                (label(&item["model"]), None),
                (label(&item["skill"]), None),
                (
                    label(&item["outcome"]),
                    Some(outcome_role(&item["outcome"])),
                ),
                (
                    label(&item["coverage"]),
                    Some(coverage_role(&item["coverage"])),
                ),
                (item["execution_count"].to_string(), None),
                (ms(&item["wall_elapsed_ms"]), None),
                (tokens(&item["tokens"]["total"]), None),
                (tokens(&item["tokens"]["non_cache_read"]), None),
                (label(&item["id"]), Some(Role::Accent)),
            ]);
        }
        table.render(&mut out, style);
    }
    warnings(&mut out, data, style);
    for item in data["unavailable"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "  {} {}",
            label(&item["id"]),
            style.paint(Role::Error, text(&item["code"]))
        );
    }
    out
}

fn outcome_role(outcome: &Value) -> Role {
    match outcome.as_str() {
        Some("completed") => Role::Success,
        Some("failed") => Role::Error,
        Some("incomplete") => Role::Muted,
        _ => Role::Warning,
    }
}

fn coverage_role(coverage: &Value) -> Role {
    match coverage.as_str() {
        Some("complete") => Role::Success,
        Some("partial") => Role::Warning,
        _ => Role::Muted,
    }
}

fn show(data: &Value, style: Style) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Report {} {} {}",
        style.paint(Role::Accent, text(&data["id"])),
        style.dot(),
        style.state(text(&data["outcome"]))
    );
    detail(&mut out, "Task", text(&data["task_id"]));
    detail(&mut out, "Time", &ms(&data["wall_elapsed_ms"]));
    detail(&mut out, "Coverage", &label(&data["coverage"]));
    if let Some(omitted) = data["omitted_executions"]
        .as_u64()
        .filter(|omitted| *omitted > 0)
    {
        detail(
            &mut out,
            "Omitted",
            &format!("{omitted} executions past the 128-row limit"),
        );
    }
    let tokens = &data["tokens"];
    if tokens.is_object() {
        token_breakdown(&mut out, tokens, style);
    } else {
        detail(&mut out, "Tokens", "not measured");
    }
    heading(&mut out, "Executions", style);
    let executions = data["executions"].as_array().map_or(&[][..], Vec::as_slice);
    tree(&mut out, executions, None, 0, style);
    out
}

fn token_breakdown(out: &mut String, usage: &Value, style: Style) {
    let count = |name: &str| tokens(&usage[name]);
    detail(
        out,
        "Tokens",
        &format!(
            "{} total {} {} not from cache {} {} cache hits",
            count("total"),
            style.dot(),
            count("non_cache_read"),
            style.dot(),
            rate(&usage["cache_hit_rate"]),
        ),
    );
    detail(
        out,
        "Input",
        &format!(
            "{} = {} uncached + {} cache read + {} cache write",
            count("total_input"),
            count("uncached_input"),
            count("cache_read_input"),
            count("cache_write_input"),
        ),
    );
    detail(
        out,
        "Output",
        &format!(
            "{} including {} reasoning",
            count("output"),
            count("reasoning_output"),
        ),
    );
}

/// Executions under `parent`, depth first, in their saved order.
fn tree(out: &mut String, executions: &[Value], parent: Option<&str>, depth: usize, style: Style) {
    if depth > 16 {
        return;
    }
    for execution in executions
        .iter()
        .filter(|execution| execution["parent_execution_id"].as_str() == parent)
    {
        let facets = &execution["facets"];
        let evidence = &facets["evidence"];
        let what: Vec<&str> = [
            &facets["model"],
            &evidence["skill"],
            &evidence["role"],
            &evidence["category"],
        ]
        .into_iter()
        .filter_map(Value::as_str)
        .collect();
        let normalized = &execution["normalized_tokens"];
        let usage = if normalized.is_object() {
            format!(
                "{} tokens, {} not from cache",
                tokens(&normalized["total"]),
                tokens(&normalized["non_cache_read"])
            )
        } else {
            "tokens not measured".into()
        };
        let wait = execution["input_wait_ms"]
            .as_u64()
            .filter(|wait| *wait > 0)
            .map_or_default(|wait| format!(", {} waiting", duration(wait)));
        let branch = if depth == 0 {
            String::new()
        } else {
            format!(
                "{}{} ",
                "  ".repeat(depth - 1),
                if style.unicode { "└─" } else { "\\-" }
            )
        };
        let _ = writeln!(
            out,
            "  {branch}{} {} {} {} {}{wait} {} {usage}",
            style.paint(Role::Heading, text(&facets["agent"])),
            what.join(" "),
            style.state(text(&facets["outcome"])),
            style.dot(),
            ms(&execution["elapsed_ms"]),
            style.dot(),
        );
        if let Some(id) = execution["id"].as_str() {
            tree(out, executions, Some(id), depth + 1, style);
        }
    }
}

fn health(out: &mut String, data: &Value, style: Style) {
    let health = &data["health"];
    let totals = &data["totals"];
    let dot = style.dot();
    let range = match (
        health["first_started_at"].as_u64(),
        health["last_started_at"].as_u64(),
    ) {
        (Some(first), Some(last)) => format!(
            " {dot} {} {} {}",
            time::minute(first),
            style.arrow(),
            time::minute(last)
        ),
        _ => String::new(),
    };
    detail(
        out,
        "Reports",
        &format!(
            "{} reports {dot} {} executions {dot} {} tasks{range}",
            health["reports"], health["executions"], health["tasks"]
        ),
    );
    let outcomes = &health["outcomes"];
    detail(
        out,
        "Outcomes",
        &format!(
            "{} completed ({}) {dot} {} failed {dot} {} cancelled {dot} {} interrupted {dot} {} incomplete",
            outcomes["completed"],
            rate(&health["completion_rate"]),
            outcomes["failed"],
            outcomes["cancelled"],
            outcomes["interrupted"],
            outcomes["incomplete"],
        ),
    );
    let coverage = &health["coverage"];
    detail(
        out,
        "Coverage",
        &format!(
            "{} complete {dot} {} partial {dot} {} unknown ({} measured)",
            coverage["complete"],
            coverage["partial"],
            coverage["unknown"],
            rate(&health["coverage_rate"]),
        ),
    );
    detail(
        out,
        "Tokens",
        &format!(
            "{} total {dot} {} not from cache {dot} {} cache hits {dot} {} per completed run",
            tokens(&totals["total_tokens"]),
            tokens(&totals["non_cache_read_tokens"]),
            rate(&totals["cache_hit_rate"]),
            mean(&totals["effective_tokens_per_completed"]),
        ),
    );
    detail(
        out,
        "Time",
        &format!(
            "{} summed over executions {dot} {} waiting for input {dot} p50 {} {dot} p95 {}",
            ms(&totals["total_elapsed_ms"]),
            rate(&totals["wait_share"]),
            ms(&totals["p50_elapsed_ms"]),
            ms(&totals["p95_elapsed_ms"]),
        ),
    );
}

/// A column header for each dimension in `group_by`.
fn key_columns(data: &Value) -> Vec<String> {
    data["group_by"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_uppercase)
        .collect()
}

fn key_cells(group: &Value, data: &Value) -> Vec<(String, Option<Role>)> {
    data["group_by"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|dimension| (label(&group["key"][dimension]), Some(Role::Heading)))
        .collect()
}

fn summary(data: &Value, style: Style) -> String {
    let mut out = String::new();
    health(&mut out, data, style);
    warnings(&mut out, data, style);
    let groups = data["groups"].as_array().map_or(&[][..], Vec::as_slice);
    if !groups.is_empty() {
        heading(&mut out, "Groups", style);
        let keys = key_columns(data);
        let mut columns: Vec<(&str, bool)> = keys.iter().map(|key| (key.as_str(), false)).collect();
        columns.extend([
            ("RUNS", true),
            ("DONE", true),
            ("TOKENS", true),
            ("SHARE", true),
            ("MEAN", true),
            ("P50", true),
            ("P95", true),
            ("NON-CACHE", true),
            ("CACHE", true),
            ("P50 TIME", true),
            ("P95 TIME", true),
            ("WAIT", true),
        ]);
        let mut table = Table::new(&columns);
        for group in groups {
            let metrics = &group["metrics"];
            let mut cells = key_cells(group, data);
            cells.extend(
                [
                    metrics["runs"].to_string(),
                    rate(&metrics["completion_rate"]),
                    tokens(&metrics["total_tokens"]),
                    rate(&metrics["share"]),
                    mean(&metrics["mean_tokens"]),
                    tokens(&metrics["p50_tokens"]),
                    tokens(&metrics["p95_tokens"]),
                    tokens(&metrics["non_cache_read_tokens"]),
                    rate(&metrics["cache_hit_rate"]),
                    ms(&metrics["p50_elapsed_ms"]),
                    ms(&metrics["p95_elapsed_ms"]),
                    rate(&metrics["wait_share"]),
                ]
                .map(|cell| (cell, None)),
            );
            table.row(cells);
        }
        table.render(&mut out, style);
        more(&mut out, groups.len(), &data["groups_total"], "groups");
    }
    top(&mut out, data, style);
    out
}

fn more(out: &mut String, shown: usize, total: &Value, what: &str) {
    if let Some(total) = total.as_u64().filter(|total| *total > shown as u64) {
        let _ = writeln!(
            out,
            "  Showing {shown} of {total} {what}; see them all with hub report export --group-by."
        );
    }
}

fn top(out: &mut String, data: &Value, style: Style) {
    let rows = data["top"].as_array().map_or(&[][..], Vec::as_slice);
    if rows.is_empty() {
        return;
    }
    heading(out, "Most tokens", style);
    let mut table = Table::new(&[
        ("TOKENS", true),
        ("NON-CACHE", true),
        ("AGENT", false),
        ("MODEL", false),
        ("SKILL", false),
        ("OUTCOME", false),
        ("TIME", true),
        ("REPORT", false),
    ]);
    for row in rows {
        table.row(vec![
            (tokens(&row["tokens"]["total"]), Some(Role::Heading)),
            (tokens(&row["tokens"]["non_cache_read"]), None),
            (label(&row["agent"]), None),
            (label(&row["model"]), None),
            (label(&row["skill"]), None),
            (label(&row["outcome"]), Some(outcome_role(&row["outcome"]))),
            (ms(&row["elapsed_ms"]), None),
            (label(&row["report_id"]), Some(Role::Accent)),
        ]);
    }
    table.render(out, style);
}

/// A metric's value in its unit.
fn metric(name: &str, value: &Value) -> String {
    if value.is_null() {
        return NONE.into();
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Displayed as rounded whole units"
    )]
    let whole = value.as_f64().map_or(0, |value| value.abs().round() as u64);
    let sign = if value.as_f64().is_some_and(|value| value < 0.0) {
        "-"
    } else {
        ""
    };
    if name.ends_with("_rate") || name == "wait_share" {
        rate(value)
    } else if name.ends_with("_ms") {
        format!("{sign}{}", duration(whole))
    } else if name == "output_tokens_per_second" {
        format!("{:.1}/s", value.as_f64().unwrap_or(0.0))
    } else if name == "runs" {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{}", count(whole))
    }
}

fn compare(data: &Value, style: Style) -> String {
    let mut out = String::new();
    let split = &data["split"];
    let side = |side: &Value| {
        side["label"].as_str().map_or_else(
            || {
                let bound = |value: &Value| value.as_u64().map_or_else(|| "…".into(), time::minute);
                format!(
                    "{} {} {}",
                    bound(&side["since"]),
                    style.arrow(),
                    bound(&side["before"])
                )
            },
            str::to_owned,
        )
    };
    let title = if split["mode"] == "facet" {
        format!("Compare {}: ", text(&split["dimension"]))
    } else {
        "Compare windows: ".into()
    };
    let _ = writeln!(
        out,
        "{}{} {} {}",
        style.paint(Role::Heading, &title),
        side(&data["baseline"]),
        style.paint(Role::Muted, "vs"),
        style.paint(Role::Accent, &side(&data["candidate"])),
    );
    let mut table = Table::new(&[
        ("METRIC", false),
        ("BASELINE", true),
        ("CANDIDATE", true),
        ("CHANGE", true),
        ("", false),
    ]);
    for delta in data["deltas"].as_array().into_iter().flatten() {
        let name = text(&delta["metric"]);
        let (mark, role) = match delta["better"].as_str() {
            Some("candidate") => (style.ok(), Some(Role::Success)),
            Some("baseline") => (style.fail(), Some(Role::Error)),
            _ => ("", None),
        };
        let change = if delta["delta_pct"].is_null() {
            metric(name, &delta["delta"])
        } else {
            signed_percent(&delta["delta_pct"])
        };
        table.row(vec![
            (name.replace('_', " "), None),
            (metric(name, &delta["baseline"]), None),
            (metric(name, &delta["candidate"]), None),
            (change, role),
            (mark.to_owned(), role),
        ]);
    }
    table.render(&mut out, style);
    ratios(&mut out, &data["ratios"], style);
    breakdown(&mut out, &data["breakdown"], style);
    warnings(&mut out, data, style);
    out
}

fn ratios(out: &mut String, ratios: &Value, style: Style) {
    let describe = |name: &str, cheaper: &str, dearer: &str| {
        ratios[name].as_f64().map(|ratio| {
            if ratio >= 1.0 {
                format!("{ratio:.2}× {cheaper}")
            } else {
                format!("{:.2}× {dearer}", 1.0 / ratio)
            }
        })
    };
    let parts: Vec<String> = [
        describe(
            "token_efficiency",
            "fewer tokens per run",
            "more tokens per run",
        ),
        describe(
            "effective_token_efficiency",
            "fewer tokens per completed run",
            "more tokens per completed run",
        ),
        describe(
            "speedup_p50",
            "faster at the median",
            "slower at the median",
        ),
    ]
    .into_iter()
    .flatten()
    .map(|part| {
        if style.unicode {
            part
        } else {
            part.replace('×', "x")
        }
    })
    .collect();
    if !parts.is_empty() {
        let _ = writeln!(
            out,
            "\n  Candidate: {}",
            parts.join(&format!(" {} ", style.dot()))
        );
    }
}

fn breakdown(out: &mut String, breakdown: &Value, style: Style) {
    let rows = breakdown["rows"].as_array().map_or(&[][..], Vec::as_slice);
    if rows.is_empty() {
        return;
    }
    let dimension = text(&breakdown["dimension"]);
    heading(out, &format!("By {dimension}"), style);
    let header = dimension.to_uppercase();
    let mut table = Table::new(&[
        (header.as_str(), false),
        ("RUNS", true),
        ("MEAN TOKENS", true),
        ("CHANGE", true),
        ("P50 TIME", true),
        ("SPEEDUP", true),
    ]);
    for row in rows {
        let (before, after) = (&row["baseline"], &row["candidate"]);
        let change = row["token_delta_pct"].as_f64();
        table.row(vec![
            (label(&row["key"][dimension]), Some(Role::Heading)),
            (
                format!("{} {} {}", before["runs"], style.arrow(), after["runs"]),
                None,
            ),
            (
                format!(
                    "{} {} {}",
                    mean(&before["mean_tokens"]),
                    style.arrow(),
                    mean(&after["mean_tokens"])
                ),
                None,
            ),
            (
                signed_percent(&row["token_delta_pct"]),
                change.map(|change| {
                    if change <= 0.0 {
                        Role::Success
                    } else {
                        Role::Error
                    }
                }),
            ),
            (
                format!(
                    "{} {} {}",
                    ms(&before["p50_elapsed_ms"]),
                    style.arrow(),
                    ms(&after["p50_elapsed_ms"])
                ),
                None,
            ),
            (
                row["speedup_p50"]
                    .as_f64()
                    .map_or_else(|| NONE.into(), |speed| format!("{speed:.2}x")),
                None,
            ),
        ]);
    }
    table.render(out, style);
    more(out, rows.len(), &breakdown["rows_total"], "pairs");
    if let Some(unpaired) = breakdown["unpaired"].as_u64().filter(|count| *count > 0) {
        let _ = writeln!(out, "  {unpaired} values appear in only one cohort.");
    }
}

fn badge(verdict: &str, style: Style) -> (String, Option<Role>) {
    match verdict {
        "pass" => (format!("{} PASS", style.ok()), Some(Role::Success)),
        "fail" => (format!("{} FAIL", style.fail()), Some(Role::Error)),
        _ => ("! WARN".into(), Some(Role::Warning)),
    }
}

fn benchmark(data: &Value, style: Style) -> String {
    let mut out = String::new();
    let baseline = &data["baseline"];
    let against = match baseline["source"].as_str() {
        Some("file") => format!(" against {}", text(&baseline["path"])),
        Some("window") => " against the baseline window".into(),
        _ => String::new(),
    };
    let _ = writeln!(out, "{}{against}", style.paint(Role::Heading, "Benchmark"));
    let keys = key_columns(data);
    let mut columns: Vec<(&str, bool)> = vec![("VERDICT", false)];
    columns.extend(keys.iter().map(|key| (key.as_str(), false)));
    columns.extend([
        ("RUNS", true),
        ("DONE", true),
        ("MEAN TOK", true),
        ("P95 TOK", true),
        ("PER DONE", true),
        ("CACHE", true),
        ("P50", true),
        ("P95", true),
        ("OUT/S", true),
        ("TOK CHANGE", true),
        ("TIME CHANGE", true),
    ]);
    let mut table = Table::new(&columns);
    let groups = data["groups"].as_array().map_or(&[][..], Vec::as_slice);
    for group in groups {
        let metrics = &group["metrics"];
        let mut cells = vec![badge(text(&group["verdict"]), style)];
        cells.extend(key_cells(group, data));
        cells.extend(
            [
                metrics["runs"].to_string(),
                rate(&metrics["completion_rate"]),
                mean(&metrics["mean_tokens"]),
                tokens(&metrics["p95_tokens"]),
                mean(&metrics["effective_tokens_per_completed"]),
                rate(&metrics["cache_hit_rate"]),
                ms(&metrics["p50_elapsed_ms"]),
                ms(&metrics["p95_elapsed_ms"]),
                metric(
                    "output_tokens_per_second",
                    &metrics["output_tokens_per_second"],
                ),
                signed_percent(&group["token_regression_pct"]),
                signed_percent(&group["latency_regression_pct"]),
            ]
            .map(|cell| (cell, None)),
        );
        table.row(cells);
    }
    table.render(&mut out, style);
    more(&mut out, groups.len(), &data["groups_total"], "groups");
    for group in groups.iter().filter(|group| group["verdict"] != "pass") {
        let name: Vec<String> = key_cells(group, data)
            .into_iter()
            .map(|(cell, _)| cell)
            .collect();
        for reason in group["reasons"].as_array().into_iter().flatten() {
            let _ = writeln!(out, "  {}: {}", name.join(" "), text(&reason["message"]));
        }
    }
    warnings(&mut out, data, style);
    if let Some(path) = data["saved_baseline"].as_str() {
        let _ = writeln!(out, "Saved baseline to {path}");
    }
    let check = &data["check"];
    if check.is_object() {
        let line = if check["passed"] == true {
            style.paint(Role::Success, &format!("{} Check passed", style.ok()))
        } else {
            style.paint(
                Role::Error,
                &format!(
                    "{} Check failed: {} groups",
                    style.fail(),
                    check["failures"]
                ),
            )
        };
        let _ = writeln!(out, "{line}");
    }
    out
}

/// Exported content alone on stdout, so redirecting it yields a clean file;
/// warnings about missing rows then go to stderr.
fn export(data: &Value, style: Style) -> String {
    let mut notes = String::new();
    warnings(&mut notes, data, Style::plain(style.unicode));
    if let Some(path) = data["path"].as_str() {
        return format!(
            "Wrote {} rows to {path} ({})\n{notes}",
            data["rows"],
            text(&data["format"])
        );
    }
    if !notes.is_empty() {
        let _ = std::io::Write::write_all(&mut std::io::stderr().lock(), notes.as_bytes());
    }
    text(&data["content"]).to_owned()
}

fn delete(data: &Value) -> String {
    let id = text(&data["id"]);
    if data["outcome"] == "deleted" {
        format!("Deleted report {id}")
    } else {
        format!("Would delete report {id}. Add --yes to delete it.")
    }
}

fn prune(data: &Value) -> String {
    let eligible = &data["eligible"];
    if data["deleted"].as_u64().is_some_and(|deleted| deleted > 0) {
        format!("Deleted {} expired reports", data["deleted"])
    } else if eligible.as_u64().is_some_and(|eligible| eligible > 0) {
        format!("{eligible} reports are past the retention age. Add --yes to delete them.")
    } else {
        "No reports are past the retention age.".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compact_units_keep_three_significant_digits() {
        assert_eq!(
            [
                0,
                812,
                8_120,
                81_200,
                812_000,
                999_499,
                999_500,
                3_520_000,
                1_200_000_000
            ]
            .map(count),
            [
                "0", "812", "8.12K", "81.2K", "812K", "999K", "1.00M", "3.52M", "1.20B"
            ]
        );
        assert_eq!(
            [850, 33_700, 936_000, 8_280_000].map(duration),
            ["850ms", "33.7s", "15.6m", "2.3h"]
        );
        assert_eq!(percent(0.944), "94.4%");
    }

    #[test]
    fn plain_tables_align_and_failed_checks_set_the_exit_status() {
        let style = Style::plain(false);
        let data = json!({
            "group_by":["agent"], "baseline":{"source":"window"},
            "groups":[
                {"key":{"agent":"codex"},"verdict":"fail","reasons":[{"code":"token_regression","message":"Mean tokens rose 425.0%, above 10%"}],
                 "metrics":{"runs":4,"completion_rate":0.75,"mean_tokens":2917.5,"p95_tokens":10000,"p50_elapsed_ms":20000},
                 "token_regression_pct":424.1,"latency_regression_pct":null},
                {"key":{"agent":"claude"},"verdict":"pass","reasons":[],"metrics":{"runs":2}},
            ],
            "groups_total":2, "check":{"enforced":true,"passed":false,"failures":1},
        });
        let (text, code) = (benchmark(&data, style), status(&data));
        assert_eq!(code, 1);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "Benchmark against the baseline window");
        let cells = |line: &str| {
            line.split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(cells(lines[1])[..3], ["VERDICT", "AGENT", "RUNS"]);
        assert_eq!(
            cells(lines[2])[..7],
            ["x", "FAIL", "codex", "4", "75.0%", "2.92K", "10.0K"]
        );
        assert_eq!(cells(lines[3])[..4], ["ok", "PASS", "claude", "2"]);
        // Columns line up: each row's agent starts where the header's does.
        assert_eq!(lines[2].find("codex"), lines[1].find("AGENT"));
        assert_eq!(lines[3].find("claude"), lines[1].find("AGENT"));
        assert!(text.contains("codex: Mean tokens rose 425.0%, above 10%"));
        assert!(text.ends_with("x Check failed: 1 groups\n"));
        assert!(text.is_ascii());
        assert_eq!(
            status(&json!({"check":{"enforced":false,"passed":false}})),
            0
        );
    }

    #[test]
    fn exports_keep_stdout_to_the_content_and_name_missing_rows() {
        let warned = json!({"format":"csv","rows":3,"warnings":[
            {"code":"unavailable","message":"1 reports are unreadable and left out"},
            {"code":"no_matches","message":"none"}],"unavailable_total":1});
        let mut to_file = warned.clone();
        to_file["path"] = json!("runs.csv");
        assert_eq!(
            export(&to_file, Style::plain(false)),
            "Wrote 3 rows to runs.csv (csv)\n! 1 reports are unreadable and left out\n"
        );
        let mut to_stdout = warned;
        to_stdout["content"] = json!("a,b\n1,2\n");
        assert_eq!(export(&to_stdout, Style::plain(false)), "a,b\n1,2\n");
    }

    #[test]
    fn report_show_draws_the_execution_tree_with_normalized_tokens() {
        let data = json!({
            "id":"r1","task_id":"t1","outcome":"completed","wall_elapsed_ms":61000,"coverage":"complete",
            "tokens":{"total":1930,"non_cache_read":330,"cache_hit_rate":0.8,"total_input":1850,
                "uncached_input":200,"cache_read_input":1600,"cache_write_input":50,"output":80,"reasoning_output":10},
            "executions":[
                {"id":"a","parent_execution_id":null,"elapsed_ms":61000,"input_wait_ms":1000,
                 "facets":{"agent":"claude","model":"claude-x","outcome":"completed","evidence":{"skill":"review"}},
                 "normalized_tokens":{"total":990,"non_cache_read":190}},
                {"id":"b","parent_execution_id":"a","elapsed_ms":30000,"input_wait_ms":0,
                 "facets":{"agent":"codex","outcome":"interrupted","evidence":{}}},
            ],
        });
        let text = show(&data, Style::plain(true));
        assert!(
            text.contains("  Input    1.85K = 200 uncached + 1.60K cache read + 50 cache write"),
            "{text}"
        );
        assert!(text.contains("  claude claude-x review completed · 1.0m, 1.0s waiting · 990 tokens, 190 not from cache"), "{text}");
        assert!(
            text.contains("  └─ codex  interrupted · 30.0s · tokens not measured"),
            "{text}"
        );
    }
}
