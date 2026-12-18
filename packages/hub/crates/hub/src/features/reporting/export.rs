//! Report export: matching executions, or grouped metrics, as CSV, JSON Lines
//! or Markdown. Exports hold the same fields as reports (identifiers, facets,
//! timings and counters) and never prompts, responses or native session IDs.

use super::{
    analysis::{Dimension, Metrics, Sample, Selection, grouped, load},
    tokens::Normalized,
};
use crate::workspaces::{Error, Result};
use serde_json::{Value, json};
use std::{fmt::Write as _, path::PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Format {
    #[default]
    Csv,
    Jsonl,
    Markdown,
}

#[derive(Clone, Debug, clap::Args)]
pub struct ExportArgs {
    #[command(flatten)]
    pub(crate) selection: Selection,
    /// Export one row per group of these dimensions instead of one per execution.
    #[arg(long, value_enum, value_delimiter = ',')]
    pub(crate) group_by: Vec<Dimension>,
    /// Output format.
    #[arg(long, value_enum, default_value_t = Format::Csv)]
    pub(crate) format: Format,
    /// Write to this file instead of standard output.
    #[arg(long, short = 'o', value_name = "PATH")]
    pub(crate) output: Option<PathBuf>,
}

const EXECUTION_COLUMNS: [&str; 30] = [
    "report_id",
    "task_id",
    "execution_id",
    "parent_execution_id",
    "started_at",
    "ended_at",
    "agent",
    "model",
    "category",
    "role",
    "skill",
    "outcome",
    "coverage",
    "elapsed_ms",
    "input_wait_ms",
    "active_ms",
    "input",
    "output",
    "cache_read_input",
    "cache_write_input",
    "reasoning_output",
    "total_tokens",
    "total_input",
    "uncached_input",
    "normalized_output",
    "normalized_cache_read_input",
    "normalized_cache_write_input",
    "normalized_reasoning_output",
    "non_cache_read_tokens",
    "cache_hit_rate",
];

/// One execution's cells, in `EXECUTION_COLUMNS` order. Unmeasured
/// executions leave normalized counts empty.
fn execution_cells(sample: &Sample) -> Vec<Value> {
    let measured = sample.measured().then_some(sample.tokens);
    let derived = |pick: fn(&Normalized) -> u64| json!(measured.as_ref().map(pick));
    vec![
        json!(sample.report_id),
        json!(sample.task_id),
        json!(sample.execution_id),
        json!(sample.parent_execution_id),
        json!(sample.started_at),
        json!(sample.ended_at),
        json!(sample.agent),
        json!(sample.model),
        json!(sample.category),
        json!(sample.role),
        json!(sample.skill),
        json!(sample.outcome),
        json!(sample.coverage),
        json!(sample.elapsed_ms),
        json!(sample.input_wait_ms),
        json!(sample.active_ms()),
        json!(sample.raw.input),
        json!(sample.raw.output),
        json!(sample.raw.cache_read_input),
        json!(sample.raw.cache_write_input),
        json!(sample.raw.reasoning_output),
        derived(|tokens| tokens.total),
        derived(|tokens| tokens.total_input),
        derived(|tokens| tokens.uncached_input),
        derived(|tokens| tokens.output),
        derived(|tokens| tokens.cache_read_input),
        derived(|tokens| tokens.cache_write_input),
        derived(|tokens| tokens.reasoning_output),
        derived(Normalized::non_cache_read),
        json!(measured.and_then(|tokens| tokens.cache_hit_rate())),
    ]
}

/// The columns and cells of every row to export.
fn table(args: &ExportArgs, samples: &[Sample]) -> (Vec<String>, Vec<Vec<Value>>) {
    if args.group_by.is_empty() {
        let columns = EXECUTION_COLUMNS
            .iter()
            .map(|&name| name.to_owned())
            .collect();
        return (columns, samples.iter().map(execution_cells).collect());
    }
    let total = Metrics::of(samples).total_tokens;
    let groups = grouped(samples, &args.group_by, total);
    let mut columns: Vec<String> = args
        .group_by
        .iter()
        .map(|dimension| dimension.as_str().to_owned())
        .collect();
    let metric_columns: Vec<String> = json!(Metrics::default())
        .as_object()
        .expect("metrics serialize as an object")
        .keys()
        .cloned()
        .collect();
    columns.extend(metric_columns.iter().cloned());
    let rows = groups
        .into_iter()
        .map(|(key, metrics)| {
            let metrics = json!(metrics);
            let mut cells: Vec<Value> = key.iter().map(|value| json!(value)).collect();
            cells.extend(metric_columns.iter().map(|name| metrics[name].clone()));
            cells
        })
        .collect();
    (columns, rows)
}

pub(super) fn run(root: &std::path::Path, args: &ExportArgs) -> Result<Value> {
    if !args.group_by.is_empty() {
        super::analysis::check_dimensions(&args.group_by)?;
    }
    let filters = args.selection.resolve()?;
    let population = load(root, &filters)?;
    let (columns, rows) = table(args, &population.samples);
    let content = match args.format {
        Format::Csv => csv(&columns, &rows),
        Format::Jsonl => jsonl(&columns, &rows),
        Format::Markdown => markdown(&columns, &rows),
    };
    let mut result = json!({"format":args.format, "rows":rows.len(), "columns":columns});
    if let Some(path) = &args.output {
        std::fs::write(path, content.as_bytes()).map_err(|_| {
            let mut error = Error::new("report_export_unwritable", "Cannot write the export file");
            error
                .context
                .insert("path".into(), json!(path.display().to_string()));
            error
        })?;
        result["path"] = json!(path.display().to_string());
    } else {
        result["content"] = json!(content);
    }
    population.describe(&mut result);
    Ok(result)
}

fn plain(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// RFC 4180 quoting with LF line ends: quote cells holding a comma, quote,
/// CR or LF and double quotes. Cells that a spreadsheet would run as a
/// formula get a leading apostrophe.
fn csv(columns: &[String], rows: &[Vec<Value>]) -> String {
    let cell = |value: &Value| {
        let mut text = plain(value);
        if value.is_string() && text.starts_with(['=', '+', '-', '@']) {
            text.insert(0, '\'');
        }
        if text.contains([',', '"', '\r', '\n']) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text
        }
    };
    let mut out = String::new();
    let header: Vec<String> = columns.iter().map(|name| cell(&json!(name))).collect();
    out.push_str(&header.join(","));
    out.push('\n');
    for row in rows {
        let cells: Vec<String> = row.iter().map(cell).collect();
        out.push_str(&cells.join(","));
        out.push('\n');
    }
    out
}

fn jsonl(columns: &[String], rows: &[Vec<Value>]) -> String {
    let mut out = String::new();
    for row in rows {
        let object: serde_json::Map<String, Value> =
            columns.iter().cloned().zip(row.iter().cloned()).collect();
        out.push_str(&Value::Object(object).to_string());
        out.push('\n');
    }
    out
}

fn markdown(columns: &[String], rows: &[Vec<Value>]) -> String {
    let cell = |value: &Value| plain(value).replace('|', "\\|").replace(['\r', '\n'], " ");
    let mut out = String::new();
    let _ = writeln!(out, "| {} |", columns.join(" | "));
    let _ = writeln!(out, "|{}", " --- |".repeat(columns.len()));
    for row in rows {
        let cells: Vec<String> = row.iter().map(cell).collect();
        let _ = writeln!(out, "| {} |", cells.join(" | "));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_quotes_delimiters_and_neutralizes_formulas() {
        let columns = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let rows = vec![
            vec![json!("x,y"), json!("=SUM(A1)"), json!(null)],
            vec![json!("q\"t"), json!(-3), json!(0.5)],
        ];
        assert_eq!(
            csv(&columns, &rows),
            "a,b,c\n\"x,y\",'=SUM(A1),\n\"q\"\"t\",-3,0.5\n"
        );
        assert_eq!(
            jsonl(&columns, &rows[..1]),
            "{\"a\":\"x,y\",\"b\":\"=SUM(A1)\",\"c\":null}\n"
        );
        assert_eq!(
            markdown(&columns[..1], &[vec![json!("a|b\nc")]]),
            "| a |\n| --- |\n| a\\|b c |\n"
        );
    }
}
