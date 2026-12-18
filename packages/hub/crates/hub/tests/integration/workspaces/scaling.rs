//! Command costs on fresh and aged project state, read from `HUB_TRACE` reports.
//!
//! Each test builds projects with tests/fixtures/scaling/aged-project.sh: the same Hub
//! project and workspaces, with and without a history of recorded commands. A
//! command's state reads, compiles and subprocesses must not depend on that
//! history, and later reads in one command reuse state while nothing was
//! committed, and the journal compacts so a replay stays bounded.
#![cfg(test)]

use super::*;

/// Recorded commands in the aged project, alternating between its two workspaces:
/// more than each workspace keeps, so retention retires some, and more journal
/// entries than compaction allows, so the journal was compacted.
const HISTORY: u32 = 70;

/// Finished commands each workspace keeps; the retention module's `KEPT`.
const KEPT: u64 = 32;

/// Explicit shell admission uses a freshly started owned manager; implicit
/// selection stays cold and inspection stays offline. Reports include startup reads.
/// Cold foreground startup is checked separately for writer-only replay.
const COMMANDS: [&[&str]; 3] = [
    &["shell", "--workspace", "acme-1", "--", "/usr/bin/true"],
    &["--json", "workspace", "show", "-w", "acme-1"],
    &["--json", "workspace", "list"],
];

/// One Hub process's `HUB_TRACE` report.
struct Report(Value, Option<Value>);

impl Report {
    /// Calls of every phase named `name`, at any depth.
    fn calls(&self, name: &str) -> u64 {
        self.phases()
            .filter(|(phase, _)| phase.rsplit(" > ").next() == Some(name))
            .map(|(_, calls)| calls)
            .sum()
    }

    /// Subprocesses started, of any program.
    fn spawns(&self) -> u64 {
        self.phases()
            .filter(|(phase, _)| {
                phase
                    .rsplit(" > ")
                    .next()
                    .is_some_and(|last| last.starts_with("spawn "))
            })
            .map(|(_, calls)| calls)
            .sum()
    }

    /// State snapshots and opens, each of which replays the journal.
    fn state_reads(&self) -> u64 {
        self.calls("state.snapshot") + self.calls("state.open")
    }

    fn count(&self, name: &str) -> u64 {
        self.0["counts"][name].as_u64().unwrap_or(0)
    }

    fn phases(&self) -> impl Iterator<Item = (&str, u64)> {
        self.0["phases"]
            .as_array()
            .expect("trace phases")
            .iter()
            .map(|phase| {
                (
                    phase["phase"].as_str().expect("phase name"),
                    phase["calls"].as_u64().expect("phase calls"),
                )
            })
    }
}

/// A project built by the aged-project generator, with its manager stopped.
struct Project {
    _temp: TempDir,
    dir: PathBuf,
    traces: std::cell::Cell<u32>,
}

impl Project {
    fn build(commands: u32) -> Self {
        let temp = TempDir::new_in("/private/tmp").expect("short-path fixture");
        let dir = temp.path().join("aged");
        let output = Command::new("bash")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/scaling/aged-project.sh"),
            )
            .args(["--hub", env!("CARGO_BIN_EXE_hub"), "--workspaces", "2"])
            .args(["--commands", &commands.to_string(), "--dir"])
            .arg(&dir)
            .env_remove("HUB_TEST_USER_DIR")
            .env_remove("HUB_TRACE")
            .output()
            .expect("run the aged-project generator");
        assert!(
            output.status.success(),
            "generator: {}{}\nfixture preserved at {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            temp.into_persistent().path().display()
        );
        Self {
            _temp: temp,
            dir,
            traces: std::cell::Cell::new(0),
        }
    }

    /// The project's state folder.
    fn state(&self) -> PathBuf {
        self.dir.join("source/.hub/local/state")
    }

    /// Hub run in the project, with the fixture's per-user endpoints.
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hub"));
        command
            .current_dir(self.dir.join("source"))
            .env("HUB_TEST_USER_DIR", self.dir.join("u"))
            .stdin(Stdio::null());
        command
    }

    /// Runs `hub <args>` in the project, or in `cwd` when given, with
    /// tracing, and returns the report of the invoking process.
    fn traced(&self, args: &[&str], cwd: Option<&Path>) -> Report {
        self.traced_mode(args, cwd, is_shell(args) && args.contains(&"--workspace"))
    }

    fn traced_mode(&self, args: &[&str], cwd: Option<&Path>, warm: bool) -> Report {
        let stopped = self
            .command()
            .args(["--json", "manager", "stop"])
            .env_remove("HUB_TRACE")
            .output()
            .unwrap();
        assert!(
            stopped.status.success(),
            "{}",
            String::from_utf8_lossy(&stopped.stdout)
        );
        let index = self.traces.get() + 1;
        self.traces.set(index);
        let file = self.dir.join(format!("trace-{index}.jsonl"));
        let _manager = if warm {
            let mut child = crate::owned_child::OwnedChild(
                self.command()
                    .args(["manager", "start"])
                    .env("HUB_TRACE", &file)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("start measured manager"),
            );
            wait_ready(&self.state(), Some(&mut child.0));
            Some(child)
        } else {
            None
        };
        let mut command = self.command();
        command.args(args).env("HUB_TRACE", &file);
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        let output = command.output().expect("run traced Hub");
        assert!(
            output.status.success(),
            "hub {args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let words: Vec<&str> = args
            .iter()
            .copied()
            .filter(|arg| !arg.starts_with('-'))
            .take(
                if args.contains(&"workspace") || args.contains(&"process") {
                    2
                } else {
                    1
                },
            )
            .collect();
        let expects_manager = is_shell(&words) || warm;
        if expects_manager {
            let stopped = self
                .command()
                .args(["--json", "manager", "stop"])
                .env_remove("HUB_TRACE")
                .output()
                .unwrap();
            assert!(stopped.status.success(), "{stopped:?}");
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let reports: Vec<Value> = fs::read_to_string(&file)
                .expect("trace file")
                .lines()
                .map(|line| serde_json::from_str(line).expect("trace line"))
                .collect();
            let manager = reports
                .iter()
                .find(|line| line["command"] == json!(["manager", "start"]))
                .cloned();
            if expects_manager && manager.is_none() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "missing manager trace"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            let client = reports
                .into_iter()
                .find(|line| line["command"] == json!(words))
                .unwrap_or_else(|| panic!("no trace for hub {args:?}"));
            return Report(client, manager);
        }
    }
}

/// Whether these command words open `hub shell`.
fn is_shell(command: &[&str]) -> bool {
    command.starts_with(&["shell"])
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = self
            .command()
            .args(["--json", "manager", "stop"])
            .env_remove("HUB_TRACE")
            .output();
    }
}

#[test]
fn lab_generator_isolates_user_state_without_an_inherited_override() {
    let project = Project::build(0);
    let endpoints = project.dir.join("u/projects");
    assert!(
        endpoints.is_dir(),
        "the generator must keep endpoints in its fixture"
    );
    assert_eq!(fs::read_dir(endpoints).unwrap().count(), 1);
    let output = project
        .command()
        .args(["--json", "workspace", "show", "-w", "acme-1"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn projects() -> (Project, Project) {
    let fresh = Project::build(0);
    let aged = Project::build(HISTORY);
    // What the comparisons rely on: the aged project's workspaces retired
    // their oldest commands, keeping exactly the newest.
    let retained = aged
        .command()
        .args(["--json", "workspace", "show", "-w", "acme-1"])
        .env_remove("HUB_TRACE")
        .output()
        .expect("status");
    assert!(
        retained.status.success(),
        "status of the aged workspace: {}{}",
        String::from_utf8_lossy(&retained.stdout),
        String::from_utf8_lossy(&retained.stderr)
    );
    let retained: Value = serde_json::from_slice(&retained.stdout).expect("status JSON");
    // `executions` is a 16-item preview; its total counts every retained one.
    assert_eq!(
        retained["data"]["executions_total"].as_u64(),
        Some(KEPT),
        "the aged workspace retired its oldest commands"
    );
    (fresh, aged)
}

#[test]
fn state_reads_compiles_and_subprocesses_do_not_grow_with_project_history() {
    let (fresh, aged) = projects();
    let measured = |project: &Project| {
        let mut reports: Vec<_> = COMMANDS
            .iter()
            .map(|command| (command.to_vec(), project.traced(command, None)))
            .collect();
        // A shell that infers its project and workspace from the current directory.
        let checkout = project.dir.join("workspaces/acme-1");
        let implicit = ["shell", "--", "/usr/bin/true"];
        reports.push((
            implicit.to_vec(),
            project.traced(&implicit, Some(&checkout)),
        ));
        reports
    };
    for ((command, before), (_, after)) in measured(&fresh).into_iter().zip(measured(&aged)) {
        if is_shell(&command) {
            let manager_before = Report(before.1.clone().expect("fresh manager trace"), None);
            let manager_after = Report(after.1.clone().expect("aged manager trace"), None);
            assert!(manager_before.state_reads() > 0);
            assert_eq!(
                manager_before.state_reads(),
                manager_after.state_reads(),
                "{command:?} manager reads"
            );
            // Admission verifies the checkout once, with one Git process for
            // its repository directories.
            for report in [&manager_before, &manager_after] {
                assert_eq!(
                    report.calls("checkout.verify"),
                    1,
                    "{command:?} verifications"
                );
                let git: u64 = report
                    .phases()
                    .filter(|(phase, _)| phase.ends_with("checkout.verify > spawn git"))
                    .map(|(_, calls)| calls)
                    .sum();
                assert_eq!(git, 1, "{command:?} Git processes per verification");
            }
        }
        // An explicit managed shell sends admission to its owner without a
        // client-side replay. Inference and offline inspection read saved state;
        // repeated snapshot calls must share the same journal replay.
        let reads = u64::from(!is_shell(&command) || !command.contains(&"--workspace"));
        assert_eq!(
            before.state_reads() > 0,
            reads > 0,
            "{command:?} client reads"
        );
        assert_eq!(before.state_reads(), after.state_reads(), "{command:?}");
        assert_eq!(before.spawns(), after.spawns(), "{command:?}");
        for phase in ["config.load", "policy.load"] {
            assert_eq!(
                before.calls(phase),
                after.calls(phase),
                "{command:?} {phase}"
            );
        }
        // Later reads in one command reuse state while nothing was committed.
        for report in [&before, &after] {
            assert_eq!(report.calls("journal.replay"), reads, "{command:?}");
        }
    }
}

/// Deltas after a checkpoint grow to the checkpoint's size, and at least to
/// this, before a commit compacts; the storage module's `MIN_JOURNAL_TAIL`.
const MIN_JOURNAL_TAIL: u64 = 1024 * 1024;

/// A replay reads one checkpoint and the deltas compaction allows after it,
/// however long the project's history is.
fn assert_bounded_replay(report: &Report, label: &str) {
    let checkpoint = report.count("journal.registry_bytes");
    let read = report.count("journal.bytes");
    assert!(checkpoint > 0, "{label}");
    assert!(
        read <= checkpoint + checkpoint.max(MIN_JOURNAL_TAIL),
        "{label} replays {read} journal bytes over a {checkpoint}-byte checkpoint"
    );
}

#[test]
fn state_reads_do_not_replay_project_history() {
    let (fresh, aged) = projects();
    for project in [&fresh, &aged] {
        let cold = project.traced_mode(COMMANDS[0], None, false);
        assert_eq!(cold.state_reads(), 0, "only the writer reads cold state");
        assert_eq!(cold.calls("journal.replay"), 0);
        assert_eq!(cold.calls("manager.readiness"), 1);
        assert_eq!(cold.calls("manager.identity"), 0);
        assert_eq!(cold.calls("manager.handover_status"), 0);
        let writer = Report(cold.1.expect("cold manager trace"), None);
        assert_eq!(writer.calls("state.open"), 1);
        assert_eq!(writer.calls("journal.replay"), 1);
        assert_bounded_replay(&writer, "cold writer");

        let warm_show = project.traced_mode(COMMANDS[1], None, true);
        assert_eq!(warm_show.state_reads(), 0);
        assert_eq!(warm_show.calls("journal.replay"), 0);
    }
    for command in COMMANDS {
        let (before, after) = (fresh.traced(command, None), aged.traced(command, None));
        if is_shell(command) {
            assert_eq!(before.calls("manager.identity"), 1);
            assert_eq!(after.calls("manager.identity"), 1);
            assert_eq!(before.calls("manager.handover_status"), 0);
            assert_eq!(after.calls("manager.handover_status"), 0);
            assert_eq!(before.count("journal.entries"), 0);
            assert_eq!(after.count("journal.entries"), 0);
            continue;
        }
        assert!(before.count("journal.entries") > 0, "{command:?}");
        assert_bounded_replay(&after, &format!("{command:?}"));
    }
}

/// A native hook from an agent Hub did not start reads no registry state,
/// however long the project's history is.
#[cfg(target_os = "macos")]
#[test]
fn native_trace_hooks_outside_hub_agents_read_no_state() {
    use std::io::Write as _;
    let aged = Project::build(HISTORY);
    let file = aged.dir.join("hook-trace.jsonl");
    for event in [
        r#"{"session_id":"acme-session","prompt_id":"acme-prompt","hook_event_name":"UserPromptSubmit"}"#,
        r#"{"session_id":"acme-session","prompt_id":"acme-prompt","hook_event_name":"PostToolUse","tool_use_id":"acme-call","tool_name":"mcp__acme__search"}"#,
    ] {
        let mut hook = aged
            .command()
            .args(["__trace-hook", "claude"])
            .env("HUB_TRACE", &file)
            .env_remove("HUB_EXECUTION_ID")
            .stdin(Stdio::piped())
            .spawn()
            .expect("run the trace hook");
        hook.stdin
            .take()
            .unwrap()
            .write_all(event.as_bytes())
            .unwrap();
        assert!(hook.wait().unwrap().success());
    }
    let reports: Vec<Report> = fs::read_to_string(&file)
        .expect("trace file")
        .lines()
        .map(|line| Report(serde_json::from_str(line).expect("trace line"), None))
        .collect();
    assert_eq!(reports.len(), 2);
    for report in reports {
        assert_eq!(report.state_reads(), 0);
        assert_eq!(report.calls("journal.replay"), 0);
    }
}

#[test]
fn live_task_summary_skips_checkout_provider_commands() {
    let project = Project::build(0);
    let workspace = project.traced_mode(COMMANDS[1], None, true);
    let manager = Report(workspace.1.unwrap(), None);
    assert!(
        manager.calls("spawn git") > 0,
        "workspace status observes its Git checkout"
    );

    let task = project.traced_mode(
        &[
            "--json",
            "task",
            "show",
            "-w",
            "acme-1",
            "--section",
            "summary",
        ],
        None,
        true,
    );
    assert_eq!(
        task.spawns(),
        0,
        "task client should not start subprocesses"
    );
    let manager = Report(task.1.unwrap(), None);
    assert_eq!(manager.calls("workspace.runtime_state"), 1);
    assert_eq!(
        manager.spawns(),
        0,
        "runtime observation should not start subprocesses"
    );
}
