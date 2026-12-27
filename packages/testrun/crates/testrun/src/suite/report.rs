//! Suite reports: the JSON summary, JUnit XML, CTRF JSON, per-goal failure
//! evidence, GitHub annotations and the GitHub step summary.

use super::Entry;
use crate::error::{Error, Result};
use crate::program::config::CliProject;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// The evidence file with the text a failed check read.
pub(crate) const ACTUAL_FILE: &str = "actual.txt";
const RESULT_FILE: &str = "result.json";
const SCREEN_FILE: &str = "screen.txt";
const OUTPUT_FILE: &str = "output.txt";
const DIFF_FILE: &str = "diff.txt";
const TRANSCRIPT_FILE: &str = "transcript.txt";
/// Evidence files with one fixed name, which a later run replaces.
const EVIDENCE_FILES: &[&str] = &[
    ACTUAL_FILE,
    RESULT_FILE,
    SCREEN_FILE,
    OUTPUT_FILE,
    DIFF_FILE,
    TRANSCRIPT_FILE,
];
/// Where `result.json` lists the recordings and pictures saved beside it.
const MEDIA_KEY: &str = "media";

/// The suite summary every surface returns.
pub(crate) fn summary(
    project: &CliProject,
    entries: &[Entry],
    started_ms: u64,
    elapsed: Duration,
    fail_on_flaky: bool,
    shard: Option<(u32, u32)>,
) -> Value {
    let count = |outcome: &str| entries.iter().filter(|e| e.outcome == outcome).count();
    let failed = entries.iter().any(|e| e.fails(fail_on_flaky));
    let host_home = crate::snapshot::Redaction::host_home();
    let mut summary = json!({
        "state":if failed {"failed"} else {"passed"},
        "project":project.describe(),
        "counts":{
            "total":entries.len(),"passed":count("passed"),"failed":count("failed"),"skipped":count("skipped"),
            "flaky":count("flaky"),"quarantined":count("quarantined"),"known":count("known"),"fixed":count("fixed"),
            "review":count("review"),
        },
        "startedAtMs":started_ms,
        "durationMs":elapsed.as_millis() as u64,
        "goals":entries.iter().map(|entry| {
            let mut item = json!({
                "goal":entry.goal,"outcome":entry.outcome,"durationMs":entry.result.duration_ms,
                "attempts":entry.result.attempts,
            });
            if let Some(failure) = &entry.result.failure {
                item["failure"] = json!(failure);
            }
            if let Some(reason) = &entry.result.skip_reason {
                item["skipReason"] = json!(reason);
            }
            if let Some(root) = &entry.result.kept_root {
                item["keptRoot"] = json!(root);
            }
            if !entry.result.violations.is_empty() {
                item["violations"] = json!(entry.result.violations);
                host_home.apply_paths_to(&mut item["violations"]);
            }
            if !entry.result.reviews.is_empty() {
                item["reviews"] = json!(entry.result.reviews);
            }
            if entry.outcome == "fixed" {
                item["nextAction"] = json!("Remove this goal from the known-failures baseline");
            }
            item
        }).collect::<Vec<_>>(),
        "isolation":entries.iter().find_map(|e| e.result.isolation.clone()),
    });
    // Only a sharded run names its shard.
    if let Some((index, total)) = shard {
        summary["shard"] = json!(format!("{index}/{total}"));
    }
    summary
}

/// Writes JUnit, CTRF, the summary and the evidence of goals that failed,
/// need a review or took a screenshot under `dir`. Evidence an earlier run
/// left for these goals is replaced.
pub(crate) fn write(dir: &Path, entries: &[Entry], summary: &Value) -> Result<()> {
    let io = |error: std::io::Error| {
        Error::new(
            "REPORT_WRITE",
            format!("Cannot write the report in {}: {error}", dir.display()),
        )
    };
    std::fs::create_dir_all(dir).map_err(io)?;
    // Every folder is cleared before any is written: two goals can share one.
    for entry in entries {
        clear(&dir.join("evidence").join(slug(&entry.goal))).map_err(io)?;
    }
    std::fs::write(dir.join("junit.xml"), junit(entries, summary)).map_err(io)?;
    std::fs::write(
        dir.join("ctrf.json"),
        serde_json::to_vec_pretty(&ctrf(entries, summary)).unwrap_or_default(),
    )
    .map_err(io)?;
    std::fs::write(
        dir.join("summary.json"),
        serde_json::to_vec_pretty(summary).unwrap_or_default(),
    )
    .map_err(io)?;
    let host_home = crate::snapshot::Redaction::host_home();
    for entry in entries {
        let failure = entry.result.failure.as_ref();
        if failure.is_none() && entry.result.evidence.is_none() {
            continue;
        }
        let evidence = dir.join("evidence").join(slug(&entry.goal));
        std::fs::create_dir_all(&evidence).map_err(io)?;
        let media = entry.result.evidence.as_ref().map_or_else(Vec::new, media);
        let mut result = json!(entry.result);
        host_home.apply_paths_to(&mut result);
        // Tells a later run which recordings and pictures it can replace.
        result[MEDIA_KEY] = media.iter().map(|(name, _)| json!(name)).collect();
        std::fs::write(
            evidence.join(RESULT_FILE),
            serde_json::to_vec_pretty(&result).unwrap_or_default(),
        )
        .map_err(io)?;
        for (name, content) in [
            (SCREEN_FILE, failure.and_then(|f| f.screen.as_ref())),
            (OUTPUT_FILE, failure.and_then(|f| f.output.as_ref())),
            (DIFF_FILE, failure.and_then(|f| f.diff.as_ref())),
        ] {
            if let Some(content) = content {
                std::fs::write(evidence.join(name), content).map_err(io)?;
            }
        }
        if let Some(kept) = &entry.result.evidence {
            if let Some(actual) = &kept.actual {
                std::fs::write(evidence.join(ACTUAL_FILE), actual).map_err(io)?;
            }
            if !kept.transcript.is_empty() {
                std::fs::write(evidence.join(TRANSCRIPT_FILE), &kept.transcript).map_err(io)?;
            }
        }
        for (name, content) in media {
            std::fs::write(evidence.join(name), content).map_err(io)?;
        }
    }
    Ok(())
}

/// The recordings and pictures of a goal, with their file names.
fn media(evidence: &crate::goal::run::Evidence) -> Vec<(String, &[u8])> {
    let casts = evidence.casts.iter().enumerate();
    let casts =
        casts.map(|(index, cast)| (format!("terminal-{}.cast", index + 1), cast.as_bytes()));
    let pictures = evidence.screenshots.iter();
    let pictures = pictures.map(|shot| (format!("{}.png", shot.name), shot.png.as_slice()));
    let mut frames: Vec<_> = evidence
        .screenshots
        .iter()
        .filter_map(|shot| {
            shot.frame
                .as_deref()
                .map(|bytes| (format!("{}.frame.json", shot.name), bytes))
        })
        .collect();
    frames.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    casts.chain(pictures).chain(frames).collect()
}

/// Removes the evidence an earlier run wrote to `folder`, and the folder when
/// nothing else is in it. Files the run didn't write stay.
fn clear(folder: &Path) -> std::io::Result<()> {
    let files = match std::fs::read_dir(folder) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let earlier: Value = std::fs::read(folder.join(RESULT_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let media = earlier[MEDIA_KEY].as_array().cloned().unwrap_or_default();
    let mut empty = true;
    for file in files {
        let file = file?;
        let name = file.file_name();
        let name = name.to_string_lossy();
        let ours =
            EVIDENCE_FILES.contains(&name.as_ref()) || media.iter().any(|kept| *kept == *name);
        if ours && !file.file_type()?.is_dir() {
            std::fs::remove_file(file.path())?;
        } else {
            empty = false;
        }
    }
    if empty {
        std::fs::remove_dir(folder)?;
    }
    Ok(())
}

/// Points the summary at the evidence files `write` creates: the whole text a
/// failed check read, and the screenshot each review asks about. A goal that
/// stopped before taking it leaves the review without one.
pub(crate) fn link_evidence(summary: &mut Value, dir: &Path, entries: &[Entry]) {
    let goals = summary["goals"].as_array_mut().into_iter().flatten();
    for (item, entry) in goals.zip(entries) {
        let Some(kept) = &entry.result.evidence else {
            continue;
        };
        let evidence = dir.join("evidence").join(slug(&entry.goal));
        if kept.actual.is_some() {
            item["failure"]["actualPath"] = json!(evidence.join(ACTUAL_FILE));
        }
        for review in item["reviews"].as_array_mut().into_iter().flatten() {
            let Some(name) = review["screenshot"].as_str() else {
                continue;
            };
            let shot = kept
                .screenshots
                .iter()
                .find(|shot| shot.name.eq_ignore_ascii_case(name));
            if let Some(shot) = shot {
                review["screenshotPath"] = json!(evidence.join(format!("{}.png", shot.name)));
                if shot.frame.is_some() {
                    review["framePath"] = json!(evidence.join(format!("{}.frame.json", shot.name)));
                }
            }
        }
    }
}

fn slug(goal: &str) -> String {
    goal.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // XML 1.0 forbids most control characters.
            c if c.is_control() && !matches!(c, '\n' | '\t' | '\r') => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

fn failure_text(entry: &Entry) -> String {
    let Some(failure) = &entry.result.failure else {
        return String::new();
    };
    let mut text = format!("{}:{}: {}\n", entry.goal, failure.line, failure.message);
    if let Some(section) = &failure.section {
        text.push_str(&format!("section: {section}\n"));
    }
    if !failure.step.is_empty() {
        text.push_str(&format!("step: {}\n", failure.step));
    }
    for (label, value) in [
        ("actual", &failure.actual),
        ("diff", &failure.diff),
        ("screen", &failure.screen),
        ("output", &failure.output),
    ] {
        if let Some(value) = value {
            text.push_str(&format!("--- {label}\n{value}\n"));
        }
    }
    text
}

/// The questions a goal leaves for its reviewer.
fn questions(entry: &Entry) -> String {
    entry
        .result
        .reviews
        .iter()
        .map(|review| format!("{}:{}: {}\n", entry.goal, review.line, review.text))
        .collect()
}

/// JUnit XML, the format most CI systems read.
pub(crate) fn junit(entries: &[Entry], summary: &Value) -> String {
    let failures = entries
        .iter()
        .filter(|e| matches!(e.outcome, "failed" | "fixed"))
        .count();
    let skipped = entries
        .iter()
        .filter(|e| matches!(e.outcome, "skipped" | "quarantined" | "known" | "review"))
        .count();
    let seconds = |ms: u64| format!("{:.3}", ms as f64 / 1000.0);
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites name=\"testrun\" tests=\"{}\" failures=\"{failures}\" skipped=\"{skipped}\" time=\"{}\">\n  <testsuite name=\"goals\" tests=\"{}\" failures=\"{failures}\" skipped=\"{skipped}\" time=\"{}\">\n",
        entries.len(),
        seconds(summary["durationMs"].as_u64().unwrap_or(0)),
        entries.len(),
        seconds(summary["durationMs"].as_u64().unwrap_or(0)),
    );
    for entry in entries {
        let (class, name) = entry
            .goal
            .rsplit_once('/')
            .unwrap_or(("goals", &entry.goal));
        xml.push_str(&format!(
            "    <testcase classname=\"{}\" name=\"{}\" file=\"{}\" time=\"{}\"",
            escape(class),
            escape(name),
            escape(&entry.goal),
            seconds(entry.result.duration_ms)
        ));
        let body = match entry.outcome {
            "failed" | "fixed" => {
                let message = entry.result.failure.as_ref().map_or_else(
                    || "The goal passed but the baseline expects it to fail".to_owned(),
                    |f| f.message.clone(),
                );
                format!(
                    "      <failure message=\"{}\">{}</failure>\n",
                    escape(&message),
                    escape(&failure_text(entry))
                )
            }
            "skipped" => format!(
                "      <skipped message=\"{}\"/>\n",
                escape(entry.result.skip_reason.as_deref().unwrap_or("skipped"))
            ),
            "quarantined" | "known" => format!(
                "      <skipped message=\"{} failure\"/>\n      <system-out>{}</system-out>\n",
                entry.outcome,
                escape(&failure_text(entry))
            ),
            // JUnit has no outcome for a goal nobody has judged yet.
            "review" => format!(
                "      <skipped message=\"needs review\"/>\n      <system-out>{}</system-out>\n",
                escape(&questions(entry))
            ),
            "flaky" => format!(
                "      <system-out>Passed after {} attempts</system-out>\n",
                entry.result.attempts
            ),
            _ => String::new(),
        };
        if body.is_empty() {
            xml.push_str("/>\n");
        } else {
            xml.push_str(">\n");
            xml.push_str(&body);
            xml.push_str("    </testcase>\n");
        }
    }
    xml.push_str("  </testsuite>\n</testsuites>\n");
    xml
}

/// Common Test Report Format JSON.
pub(crate) fn ctrf(entries: &[Entry], summary: &Value) -> Value {
    let status = |outcome: &str| match outcome {
        "passed" | "flaky" => "passed",
        "failed" | "fixed" => "failed",
        "skipped" => "skipped",
        _ => "other",
    };
    let count = |wanted: &str| {
        entries
            .iter()
            .filter(|e| status(e.outcome) == wanted)
            .count()
    };
    let start = summary["startedAtMs"].as_u64().unwrap_or(0);
    json!({
        "reportFormat":"CTRF","specVersion":"0.0.0",
        "results":{
            "tool":{"name":"testrun","version":env!("CARGO_PKG_VERSION")},
            "summary":{
                "tests":entries.len(),"passed":count("passed"),"failed":count("failed"),"skipped":count("skipped"),
                "pending":0,"other":count("other"),"start":start,"stop":start + summary["durationMs"].as_u64().unwrap_or(0),
            },
            "tests":entries.iter().map(|entry| {
                let failure = entry.result.failure.as_ref();
                let review = (entry.outcome == "review").then(|| questions(entry));
                json!({
                    "name":entry.goal,"status":status(entry.outcome),"rawStatus":entry.outcome,
                    "duration":entry.result.duration_ms,"filePath":entry.goal,
                    "line":failure.map(|f| f.line),"message":failure.map(|f| f.message.clone()).or(review),
                    "trace":failure.map(|_| failure_text(entry)),
                    "flaky":entry.outcome == "flaky","retries":entry.result.attempts.saturating_sub(1),
                    "tags":entry.result.tags,
                })
            }).collect::<Vec<_>>(),
        },
    })
}

/// GitHub workflow commands that annotate failing goal lines, with paths
/// relative to `$GITHUB_WORKSPACE` when it is set.
pub(crate) fn github_annotations(summary: &Value) -> Vec<String> {
    let workspace = std::env::var_os("GITHUB_WORKSPACE").filter(|value| !value.is_empty());
    annotations(summary, workspace.as_deref().map(Path::new))
}

/// A goal path as GitHub resolves annotation files: relative to the
/// repository checkout (`workspace`), not the project root. Goal paths are
/// relative to the project's `applicationRoot`, which can be a subdirectory of
/// the repository; without this, `file=` names a path GitHub cannot find.
/// Paths outside the workspace, or without one, are left as reported.
fn workspace_path(goal: &str, root: Option<&str>, workspace: Option<&Path>) -> String {
    let (Some(root), Some(workspace)) = (root, workspace) else {
        return goal.to_owned();
    };
    match Path::new(root).join(goal).strip_prefix(workspace) {
        Ok(relative) if !relative.as_os_str().is_empty() => {
            relative.to_string_lossy().replace('\\', "/")
        }
        _ => goal.to_owned(),
    }
}

fn annotations(summary: &Value, workspace: Option<&Path>) -> Vec<String> {
    let root = summary["project"]["applicationRoot"].as_str();
    let escape = |text: &str| {
        text.replace('%', "%25")
            .replace('\r', "%0D")
            .replace('\n', "%0A")
    };
    let property = |text: &str| escape(text).replace(':', "%3A").replace(',', "%2C");
    summary["goals"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|goal| {
            let level = match goal["outcome"].as_str()? {
                "failed" | "fixed" => "error",
                "flaky" | "quarantined" => "warning",
                _ => return None,
            };
            let file = goal["goal"].as_str()?;
            let line = goal["failure"]["line"].as_u64().filter(|l| *l > 0);
            let message = goal["failure"]["message"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| goal["nextAction"].as_str().map(str::to_owned))
                .unwrap_or_else(|| {
                    format!("{} goal", goal["outcome"].as_str().unwrap_or_default())
                });
            let line = line.map(|l| format!(",line={l}")).unwrap_or_default();
            let file = workspace_path(file, root, workspace);
            Some(format!(
                "::{level} file={}{line},title=testrun::{}",
                property(&file),
                escape(&message)
            ))
        })
        .collect()
}

/// Markdown for `$GITHUB_STEP_SUMMARY`.
pub(crate) fn step_summary(summary: &Value) -> String {
    let counts = &summary["counts"];
    let mut text = format!(
        "### Testrun goals: {}\n\n| Total | Passed | Failed | Flaky | Skipped | Quarantined | Known | Fixed | Needs review |\n|---|---|---|---|---|---|---|---|---|\n| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
        summary["state"].as_str().unwrap_or_default(),
        counts["total"],
        counts["passed"],
        counts["failed"],
        counts["flaky"],
        counts["skipped"],
        counts["quarantined"],
        counts["known"],
        counts["fixed"],
        counts["review"],
    );
    let cell = |text: &str| text.replace('|', "\\|").replace('\n', " ");
    let goals = || summary["goals"].as_array().into_iter().flatten();
    let failing: Vec<&Value> = goals()
        .filter(|g| matches!(g["outcome"].as_str(), Some("failed" | "fixed" | "flaky")))
        .collect();
    if !failing.is_empty() {
        text.push_str("\n| Goal | Outcome | Line | Message |\n|---|---|---|---|\n");
        for goal in failing {
            text.push_str(&format!(
                "| `{}` | {} | {} | {} |\n",
                goal["goal"].as_str().unwrap_or_default(),
                goal["outcome"].as_str().unwrap_or_default(),
                goal["failure"]["line"]
                    .as_u64()
                    .map(|l| l.to_string())
                    .unwrap_or_default(),
                cell(goal["failure"]["message"].as_str().unwrap_or_default()),
            ));
        }
    }
    let judged: Vec<&Value> = goals().filter(|g| g["outcome"] == "review").collect();
    if !judged.is_empty() {
        text.push_str("\n| Goal | Line | Needs review |\n|---|---|---|\n");
        for goal in judged {
            for review in goal["reviews"].as_array().into_iter().flatten() {
                text.push_str(&format!(
                    "| `{}` | {} | {} |\n",
                    goal["goal"].as_str().unwrap_or_default(),
                    review["line"],
                    cell(review["text"].as_str().unwrap_or_default()),
                ));
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal::run::{Failure, GoalResult, Status};
    use std::path::PathBuf;

    fn entry(goal: &str, outcome: &'static str, failure: Option<Failure>) -> Entry {
        let status = if failure.is_some() {
            Status::Failed
        } else {
            Status::Passed
        };
        let mut result = GoalResult::new(Path::new(goal), status, failure);
        result.duration_ms = 1500;
        Entry {
            goal: goal.into(),
            outcome,
            result,
        }
    }

    #[test]
    fn writes_junit_ctrf_and_annotations() {
        let failure = Failure {
            line: 3,
            step: "exit 0".into(),
            message: "Expected exit code 0, got exit code 2 <&>".into(),
            ..Failure::default()
        };
        let entries = vec![
            entry("goals/init.md", "failed", Some(failure)),
            entry("goals/help.md", "passed", None),
        ];
        let project = CliProject::unconfigured(PathBuf::from("/acme"));
        let summary = summary(&project, &entries, 0, Duration::from_secs(2), false, None);
        assert_eq!(summary["state"], "failed");
        assert!(summary.get("shard").is_none(), "{summary}");
        let xml = junit(&entries, &summary);
        assert!(xml.contains("failures=\"1\""));
        assert!(xml.contains("&lt;&amp;&gt;"));
        assert!(xml.contains(
            "<testcase classname=\"goals\" name=\"help.md\" file=\"goals/help.md\" time=\"1.500\"/>"
        ));
        let report = ctrf(&entries, &summary);
        assert_eq!(report["results"]["summary"]["failed"], 1);
        let annotations = annotations(&summary, None);
        assert_eq!(annotations.len(), 1);
        assert!(
            annotations[0].starts_with("::error file=goals/init.md,line=3,title=testrun::Expected")
        );
        assert!(step_summary(&summary).contains("| `goals/init.md` | failed | 3 |"));
    }

    /// Every outcome has a step-summary column, so the columns add up to
    /// the total.
    #[test]
    fn step_summary_columns_add_up_to_the_total() {
        let outcomes = [
            "passed",
            "failed",
            "flaky",
            "skipped",
            "quarantined",
            "known",
            "fixed",
            "review",
        ];
        let entries: Vec<Entry> = outcomes
            .into_iter()
            .map(|outcome| entry(&format!("goals/{outcome}.md"), outcome, None))
            .collect();
        let project = CliProject::unconfigured(PathBuf::from("/acme"));
        let summary = summary(&project, &entries, 0, Duration::from_secs(1), false, None);
        let text = step_summary(&summary);
        let mut lines = text.lines().skip(2);
        let header: Vec<&str> = lines.next().unwrap().split('|').map(str::trim).collect();
        let values: Vec<u64> = lines
            .nth(1)
            .unwrap()
            .split('|')
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .map(|cell| cell.parse().unwrap())
            .collect();
        assert!(header.contains(&"Fixed"), "{text}");
        assert_eq!(values[0], outcomes.len() as u64, "{text}");
        assert_eq!(values[1..].iter().sum::<u64>(), values[0], "{text}");
    }

    #[test]
    fn annotations_resolve_goal_paths_from_the_repository_checkout() {
        let failure = Failure {
            line: 3,
            message: "Expected exit code 0".into(),
            ..Failure::default()
        };
        let entries = vec![entry("goals/init.md", "failed", Some(failure))];
        let project = CliProject::unconfigured(PathBuf::from("/work/acme/apps/cli"));
        let summary = summary(&project, &entries, 0, Duration::from_secs(1), false, None);
        let file = |workspace: Option<&str>| {
            let line = annotations(&summary, workspace.map(Path::new)).remove(0);
            line.split_once(',')
                .unwrap()
                .0
                .trim_start_matches("::error file=")
                .to_owned()
        };
        assert_eq!(file(Some("/work/acme")), "apps/cli/goals/init.md");
        assert_eq!(file(Some("/work/acme/apps/cli")), "goals/init.md");
        assert_eq!(file(Some("/elsewhere")), "goals/init.md");
        assert_eq!(file(None), "goals/init.md");
    }

    #[test]
    fn screenshots_are_evidence_files() {
        let mut passed = entry("goals/page.md", "passed", None);
        let mut kept = crate::goal::run::Evidence::default();
        kept.screenshots
            .push(crate::goal::run::browser::Screenshot {
                name: "saved".into(),
                frame: Some(b"{}".to_vec()),
                png: b"png".to_vec(),
            });
        passed.result.evidence = Some(kept);
        let review = |screenshot: &str| crate::goal::syntax::Review {
            line: 4,
            section: None,
            text: "Does the page look right?".into(),
            screenshot: Some(screenshot.into()),
        };
        passed.result.reviews = vec![review("Saved"), review("never-taken")];
        let dir = tempfile::tempdir().unwrap();
        let entries = [passed];
        let mut summary = json!({"goals":[{"reviews":entries[0].result.reviews}]});
        link_evidence(&mut summary, dir.path(), &entries);
        write(dir.path(), &entries, &summary).unwrap();
        let file = dir.path().join("evidence/goals_page.md/saved.png");
        assert_eq!(std::fs::read(&file).unwrap(), b"png");
        let frame = file.with_extension("frame.json");
        assert_eq!(summary["goals"][0]["reviews"][0]["framePath"], json!(frame));
        assert_eq!(std::fs::read(frame).unwrap(), b"{}");
        // The question points at the picture it is about, by the step's name.
        assert_eq!(
            summary["goals"][0]["reviews"][0]["screenshotPath"],
            json!(file)
        );
        assert!(
            summary["goals"][0]["reviews"][1]
                .get("screenshotPath")
                .is_none()
        );
    }

    /// A reused report directory holds only the latest evidence of the goals
    /// that ran, and keeps files Testrun didn't write.
    #[test]
    fn a_reused_report_replaces_earlier_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let folder = |goal: &str| dir.path().join("evidence").join(slug(goal));
        let failed = |goal: &str| {
            let failure = Failure {
                output: Some("earlier".into()),
                screen: Some("earlier".into()),
                ..Failure::default()
            };
            let mut entry = entry(goal, "failed", Some(failure));
            entry.result.evidence = Some(crate::goal::run::Evidence {
                transcript: "earlier".into(),
                actual: Some("earlier".into()),
                casts: vec!["{}".into()],
                screenshots: vec![crate::goal::run::browser::Screenshot {
                    name: "failure".into(),
                    frame: None,
                    png: b"png".to_vec(),
                }],
                ..Default::default()
            });
            entry
        };
        let run = |entries: &[Entry]| write(dir.path(), entries, &json!({})).unwrap();
        run(&[
            failed("goals/a.md"),
            failed("goals/b.md"),
            failed("goals/other.md"),
            failed("goals/noted.md"),
        ]);
        for name in ["comparison.png", "notes.txt", "terminal-manual.cast"] {
            std::fs::write(folder("goals/noted.md").join(name), "mine").unwrap();
        }

        let mut review = entry("goals/a.md", "review", None);
        review.result.evidence = Some(crate::goal::run::Evidence {
            transcript: "latest".into(),
            ..Default::default()
        });
        run(&[
            review,
            entry("goals/b.md", "passed", None),
            entry("goals/noted.md", "passed", None),
        ]);
        let files = |goal: &str| {
            let mut names: Vec<String> = std::fs::read_dir(folder(goal))
                .unwrap()
                .map(|file| file.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        assert_eq!(files("goals/a.md"), ["result.json", "transcript.txt"]);
        let transcript = folder("goals/a.md").join("transcript.txt");
        assert_eq!(std::fs::read_to_string(transcript).unwrap(), "latest");
        assert!(!folder("goals/b.md").exists());
        assert_eq!(
            files("goals/noted.md"),
            ["comparison.png", "notes.txt", "terminal-manual.cast"]
        );
        // A goal this run left out keeps its evidence.
        assert_eq!(files("goals/other.md").len(), 7);
    }

    #[test]
    fn evidence_and_findings_never_show_the_host_home() {
        let home = dirs::home_dir().unwrap();
        let failure = Failure {
            line: 2,
            message: "Violations".into(),
            ..Failure::default()
        };
        let mut failed = entry("goals/leak.md", "failed", Some(failure));
        failed.result.path = home.join("acme/goals/leak.md");
        failed.result.violations.push(crate::isolation::Violation {
            operation: "write".into(),
            target: home.join(".acmerc").to_string_lossy().into_owned(),
            detail: "file-write-create".into(),
            process: None,
        });
        let entries = vec![failed];
        let project = CliProject::unconfigured(PathBuf::from("/acme"));
        let summary = summary(
            &project,
            &entries,
            0,
            Duration::from_secs(1),
            false,
            Some((2, 4)),
        );
        assert_eq!(summary["shard"], "2/4");
        assert_eq!(
            summary["goals"][0]["violations"][0]["target"],
            "[HOST_HOME]/.acmerc"
        );
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), &entries, &summary).unwrap();
        let result =
            std::fs::read_to_string(dir.path().join("evidence/goals_leak.md/result.json")).unwrap();
        assert!(
            !result.contains(home.to_string_lossy().as_ref()),
            "{result}"
        );
        assert!(result.contains("[HOST_HOME]/.acmerc"), "{result}");
    }
}
