//! The read-only views of project run reports.

use super::super::commands::REPORT_TIME_MAX;
use canonic_mcp_kit::{Tool, page::Limits};
use serde_json::{Value, json};

fn label(what: &str) -> Value {
    json!({
        "type":"string","pattern":crate::features::reporting::LABEL_PATTERN,
        "maxLength":64,"description":what
    })
}

fn time(what: &str) -> Value {
    json!({"type":"integer","minimum":0,"maximum":REPORT_TIME_MAX,"description":what})
}

fn id(what: &str) -> Value {
    json!({"type":"string","pattern":"^[0-9a-f]{32}$","maxLength":32,"description":what})
}

const DIMENSIONS: [&str; 10] = [
    "agent", "model", "skill", "role", "category", "outcome", "coverage", "task", "day", "week",
];

fn group_by(what: &str) -> Value {
    json!({"type":"array","items":{"enum":DIMENSIONS},"minItems":1,"maxItems":4,
        "uniqueItems":true,"description":what})
}

fn duration(what: &str) -> Value {
    json!({"type":"string","pattern":"^[0-9]{1,12}[smhdw]$","description":what})
}

fn count(minimum: u64, maximum: u64, what: &str) -> Value {
    json!({"type":"integer","minimum":minimum,"maximum":maximum,"description":what})
}

/// The filters every report view shares.
fn filters() -> Vec<(&'static str, Value)> {
    vec![
        (
            "since",
            time("Reports started at or after this Unix second."),
        ),
        ("before", time("Reports started before this Unix second.")),
        ("task", id("Originating task ID.")),
        ("category", label("Work category.")),
        ("role", label("Work role.")),
        ("skill", label("Skill ID.")),
        (
            "agent",
            json!({"enum":crate::features::reporting::Agent::ids().collect::<Vec<_>>(),"description":"Agent kind."}),
        ),
        (
            "model",
            json!({
                "type":"string","pattern":crate::features::reporting::MODEL_PATTERN,
                "maxLength":128,"description":"Observed model."
            }),
        ),
        (
            "outcome",
            json!({"enum":["incomplete","completed","failed","interrupted","cancelled"],"description":"Execution outcome."}),
        ),
        (
            "coverage",
            json!({"enum":["unknown","partial","complete"],"description":"Token coverage."}),
        ),
    ]
}

/// Filters plus `last`, for the aggregate views.
fn selection() -> Vec<(&'static str, Value)> {
    let mut properties = filters();
    properties.push((
        "last",
        duration(
            "Only reports started within this long before now, such as 24h or 7d; replaces since.",
        ),
    ));
    properties
}

pub(super) fn tools() -> Vec<Tool> {
    let page = Limits::STANDARD.properties();
    let mut list = filters();
    list.extend([
        ("cursor", page["cursor"].clone()),
        ("limit", page["limit"].clone()),
    ]);
    let mut summary = selection();
    summary.extend([
        ("group_by", group_by("Group executions by these dimensions; default agent.")),
        (
            "sort",
            json!({"enum":["total_tokens","non_cache_read","output","avg_tokens","p95_tokens","elapsed_ms","p95_elapsed_ms","runs","completion_rate","cache_hit_rate"],
                "description":"Order groups by this metric, largest first; default total_tokens."}),
        ),
        ("top", count(0, 16, "How many of the executions that used the most tokens to list; default 5.")),
        ("limit", count(1, 16, "Most groups to return; default 16. groups_total counts them all.")),
    ]);
    let mut compare = selection();
    compare.extend([
        (
            "by",
            json!({"type":"array","items":{"type":"string","minLength":1,"maxLength":128},"minItems":3,"maxItems":3,
                "description":"A dimension (agent, model, skill, role or category), then the baseline and candidate values."}),
        ),
        ("window", duration("Compare the latest window, such as 7d, with the one before it.")),
        ("baseline_since", time("Baseline reports started at or after this Unix second.")),
        ("baseline_before", time("Baseline reports started before this Unix second.")),
        ("candidate_since", time("Candidate reports started at or after this Unix second.")),
        ("candidate_before", time("Candidate reports started before this Unix second.")),
        (
            "breakdown",
            json!({"enum":DIMENSIONS,"description":"Pair the cohorts within each value of this dimension."}),
        ),
    ]);
    let mut benchmark = selection();
    let percent = |what: &str| json!({"type":"number","minimum":0,"description":what});
    benchmark.extend([
        ("group_by", group_by("Score groups by these dimensions; default agent and model.")),
        ("baseline_since", time("Use reports started at or after this Unix second as the baseline.")),
        ("baseline_before", time("Use reports started before this Unix second as the baseline.")),
        ("max_token_regression_pct", percent("Fail a group whose mean tokens rose by more than this percentage.")),
        ("max_latency_regression_pct", percent("Fail a group whose median elapsed time rose by more than this percentage.")),
        (
            "min_completion_rate",
            json!({"type":"number","minimum":0,"maximum":1,"description":"Fail a group whose completion rate is below this fraction."}),
        ),
        ("limit", count(1, 16, "Most groups to return; verdicts cover every group. Default 16.")),
    ]);
    vec![
        super::tool(
            "report_list",
            "List saved foreground agent runs in this project whose execution filters match a single execution.",
            &list,
            &[],
        ),
        super::tool(
            "report_show",
            "Read one or more saved foreground runs' timing, execution trees, token counters and coverage.",
            &[
                ("id", id("Run report ID; give this or ids.")),
                (
                    "ids",
                    json!({
                        "type":"array","minItems":1,"maxItems":64,"uniqueItems":true,
                        "items":{"type":"string","pattern":"^[0-9a-f]{32}$","maxLength":32},
                        "description":"Run report IDs to inspect in parallel; excludes id."
                    }),
                ),
            ],
            &[],
        ),
        super::tool(
            "report_summary",
            "Summarize agent runs in this project: health, token use, cache hits and time per agent, model, skill or day, with unmeasured runs called out.",
            &summary,
            &[],
        ),
        super::tool(
            "report_compare",
            "Compare two sets of agent runs, such as two agents, models or skills, or two time windows, with deltas and warnings.",
            &compare,
            &[],
        ),
        super::tool(
            "report_benchmark",
            "Score token efficiency, latency and reliability per agent, model or skill, with pass, warn or fail verdicts against a baseline window.",
            &benchmark,
            &[],
        ),
    ]
}
