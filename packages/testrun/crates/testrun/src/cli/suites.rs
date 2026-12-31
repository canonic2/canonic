//! `testrun suite run` and `testrun snapshot accept`.
//!
//! Suites run in this process, like their MCP tool. Under GitHub Actions
//! the run also prints workflow annotations for failing goal lines and
//! appends a summary table to `$GITHUB_STEP_SUMMARY`.

use super::arguments::{GoalLocation, SnapshotCommand, SuiteCommand};
use super::presentation::print_result;
use crate::error::{Error, Result};
use std::io::Write as _;

fn request(location: &GoalLocation) -> Result<crate::suite::Request> {
    let root = std::path::absolute(&location.root).map_err(|error| {
        Error::invalid(format!(
            "Cannot resolve {}: {error}",
            location.root.display()
        ))
    })?;
    Ok(crate::suite::Request {
        root,
        config: location.config.clone(),
        project: location.project.clone(),
        goals: location.goals.clone(),
        keep_failed: true,
        ..crate::suite::Request::default()
    })
}

pub(super) async fn run(command: SuiteCommand, machine: bool) -> Result<()> {
    let SuiteCommand::Run {
        location,
        args,
        tags,
        filter,
        shard,
        jobs,
        retries,
        update_snapshots,
        report_dir,
        no_keep_failed,
    } = command;
    let mut suite = request(&location)?;
    suite.args = args.into_iter().collect();
    suite.tags = tags;
    suite.filter = filter;
    suite.shard = shard
        .as_deref()
        .map(crate::suite::parse_shard)
        .transpose()?;
    suite.jobs = jobs;
    suite.retries = retries;
    suite.update_snapshots = update_snapshots;
    suite.report_dir = report_dir;
    suite.keep_failed = !no_keep_failed;
    let report = crate::suite::run(suite).await?;
    if std::env::var_os("GITHUB_ACTIONS").is_some_and(|v| v == "true") {
        github(&report);
    }
    let failed = report["state"] == "failed";
    print_result(report, machine, "Suite")?;
    if failed {
        return Err(Error::new(
            "SUITE_FAILED",
            "At least one goal failed; see the goals above",
        )
        .details(serde_json::json!({"reported":true})));
    }
    Ok(())
}

/// Workflow annotations on stderr and the step summary, best effort.
fn github(report: &serde_json::Value) {
    let mut stderr = std::io::stderr().lock();
    for line in crate::suite::report::github_annotations(report) {
        let _ = writeln!(stderr, "{line}");
    }
    if let Some(path) = std::env::var_os("GITHUB_STEP_SUMMARY")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
    {
        let _ = file.write_all(crate::suite::report::step_summary(report).as_bytes());
    }
}

pub(super) async fn snapshot(command: SnapshotCommand, machine: bool) -> Result<()> {
    match command {
        SnapshotCommand::Accept { location, names } => {
            let accepted = crate::suite::accept(&request(&location)?, &names)?;
            print_result(accepted, machine, "Accepted snapshots")
        }
        SnapshotCommand::Render { recording, at_ms } => {
            let frame = crate::program::capture::replay::read(&recording, at_ms)?;
            print_result(
                frame.save_in(crate::managed::data_root()?).await?,
                machine,
                "Replayed terminal",
            )
        }
    }
}
