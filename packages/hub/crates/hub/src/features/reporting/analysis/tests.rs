use super::*;
use crate::features::reporting::{
    Evidence, Execution, Facets, Report, VERSION,
    export::{ExportArgs, Format},
    storage::{index_path, write_fixture},
};

const T0: u64 = 1_797_000_000;
const TASK_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TASK_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn private_project() -> tempfile::TempDir {
    let project = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(project.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    project
}

struct Row {
    agent: Agent,
    model: &'static str,
    skill: &'static str,
    outcome: Outcome,
    coverage: Coverage,
    tokens: Tokens,
    elapsed_ms: u64,
    input_wait_ms: u64,
}

fn tokens(
    input: u64,
    output: u64,
    read: u64,
    write: Option<u64>,
    reasoning: Option<u64>,
) -> Tokens {
    Tokens {
        input: Some(input),
        output: Some(output),
        cache_read_input: Some(read),
        cache_write_input: write,
        reasoning_output: reasoning,
    }
}

/// Saves a report whose ID encodes its start, as Hub generates them.
fn save(root: &std::path::Path, number: u64, task: &str, started_at: u64, rows: &[Row]) -> String {
    let id = format!("{:016x}{number:016x}", u64::MAX - started_at);
    let root_execution = format!("{number:016x}{:016x}", 0);
    let executions = rows
        .iter()
        .enumerate()
        .map(|(index, row)| Execution {
            id: format!("{number:016x}{index:016x}"),
            workspace_id: task.into(),
            parent_execution_id: (index > 0).then(|| root_execution.clone()),
            started_at: started_at + index as u64,
            ended_at: Some(started_at + row.elapsed_ms / 1_000),
            elapsed_ms: Some(row.elapsed_ms),
            input_wait_ms: Some(row.input_wait_ms),
            tokens: row.tokens,
            facets: Facets {
                evidence: Evidence {
                    skill: Some(row.skill.into()),
                    ..Evidence::default()
                },
                agent: row.agent,
                model: Some(row.model.into()),
                outcome: row.outcome,
                coverage: row.coverage,
            },
        })
        .collect();
    write_fixture(
        root,
        &Report {
            version: VERSION,
            id: id.clone(),
            task_id: task.into(),
            workspace_id: task.into(),
            omitted_executions: 0,
            executions,
        },
    );
    id
}

fn claude(
    skill: &'static str,
    outcome: Outcome,
    coverage: Coverage,
    tokens: Tokens,
    elapsed_ms: u64,
) -> Row {
    Row {
        agent: Agent::CLAUDE,
        model: "claude-x",
        skill,
        outcome,
        coverage,
        tokens,
        elapsed_ms,
        input_wait_ms: elapsed_ms / 6,
    }
}

fn codex(
    skill: &'static str,
    outcome: Outcome,
    coverage: Coverage,
    tokens: Tokens,
    elapsed_ms: u64,
) -> Row {
    Row {
        agent: Agent::CODEX,
        model: "gpt-x",
        skill,
        outcome,
        coverage,
        tokens,
        elapsed_ms,
        input_wait_ms: 0,
    }
}

/// Four reports: a Claude run with a Codex child, an unmeasured interrupted
/// Claude run, a failed partially measured Codex run and an old Codex run.
fn project() -> tempfile::TempDir {
    let project = private_project();
    let root = project.path();
    save(
        root,
        1,
        TASK_A,
        T0 + 100,
        &[
            claude(
                "code-review",
                Outcome::Completed,
                Coverage::Complete,
                tokens(100, 40, 800, Some(50), None),
                60_000,
            ),
            codex(
                "code-review",
                Outcome::Completed,
                Coverage::Complete,
                tokens(900, 40, 800, None, Some(10)),
                30_000,
            ),
        ],
    );
    save(
        root,
        2,
        TASK_A,
        T0 + 200,
        &[claude(
            "code-review",
            Outcome::Interrupted,
            Coverage::Unknown,
            Tokens::default(),
            5_000,
        )],
    );
    save(
        root,
        3,
        TASK_B,
        T0 + 300,
        &[codex(
            "write-tests",
            Outcome::Failed,
            Coverage::Partial,
            tokens(500, 20, 100, None, None),
            20_000,
        )],
    );
    save(
        root,
        4,
        TASK_A,
        T0 - 10 * 86_400,
        &[codex(
            "code-review",
            Outcome::Completed,
            Coverage::Complete,
            tokens(200, 10, 0, None, Some(0)),
            10_000,
        )],
    );
    project
}

fn selection(filters: Filters) -> Selection {
    Selection {
        filters,
        last: None,
    }
}

fn summary_args(group_by: Vec<Dimension>) -> SummaryArgs {
    SummaryArgs {
        selection: Selection::default(),
        group_by,
        sort: Metric::TotalTokens,
        top: 5,
        limit: 16,
    }
}

#[test]
fn summary_groups_measured_tokens_and_calls_out_unmeasured_unfinished_runs() {
    let project = project();
    let result = summary(project.path(), &summary_args(vec![Dimension::Agent])).unwrap();
    let health = &result["health"];
    assert_eq!(
        (&health["reports"], &health["executions"], &health["tasks"]),
        (&json!(4), &json!(5), &json!(2))
    );
    assert_eq!(
        health["outcomes"],
        json!({"completed":3,"failed":1,"cancelled":0,"interrupted":1,"incomplete":0})
    );
    assert_eq!(health["unmeasured_unfinished"], 1);
    assert_eq!(result["warnings"][0]["code"], "unmeasured_unfinished");
    assert_eq!(result["totals"]["total_tokens"], 990 + 940 + 520 + 210);
    // Codex used more tokens, so it sorts first.
    let codex = &result["groups"][0];
    assert_eq!(codex["key"], json!({"agent":"codex"}));
    let metrics = &codex["metrics"];
    assert_eq!(
        (&metrics["runs"], &metrics["completed"], &metrics["failed"]),
        (&json!(3), &json!(2), &json!(1))
    );
    assert_eq!(metrics["total_tokens"], 1_670);
    assert_eq!(
        (&metrics["p50_tokens"], &metrics["p95_tokens"]),
        (&json!(520), &json!(940))
    );
    assert_eq!(metrics["mean_tokens"], 556.6667);
    assert_eq!(metrics["effective_tokens_per_completed"], 835.0);
    assert_eq!(metrics["share"], 0.6278);
    let claude = &result["groups"][1]["metrics"];
    // The unmeasured run counts as a run but not in token statistics.
    assert_eq!(
        (
            &claude["runs"],
            &claude["mean_tokens"],
            &claude["coverage_rate"]
        ),
        (&json!(2), &json!(990.0), &json!(0.5))
    );
    assert_eq!(claude["wait_share"], 0.1667);
    assert_eq!(claude["p50_active_ms"], 4_167);
    assert_eq!(result["top"][0]["tokens"]["total"], 990);
    assert_eq!(result["top"].as_array().unwrap().len(), 4);
    assert_eq!(result["groups_total"], 2);
}

#[test]
fn the_analysis_limit_counts_matching_reports_so_old_windows_stay_reachable() {
    use crate::features::reporting::storage::scan_up_to;
    let project = project();
    let root = project.path();
    let window = |since, before| Filters {
        since,
        before,
        ..Filters::default()
    };
    // Three newer reports sit ahead of the only one before T0.
    let old = scan_up_to(root, &window(None, Some(T0)), 1).unwrap();
    assert_eq!(old.rows.len(), 1);
    assert_eq!(old.rows[0].started_at, T0 - 10 * 86_400);
    assert!(!old.truncated);
    let all = scan_up_to(root, &Filters::default(), 2).unwrap();
    assert_eq!((all.rows.len(), all.truncated), (2, true));
    // Reaching the limit exactly at the window's edge is not truncation.
    let recent = scan_up_to(root, &window(Some(T0 + 150), None), 2).unwrap();
    assert_eq!((recent.rows.len(), recent.truncated), (2, false));
}

#[test]
fn summary_filters_windows_and_multi_dimension_groups() {
    let project = project();
    let mut args = summary_args(vec![Dimension::Agent, Dimension::Skill]);
    args.selection = selection(Filters {
        since: Some(T0),
        ..Filters::default()
    });
    args.sort = Metric::Runs;
    let result = summary(project.path(), &args).unwrap();
    assert_eq!(result["health"]["executions"], 4);
    assert_eq!(result["groups_total"], 3);
    assert_eq!(
        result["groups"][0]["key"],
        json!({"agent":"claude","skill":"code-review"})
    );
    let mut day = summary_args(vec![Dimension::Day]);
    day.selection = selection(Filters {
        agent: Some(Agent::CODEX),
        ..Filters::default()
    });
    let days = summary(project.path(), &day).unwrap();
    assert_eq!(days["groups_total"], 2);
    assert_eq!(days["health"]["executions"], 3);
    for invalid in [vec![], vec![Dimension::Agent, Dimension::Agent]] {
        assert_eq!(
            summary(project.path(), &summary_args(invalid))
                .unwrap_err()
                .code,
            "invalid_arguments"
        );
    }
}

#[test]
fn compare_by_facet_reports_deltas_ratios_breakdown_and_small_sample_warnings() {
    let project = project();
    let args = CompareArgs {
        by: vec!["agent".into(), "claude".into(), "codex".into()],
        breakdown: Some(Dimension::Skill),
        ..CompareArgs::default()
    };
    let result = compare(project.path(), &args).unwrap();
    assert_eq!(result["split"], json!({"mode":"facet","dimension":"agent"}));
    assert_eq!(result["baseline"]["metrics"]["runs"], 2);
    assert_eq!(result["candidate"]["metrics"]["runs"], 3);
    let mean = result["deltas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|delta| delta["metric"] == "mean_tokens")
        .unwrap();
    assert_eq!(mean["better"], "candidate");
    assert_eq!(mean["delta_pct"], -43.771);
    assert_eq!(result["ratios"]["token_efficiency"], 1.7784);
    let breakdown = &result["breakdown"];
    assert_eq!(
        (&breakdown["rows_total"], &breakdown["unpaired"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(breakdown["rows"][0]["key"], json!({"skill":"code-review"}));
    let codes: Vec<&str> = result["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|warning| warning["code"].as_str())
        .collect();
    assert!(codes.contains(&"low_sample"), "{codes:?}");
    assert!(codes.contains(&"coverage_asymmetry"), "{codes:?}");
    for args in [
        CompareArgs::default(),
        CompareArgs {
            by: vec!["outcome".into(), "failed".into(), "completed".into()],
            ..CompareArgs::default()
        },
        CompareArgs {
            by: vec!["agent".into(), "codex".into(), "codex".into()],
            ..CompareArgs::default()
        },
        CompareArgs {
            by: vec!["skill".into(), "a".into(), "b".into()],
            breakdown: Some(Dimension::Skill),
            ..CompareArgs::default()
        },
    ] {
        assert_eq!(
            compare(project.path(), &args).unwrap_err().code,
            "invalid_arguments"
        );
    }
}

#[test]
fn compare_time_windows_split_reports_by_start() {
    let project = project();
    let args = CompareArgs {
        windows: compare::Windows {
            baseline_before: Some(T0 + 150),
            candidate_since: Some(T0 + 150),
            ..compare::Windows::default()
        },
        ..CompareArgs::default()
    };
    let result = compare(project.path(), &args).unwrap();
    assert_eq!(result["split"]["mode"], "time");
    assert_eq!(result["baseline"]["metrics"]["runs"], 3);
    assert_eq!(result["candidate"]["metrics"]["runs"], 2);
    let mut overlapping = args.clone();
    overlapping.selection = selection(Filters {
        since: Some(T0),
        ..Filters::default()
    });
    assert_eq!(
        compare(project.path(), &overlapping).unwrap_err().code,
        "invalid_arguments"
    );
    let crossing = CompareArgs {
        windows: compare::Windows {
            baseline_since: Some(T0),
            baseline_before: Some(T0 + 250),
            candidate_since: Some(T0 + 150),
            ..compare::Windows::default()
        },
        ..CompareArgs::default()
    };
    assert_eq!(
        compare(project.path(), &crossing).unwrap_err().code,
        "invalid_arguments"
    );
    for (a, b, shared) in [
        ((None, Some(5)), (Some(5), None), false),
        ((Some(1), Some(5)), (Some(4), Some(9)), true),
        ((None, None), (Some(4), Some(9)), true),
        ((Some(9), None), (None, Some(9)), false),
    ] {
        assert_eq!(compare::overlap(a, b), shared, "{a:?} {b:?}");
        assert_eq!(compare::overlap(b, a), shared, "{b:?} {a:?}");
    }
    let recent = CompareArgs {
        window: Some(3_600),
        ..CompareArgs::default()
    };
    // Every fixture report is older than both one-hour windows.
    assert_eq!(
        compare(project.path(), &recent).unwrap()["candidate"]["metrics"]["runs"],
        0
    );
}

fn benchmark_args(group_by: Vec<Dimension>) -> BenchmarkArgs {
    BenchmarkArgs {
        selection: Selection::default(),
        group_by,
        save_baseline: None,
        baseline: None,
        baseline_since: None,
        baseline_before: None,
        max_token_regression_pct: None,
        max_latency_regression_pct: None,
        min_completion_rate: None,
        check: false,
        limit: 16,
    }
}

#[test]
fn benchmark_saves_a_baseline_and_fails_a_regressed_group_on_check() {
    let project = project();
    let root = project.path();
    let file = root.join("baseline.json");
    let mut save_args = benchmark_args(vec![Dimension::Agent]);
    save_args.save_baseline = Some(file.clone());
    let saved = benchmark(root, &save_args).unwrap();
    assert!(saved.get("check").is_none());
    assert_eq!(saved["groups_total"], 2);
    let written: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        (&written["version"], &written["kind"]),
        (&json!(1), &json!("hub.report.benchmark"))
    );

    save(
        root,
        5,
        TASK_B,
        T0 + 400,
        &[codex(
            "code-review",
            Outcome::Completed,
            Coverage::Complete,
            tokens(9_000, 1_000, 0, None, Some(0)),
            90_000,
        )],
    );
    let mut check = benchmark_args(vec![Dimension::Agent]);
    check.baseline = Some(file.clone());
    check.max_token_regression_pct = Some(10.0);
    check.min_completion_rate = Some(0.4);
    check.check = true;
    let result = benchmark(root, &check).unwrap();
    assert_eq!(result["check"]["enforced"], true);
    assert_eq!(result["check"]["passed"], false);
    assert_eq!(result["check"]["failures"], 1);
    let codex = &result["groups"][0];
    assert_eq!(
        (&codex["key"], &codex["verdict"]),
        (&json!({"agent":"codex"}), &json!("fail"))
    );
    assert_eq!(codex["reasons"][0]["code"], "token_regression");
    assert_eq!(codex["baseline"]["runs"], 3);
    assert_eq!(result["groups"][1]["verdict"], "warn");

    let mut mismatch = check.clone();
    mismatch.group_by = vec![Dimension::Agent, Dimension::Model];
    assert_eq!(
        benchmark(root, &mismatch).unwrap_err().code,
        "report_baseline_mismatch"
    );
    let mut bare = benchmark_args(vec![Dimension::Agent]);
    bare.check = true;
    assert_eq!(
        benchmark(root, &bare).unwrap_err().code,
        "invalid_arguments"
    );
    bare.check = false;
    bare.max_latency_regression_pct = Some(5.0);
    assert_eq!(
        benchmark(root, &bare).unwrap_err().code,
        "invalid_arguments"
    );
    std::fs::write(&file, b"{\"version\":1}").unwrap();
    assert_eq!(
        benchmark(root, &check).unwrap_err().code,
        "report_baseline_invalid"
    );
}

#[test]
fn benchmark_uses_a_time_window_as_its_baseline() {
    let project = project();
    let mut args = benchmark_args(vec![Dimension::Agent]);
    args.selection = selection(Filters {
        since: Some(T0),
        ..Filters::default()
    });
    args.baseline_before = Some(T0);
    args.max_latency_regression_pct = Some(50.0);
    let result = benchmark(project.path(), &args).unwrap();
    assert_eq!(result["baseline"]["source"], "window");
    let codex = result["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["key"]["agent"] == "codex")
        .unwrap();
    // The old Codex run took 10s; the recent median (nearest rank) is 20s.
    assert_eq!(codex["latency_regression_pct"], 100.0);
    assert_eq!(codex["verdict"], "fail");
    assert_eq!(result["check"]["enforced"], false);
    let claude = result["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["key"]["agent"] == "claude")
        .unwrap();
    assert_eq!(
        claude["reasons"].as_array().unwrap().last().unwrap()["code"],
        "new_group"
    );
}

#[test]
fn benchmark_fails_a_rise_from_a_zero_baseline_and_refuses_overlapping_windows() {
    let project = private_project();
    let root = project.path();
    let zero = tokens(0, 0, 0, Some(0), None);
    save(
        root,
        1,
        TASK_A,
        T0,
        &[claude("a", Outcome::Completed, Coverage::Complete, zero, 0)],
    );
    save(
        root,
        2,
        TASK_A,
        T0 + 100,
        &[claude(
            "a",
            Outcome::Completed,
            Coverage::Complete,
            tokens(10, 5, 0, Some(0), None),
            1_000,
        )],
    );
    let mut args = benchmark_args(vec![Dimension::Agent]);
    args.selection = selection(Filters {
        since: Some(T0 + 50),
        ..Filters::default()
    });
    args.baseline_before = Some(T0 + 50);
    args.max_token_regression_pct = Some(10.0);
    args.max_latency_regression_pct = Some(10.0);
    args.check = true;
    let result = benchmark(root, &args).unwrap();
    assert_eq!(result["check"]["passed"], false, "{result}");
    let group = &result["groups"][0];
    assert!(group["token_regression_pct"].is_null());
    let codes: Vec<&str> = group["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|reason| reason["code"].as_str())
        .collect();
    assert_eq!(codes[..2], ["token_regression", "latency_regression"]);
    // A baseline window that shares runs with the scored selection refuses.
    args.selection = Selection::default();
    args.baseline_before = None;
    args.baseline_since = Some(T0 + 50);
    assert_eq!(
        benchmark(root, &args).unwrap_err().code,
        "invalid_arguments"
    );
    args.limit = 0;
    args.baseline_since = None;
    args.baseline_before = Some(T0 + 50);
    args.selection = selection(Filters {
        since: Some(T0 + 50),
        ..Filters::default()
    });
    assert_eq!(
        benchmark(root, &args).unwrap_err().code,
        "invalid_arguments"
    );
}

#[test]
fn export_writes_every_execution_or_grouped_rows_without_private_fields() {
    let project = project();
    let root = project.path();
    let args = ExportArgs {
        selection: Selection::default(),
        group_by: Vec::new(),
        format: Format::Csv,
        output: None,
    };
    let csv = super::super::export::run(root, &args).unwrap();
    assert_eq!(csv["rows"], 5);
    let content = csv["content"].as_str().unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 6);
    assert!(lines[0].starts_with("report_id,task_id,execution_id,"));
    assert!(!content.contains("session"));
    let jsonl = super::super::export::run(
        root,
        &ExportArgs {
            format: Format::Jsonl,
            ..args.clone()
        },
    )
    .unwrap();
    let rows: Vec<Value> = jsonl["content"]
        .as_str()
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let unmeasured = rows
        .iter()
        .find(|row| row["coverage"] == "unknown")
        .unwrap();
    assert!(unmeasured["total_tokens"].is_null());
    let file = root.join("groups.md");
    let grouped = super::super::export::run(
        root,
        &ExportArgs {
            group_by: vec![Dimension::Agent],
            format: Format::Markdown,
            output: Some(file.clone()),
            ..args
        },
    )
    .unwrap();
    assert_eq!(grouped["rows"], 2);
    assert!(grouped.get("content").is_none());
    let markdown = std::fs::read_to_string(file).unwrap();
    assert!(markdown.starts_with("| agent | "));
    assert_eq!(markdown.lines().count(), 4);
}

#[test]
fn list_rebuilds_a_version_1_index_and_reports_enriched_rows() {
    let project = project();
    let root = project.path();
    let id = format!("{:016x}{:016x}", u64::MAX - (T0 + 100), 1);
    let path = index_path(root, &id);
    let mut index: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(index["version"], 2);
    // The version 1 row held only IDs and facets.
    index["version"] = json!(1);
    let row = index["row"].as_object_mut().unwrap();
    row.remove("wall_elapsed_ms");
    for execution in row["executions"].as_array_mut().unwrap() {
        let execution = execution.as_object_mut().unwrap();
        execution.retain(|name, _| name == "id" || name == "facets");
    }
    std::fs::write(&path, serde_json::to_vec(&index).unwrap()).unwrap();
    let listed = crate::features::reporting::list(
        root,
        &Filters {
            task: Some(TASK_A.into()),
            ..Filters::default()
        },
        &crate::features::pagination::Arguments::default(),
    )
    .unwrap();
    let item = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap()
        .clone();
    assert_eq!(item["wall_elapsed_ms"], 60_000);
    assert_eq!(
        (&item["coverage"], &item["model"], &item["skill"]),
        (
            &json!("complete"),
            &json!("claude-x"),
            &json!("code-review")
        )
    );
    assert_eq!(item["tokens"]["total"], 990 + 940);
    assert_eq!(item["execution_count"], 2);
    let rebuilt: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(rebuilt["version"], 2);
    let unmeasured = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["coverage"] == "unknown")
        .unwrap();
    assert!(unmeasured["tokens"].is_null());
}
