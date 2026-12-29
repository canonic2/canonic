//! Suites: discover goal files, run them in parallel isolated runs, retry
//! and classify flaky goals, honor quarantine tags and a known-failures
//! baseline, and write JUnit, CTRF and evidence for CI.

pub(crate) mod report;

use crate::error::{Error, Result};
use crate::goal::run::{GoalResult, Options, Status};
use crate::program::config::{self, CliProject};
use serde_json::{Value, json};
use sha2::Digest;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The tag whose goals run but cannot fail the suite.
pub(crate) const QUARANTINE: &str = "quarantine";

/// What to run.
#[derive(Clone, Debug, Default)]
pub(crate) struct Request {
    pub(crate) root: PathBuf,
    pub(crate) config: Option<PathBuf>,
    pub(crate) project: Option<String>,
    pub(crate) goals: Vec<String>,
    /// Argument values that win over those in testrun.yml.
    pub(crate) args: BTreeMap<String, String>,
    pub(crate) tags: Vec<String>,
    pub(crate) filter: Option<String>,
    pub(crate) shard: Option<(u32, u32)>,
    pub(crate) jobs: Option<u32>,
    pub(crate) retries: Option<u32>,
    pub(crate) update_snapshots: bool,
    pub(crate) report_dir: Option<PathBuf>,
    pub(crate) keep_failed: bool,
}

impl Request {
    /// Reads MCP `suite_run` or `snapshot_accept` arguments.
    pub(crate) fn from_args(args: &Value) -> Result<Self> {
        let root = args["root"]
            .as_str()
            .map(PathBuf::from)
            .ok_or_else(|| Error::invalid("Give root, the absolute project directory"))?;
        if !root.is_absolute() {
            return Err(Error::invalid("root must be an absolute path"));
        }
        let strings = |field: &str| -> Vec<String> {
            args[field]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        };
        Ok(Self {
            root,
            config: args["config"].as_str().map(PathBuf::from),
            project: args["project"].as_str().map(str::to_owned),
            goals: strings("goals"),
            args: args["args"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                .collect(),
            tags: strings("tags"),
            filter: args["filter"].as_str().map(str::to_owned),
            shard: args["shard"].as_str().map(parse_shard).transpose()?,
            jobs: args["jobs"].as_u64().map(|j| j as u32),
            retries: args["retries"].as_u64().map(|r| r as u32),
            update_snapshots: args["updateSnapshots"].as_bool().unwrap_or(false),
            report_dir: args["reportDir"].as_str().map(PathBuf::from),
            keep_failed: args["keepFailed"].as_bool().unwrap_or(true),
        })
    }
}

/// Parses `INDEX/TOTAL`.
pub(crate) fn parse_shard(value: &str) -> Result<(u32, u32)> {
    let parsed = value
        .split_once('/')
        .and_then(|(i, n)| Some((i.parse::<u32>().ok()?, n.parse::<u32>().ok()?)));
    match parsed {
        Some((index, total)) if total >= 1 && (1..=total).contains(&index) => Ok((index, total)),
        _ => Err(Error::invalid(format!(
            "Shard `{value}` must be INDEX/TOTAL with 1 <= INDEX <= TOTAL"
        ))),
    }
}

/// Whether `relative` belongs to shard `index` of `total`. Hashing the path
/// keeps assignment stable as goals are added.
fn in_shard(relative: &str, (index, total): (u32, u32)) -> bool {
    let digest = sha2::Sha256::digest(relative.as_bytes());
    let value = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    value % total == index - 1
}

fn relative(project: &CliProject, path: &Path) -> String {
    path.strip_prefix(&project.root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// `path` spelled beneath the project root, however it was given: absolute,
/// through another spelling of the root (macOS's `/tmp` for
/// `/private/tmp`) or with `..` components. Only the part naming the root
/// is resolved: the nearest ancestor that is the root, so the rest keeps
/// the name the goal was found under, even through a symlinked directory
/// inside the root (canonicalizing the whole path would rename it, and its
/// baseline entry would stop matching). A path outside the root is
/// returned unchanged.
fn under_root(project: &CliProject, path: PathBuf) -> PathBuf {
    let Ok(root) = project.root.canonicalize() else {
        return path;
    };
    let inside = path
        .ancestors()
        .skip(1)
        .find(|ancestor| ancestor.canonicalize().is_ok_and(|a| a == root))
        .and_then(|ancestor| path.strip_prefix(ancestor).ok())
        .map(|relative| project.root.join(relative));
    inside.unwrap_or(path)
}

/// Every goal file at a request's locations, spelled beneath the project
/// root so baseline entries, shards and reports see one name.
fn find(project: &CliProject, request: &Request) -> Result<Vec<PathBuf>> {
    let paths = if request.goals.is_empty() {
        project.goal_paths()
    } else {
        request.goals.clone()
    };
    let mut goals: Vec<PathBuf> = crate::goal::discover(&project.root, &paths)?
        .into_iter()
        .map(|path| under_root(project, path))
        .collect();
    // The same goal given twice, in two spellings, runs once.
    goals.sort();
    goals.dedup();
    Ok(goals)
}

/// Refuses a requested argument none of `goals` declares, which is most
/// likely a typo that would leave a default in place. A goal that cannot say
/// what it declares may declare it: the suite runs and that goal fails with
/// the real problem.
fn require_declared(goals: &[PathBuf], args: &BTreeMap<String, String>) -> Result<()> {
    if args.is_empty() {
        return Ok(());
    }
    let mut declared = BTreeSet::new();
    for path in goals {
        match crate::goal::declared_arguments(path) {
            Some(names) => declared.extend(names),
            None => return Ok(()),
        }
    }
    match args.keys().find(|name| !declared.contains(*name)) {
        Some(name) => Err(Error::invalid(format!(
            "No goal declares the argument `{name}`; add it to `args` in a goal's front matter or check its spelling"
        ))),
        None => Ok(()),
    }
}

/// The goals a request's filter, shard and tags keep.
fn narrow(project: &CliProject, request: &Request, mut goals: Vec<PathBuf>) -> Vec<PathBuf> {
    if let Some(filter) = &request.filter {
        goals.retain(|path| relative(project, path).contains(filter.as_str()));
    }
    if let Some(shard) = request.shard {
        goals.retain(|path| in_shard(&relative(project, path), shard));
    }
    if !request.tags.is_empty() {
        goals.retain(|path| {
            // A goal whose tags cannot be read runs, and fails saying why.
            crate::goal::tags(path)
                .is_none_or(|tags| tags.iter().any(|tag| request.tags.contains(tag)))
        });
    }
    goals
}

/// Goals the baseline expects to fail, by relative path.
fn baseline(project: &CliProject) -> Result<BTreeSet<String>> {
    let Some(file) = &project.config.suite.baseline else {
        return Ok(BTreeSet::new());
    };
    let path = project.root.join(file);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => {
            return Err(Error::new(
                "BASELINE_READ",
                format!("Cannot read {}: {error}", path.display()),
            ));
        }
    };
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect())
}

/// One goal's suite outcome.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Entry {
    pub(crate) goal: String,
    /// passed, review, failed, skipped, flaky, quarantined, known or fixed.
    pub(crate) outcome: &'static str,
    pub(crate) result: GoalResult,
}

impl Entry {
    /// Whether this entry fails the suite.
    pub(crate) fn fails(&self, fail_on_flaky: bool) -> bool {
        matches!(self.outcome, "failed" | "fixed") || (fail_on_flaky && self.outcome == "flaky")
    }
}

fn classify(
    result: &GoalResult,
    first_failed: bool,
    quarantined: bool,
    known: bool,
) -> &'static str {
    match result.status {
        Status::Skipped => "skipped",
        Status::Failed if quarantined => "quarantined",
        Status::Failed if known => "known",
        Status::Failed => "failed",
        // A goal the baseline expects to fail now passes: update the baseline.
        Status::Passed if known => "fixed",
        Status::Passed if first_failed => "flaky",
        // Its steps passed, and someone still has to answer its questions.
        Status::Passed if !result.reviews.is_empty() => "review",
        Status::Passed => "passed",
    }
}

/// What every goal of a suite runs with. Requested arguments win over the
/// project's.
fn goal_options(project: &CliProject, request: &Request) -> Options {
    let mut arguments = project.goals.args.clone();
    arguments.extend(request.args.clone());
    Options {
        signing_root: request.root.clone(),
        signing_config: request.config.clone(),
        update_snapshots: request.update_snapshots,
        keep_failed: request.keep_failed,
        binaries: crate::program::binary::Binaries::default(),
        timeout: project
            .config
            .suite
            .timeout_ms
            .map_or(crate::goal::run::GOAL_TIMEOUT, Duration::from_millis),
        build: true,
        services: crate::fixture::service::Pool::default(),
        inputs: Arc::new(crate::goal::arguments::Inputs::from_environment(arguments)),
    }
}

/// Runs a suite and returns its report.
pub(crate) async fn run(request: Request) -> Result<Value> {
    let started = Instant::now();
    let started_ms = now_ms();
    let project = config::load(
        &request.root,
        request.config.as_deref(),
        request.project.as_deref(),
        config::SUITES,
    )?;
    if request.update_snapshots && crate::snapshot::under_ci() {
        return Err(Error::new(
            "SNAPSHOT_UPDATE_REFUSED",
            "Snapshots never update under CI; accept them locally",
        ));
    }
    let goals = find(&project, &request)?;
    require_declared(&goals, &request.args)?;
    let goals = narrow(&project, &request, goals);
    let known = baseline(&project)?;
    let suite = project.config.suite.clone();
    let jobs = request
        .jobs
        .or(suite.jobs)
        .unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(4, |n| n.get().min(8) as u32)
        })
        .max(1);
    let retries = request.retries.or(suite.retries).unwrap_or(0);
    let options = goal_options(&project, &request);
    let project = Arc::new(project);
    let semaphore = Arc::new(tokio::sync::Semaphore::new(jobs as usize));
    let mut tasks = tokio::task::JoinSet::new();
    let mut indexes = HashMap::new();
    for (index, path) in goals.iter().enumerate() {
        let (project, options, semaphore, path) = (
            project.clone(),
            options.clone(),
            semaphore.clone(),
            path.clone(),
        );
        let task = tasks.spawn(async move {
            let _permit = semaphore.acquire_owned().await;
            let mut attempts = 0;
            let mut first_failed = false;
            loop {
                attempts += 1;
                let mut result = crate::goal::run::run(&project, &path, &options).await;
                result.attempts = attempts;
                // A new or changed snapshot fails the same way every time.
                let deterministic = result.failure.as_ref().is_some_and(|f| f.pending.is_some());
                if result.status != Status::Failed || attempts > retries || deterministic {
                    return (index, result, first_failed);
                }
                first_failed = true;
            }
        });
        indexes.insert(task.id(), index);
    }
    let mut results = gather(tasks, &indexes, &goals).await;
    // The pool's last holder: shared services stop once every goal ended.
    drop(options);
    results.sort_by_key(|(index, ..)| *index);
    let entries: Vec<Entry> = results
        .into_iter()
        .map(|(_, result, first_failed)| {
            let goal = relative(&project, &result.path);
            let quarantined = result.tags.iter().any(|t| t == QUARANTINE);
            let outcome = classify(&result, first_failed, quarantined, known.contains(&goal));
            Entry {
                goal,
                outcome,
                result,
            }
        })
        .collect();
    let mut report = report::summary(
        &project,
        &entries,
        started_ms,
        started.elapsed(),
        suite.fail_on_flaky,
        request.shard,
    );
    if let Some(dir) = &request.report_dir {
        let dir = if dir.is_absolute() {
            dir.clone()
        } else {
            project.root.join(dir)
        };
        report::link_evidence(&mut report, &dir, &entries);
        report::write(&dir, &entries, &report)?;
    }
    Ok(report)
}

type Joined = (usize, GoalResult, bool);

/// Collects every goal task. A task that panicked or was cancelled becomes
/// a failed goal: dropping it would shrink the report, and a suite missing
/// a failed goal could report `passed`.
async fn gather(
    mut tasks: tokio::task::JoinSet<Joined>,
    indexes: &HashMap<tokio::task::Id, usize>,
    goals: &[PathBuf],
) -> Vec<Joined> {
    let mut results = Vec::with_capacity(goals.len());
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok(item) => results.push(item),
            Err(error) => {
                let Some(&index) = indexes.get(&error.id()) else {
                    continue;
                };
                let reason = if error.is_panic() {
                    let payload = error.into_panic();
                    let text = payload
                        .downcast_ref::<&str>()
                        .map(|s| (*s).to_owned())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_default();
                    format!("Testrun stopped this goal unexpectedly (internal error: {text})")
                } else {
                    "The goal was cancelled before it finished".to_owned()
                };
                results.push((index, stopped(&goals[index], reason), false));
            }
        }
    }
    results
}

/// The result of a goal whose run ended without producing one.
fn stopped(path: &Path, message: String) -> GoalResult {
    let failure = crate::goal::run::Failure {
        message,
        ..Default::default()
    };
    let mut result = GoalResult::new(path, Status::Failed, Some(failure));
    result.tags = crate::goal::tags(path).unwrap_or_default();
    result
}

/// Whether a public tool belongs to suites.
pub(crate) fn handles(name: &str) -> bool {
    matches!(name, "suite_run" | "snapshot_accept")
}

/// Runs `suite_run` or `snapshot_accept` in this process; goals run on the
/// runtime's workers.
pub(crate) async fn call(name: &str, args: &Value) -> Result<Value> {
    let request = Request::from_args(args)?;
    if name == "snapshot_accept" {
        let names: Vec<String> = args["names"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str().map(str::to_owned))
            .collect();
        return accept(&request, &names);
    }
    tokio::spawn(run(request))
        .await
        .unwrap_or_else(|_| Err(Error::new("INTERNAL", "The suite stopped unexpectedly")))
}

/// Accepts pending snapshots of the selected goals.
pub(crate) fn accept(request: &Request, names: &[String]) -> Result<Value> {
    let project = config::load(
        &request.root,
        request.config.as_deref(),
        request.project.as_deref(),
        config::SUITES,
    )?;
    let goals = narrow(&project, request, find(&project, request)?);
    let accepted = crate::snapshot::accept(&goals, names)?;
    Ok(json!({
        "accepted":accepted.iter().map(|p| relative(&project, p)).collect::<Vec<_>>(),
        "count":accepted.len(),
    }))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs real goals end to end: commands, inline files, a missing exit
    /// check, a new snapshot and its acceptance, a terminal prompt and, where
    /// the write guard exists, a reported outside write.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[expect(
        clippy::too_many_lines,
        reason = "one end-to-end suite run whose report every assertion reads; splitting would rerun the suite"
    )]
    async fn runs_goals_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let goals = root.join("goals");
        std::fs::create_dir_all(&goals).unwrap();
        let write = |name: &str, steps: &str| {
            std::fs::write(goals.join(name), crate::goal::document(steps)).unwrap();
        };
        write(
            "pass.md",
            "env ACME=world\nrun /bin/sh -c 'echo hello $ACME; mkdir out; echo data > out/a.txt'\nstdout matches '^hello world$'\nfile out/a.txt == want.txt\n! stderr contains error\nviolations none\n```\n\n```text file=want.txt\ndata\n",
        );
        write(
            "fail.md",
            "run /bin/sh -c 'echo bad >&2; touch made.txt; exit 3'\n",
        );
        write(
            "term-fail.md",
            "terminal /bin/sh -c 'echo Hello; sleep 5'\nwait text Nope within 300ms\n",
        );
        write("snap.md", "snapshot as greet /bin/echo hi\n");
        write(
            "term.md",
            "terminal --size 40x5 /bin/sh -c 'printf \"Name: \"; read n; echo \"Hi $n\"'\nwait text Name:\ntype Ada\npress Enter\nwait text 'Hi Ada'\nscreen contains 'Hi Ada'\nwait exit 0\n",
        );
        let leak = root.join("leak.txt");
        write(
            "guard.md",
            &format!(
                "[!guard] skip 'no write guard'\nrun /bin/sh -c 'echo x > {}'\nexit nonzero\nviolation write leak.txt\n",
                leak.display()
            ),
        );
        let request = Request {
            root: root.clone(),
            report_dir: Some(root.join("report")),
            keep_failed: false,
            ..Request::default()
        };
        let report = run(request.clone()).await.unwrap();
        let outcome = |goal: &str| {
            report["goals"]
                .as_array()
                .unwrap()
                .iter()
                .find(|g| g["goal"] == format!("goals/{goal}"))
                .map(|g| {
                    (
                        g["outcome"].as_str().unwrap().to_owned(),
                        g["failure"]["message"].clone(),
                    )
                })
                .unwrap()
        };
        assert_eq!(outcome("pass.md").0, "passed", "{report:#}");
        assert_eq!(outcome("term.md").0, "passed", "{report:#}");
        let (failed, message) = outcome("fail.md");
        assert_eq!(failed, "failed");
        assert!(
            message.as_str().unwrap().contains("exit code 3"),
            "{message}"
        );
        let (snap, message) = outcome("snap.md");
        assert_eq!(snap, "failed");
        assert!(message.as_str().unwrap().contains("is new"), "{message}");
        let guarded = outcome("guard.md").0;
        assert!(guarded == "passed" || guarded == "skipped", "{report:#}");
        if guarded == "passed" {
            assert!(!leak.exists(), "the guard blocked the write");
        }
        assert_eq!(report["state"], "failed");
        let junit = std::fs::read_to_string(root.join("report/junit.xml")).unwrap();
        assert!(junit.contains("tests=\"6\""), "{junit}");
        assert!(root.join("report/ctrf.json").exists());
        let evidence = root.join("report/evidence/goals_fail.md");
        let result: Value =
            serde_json::from_slice(&std::fs::read(evidence.join("result.json")).unwrap()).unwrap();
        assert_eq!(
            result["evidence"]["files"]["added"],
            json!(["made.txt"]),
            "{result:#}"
        );
        assert_eq!(result["evidence"]["programs"][0]["argv"][0], "/bin/sh");
        assert!(
            std::fs::read_to_string(evidence.join("transcript.txt"))
                .unwrap()
                .contains("bad")
        );
        assert_eq!(outcome("term-fail.md").0, "failed");
        let cast = std::fs::read_to_string(
            root.join("report/evidence/goals_term-fail.md/terminal-1.cast"),
        )
        .unwrap();
        assert!(cast.starts_with("{") && cast.contains("Hello"), "{cast}");
        let accepted = accept(&request, &[]).unwrap();
        assert_eq!(accepted["count"], 1);
        let snapshot = std::fs::read_to_string(goals.join("snapshots/snap/greet.snap")).unwrap();
        assert_eq!(snapshot, "$ /bin/echo hi\n? 0\nhi\n--- stderr\n");
        let rerun = run(Request {
            filter: Some("snap".into()),
            ..request
        })
        .await
        .unwrap();
        assert_eq!(rerun["state"], "passed", "{rerun:#}");
    }

    /// A service fixture is worker-scoped: every goal of a suite run (and
    /// each retry) shares one start, and it stops when the suite ends.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn service_fixtures_start_once_per_suite_run() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let starts = root.join("starts.txt");
        std::fs::write(
            root.join("testrun.yml"),
            format!(
                "version: 2\nprojects:\n  acme:\n    root: .\n    kind: cli\n    cli:\n      fixtures:\n        api:\n          service:\n            command: [/bin/sh, -c, \"echo {{port}} >> '{}'; exec nc -lk 127.0.0.1 {{port}}\"]\n            env_var: ACME_API_URL\n",
                starts.display()
            ),
        )
        .unwrap();
        let goals = root.join("goals");
        std::fs::create_dir_all(&goals).unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(
                goals.join(format!("{name}.md")),
                "---\nuse: [api]\n---\n\n```goal\nrun /bin/sh -c 'echo $ACME_API_URL'\nstdout contains http://\n```\n",
            )
            .unwrap();
        }
        let request = Request {
            root: root.clone(),
            jobs: Some(3),
            keep_failed: false,
            ..Request::default()
        };
        let report = run(request).await.unwrap();
        assert_eq!(report["state"], "passed", "{report:#}");
        let ports: Vec<u16> = std::fs::read_to_string(&starts)
            .unwrap()
            .lines()
            .map(|l| l.parse().unwrap())
            .collect();
        assert_eq!(ports.len(), 1, "one start for three goals: {ports:?}");
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::net::TcpStream::connect(("127.0.0.1", ports[0])).is_ok() {
            assert!(
                Instant::now() < deadline,
                "the service stops with the suite"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The baseline and reports see a goal's root-relative name however
    /// the goal was given: absolute through another spelling of the root,
    /// with `..`, or twice.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn goal_paths_are_root_relative_however_they_are_given() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        // A symlink gives the root a second spelling, as /tmp does on macOS.
        let alias = tempfile::tempdir().unwrap();
        let alias = alias.path().join("acme");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        std::fs::write(
            root.join("testrun.yml"),
            "version: 2\nprojects:\n  acme:\n    root: .\n    kind: cli\n    cli:\n      suite:\n        baseline: tests/known-failures.txt\n",
        )
        .unwrap();
        let goals = root.join("goals");
        std::fs::create_dir_all(&goals).unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        let exits = |code: u8| crate::goal::document(&format!("run /bin/sh -c 'exit {code}'\n"));
        std::fs::write(goals.join("known.md"), exits(3)).unwrap();
        std::fs::write(goals.join("fixed.md"), exits(0)).unwrap();
        std::fs::write(
            root.join("tests/known-failures.txt"),
            "goals/known.md\ngoals/fixed.md\n",
        )
        .unwrap();
        let run_goals = |goals: Vec<String>| {
            run(Request {
                root: alias.clone(),
                goals,
                keep_failed: false,
                ..Request::default()
            })
        };
        let known = alias.join("goals/known.md");
        let report = run_goals(vec![
            known.to_string_lossy().into_owned(),
            "goals/../goals/known.md".into(),
        ])
        .await
        .unwrap();
        assert_eq!(report["counts"]["total"], 1, "{report:#}");
        assert_eq!(report["goals"][0]["goal"], "goals/known.md");
        assert_eq!(report["goals"][0]["outcome"], "known", "{report:#}");
        assert_eq!(report["state"], "passed");
        let fixed = root.join("goals/fixed.md");
        let report = run_goals(vec![fixed.to_string_lossy().into_owned()])
            .await
            .unwrap();
        assert_eq!(report["goals"][0]["goal"], "goals/fixed.md");
        assert_eq!(report["goals"][0]["outcome"], "fixed", "{report:#}");
        // A goal reached through a symlinked directory inside the root keeps
        // the name it was found under.
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::write(root.join("shared/linked.md"), exits(3)).unwrap();
        std::os::unix::fs::symlink("../shared", goals.join("shared")).unwrap();
        std::fs::write(
            root.join("tests/known-failures.txt"),
            "goals/shared/linked.md\n",
        )
        .unwrap();
        let linked = alias.join("goals/shared/linked.md");
        let report = run_goals(vec![
            "goals/shared/linked.md".into(),
            linked.to_string_lossy().into_owned(),
        ])
        .await
        .unwrap();
        assert_eq!(report["counts"]["total"], 1, "{report:#}");
        assert_eq!(report["goals"][0]["goal"], "goals/shared/linked.md");
        assert_eq!(report["goals"][0]["outcome"], "known", "{report:#}");
        // A goal outside the root keeps the path it was given.
        let outside = tempfile::tempdir().unwrap();
        let elsewhere = outside.path().canonicalize().unwrap().join("other.md");
        std::fs::write(&elsewhere, exits(0)).unwrap();
        let report = run_goals(vec![elsewhere.to_string_lossy().into_owned()])
            .await
            .unwrap();
        assert_eq!(report["goals"][0]["goal"], json!(elsewhere), "{report:#}");
    }

    /// Arguments come from the request, then testrun.yml, then the goal, and
    /// a name no goal declares is refused, whatever the filter leaves out.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn arguments_reach_goals_and_unknown_ones_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(
            root.join("testrun.yml"),
            "version: 2\nprojects:\n  acme:\n    root: .\n    kind: cli\n    goals:\n      args:\n        team: from-config\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("goals")).unwrap();
        std::fs::write(
            root.join("goals/args.md"),
            "---\nargs:\n  name: from-goal\n  team: from-goal\n  port: from-goal\n---\n# Arguments\n\n```goal\nrun /bin/echo ${{ name }} ${{ team }} ${{ port }}\nstdout contains 'a b from-config from-goal'\n```\n",
        )
        .unwrap();
        std::fs::write(
            root.join("goals/needs.md"),
            "---\nargs:\n  url:\ntags: [quarantine]\n---\n```goal\nrun /bin/echo ${{ url }}\n```\n",
        )
        .unwrap();
        let request = |args: &[(&str, &str)], filter: Option<&str>| Request {
            root: root.clone(),
            args: args
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect(),
            filter: filter.map(str::to_owned),
            keep_failed: false,
            ..Request::default()
        };
        let report = run(request(&[("name", "a b")], None)).await.unwrap();
        assert_eq!(report["goals"][0]["outcome"], "passed", "{report:#}");
        // A goal that cannot start still carries its tags.
        let needs = &report["goals"][1];
        assert_eq!(needs["outcome"], "quarantined", "{report:#}");
        let message = needs["failure"]["message"].as_str().unwrap();
        assert!(message.contains("--arg url=VALUE"), "{message}");

        let error = run(request(&[("nmae", "x")], None)).await.unwrap_err();
        assert!(error.message.contains("`nmae`"), "{error}");
        let report = run(request(&[("url", "x")], Some("needs"))).await.unwrap();
        assert_eq!(report["counts"]["passed"], 1, "{report:#}");
        run(request(&[("url", "x")], Some("args"))).await.unwrap();

        // A tag filter never hides a goal whose tags cannot be read.
        std::fs::write(root.join("goals/old.goal"), "tag smoke\nrun /bin/echo\n").unwrap();
        std::fs::write(
            root.join("goals/typo.md"),
            "---\ntag: [smoke]\n---\n```goal\nrun /bin/echo\n```\n",
        )
        .unwrap();
        let report = run(Request {
            tags: vec!["smoke".into()],
            ..request(&[], None)
        })
        .await
        .unwrap();
        assert_eq!(report["counts"]["failed"], 2, "{report:#}");
        assert_eq!(report["counts"]["total"], 2, "{report:#}");
    }

    /// A goal with questions never counts as passed, and it leaves what its
    /// reviewer needs.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn goals_with_questions_need_a_review() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("goals")).unwrap();
        std::fs::write(
            root.join("goals/help.md"),
            "# Help\n\n```goal\nrun /bin/echo usage text\n```\n\n## Judge it\n\n```review\nIs it clear?\n```\n",
        )
        .unwrap();
        let report = run(Request {
            root: root.clone(),
            report_dir: Some(root.join("report")),
            keep_failed: false,
            ..Request::default()
        })
        .await
        .unwrap();
        assert_eq!(report["state"], "passed", "{report:#}");
        assert_eq!(report["counts"]["passed"], 0);
        assert_eq!(report["counts"]["review"], 1);
        assert_eq!(
            report["goals"][0]["reviews"],
            json!([{"line":9,"section":"Judge it","text":"Is it clear?"}])
        );
        let transcript =
            std::fs::read_to_string(root.join("report/evidence/goals_help.md/transcript.txt"))
                .unwrap();
        assert!(transcript.contains("usage text"), "{transcript}");
        let junit = std::fs::read_to_string(root.join("report/junit.xml")).unwrap();
        assert!(junit.contains("needs review"), "{junit}");
    }

    /// A secret the program prints is compared as it is and never written.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn secrets_never_reach_results_or_snapshots() {
        // Neither line can occur in a random hexadecimal goal ID in the transcript.
        const KEY: &str = "xy1\nzw2";
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("secret.md");
        let head = "---\nsecrets: [token, key]\n---\n\n## Print it\n\n```goal\nenv TOKEN=${{ secrets.token }}\nenv KEY=${{ secrets.key }}\n";
        let options = Options {
            signing_root: root.clone(),
            signing_config: None,
            update_snapshots: false,
            keep_failed: false,
            binaries: crate::program::binary::Binaries::default(),
            timeout: crate::goal::run::GOAL_TIMEOUT,
            build: true,
            services: crate::fixture::service::Pool::default(),
            inputs: Arc::new(crate::goal::arguments::Inputs::fixed(
                &[],
                &[
                    ("TESTRUN_SECRET_TOKEN", "hunter2"),
                    ("TESTRUN_SECRET_KEY", KEY),
                ],
            )),
        };
        let project = CliProject::unconfigured(root.clone());
        let goal = async |steps: &str| {
            std::fs::write(&path, format!("{head}{steps}```\n")).unwrap();
            crate::goal::run::run(&project, &path, &options).await
        };
        let passed = goal("run /bin/sh -c 'echo $TOKEN'\nstdout contains ${{ secrets.token }}\n");
        assert_eq!(passed.await.status, Status::Passed);
        let failed = goal(
            "run /bin/sh -c 'echo $TOKEN; echo $TOKEN >&2; echo x > $TOKEN' ${{ secrets.token }}\nstdout contains never\n",
        )
        .await;
        let failure = failed.failure.as_ref().unwrap();
        assert_eq!(failure.section.as_deref(), Some("Print it"));
        let written = json!(failed).to_string();
        assert!(written.contains("[SECRET]"), "{written}");
        assert!(!written.contains("hunter2"), "{written}");
        // The whole text of a failed check is a file of its own.
        let failed = goal(
            "run /bin/sh -c 'i=0; while [ $i -lt 500 ]; do echo $TOKEN; i=$((i+1)); done'\nstdout contains never\n",
        )
        .await;
        let actual = failed.evidence.unwrap().actual.unwrap();
        assert!(actual.contains("[SECRET]"), "{actual}");
        assert!(!actual.contains("hunter2"), "{actual}");
        // The diff puts a mark before every line of the multi-line secret.
        let failed = goal(
            "run /bin/sh -c 'echo \"$KEY\"'\nstdout == want.txt\n```\n\n```text file=want.txt\nother\n",
        )
        .await;
        let diff = failed.failure.unwrap().diff.unwrap();
        assert!(diff.contains("[SECRET]"), "{diff}");
        assert!(KEY.lines().all(|line| !diff.contains(line)), "{diff}");
        // An MCP exchange holds the secret as JSON, in the request and here
        // also in the reply.
        let failed = goal(
            r#"mcp /bin/sh server.sh
request acme/echo '{"key":"${KEY}"}'
json result /missing == '1'
```

```sh file=server.sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{},"serverInfo":{"name":"acme","version":"1.0.0"}}}\n' "$id";;
    *'"acme/echo"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$line";;
  esac
done
"#,
        )
        .await;
        let shown = [
            failed.failure.unwrap().actual.unwrap(),
            failed.evidence.unwrap().transcript,
        ];
        for text in shown {
            assert!(text.contains("[SECRET]"), "{text}");
            assert!(KEY.lines().all(|line| !text.contains(line)), "{text}");
        }
        goal("snapshot /bin/sh -c 'echo $TOKEN' ${{ secrets.token }}\n").await;
        let mut pending = Vec::new();
        let mut stack = vec![root.join("snapshots")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                if entry.path().is_dir() {
                    stack.push(entry.path());
                } else {
                    pending.push(entry.path());
                }
            }
        }
        assert_eq!(pending.len(), 1, "{pending:?}");
        assert!(!pending[0].to_string_lossy().contains("hunter2"));
        let snapshot = std::fs::read_to_string(&pending[0]).unwrap();
        assert!(snapshot.contains("[SECRET]"), "{snapshot}");
        assert!(!snapshot.contains("hunter2"), "{snapshot}");
    }

    /// A goal whose task panics stays in the report as a failure.
    #[tokio::test]
    async fn a_panicked_goal_is_reported_failed() {
        let goals = vec![PathBuf::from("ok.md"), PathBuf::from("boom.md")];
        let mut tasks = tokio::task::JoinSet::new();
        let mut indexes = HashMap::new();
        let ok = goals[0].clone();
        indexes.insert(
            tasks
                .spawn(async move { (0, stopped(&ok, "placeholder".into()), false) })
                .id(),
            0,
        );
        indexes.insert(tasks.spawn(async { panic!("acme invariant") }).id(), 1);
        let mut results = gather(tasks, &indexes, &goals).await;
        results.sort_by_key(|(index, ..)| *index);
        assert_eq!(results.len(), 2, "every goal is reported");
        let (index, result, _) = &results[1];
        assert_eq!((*index, result.status), (1, Status::Failed));
        assert!(
            result
                .failure
                .as_ref()
                .unwrap()
                .message
                .contains("acme invariant"),
            "{:?}",
            result.failure
        );
    }

    #[test]
    fn shards_partition_goals() {
        let names: Vec<String> = (0..50).map(|i| format!("goals/g{i}.md")).collect();
        let mut total = 0;
        for index in 1..=3 {
            total += names.iter().filter(|n| in_shard(n, (index, 3))).count();
        }
        assert_eq!(total, 50);
        assert_eq!(parse_shard("2/3").unwrap(), (2, 3));
        assert!(parse_shard("0/3").is_err());
        assert!(parse_shard("4/3").is_err());
    }

    #[test]
    fn classifies_outcomes() {
        let result = |status| GoalResult::new(Path::new("a.md"), status, None);
        assert_eq!(
            classify(&result(Status::Passed), true, false, false),
            "flaky"
        );
        assert_eq!(
            classify(&result(Status::Failed), false, true, false),
            "quarantined"
        );
        assert_eq!(
            classify(&result(Status::Passed), false, false, true),
            "fixed"
        );
        assert_eq!(
            classify(&result(Status::Failed), false, false, true),
            "known"
        );
        let entry = Entry {
            goal: "a.md".into(),
            outcome: "flaky",
            result: result(Status::Passed),
        };
        assert!(!entry.fails(false));
        assert!(entry.fails(true));
    }
}
