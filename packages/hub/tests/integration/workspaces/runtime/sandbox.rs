//! The write guard on real services, commands and exec: writes inside the workspace
//! and declared paths succeed, every other write fails, including descendants'.

use super::*;

/// A folder outside the checkout and Hub's data, in the fixture's own temporary directory.
fn outside(runtime: &Runtime) -> PathBuf {
    let path = runtime.manager.checkout.parent().unwrap().join("outside");
    fs::create_dir_all(path.join("allowed")).unwrap();
    path
}

/// Writes `$1`, exiting 9 only when the write is refused, so a refusal is
/// distinguishable from a command that failed for another reason.
const DENIED_EXITS_9: &str = r#"touch "$1" 2>/dev/null || exit 9"#;

fn exec(runtime: &Runtime, script: &str, target: &Path) -> std::process::ExitStatus {
    Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args([
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            script,
            "acme",
        ])
        .arg(target)
        .output()
        .unwrap()
        .status
}

#[test]
fn a_sandboxed_job_writes_only_inside_its_workspace_and_declared_paths() {
    let mut runtime = Runtime::new(json!({"version":2}));
    runtime.roots = vec!["setup".into()];
    let outside = outside(&runtime);
    let allowed = outside.join("allowed");
    // Every check runs in the job; the exit code names the first one that failed.
    let script = r#"
        touch inside || exit 2
        touch "$OUTSIDE/allowed/declared" || exit 3
        /bin/ps -p $$ >/dev/null || exit 4
        touch "$TMPDIR/inside-temp" || exit 7
        "$1" -e '
            const path = require("node:path");
            const socketDirectory = path.join(process.env.TMPDIR, "tsx-fixture");
            require("node:fs").mkdirSync(socketDirectory);
            const server = require("node:net").createServer();
            server.listen(path.join(socketDirectory, process.pid + ".pipe"), () => server.close());
        ' || exit 8
        if touch "$OUTSIDE/denied" 2>/dev/null; then exit 5; fi
        /bin/sh -c 'touch "$OUTSIDE/descendant"' 2>/dev/null
        ( sleep 0.1; touch "$OUTSIDE/background" ) 2>/dev/null &
        wait
        ln -s "$OUTSIDE/through-link" link && { echo x > link; } 2>/dev/null
        if touch "$RECORDS/planted" 2>/dev/null; then exit 6; fi
        exit 0
    "#;
    fs::write(
        runtime.manager.checkout.join("hub.yml"),
        serde_json::to_vec(&json!({"version":2,
            "sandbox":{"mode":"write_guard","writable":[allowed]},
            "commands":{"setup":{
                "command":["/bin/sh","-c",script,"setup",node()],
                // The workspace data root holds Hub's plans, receipts and logs.
                "env":{"OUTSIDE":outside,"RECORDS":"${hub.paths.data}/.."}}}}))
        .unwrap(),
    )
    .unwrap();
    let started = runtime.start();
    assert_eq!(
        started["operation"]["phase"],
        "succeeded",
        "{started}; saved node: {}",
        runtime.saved_node(&started, "setup")
    );
    let status = runtime.status();
    let setup = runtime.saved_node(&started, "setup");
    assert_eq!(setup["services"]["setup"]["phase"], "completed", "{setup}");
    assert_eq!(
        setup["services"]["setup"]["report"]["sandbox"],
        "write_guard"
    );
    assert!(runtime.manager.checkout.join("inside").is_file());
    assert!(allowed.join("declared").is_file());
    for denied in ["denied", "descendant", "background", "through-link"] {
        assert!(!outside.join(denied).exists(), "{denied} escaped the guard");
    }
    let data = PathBuf::from(status["data_path"].as_str().unwrap());
    assert!(!data.parent().unwrap().join("planted").exists());

    // Exec uses the recipe's sandbox too.
    let target = outside.join("exec");
    assert_eq!(exec(&runtime, DENIED_EXITS_9, &target).code(), Some(9));
    assert!(!target.exists());
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn a_named_command_can_be_sandboxed_alone() {
    let runtime = Runtime::new(json!({"version":2}));
    let outside = outside(&runtime);
    let write =
        |name: &str| json!({"command":["/bin/sh","-c",DENIED_EXITS_9,"acme",outside.join(name)]});
    let mut guarded = write("guarded");
    guarded["sandbox"] = json!({"mode":"write_guard"});
    fs::write(
        runtime.manager.checkout.join("hub.yml"),
        serde_json::to_vec(&json!({"version":2,
            "commands":{"guarded":guarded,"open":write("open")}}))
        .unwrap(),
    )
    .unwrap();
    let run = |name: &str| {
        Command::new(env!("CARGO_BIN_EXE_hub"))
            .envs(scope_env(&runtime.manager.root))
            .args(project_args(&runtime.manager.root))
            .args(["process", "run", name, "--workspace", "acme"])
            .output()
            .unwrap()
            .status
    };
    assert_eq!(run("guarded").code(), Some(9));
    assert!(!outside.join("guarded").exists());
    assert!(run("open").success());
    assert!(outside.join("open").is_file());
    // Without a recipe sandbox, exec is unconfined.
    assert!(exec(&runtime, DENIED_EXITS_9, &outside.join("exec")).success());
}

#[test]
fn a_sandboxed_git_worktree_commits_but_cannot_change_shared_hooks_or_config() {
    use super::super::git::{git, settled};
    let mut manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(
        manager.project.join("hub.yml"),
        serde_json::to_vec(&json!({"version":2,"sandbox":{"mode":"write_guard"}})).unwrap(),
    )
    .unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let path = manager.project.parent().unwrap().join("alpha");
    let created = call(
        &manager.root,
        &[
            "--project",
            manager.project.to_str().unwrap(),
            "workspace",
            "create",
            "alpha",
            "--from",
            "HEAD",
            "--path",
            path.to_str().unwrap(),
            "--branch",
            "alpha",
        ],
    );
    let created = settled(&manager, created);
    assert_eq!(
        created["data"]["operation"]["phase"], "succeeded",
        "{created}"
    );
    // Each check exits with its own code; the shared repository is $1.
    let script = r#"
        git -c user.name=Acme -c user.email=dev@example.com -c commit.gpgsign=false \
            -c core.hooksPath=/dev/null commit -q --allow-empty -m sandboxed || exit 2
        if touch "$1/.git/hooks/planted" 2>/dev/null; then exit 3; fi
        if printf '[acme]\n' >> "$1/.git/config" 2>/dev/null; then exit 4; fi
        exit 0
    "#;
    let output = command(&manager.root)
        .args([
            "process",
            "exec",
            "--workspace",
            "alpha",
            "--",
            "/bin/sh",
            "-c",
            script,
            "acme",
        ])
        .arg(&manager.project)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?} {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        git(&manager.project, &["log", "-1", "--format=%s", "alpha"]),
        "sandboxed"
    );
    assert!(!manager.project.join(".git/hooks/planted").exists());
    manager.stop();
}
