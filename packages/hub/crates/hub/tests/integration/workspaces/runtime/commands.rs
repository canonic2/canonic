//! Real command and exec command generations: bindings, exit status, cancellation and cleanup.

use super::*;

fn run_hub(runtime: &Runtime, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hub"))
        .env_remove("_HUB_SESSION_OWNER")
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args(args)
        .output()
        .unwrap()
}

fn json_output(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stdout)))
}

fn alive(pid: &str) -> bool {
    Command::new("/bin/kill")
        .args(["-0", pid.trim()])
        .status()
        .unwrap()
        .success()
}

fn web() -> Value {
    json!({"kind":"process","command":[node(),"-e","require('http').createServer((q,s)=>s.end('web')).listen(Number(process.env.WEB_PORT),'127.0.0.1')"],
        "ports":{"WEB_PORT":{"protocol":"tcp"}},"ready":{"http":{"url":"http://127.0.0.1:${hub.ports.WEB_PORT}/"}}})
}

fn recipe() -> Value {
    json!({"version":2,"env":{"ACME_LABEL":"acme"},
    "services":{"web":web()},
    "commands":{
        "probe":{"command":[node(),"-e","const e=process.env;require('fs').writeFileSync('command.json',JSON.stringify(e));fetch(e.ACME_ORIGIN).then(r=>r.text()).then(t=>{console.log(t);process.exit(3)})"],"depends_on":{"web":"ready"},"env":{"ACME_ORIGIN":"http://127.0.0.1:${hub.ports.WEB_PORT}"}},
        "paths":{"command":["/bin/sh","-c","printf '%s' \"$1\"","acme","${hub.paths.data}"]},
        "ports":{"command":["/bin/echo","${hub.ports.WEB_PORT}"],"depends_on":{"web":"ready"}}
    }})
}

/// The manager's own socket fits in this Hub directory, but the longer name of
/// a guard's socket does not.
#[test]
#[cfg(debug_assertions)]
fn a_guard_socket_too_long_for_the_hub_directory_reports_the_recovery() {
    let mut runtime =
        Runtime::new(json!({"version":2,"commands":{"greet":{"command":["/bin/echo","hello"]}}}));
    runtime.manager.stop();
    let mut long = runtime.manager.temp().join("l").into_os_string();
    long.push("o".repeat(60 - long.len()));
    let long = PathBuf::from(long);
    let hub = |args: &[&str]| {
        let output = command(&runtime.manager.root)
            .env_remove("HUB_TEST_MANAGER_FIXTURE")
            .env("HUB_TEST_USER_DIR", &long)
            .args(args)
            .output()
            .unwrap();
        (json_output(&output), output.status)
    };
    let request = "5".repeat(32);
    let (_, status) = hub(&[
        "process",
        "run",
        "greet",
        "-w",
        "acme",
        "--request-id",
        &request,
    ]);
    let (shown, _) = hub(&["operation", "show", &request]);
    // Stop the client-started manager before any assertion can fail.
    let (stopped, _) = hub(&["manager", "stop"]);
    assert_eq!(status.code(), Some(1));
    let message = shown["data"]["failure_diagnostic"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("{shown}"));
    assert!(message.contains(long.to_str().unwrap()), "{shown}");
    assert!(message.contains("over the 100-byte limit"), "{shown}");
    assert_eq!(stopped["ok"], true, "{stopped}");
}

#[test]
#[cfg(debug_assertions)]
fn fixture_owner_loss_drains_busy_managers_started_directly_or_by_a_client() {
    use nix::{sys::signal::kill, unistd::Pid};

    for auto_start in [false, true] {
        let mut runtime = Runtime::new(json!({"version":2,"services":{"worker":{
            "kind":"process","command":["/bin/sh","-c","echo $$ > worker-pid; exec /bin/sleep 300"],
            "ready":{"exec":{"command":["/usr/bin/true"]}}
        }}}));
        if auto_start {
            runtime.manager.stop();
        }
        let started = run_hub(
            &runtime,
            &["process", "run", "worker", "-w", "acme", "--detach"],
        );
        assert!(started.status.success(), "{started:?}");
        runtime.wait(|state| state["state"] == "running");
        let worker = fs::read_to_string(runtime.manager.checkout.join("worker-pid")).unwrap();
        let worker = Pid::from_raw(worker.trim().parse().unwrap());
        let endpoint = endpoint(&runtime.manager.root, true);
        let pid = canonic_supervisor_kit::endpoint::peer_pid(&endpoint).unwrap();
        let pid = Pid::from_raw(i32::try_from(pid).unwrap());
        drop(endpoint);
        assert!(kill(worker, None).is_ok());
        assert!(kill(pid, None).is_ok());

        // The kernel also releases this lock if nextest terminates its fixture.
        drop(runtime.manager.fixture_owner.take());
        let deadline = Instant::now() + Duration::from_secs(10);
        while kill(pid, None).is_ok() {
            if let Some(child) = &mut runtime.manager.child {
                child.try_wait().unwrap();
            }
            assert!(
                Instant::now() < deadline,
                "fixture manager {pid} outlived its owner"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            kill(worker, None).is_err(),
            "fixture service {worker} survived"
        );
        assert_eq!(runtime.status()["state"], "stopped");
    }
}

#[test]
fn container_selectors_refuse_host_targets_before_running_a_command() {
    let runtime = Runtime::new(json!({"version":2,"services":{"worker":{
        "kind":"process","command":["/bin/sleep","300"],
        "ready":{"exec":{"command":["/usr/bin/true"]}}
    }}}));
    let admitted = runtime.admit(
        "acme",
        &["worker".into()],
        true,
        &std::collections::BTreeMap::new(),
    );
    let execution = admitted["execution"]["id"].as_str().unwrap();
    super::targets::wait_execution(&runtime, execution, |value| {
        value["execution"]["phase"] == "running"
    });
    for verb in ["exec", "restart", "recreate"] {
        let mut arguments = vec![
            "--json",
            "process",
            verb,
            "-w",
            "acme",
            "--execution",
            execution,
            "--target",
            "worker",
            "--service",
            "api",
        ];
        if verb == "exec" {
            arguments.extend(["--", "/bin/sh", "-c", "touch must-not-run"]);
        }
        let output = run_hub(&runtime, &arguments);
        let envelope = json_output(&output);
        assert_eq!(envelope["error"]["code"], "compose_target", "{envelope}");
        assert!(!runtime.manager.checkout.join("must-not-run").exists());
    }
    super::targets::wait_execution(&runtime, execution, |value| {
        value["execution"]["phase"] == "running"
    });
}

#[test]
fn timeout_classification_ignores_target_names_and_preserves_deadlines() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "timeout-check":{"command":["/bin/sh","-c","exit 7"]},
        "deadline":{"command":["/bin/sleep","30"],"timeout_ms":300}
    }}));
    for (target, expected, code) in [
        ("timeout-check", 7, Value::Null),
        ("deadline", 124, json!("job_timeout")),
    ] {
        let output = run_hub(
            &runtime,
            &["--json", "process", "run", target, "--workspace", "acme"],
        );
        let value = json_output(&output);
        assert_eq!(output.status.code(), Some(expected), "{value}");
        assert_eq!(value["data"]["exit_status"], expected, "{value}");
        let instance = &value["data"]["instances"][0];
        assert_eq!(instance["failure_code"], code, "{value}");
        if target == "timeout-check" {
            assert_eq!(instance["exit_code"], 7, "{value}");
        }
    }
}

#[test]
fn exec_forwards_exact_arguments_streams_and_propagates_exit_status_when_stopped() {
    let runtime = Runtime::new(recipe());
    let output = run_hub(
        &runtime,
        &[
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            "test -z \"${HUB_TASK_ID+x}\" || exit 99; printf '%s|%s|%s' \"$HUB_WORKSPACE_ID\" \"$1\" \"$WEB_PORT\"; printf problem >&2; exit 7",
            "zero",
            "two words  $HOME",
        ],
    );
    let workspace = runtime.status()["id"].as_str().unwrap().to_owned();
    assert_eq!(
        output.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{workspace}|two words  $HOME|")
    );
    assert_eq!(String::from_utf8_lossy(&output.stderr), "problem");
    let json = run_hub(
        &runtime,
        &[
            "--json",
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            "echo hidden; exit 4",
        ],
    );
    assert_eq!(json.status.code(), Some(4));
    let envelope = json_output(&json);
    assert_eq!(envelope["data"]["command"]["exit_code"], 4);
    assert_eq!(envelope["data"]["command"]["binding"], Value::Null);
    assert!(!String::from_utf8_lossy(&json.stdout).contains("hidden"));
    let paths = run_hub(
        &runtime,
        &["process", "run", "paths", "--workspace", "acme"],
    );
    assert!(String::from_utf8_lossy(&paths.stdout).ends_with("/data"));
    assert_eq!(runtime.status()["state"], "stopped");
}

fn attach_batch_workspace(runtime: &Runtime, name: &str) -> PathBuf {
    let path = runtime.manager.temp().join(name);
    fs::create_dir(&path).unwrap();
    runtime.call(&["workspace", "attach", name, path.to_str().unwrap()]);
    path
}

fn batch_row<'a>(result: &'a Value, workspace: &str) -> &'a Value {
    result["data"]["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["workspace"] == workspace)
        .unwrap_or_else(|| panic!("{workspace} missing from {result}"))
}

struct BatchClient(Option<Child>);

impl BatchClient {
    fn spawn(runtime: &Runtime, args: &[&str]) -> Self {
        Self::with_stdout(runtime, args, Stdio::piped())
    }

    fn with_stdout(runtime: &Runtime, args: &[&str], stdout: Stdio) -> Self {
        Self(Some(
            scoped(&runtime.manager.root, args)
                .stdout(stdout)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        ))
    }

    fn interrupt(&self) {
        use nix::{
            sys::signal::{Signal, kill},
            unistd::Pid,
        };
        let child = self.0.as_ref().unwrap();
        kill(
            Pid::from_raw(i32::try_from(child.id()).unwrap()),
            Signal::SIGINT,
        )
        .unwrap();
    }

    fn finish(mut self) -> std::process::Output {
        self.0.take().unwrap().wait_with_output().unwrap()
    }

    fn wait_while_output_is_unread(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.0.as_mut().unwrap().try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "interrupt stalled behind the output pipe"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for BatchClient {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_for_batch_marker(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(contents) = fs::read_to_string(path)
            && !contents.is_empty()
        {
            return contents;
        }
        assert!(Instant::now() < deadline, "missing marker {path:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn exec_all_workspaces_previews_and_continues_after_mixed_failures() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"implicit":{"kind":"process","command":["/bin/sh","-c","touch service-started; exec sleep 300"]}}}),
    );
    let missing = attach_batch_workspace(&runtime, "missing");
    fs::rename(&missing, missing.with_extension("moved")).unwrap();
    let retired = attach_batch_workspace(&runtime, "retired");
    runtime.call(&keep_all("retired"));
    let child_args = [
        "--",
        "/bin/sh",
        "-c",
        "if read -r ignored; then exit 98; fi; printf '%s|%s|%s' \"$PWD\" \"$HUB_WORKSPACE_ID\" \"$1\" > ran; printf 'out\\n'; printf 'err\\n' >&2; test \"${PWD##*/}\" != project || exit 17",
        "fixture",
        "two words $HOME",
    ];
    let args = |head: &[&'static str]| head.iter().copied().chain(child_args).collect::<Vec<_>>();
    let preview = run_hub(
        &runtime,
        &args(&["--json", "process", "exec", "--all-workspaces", "--dry-run"]),
    );
    assert_eq!(preview.status.code(), Some(1));
    let preview = json_output(&preview);
    assert_eq!(
        preview["data"]["results"].as_array().unwrap().len(),
        3,
        "{preview}"
    );
    assert_eq!(batch_row(&preview, "main")["outcome"], "ready");
    assert_eq!(batch_row(&preview, "acme")["outcome"], "ready");
    assert_eq!(batch_row(&preview, "missing")["outcome"], "unavailable");
    assert!(!runtime.manager.project.join("ran").exists());
    assert!(!runtime.manager.checkout.join("ran").exists());
    assert_eq!(
        runtime.call(&["process", "list", "-w", "acme"])["items"],
        json!([])
    );

    // Discover the project from the linked checkout, without selecting a single workspace.
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .current_dir(&runtime.manager.checkout)
        .args(args(&["--json", "process", "exec", "--all-workspaces"]))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let result = json_output(&output);
    assert_eq!(batch_row(&result, "main")["outcome"], "failed");
    assert_eq!(batch_row(&result, "main")["exit_code"], 17);
    assert_eq!(batch_row(&result, "missing")["outcome"], "unavailable");
    assert!(batch_row(&result, "missing")["execution_id"].is_null());
    let acme = batch_row(&result, "acme");
    assert_eq!(acme["outcome"], "succeeded");
    assert_eq!(acme["exit_code"], 0);
    assert!(acme["execution_id"].is_string());
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("ran")).unwrap(),
        format!(
            "{}|{}|two words $HOME",
            runtime.manager.checkout.canonicalize().unwrap().display(),
            acme["workspace_id"].as_str().unwrap()
        )
    );
    assert!(!retired.join("ran").exists());
    assert!(!runtime.manager.checkout.join("service-started").exists());

    let human = run_hub(&runtime, &args(&["process", "exec", "--all-workspaces"]));
    assert_eq!(human.status.code(), Some(1));
    let stdout = String::from_utf8(human.stdout).unwrap();
    let stderr = String::from_utf8(human.stderr).unwrap();
    assert!(
        stdout.contains("[acme] out\n") && stdout.contains("1 of 3 workspaces succeeded."),
        "{stdout}"
    );
    assert!(stderr.contains("[main] err\n"), "{stderr}");
}

#[test]
fn exec_all_workspaces_reports_an_empty_selection_without_registering_the_root() {
    let runtime = Runtime::new(json!({"version":2}));
    let empty = runtime.manager.temp().join("empty");
    fs::create_dir(&empty).unwrap();
    for preview in [true, false] {
        let output = Command::new(env!("CARGO_BIN_EXE_hub"))
            .envs(scope_env(&runtime.manager.root))
            .arg("--project")
            .arg(&empty)
            .args(["--json", "process", "exec", "--all-workspaces"])
            .args(preview.then_some("--dry-run"))
            .args(["--", "/usr/bin/touch", "ran"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(json_output(&output)["data"]["results"], json!([]));
        assert!(!empty.join(".hub").exists() && !empty.join("ran").exists());
    }
}

#[test]
fn exec_all_workspaces_rejects_invalid_timeout_before_selecting_workspaces() {
    let fixture = TempDir::new_in(short_parent()).unwrap();
    let empty = fixture.path();
    for preview in [None, Some("--dry-run")] {
        let output = Command::new(env!("CARGO_BIN_EXE_hub"))
            .env("HUB_TEST_USER_DIR", empty.join("user"))
            .arg("--project")
            .arg(empty)
            .args([
                "--json",
                "process",
                "exec",
                "--all-workspaces",
                "--timeout-ms",
                "0",
            ])
            .args(preview)
            .args(["--", "/usr/bin/touch", "ran"])
            .output()
            .unwrap();
        let result = json_output(&output);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(result["error"]["code"], "command_timeout", "{result}");
        assert!(!empty.join(".hub").exists() && !empty.join("ran").exists());
    }
}

#[test]
fn exec_all_workspaces_keeps_the_initial_ids_and_defaults_to_one_job() {
    let runtime = Runtime::new(json!({"version":2}));
    let removed = attach_batch_workspace(&runtime, "z-removed");
    let id = runtime.call(&["workspace", "show", "-w", "z-removed"])["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let gate = runtime.manager.temp().join("continue");
    let batch = BatchClient::spawn(
        &runtime,
        &[
            "--json",
            "process",
            "exec",
            "--all-workspaces",
            "--",
            "/bin/sh",
            "-c",
            "echo started > ran; if test \"${PWD##*/}\" = 'checkout with spaces'; then while ! test -e \"$1\"; do sleep .05; done; fi",
            "fixture",
            gate.to_str().unwrap(),
        ],
    );
    wait_for_batch_marker(&runtime.manager.checkout.join("ran"));
    runtime.call(&keep_all("z-removed"));
    let alias = attach_batch_workspace(&runtime, &id);
    assert!(!runtime.manager.project.join("ran").exists());
    assert!(!removed.join("ran").exists());
    fs::write(gate, "continue").unwrap();
    let output = batch.finish();
    assert_eq!(output.status.code(), Some(1));
    let result = json_output(&output);
    assert_eq!(
        result["data"]["results"].as_array().unwrap().len(),
        3,
        "{result}"
    );
    assert_eq!(batch_row(&result, "z-removed")["workspace_id"], id);
    assert_eq!(batch_row(&result, "z-removed")["outcome"], "removed");
    assert_eq!(batch_row(&result, "main")["outcome"], "succeeded");
    assert!(!alias.join("ran").exists());
}

#[test]
fn exec_all_workspaces_bounds_workers_and_interrupts_only_its_owners() {
    let runtime = Runtime::new(json!({"version":2}));
    let queued = attach_batch_workspace(&runtime, "z-queued");
    let unrelated = BatchClient::spawn(
        &runtime,
        &[
            "--json",
            "process",
            "exec",
            "-w",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            "sleep 300 & echo $! > unrelated; wait",
        ],
    );
    let unrelated_pid = wait_for_batch_marker(&runtime.manager.checkout.join("unrelated"));
    let batch = BatchClient::spawn(
        &runtime,
        &[
            "--json",
            "process",
            "exec",
            "--all-workspaces",
            "--jobs",
            "2",
            "--",
            "/bin/sh",
            "-c",
            "sleep 300 & echo $! > child; wait",
        ],
    );
    let pids = [&runtime.manager.checkout, &runtime.manager.project]
        .map(|path| wait_for_batch_marker(&path.join("child")));
    assert!(!queued.join("child").exists());
    batch.interrupt();
    let output = batch.finish();
    assert_eq!(output.status.code(), Some(130));
    let result = json_output(&output);
    assert_eq!(result["data"]["interrupted"], true);
    for name in ["acme", "main"] {
        let row = batch_row(&result, name);
        assert_eq!(row["outcome"], "cancelled", "{result}");
        assert!(row["execution_id"].is_string(), "{result}");
    }
    assert_eq!(batch_row(&result, "z-queued")["outcome"], "cancelled");
    assert!(batch_row(&result, "z-queued")["execution_id"].is_null());
    assert!(!queued.join("child").exists());
    assert!(pids.iter().all(|pid| !alive(pid)));
    assert!(alive(&unrelated_pid));
    unrelated.interrupt();
    assert_eq!(unrelated.finish().status.code(), Some(130));
}

#[test]
fn exec_all_workspaces_stops_queue_on_closed_output() {
    let runtime = Runtime::new(json!({"version":2}));
    let mut batch = BatchClient::spawn(
        &runtime,
        &[
            "process",
            "exec",
            "--all-workspaces",
            "--",
            "/bin/sh",
            "-c",
            "sleep 300 & echo $! > child; while :; do printf 'line\\n'; sleep .05; done",
        ],
    );
    let descendant = wait_for_batch_marker(&runtime.manager.checkout.join("child"));
    let mut stdout = BufReader::new(batch.0.as_mut().unwrap().stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "[acme] line\n");
    drop(stdout);
    assert_eq!(batch.finish().status.code(), Some(130));
    assert!(!alive(&descendant));
    assert!(!runtime.manager.project.join("child").exists());
}

#[test]
fn exec_all_workspaces_interrupts_with_an_unread_output_pipe() {
    use std::io::Read as _;
    let runtime = Runtime::new(json!({"version":2}));
    let mut batch = BatchClient::spawn(
        &runtime,
        &[
            "process",
            "exec",
            "--all-workspaces",
            "--",
            "/bin/sh",
            "-c",
            "sleep 300 & echo $! > child; exec /usr/bin/yes line",
        ],
    );
    let descendant = wait_for_batch_marker(&runtime.manager.checkout.join("child"));
    let child = batch.0.as_mut().unwrap();
    let stdout = child.stdout.as_mut().unwrap();
    let mut first_byte = [0];
    stdout.read_exact(&mut first_byte).unwrap();
    assert_eq!(&first_byte, b"[");
    // Leave the pipe open and unread while waiting for verified cleanup.
    batch.interrupt();
    assert_eq!(batch.wait_while_output_is_unread().code(), Some(130));
    assert!(!alive(&descendant));
    assert!(!runtime.manager.project.join("child").exists());
}

#[test]
fn exec_all_workspaces_interrupts_with_blocked_json_output() {
    let runtime = Runtime::new(json!({"version":2}));
    let (reader, mut writer) = UnixStream::pair().unwrap();
    writer.set_nonblocking(true).unwrap();
    loop {
        match writer.write(&[0; 8192]) {
            Ok(size) => assert!(size > 0),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("prefilling stdout: {error}"),
        }
    }
    writer.set_nonblocking(false).unwrap();
    let mut batch = BatchClient::with_stdout(
        &runtime,
        &[
            "--json",
            "process",
            "exec",
            "--all-workspaces",
            "--",
            "/bin/sh",
            "-c",
            "echo ran > completed",
        ],
        Stdio::from(std::os::fd::OwnedFd::from(writer)),
    );
    for checkout in [&runtime.manager.checkout, &runtime.manager.project] {
        wait_for_batch_marker(&checkout.join("completed"));
    }
    batch.interrupt();
    assert_eq!(batch.wait_while_output_is_unread().code(), Some(130));
    drop(reader);
}

#[test]
fn exec_discards_inherited_shield_launch_inputs() {
    let runtime = Runtime::new(json!({"version":2,"inherit_env":"all"}));
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
        .env_clear()
        .envs(scope_env(&runtime.manager.root))
        .env("HOME", runtime.manager.temp())
        .env("PATH", "/usr/bin:/bin")
        .env("SHIELD_LAUNCH_TOKEN", "caller-fixture")
        .env("HUB_SHIELD_LAUNCH_REF", "caller-fixture")
        .env("ACME_LABEL", "inherited")
        .args(project_args(&runtime.manager.root))
        .args([
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            "test -z \"${SHIELD_LAUNCH_TOKEN+x}${HUB_SHIELD_LAUNCH_REF+x}\" && printf '%s' \"$ACME_LABEL\"",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"inherited");
}

#[test]
fn exec_keeps_output_after_the_program_closes_its_input() {
    use std::io::{BufRead, BufReader, Write};

    let runtime = Runtime::new(recipe());
    let mut child = Command::new(env!("CARGO_BIN_EXE_hub"))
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
            "exec 0<&-; echo ready; sleep 1; echo done",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    output.read_line(&mut ready).unwrap();
    assert_eq!(ready, "ready\n");
    child.stdin.take().unwrap().write_all(b"x").unwrap();
    let mut done = String::new();
    output.read_line(&mut done).unwrap();
    assert_eq!(done, "done\n");
    assert!(child.wait_with_output().unwrap().status.success());
}

#[test]
fn exec_preserves_redirected_streams_when_stdin_is_a_terminal() {
    let runtime = Runtime::new(recipe());
    let pty = private_pty(None);
    let slave = fs::File::from(pty.slave);
    let _master = fs::File::from(pty.master);
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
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
            "printf out; printf err >&2",
        ])
        .stdin(Stdio::from(slave))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"out");
    assert_eq!(output.stderr, b"err");
}

#[test]
fn early_output_consumer_exit_cancels_exec_and_verifies_descendant_cleanup() {
    use std::io::{BufRead, BufReader};
    for stderr in [false, true] {
        let runtime = Runtime::new(json!({"version":2}));
        let script = format!(
            "sleep 300 & echo $! > sink-child; printf '%s' \"$HUB_EXECUTION_ID\" > sink-execution; exec /usr/bin/yes line{}",
            if stderr { " >&2" } else { "" }
        );
        let mut producer = Command::new(env!("CARGO_BIN_EXE_hub"));
        producer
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
                &script,
            ])
            .stdin(Stdio::null())
            .stdout(if stderr {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stderr(if stderr {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let mut launcher = crate::owned_child::OwnedChild(producer.spawn().unwrap());
        let pipe: Box<dyn std::io::Read> = if stderr {
            Box::new(launcher.0.stderr.take().unwrap())
        } else {
            Box::new(launcher.0.stdout.take().unwrap())
        };
        let mut consumer = BufReader::new(pipe);
        let mut line = String::new();
        consumer.read_line(&mut line).unwrap();
        assert_eq!(line, "line\n");
        // The same kernel pipe closure as `hub process exec ... | head -n 1`.
        drop(consumer);
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = launcher.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "exec kept draining after its {} consumer exited",
                if stderr { "stderr" } else { "stdout" }
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(130));
        let execution =
            fs::read_to_string(runtime.manager.checkout.join("sink-execution")).unwrap();
        let result = call(&runtime.manager.root, &["operation", "show", &execution]);
        assert_eq!(
            result["data"]["execution"]["phase"], "cancelled",
            "{result}"
        );
        assert_eq!(
            result["data"]["execution"]["reason"], "output_closed",
            "{result}"
        );
        assert_eq!(
            result["data"]["execution"]["references_released"], true,
            "{result}"
        );
        assert_eq!(
            result["data"]["command"]["cleanup_errors"],
            json!([]),
            "{result}"
        );
        let pid = fs::read_to_string(runtime.manager.checkout.join("sink-child")).unwrap();
        assert!(!alive(&pid), "background child survived output closure");
        call(&runtime.manager.root, &keep_all("acme"));
    }
}

#[test]
fn explicit_command_dependencies_start_only_the_declared_closure_and_release_it() {
    let runtime = Runtime::new(recipe());
    let output = run_hub(
        &runtime,
        &["process", "run", "probe", "--workspace", "acme"],
    );
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(output.stdout, b"web\n");
    let status = runtime.wait(|s| s["state"] == "stopped");
    let environment: Value =
        serde_json::from_slice(&fs::read(runtime.manager.checkout.join("command.json")).unwrap())
            .unwrap();
    let execution = status["executions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["roots"]["probe"].is_string())
        .unwrap();
    assert_eq!(environment["HUB_EXECUTION_ID"], execution["id"]);
    assert_eq!(
        environment["HUB_GENERATION_ID"],
        execution["roots"]["probe"]
    );
    assert_ne!(
        execution["roots"]["probe"],
        status["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["target"] == "web")
            .unwrap()["id"]
    );
    assert!(
        environment["WEB_PORT"]
            .as_str()
            .unwrap()
            .parse::<u16>()
            .unwrap()
            > 0
    );
    assert!(
        environment["TMPDIR"]
            .as_str()
            .unwrap()
            .contains(execution["roots"]["probe"].as_str().unwrap())
    );
    let repeat = run_hub(
        &runtime,
        &["process", "run", "probe", "--workspace", "acme"],
    );
    assert_eq!(repeat.status.code(), Some(3));
    let repeated: Value =
        serde_json::from_slice(&fs::read(runtime.manager.checkout.join("command.json")).unwrap())
            .unwrap();
    assert_ne!(
        repeated["HUB_EXECUTION_ID"],
        environment["HUB_EXECUTION_ID"]
    );
}

#[test]
fn stopping_a_generation_ends_bound_commands_before_releasing_its_ports() {
    let runtime = Runtime::new(recipe());
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    // A request ID makes the exec a recorded execution that stop can end.
    let mut command = Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args([
            "process",
            "exec",
            "--workspace",
            "acme",
            "--request-id",
            "000000000000000000000000000b0d1d",
            "--",
            "/bin/sh",
            "-c",
            "echo $$ > bound-pid; sleep 300",
        ])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let pid = runtime.manager.checkout.join("bound-pid");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !pid.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = fs::read_to_string(pid).unwrap();
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    let stopped = runtime.stop();
    assert_eq!(stopped["state"], "stopped");
    assert!(!alive(&pid));
    assert_eq!(command.wait().unwrap().code(), Some(130));
}

#[test]
fn ctrl_c_timeouts_and_left_descendants_are_owned_and_independent_of_services() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let runtime = Runtime::new(recipe());
    // Descendant ownership belongs to recorded executions.
    let mut command = Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args([
            "process",
            "exec",
            "--workspace",
            "acme",
            "--request-id",
            "000000000000000000000000000c7a1c",
            "--",
            "/bin/sh",
            "-c",
            "sleep 300 & echo $! > child; wait",
        ])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let child = runtime.manager.checkout.join("child");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !child.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    kill(
        Pid::from_raw(i32::try_from(command.id()).unwrap()),
        Signal::SIGINT,
    )
    .unwrap();
    assert_eq!(command.wait().unwrap().code(), Some(130));
    assert!(!alive(&fs::read_to_string(&child).unwrap()));

    let left = json_output(&run_hub(
        &runtime,
        &[
            "--json",
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            "sleep 300 & echo $! > left; exit 0",
        ],
    ));
    assert_eq!(left["data"]["command"]["exit_code"], 0);
    assert_eq!(
        left["data"]["command"]["failure"],
        "command: job_descendants"
    );
    assert_eq!(left["data"]["command"]["state"], "stopped");
    assert!(!alive(
        &fs::read_to_string(runtime.manager.checkout.join("left")).unwrap()
    ));
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    assert_eq!(runtime.stop()["state"], "stopped");
}

/// Moves itself into a new session or process group, as test runners and Git
/// maintenance do, records its PID in a file and sleeps.
const DETACH: &str = r#"import os, sys, time
os.setsid() if sys.argv[1] == "session" else os.setpgid(0, 0)
open(sys.argv[2], "w").write(str(os.getpid()))
time.sleep(float(sys.argv[3]))"#;

fn exec_detaching(runtime: &Runtime, options: &[&str], script: &str) -> std::process::Output {
    let mut args = vec!["process", "exec", "--workspace", "acme"];
    args.extend_from_slice(options);
    args.extend(["--", "/bin/sh", "-c", script, "sh", DETACH]);
    run_hub(runtime, &args)
}

#[test]
fn execs_follow_descendants_that_start_their_own_session_or_process_group() {
    let runtime = Runtime::new(json!({"version":2}));
    let checkout = &runtime.manager.checkout;
    let completes = "python3 -c \"$1\" session /dev/null 0.5 && python3 -c \"$1\" group /dev/null 0.5 && echo finished";
    // The recorded route, as MCP process_exec uses, completes with the exit status.
    let recorded = exec_detaching(&runtime, &["--json"], completes);
    let envelope = json_output(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{envelope}");
    assert_eq!(envelope["data"]["command"]["exit_code"], 0, "{envelope}");
    assert_eq!(
        envelope["data"]["command"]["failure"],
        Value::Null,
        "{envelope}"
    );
    // The piped route streams output and returns the program's own status.
    let piped = exec_detaching(&runtime, &[], &format!("{completes} && exit 5"));
    assert_eq!(
        piped.status.code(),
        Some(5),
        "{}",
        String::from_utf8_lossy(&piped.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&piped.stdout), "finished\n");

    // A timeout still stops a descendant in its own session.
    let timed = exec_detaching(
        &runtime,
        &["--json", "--timeout-ms", "2000"],
        "python3 -c \"$1\" session timed 300 & wait",
    );
    let envelope = json_output(&timed);
    assert_eq!(timed.status.code(), Some(124), "{envelope}");
    assert_eq!(envelope["data"]["command"]["failure"], "timeout");
    assert!(!alive(&fs::read_to_string(checkout.join("timed")).unwrap()));

    // A program that exits leaving one behind ends the exec, and Hub stops it.
    // The subshell keeps its own group while it waits, so its detached child
    // stays a verified descendant however late the guard first observes it.
    let leave = |file: &str| {
        format!(
            "(python3 -c \"$1\" group {file} 300 & wait) & while [ ! -s {file} ]; do sleep 0.05; done; exit 0"
        )
    };
    let left = exec_detaching(&runtime, &["--json"], &leave("left"));
    let envelope = json_output(&left);
    assert_eq!(envelope["data"]["command"]["exit_code"], 0, "{envelope}");
    assert_eq!(
        envelope["data"]["command"]["failure"],
        "command: job_descendants"
    );
    assert_eq!(envelope["data"]["command"]["state"], "stopped");
    assert!(!alive(&fs::read_to_string(checkout.join("left")).unwrap()));
    // The piped route returns the program's status and stops it too.
    let piped_left = exec_detaching(&runtime, &[], &leave("piped_left"));
    assert_eq!(
        piped_left.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&piped_left.stderr)
    );
    assert!(!alive(
        &fs::read_to_string(checkout.join("piped_left")).unwrap()
    ));
}

#[test]
fn piped_and_recorded_execs_run_in_a_selected_checkout_folder() {
    let runtime = Runtime::new(json!({"version":2}));
    let folder = runtime.manager.checkout.join("sub");
    fs::create_dir(&folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    let exec = |options: &[&str]| {
        let mut args = vec!["process", "exec", "--workspace", "acme"];
        args.extend_from_slice(options);
        args.extend(["--", "/bin/sh", "-c", "pwd -P | tee where"]);
        run_hub(&runtime, &args)
    };
    let piped = exec(&["--cwd", "sub"]);
    assert_eq!(
        String::from_utf8_lossy(&piped.stdout).trim(),
        folder.to_str().unwrap(),
        "{}",
        String::from_utf8_lossy(&piped.stderr)
    );
    fs::remove_file(folder.join("where")).unwrap();

    let request = "0000000000000000000000000000c3d0";
    let recorded = json_output(&exec(&["--json", "--request-id", request, "--cwd", "sub"]));
    assert_eq!(recorded["data"]["command"]["exit_code"], 0, "{recorded}");
    assert_eq!(
        fs::read_to_string(folder.join("where")).unwrap().trim(),
        folder.to_str().unwrap()
    );
    // The folder is part of the request, so another one is not a retry.
    let elsewhere = json_output(&exec(&["--json", "--request-id", request]));
    assert_eq!(
        elsewhere["error"]["code"], "request_conflict",
        "{elsewhere}"
    );

    let missing = json_output(&exec(&["--json", "--cwd", "missing"]));
    assert_eq!(missing["error"]["code"], "runtime_cwd", "{missing}");
    assert!(missing.to_string().contains("missing"), "{missing}");
}

#[test]
fn a_hub_manager_started_by_a_recorded_exec_outlives_it_while_other_descendants_stop() {
    let runtime = Runtime::new(json!({"version":2}));
    let mut shared = Runtime::new(json!({"version":2,"services":{"worker":{
        "kind":"process","command":["/bin/sleep","300"],"ready":{"exec":{"command":["/usr/bin/true"]}}
    }}}));
    shared.manager.stop();
    let start = format!(
        "{} --json process run worker --workspace acme --detach > shared.json",
        shell_hub(&shared.manager.root)
    );
    let exec = |script: &str| json_output(&exec_detaching(&runtime, &["--json"], script));

    let clean = exec(&start);
    assert_eq!(clean["data"]["command"]["exit_code"], 0, "{clean}");
    assert_eq!(clean["data"]["command"]["failure"], Value::Null, "{clean}");
    assert_eq!(
        clean["data"]["command"]["cleanup_errors"],
        json!([]),
        "{clean}"
    );
    assert_eq!(
        shared.wait(|status| status["state"] == "running")["state"],
        "running"
    );
    assert_eq!(shared.stop()["state"], "stopped");
    shared.manager.stop();

    // The transfer covers the manager alone: a child left beside it is stopped.
    let mixed = exec(&format!("{start}; sleep 300 & echo $! > left; exit 0"));
    assert_eq!(
        mixed["data"]["command"]["failure"], "command: job_descendants",
        "{mixed}"
    );
    assert!(!alive(
        &fs::read_to_string(runtime.manager.checkout.join("left")).unwrap()
    ));
    assert_eq!(
        shared.wait(|status| status["state"] == "running")["state"],
        "running"
    );
    assert_eq!(shared.stop()["state"], "stopped");
}

#[test]
fn cancelling_an_exec_stops_descendants_in_their_own_session() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let runtime = Runtime::new(json!({"version":2}));
    let mut command = Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args([
            "process",
            "exec",
            "--workspace",
            "acme",
            "--request-id",
            "000000000000000000000000000c7a1d",
            "--",
            "/bin/sh",
            "-c",
            "python3 -c \"$1\" session cancelled 300 & wait",
            "sh",
            DETACH,
        ])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let pid = runtime.manager.checkout.join("cancelled");
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read_to_string(&pid).map_or(true, |text| text.is_empty()) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    kill(
        Pid::from_raw(i32::try_from(command.id()).unwrap()),
        Signal::SIGINT,
    )
    .unwrap();
    assert_eq!(command.wait().unwrap().code(), Some(130));
    assert!(!alive(&fs::read_to_string(&pid).unwrap()));
}

#[test]
fn session_execs_start_an_owner_forward_signals_time_out_and_block_cleanup() {
    use nix::sys::signal::Signal;
    let mut runtime = Runtime::new(json!({"version":2}));
    let workspace = runtime.status()["id"].as_str().unwrap().to_owned();
    runtime.manager.stop();
    // Even a portless session has a guard and a verified execution identity.
    let output = run_hub(
        &runtime,
        &[
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            "printf '%s|%s' \"$HUB_WORKSPACE_ID\" \"${HUB_EXECUTION_ID-unset}\"; exit 5",
        ],
    );
    assert_eq!(output.status.code(), Some(5));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).split('|').next(),
        Some(workspace.as_str())
    );
    assert!(
        endpoints(&runtime.manager.root)
            .join("manager.sock")
            .exists()
    );
    let timed = run_hub(
        &runtime,
        &[
            "process",
            "exec",
            "--workspace",
            "acme",
            "--timeout-ms",
            "300",
            "--",
            "/bin/sleep",
            "30",
        ],
    );
    assert_eq!(timed.status.code(), Some(124));
    // Without a terminal, signals sent to Hub reach the program.
    for (signal, code) in [
        (Signal::SIGINT, 130),
        (Signal::SIGTERM, 143),
        (Signal::SIGHUP, 129),
    ] {
        assert_signal_releases_session_exec(&runtime, signal, code);
    }
    let planned = call(
        &runtime.manager.root,
        &["workspace", "data-reset", "-w", "acme"],
    );
    assert!(planned["data"]["digest"].is_string(), "{planned}");
}

fn assert_signal_releases_session_exec(
    runtime: &Runtime,
    signal: nix::sys::signal::Signal,
    code: i32,
) {
    let planned = call(
        &runtime.manager.root,
        &["workspace", "data-reset", "-w", "acme"],
    );
    let digest = planned["data"]["digest"].as_str().unwrap();
    let marker = runtime.manager.checkout.join("direct-started");
    let _ = fs::remove_file(&marker);
    let mut client = Command::new(env!("CARGO_BIN_EXE_hub"))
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
            "printf '%s' \"$HUB_EXECUTION_ID\" > direct-started; exec /bin/sleep 300",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let execution = loop {
        if let Ok(id) = fs::read_to_string(&marker)
            && id.len() == 32
        {
            break id;
        }
        assert!(Instant::now() < deadline, "direct exec did not start");
        std::thread::sleep(Duration::from_millis(20));
    };
    // Confirmed cleanup refuses while the guarded execution owns its resources.
    let refused = command(&runtime.manager.root)
        .args(["workspace", "data-reset", "-w", "acme", "--confirm", digest])
        .output()
        .unwrap();
    let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(refused["error"]["code"], "runtime_active", "{refused}");
    // Retiring would free the workspace's name under the running command.
    let retired = command(&runtime.manager.root)
        .args(keep_all("acme"))
        .output()
        .unwrap();
    let retired: Value = serde_json::from_slice(&retired.stdout).unwrap();
    assert_eq!(retired["error"]["code"], "runtime_active", "{retired}");
    let pid = nix::unistd::Pid::from_raw(i32::try_from(client.id()).unwrap());
    nix::sys::signal::kill(pid, signal).unwrap();
    assert_eq!(client.wait().unwrap().code(), Some(code));
    // The manager can still own cleanup after the signaled client exits.
    super::targets::wait_execution(runtime, &execution, |state| {
        state["execution"]["references_released"] == true
    });
}

/// A removal from inside that keeps every resource: a plain close with no confirmation.
const KEEP_ALL_INSIDE: &str =
    "workspace remove -w acme --keep checkout --keep branches --keep data";

/// A script for a direct exec that runs `hub ARGS` from inside the workspace,
/// saving its JSON result and the workspace's status, then marks it is still alive.
fn inside(runtime: &Runtime, args: &str, after: &str) -> String {
    let executable = format!("{} --json", shell_hub(&runtime.manager.root));
    format!(
        "{executable} {args} > closing.json; {executable} workspace show -w acme > status.json; {after}touch alive"
    )
}

#[test]
fn remove_from_inside_a_direct_exec_closes_the_workspace_when_the_session_exits() {
    let mut runtime = Runtime::new(json!({"version":2}));
    let workspace = runtime.status()["id"].as_str().unwrap().to_owned();
    runtime.manager.stop();
    let checkout = runtime.manager.checkout.clone();
    let script = inside(&runtime, KEEP_ALL_INSIDE, "");
    let output = run_hub(
        &runtime,
        &[
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            &script,
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    // The session that asked kept running, and was told what happens next.
    assert!(checkout.join("alive").exists());
    let closing: Value =
        serde_json::from_slice(&fs::read(checkout.join("closing.json")).unwrap()).unwrap();
    assert_eq!(closing["data"]["closing"], true, "{closing}");
    assert_eq!(closing["data"]["ends_session"], false);
    let status: Value =
        serde_json::from_slice(&fs::read(checkout.join("status.json")).unwrap()).unwrap();
    assert_eq!(
        status["data"]["closure"]["delete_checkout"], false,
        "{status}"
    );
    // Once it exited, its launcher removed the workspace and kept the checkout.
    assert!(stderr.contains("Hub removed the workspace"), "{stderr}");
    let removed = call(
        &runtime.manager.root,
        &["workspace", "show", "-w", &workspace],
    );
    assert!(removed["data"]["removal"].is_object(), "{removed}");
    assert!(checkout.is_dir());
}

#[test]
fn remove_with_allow_self_stop_ends_the_session_then_closes_the_workspace() {
    let mut runtime = Runtime::new(json!({"version":2}));
    let workspace = runtime.status()["id"].as_str().unwrap().to_owned();
    runtime.manager.stop();
    let checkout = runtime.manager.checkout.clone();
    let script = inside(
        &runtime,
        "workspace remove -w acme --keep checkout --keep branches --keep data --allow-self-stop",
        "sleep 30; ",
    );
    let started = Instant::now();
    let output = run_hub(
        &runtime,
        &[
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            &script,
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(started.elapsed() < Duration::from_secs(25), "{stderr}");
    assert_eq!(output.status.code(), Some(143), "{stderr}");
    assert!(!checkout.join("alive").exists());
    let closing: Value =
        serde_json::from_slice(&fs::read(checkout.join("closing.json")).unwrap()).unwrap();
    assert_eq!(closing["data"]["ends_session"], true, "{closing}");
    assert!(stderr.contains("Hub removed the workspace"), "{stderr}");
    let removed = call(
        &runtime.manager.root,
        &["workspace", "show", "-w", &workspace],
    );
    assert!(removed["data"]["removal"].is_object(), "{removed}");
}

#[test]
fn workspace_self_closure_through_mcp_preserves_the_final_note_and_outlives_the_connection() {
    for mode in ["deferred", "immediate", "tree"] {
        let mut runtime = Runtime::new(json!({"version":2,"services":{"worker":{
            "kind":"process","command":["/bin/sleep","300"],
            "ready":{"exec":{"command":["/usr/bin/true"]}}
        }}}));
        let workspace = runtime.status()["id"].as_str().unwrap().to_owned();
        if mode == "deferred" {
            runtime.admit(
                "acme",
                &["worker".into()],
                false,
                &std::collections::BTreeMap::new(),
            );
            runtime.wait(|status| status["state"] == "running");
        } else {
            runtime.manager.stop();
        }
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workspace-close.mjs");
        let output = run_hub(
            &runtime,
            &[
                "process",
                "exec",
                "--workspace",
                "acme",
                "--",
                &node(),
                fixture.to_str().unwrap(),
                env!("CARGO_BIN_EXE_hub"),
                runtime.manager.checkout.to_str().unwrap(),
                mode,
                user_dir(&runtime.manager.root).to_str().unwrap(),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(if mode == "immediate" { 143 } else { 0 }),
            "{stderr}"
        );
        let status = call(
            &runtime.manager.root,
            &["workspace", "show", "-w", &workspace],
        );
        assert!(status["data"]["removal"].is_object(), "{status}");
        assert_eq!(status["data"]["closure"]["state"], "succeeded", "{status}");
        let notes = call(
            &runtime.manager.root,
            &[
                "task",
                "show",
                "--workspace",
                &workspace,
                "--section",
                "notes",
            ],
        );
        assert_eq!(
            notes["data"]["objects"][0]["text"], "Verified; checkout retained",
            "{notes}"
        );
        let checkout = &runtime.manager.checkout;
        assert!(checkout.is_dir());
        if mode == "immediate" {
            assert!(
                checkout.join("confirmation.json").is_file(),
                "self-stop required user confirmation"
            );
            assert!(!checkout.join("final-response.txt").exists());
        } else {
            assert!(checkout.join("final-response.txt").is_file());
            let pending: Value =
                serde_json::from_slice(&fs::read(checkout.join("closing-status.json")).unwrap())
                    .unwrap();
            assert_eq!(pending["closure"]["state"], "awaiting_session_exit");
            assert_eq!(pending["closure"]["graceful_exit_supported"], false);
            assert_eq!(pending["closure"]["retry_required"], false);
            if mode == "tree" {
                let pids: Vec<u32> =
                    serde_json::from_slice(&fs::read(checkout.join("owned-pids.json")).unwrap())
                        .unwrap();
                assert_eq!(pids.len(), 6);
                for pid in pids {
                    assert!(
                        !alive(&pid.to_string()),
                        "owned child {pid} survived closure"
                    );
                }
            }
        }
    }
}

fn held_closure_launcher(runtime: &Runtime) -> crate::owned_child::OwnedChild {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workspace-close.mjs");
    crate::owned_child::OwnedChild(
        Command::new(env!("CARGO_BIN_EXE_hub"))
            .envs(scope_env(&runtime.manager.root))
            .args(project_args(&runtime.manager.root))
            .args([
                "process",
                "exec",
                "--workspace",
                "acme",
                "--",
                &node(),
                fixture.to_str().unwrap(),
                env!("CARGO_BIN_EXE_hub"),
                runtime.manager.checkout.to_str().unwrap(),
                "hold",
                user_dir(&runtime.manager.root).to_str().unwrap(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

#[test]
fn losing_the_launcher_or_manager_completes_the_closure_without_a_recovery_step() {
    for manager_loss in [false, true] {
        let mut runtime = Runtime::new(json!({"version":2}));
        let workspace = runtime.status()["id"].as_str().unwrap().to_owned();
        let mut launcher = held_closure_launcher(&runtime);
        let deadline = Instant::now() + Duration::from_secs(40);
        while !runtime.manager.checkout.join("close-result.json").exists() {
            assert!(Instant::now() < deadline, "fixture did not accept closure");
            std::thread::sleep(Duration::from_millis(20));
        }
        if manager_loss {
            // The next manager stops the lost owner's session family and
            // completes the accepted closure; nobody asks it to.
            runtime.manager.kill();
            runtime.manager.start();
        } else {
            launcher.0.kill().unwrap();
        }
        let mut status = call(
            &runtime.manager.root,
            &["workspace", "show", "-w", &workspace],
        );
        let mut asked_for_recovery = None;
        while status["data"]["closure"]["state"] != "succeeded" {
            if status["data"]["state"] == "recovery_required" {
                asked_for_recovery.get_or_insert_with(|| status.clone());
            }
            assert!(Instant::now() < deadline, "{status}");
            std::thread::sleep(Duration::from_millis(30));
            status = call(
                &runtime.manager.root,
                &["workspace", "show", "-w", &workspace],
            );
        }
        // Settling work shows `stopping`; nothing asks for recovery.
        assert_eq!(asked_for_recovery, None);
        launcher.0.wait().unwrap();
        let pids: Vec<u32> = serde_json::from_slice(
            &fs::read(runtime.manager.checkout.join("owned-pids.json")).unwrap(),
        )
        .unwrap();
        for pid in pids {
            assert!(
                !alive(&pid.to_string()),
                "owned child {pid} survived launcher death"
            );
        }
    }
}

#[test]
fn a_new_independently_owned_project_manager_survives_session_closure() {
    independent_manager_survives_session_closure(false);
}

#[test]
fn a_symlinked_hub_preserves_independent_manager_handoff_during_session_closure() {
    independent_manager_survives_session_closure(true);
}

fn independent_manager_survives_session_closure(symlinked: bool) {
    let runtime = Runtime::new(json!({"version":2}));
    let mut shared = Runtime::new(json!({"version":2,"services":{"worker":{
        "kind":"process","command":["/bin/sleep","300"],"ready":{"exec":{"command":["/usr/bin/true"]}}
    }}}));
    shared.manager.stop();
    #[cfg(debug_assertions)]
    let hold = user_dir(&shared.manager.root).join("hold-session-handoff");
    #[cfg(debug_assertions)]
    fs::write(&hold, "").unwrap();
    let script = format!(
        "{} --json process run worker --workspace acme --detach > shared.json; {}",
        shell_hub(&shared.manager.root),
        inside(&runtime, KEEP_ALL_INSIDE, "")
    );
    let binary = if symlinked {
        let alias = runtime.manager.checkout.join("hub-alias");
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_hub"), &alias).unwrap();
        alias
    } else {
        PathBuf::from(env!("CARGO_BIN_EXE_hub"))
    };
    let output = Command::new(binary)
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args([
            "shell",
            "--workspace",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            &script,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\nstdout: {}\nstderr: {}\nshared launch: {:?}\nclosure: {:?}\nshell workspace: {}\nshared workspace: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        fs::read_to_string(runtime.manager.checkout.join("shared.json")),
        fs::read_to_string(runtime.manager.checkout.join("closing.json")),
        runtime.status(),
        shared.status()
    );
    let admitted: Value =
        serde_json::from_slice(&fs::read(runtime.manager.checkout.join("shared.json")).unwrap())
            .unwrap();
    assert_eq!(admitted["ok"], true, "{admitted}");
    #[cfg(debug_assertions)]
    assert!(
        !hold.exists(),
        "the shared manager did not pause its handoff"
    );
    // Detached admission acknowledges ownership before service readiness settles.
    assert_eq!(
        shared.wait(|status| status["state"] == "running")["state"],
        "running"
    );
    assert_eq!(shared.stop()["state"], "stopped");
}

#[test]
fn direct_execs_off_a_terminal_stop_background_children_before_releasing_the_workspace() {
    let mut runtime = Runtime::new(json!({"version":2}));
    runtime.manager.stop();
    let checkout = runtime.manager.checkout.clone();
    // Without a terminal, the program leads its own group; whatever it leaves
    // there is stopped before Hub returns and cleanup can start.
    for (extra, script, code) in [
        (None, "sleep 300 & echo $! > left; exit 0", 0),
        (Some("500"), "sleep 300 & echo $! > left; wait", 124),
    ] {
        let _ = fs::remove_file(checkout.join("left"));
        let mut args = vec!["process", "exec", "--workspace", "acme"];
        if let Some(timeout) = extra {
            args.extend(["--timeout-ms", timeout]);
        }
        args.extend(["--", "/bin/sh", "-c", script]);
        let output = run_hub(&runtime, &args);
        assert_eq!(output.status.code(), Some(code), "{script}");
        assert!(
            !alive(&fs::read_to_string(checkout.join("left")).unwrap()),
            "{script} left a background child running"
        );
        let planned = call(
            &runtime.manager.root,
            &["workspace", "data-reset", "-w", "acme"],
        );
        assert!(planned["data"]["digest"].is_string(), "{planned}");
    }
    // Shells expose the same verified cleanup receipt as execs.
    for script in ["sleep 300 & exit 0", "exit 0"] {
        let ran = call(
            &runtime.manager.root,
            &[
                "shell",
                "--workspace",
                "acme",
                "--",
                "/bin/sh",
                "-c",
                script,
            ],
        );
        assert!(ran["data"]["execution"]["id"].is_string(), "{ran}");
        assert_eq!(
            ran["data"]["command"]["cleanup_errors"],
            json!([]),
            "{script}: {ran}"
        );
    }
    // SIGTERM sent to Hub reaches the whole group, background child included.
    let _ = fs::remove_file(checkout.join("left"));
    let mut client = Command::new(env!("CARGO_BIN_EXE_hub"))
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
            "sleep 300 & echo $! > left; wait",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read_to_string(checkout.join("left")).map_or(true, |pid| pid.trim().is_empty()) {
        assert!(Instant::now() < deadline, "direct exec did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(i32::try_from(client.id()).unwrap()),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    assert_eq!(client.wait().unwrap().code(), Some(143));
    assert!(!alive(&fs::read_to_string(checkout.join("left")).unwrap()));
}

#[test]
fn binary_output_streams_byte_for_byte_and_is_not_buffered_in_json_envelopes() {
    let runtime = Runtime::new(recipe());
    let script = "const b=Buffer.alloc(3*1024*1024);for(let i=0;i<b.length;i++)b[i]=(i*7)%256;process.stdout.write(b)";
    let output = run_hub(
        &runtime,
        &[
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            &node(),
            "-e",
            script,
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout.len(), 3 * 1024 * 1024);
    assert!(
        output
            .stdout
            .iter()
            .enumerate()
            .all(|(i, b)| usize::from(*b) == (i * 7) % 256)
    );
    let json = run_hub(
        &runtime,
        &[
            "--json",
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            &node(),
            "-e",
            script,
        ],
    );
    assert!(json.stdout.len() < 64 * 1024);
    assert_eq!(json_output(&json)["data"]["exit_status"], 0);
}

/// Hold the ordinary IPC connection as a real foreground command owner.
/// The reply is reduced to `result.Ok` or Hub's `result.Err`.
fn own(runtime: &Runtime, request: &str, argv: &[&str]) -> (UnixStream, Value) {
    let (reply, stream) = raw_owner(
        &runtime.manager.root,
        &json!({"command":"ad_hoc","input":{"workspace":"acme","request_id":request,"kind":"exec","argv":argv,"environment":{}}}),
    );
    let result = match error_code(&reply) {
        "" => json!({"Ok":reply["data"]}),
        _ if reply["code"] == "product" => json!({"Err":reply["data"]}),
        code => json!({"Err":{"code":code}}),
    };
    (stream, json!({"result":result}))
}

#[test]
fn command_retries_and_conflicts_keep_one_owner() {
    let runtime = Runtime::new(recipe());
    let request = format!("{:032x}", 500);
    let (owner, first) = own(&runtime, &request, &["/bin/sleep", "300"]);
    assert!(first["result"]["Err"].is_null(), "{first}");
    let (retry_owner, retry) = own(&runtime, &request, &["/bin/sleep", "300"]);
    assert_eq!(
        first["result"]["Ok"]["execution"]["id"],
        retry["result"]["Ok"]["execution"]["id"]
    );
    drop(retry_owner);
    let (_, conflict) = own(&runtime, &request, &["/bin/sleep", "301"]);
    assert_eq!(conflict["result"]["Err"]["code"], "request_conflict");
    let mut owners = vec![owner];
    for i in 1..8 {
        let (owner, result) = own(
            &runtime,
            &format!("{:032x}", 500 + i),
            &["/bin/sleep", "300"],
        );
        assert!(result["result"]["Err"].is_null(), "{result}");
        owners.push(owner);
    }
    let (_, refused) = own(&runtime, &format!("{:032x}", 509), &["/bin/sleep", "300"]);
    assert_eq!(
        refused["result"]["Err"]["code"], "execution_capacity",
        "{refused}"
    );
    let active = runtime.wait(|s| {
        s["commands"]["active"]
            .as_array()
            .is_some_and(|a| a.len() == 8 && a.iter().all(|c| c["phase"] == "running"))
    });
    assert_eq!(
        active["commands"]["active"].as_array().unwrap().len(),
        owners.len()
    );
    drop(owners);
    runtime.wait(|s| {
        s["state"] == "stopped"
            && s["commands"]["active"]
                .as_array()
                .is_some_and(Vec::is_empty)
    });
    fs::remove_file(runtime.manager.checkout.join("hub.yml")).unwrap();
    let bare = run_hub(
        &runtime,
        &[
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            "echo \"$HUB_WORKSPACE_ID\"",
        ],
    );
    assert_eq!(bare.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&bare.stdout).trim(),
        runtime.status()["id"].as_str().unwrap()
    );
}

#[test]
fn manager_loss_settles_commands_without_a_recovery_step() {
    let mut runtime = Runtime::new(recipe());
    let mut owners = Vec::new();
    let mut generations = Vec::new();
    for number in 600..602 {
        let (owner, result) = own(&runtime, &format!("{number:032x}"), &["/bin/sleep", "300"]);
        assert!(result["result"]["Err"].is_null(), "{result}");
        generations.push(
            result["result"]["Ok"]["execution"]["roots"]["command"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
        owners.push(owner);
    }
    runtime.wait(|s| {
        s["commands"]["active"]
            .as_array()
            .is_some_and(|a| a.len() == 2 && a.iter().all(|c| c["phase"] == "running"))
    });
    runtime.manager.kill();
    drop(owners);
    runtime.manager.start();
    // The next manager settles both commands; nobody asks it to.
    for generation in &generations {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let current = runtime.call(&["operation", "show", generation]);
            assert_ne!(
                current["generation"]["state"], "recovery_required",
                "{current}"
            );
            if current["generation"]["state"] == "stopped" {
                break;
            }
            assert!(Instant::now() < deadline, "{current}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    runtime.wait(|s| s["state"] == "stopped");
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn operation_logs_without_follow_return_one_bounded_tail_envelope() {
    let runtime = Runtime::new(recipe());
    let ran = json_output(&run_hub(
        &runtime,
        &[
            "--json",
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "/bin/echo",
            "kept",
        ],
    ));
    let operation = ran["data"]["command"]["operation_id"].as_str().unwrap();
    let tail = json_output(&run_hub(
        &runtime,
        &[
            "--json",
            "process",
            "logs",
            "-w",
            "acme",
            "--operation",
            operation,
        ],
    ));
    assert_eq!(tail["version"], 2, "{tail}");
    assert_eq!(tail["data"]["bytes"], "a2VwdAo=");
    assert!(tail["data"]["next_cursor"].is_null());
}

#[test]
fn malformed_command_requests_and_output_reads_refuse_before_any_effect() {
    let runtime = Runtime::new(recipe());
    let exec = |rest: &[&'static str]| {
        [
            &["--json", "process", "exec", "--workspace", "acme"][..],
            rest,
        ]
        .concat()
    };
    for (args, code) in [
        (
            vec!["--json", "process", "run", "absent", "--workspace", "acme"],
            "target_graph",
        ),
        (
            exec(&["--request-id", "short", "--", "/bin/true"]),
            "request_id",
        ),
        (
            vec![
                "--json",
                "process",
                "run",
                "paths",
                "-w",
                "acme",
                "--request-id",
                "short",
            ],
            "request_id",
        ),
        (
            exec(&["--timeout-ms", "0", "--", "/bin/true"]),
            "command_timeout",
        ),
        (exec(&["--", "hub-absent-executable"]), "runtime_executable"),
        (
            vec![
                "--json",
                "process",
                "logs",
                "-w",
                "acme",
                "--operation",
                "00000000000000000000000000000000",
            ],
            "runtime_log",
        ),
    ] {
        let output = json_output(&run_hub(&runtime, &args));
        assert_eq!(output["error"]["code"], code, "{args:?}: {output}");
        if code == "request_id" {
            assert!(
                output.to_string().contains("32 lowercase hex digits"),
                "{output}"
            );
        }
    }
    let ran = json_output(&run_hub(
        &runtime,
        &[
            "--json",
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "/bin/echo",
            "kept",
        ],
    ));
    let operation = ran["data"]["command"]["operation_id"].as_str().unwrap();
    let logs = run_hub(
        &runtime,
        &["process", "logs", "-w", "acme", "--operation", operation],
    );
    assert_eq!(String::from_utf8_lossy(&logs.stdout), "kept\n");
    let stderr = run_hub(
        &runtime,
        &[
            "process",
            "logs",
            "-w",
            "acme",
            "--operation",
            operation,
            "--stream",
            "stderr",
        ],
    );
    assert_eq!(stderr.stdout, b"");
    assert_eq!(runtime.status()["commands"]["retained"], 1);
}

#[test]
fn symlinked_program_names_reach_multicall_tools_as_argv0() {
    let mut runtime = Runtime::new(recipe());
    // Multicall tools such as rustup proxies choose their behavior from argv[0];
    // Hub runs the verified target while keeping the name the command used.
    let tools = runtime.manager.project.parent().unwrap().join("tools");
    fs::create_dir(&tools).unwrap();
    symlink(node(), tools.join("acme-node")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
        .args([
            "process",
            "exec",
            "--workspace",
            "acme",
            "--",
            "acme-node",
            "-e",
            "process.stdout.write(process.argv0)",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "acme-node");
    runtime.manager.stop();
}

#[test]
fn archived_ad_hoc_commands_accept_exact_retries_and_refuse_changed_arguments() {
    let runtime = Runtime::new(json!({"version":2}));
    let request = fresh_id();
    let exec = |id: &str, value: &str| {
        run_hub(
            &runtime,
            &[
                "--json",
                "process",
                "exec",
                "-w",
                "acme",
                "--request-id",
                id,
                "--",
                "/bin/echo",
                value,
            ],
        )
    };
    let first = exec(&request, "original");
    assert!(first.status.success(), "{first:?}");
    let first = json_output(&first);
    for _ in 0..5 {
        let later = exec(&fresh_id(), "later");
        assert!(later.status.success(), "{later:?}");
    }
    let state = committed_state(&runtime.manager.root);
    assert_eq!(state["history"][&request]["kind"], "execution");
    assert!(state["executions"]["executions"][&request].is_null());

    let retry = exec(&request, "original");
    assert!(retry.status.success(), "{retry:?}");
    let retry = json_output(&retry);
    assert_eq!(retry["data"]["execution"]["id"], request);
    assert_eq!(
        retry["data"]["command"]["operation_id"],
        first["data"]["command"]["operation_id"]
    );
    assert_eq!(retry["data"]["exit_status"], 0);

    let conflict = exec(&request, "different");
    assert!(!conflict.status.success(), "{conflict:?}");
    assert_eq!(json_output(&conflict)["error"]["code"], "request_conflict");
}

/// Earlier builds recorded a command without a timeout under their own default,
/// which is the same request as that timeout set explicitly.
#[test]
fn a_command_without_a_timeout_matches_its_request_from_an_earlier_build() {
    let runtime = Runtime::new(json!({"version":2}));
    let exec = |id: &str, timeout: Option<&str>| {
        let mut args = vec![
            "--json",
            "process",
            "exec",
            "-w",
            "acme",
            "--request-id",
            id,
        ];
        args.extend(timeout.iter().flat_map(|timeout| ["--timeout-ms", timeout]));
        args.extend(["--", "/bin/echo", "once"]);
        run_hub(&runtime, &args)
    };
    for default in ["86400000", "600000"] {
        let request = fresh_id();
        let first = exec(&request, Some(default));
        assert!(first.status.success(), "{first:?}");
        let retry = exec(&request, None);
        assert!(retry.status.success(), "{retry:?}");
        assert_eq!(
            json_output(&retry)["data"]["command"]["operation_id"],
            json_output(&first)["data"]["command"]["operation_id"],
            "the retry returns the recorded command instead of running it again"
        );
    }

    // Any other recorded timeout was the caller's, so leaving it out differs.
    let request = fresh_id();
    assert!(exec(&request, Some("5000")).status.success());
    let conflict = exec(&request, None);
    assert!(!conflict.status.success(), "{conflict:?}");
    assert_eq!(json_output(&conflict)["error"]["code"], "request_conflict");
}

#[test]
fn a_workspace_keeps_its_newest_finished_commands_and_deletes_older_ones_with_their_logs() {
    const KEPT: usize = 32;
    let mut runtime = Runtime::new(json!({"version":2}));
    let commands: Vec<(String, String)> = (0..KEPT + 2)
        .map(|index| {
            let output = run_hub(
                &runtime,
                &[
                    "--json",
                    "process",
                    "exec",
                    "--workspace",
                    "acme",
                    "--",
                    "/bin/echo",
                    &format!("acme-{index}"),
                ],
            );
            assert!(output.status.success(), "{output:?}");
            let value = json_output(&output);
            let id = |field: &Value| field.as_str().expect("identifier").to_owned();
            (
                id(&value["data"]["execution"]["id"]),
                id(&value["data"]["command"]["operation_id"]),
            )
        })
        .collect();
    let status = runtime.status();
    assert_eq!(status["commands"]["retained"], KEPT, "{status}");
    let generations = runtime
        .manager
        .root
        .join("workspaces")
        .join(status["data_id"].as_str().expect("data ID"))
        .join("generations");
    let (retired, kept) = commands.split_at(2);
    for (execution, generation) in retired {
        for id in [execution, generation] {
            let output = json_output(&run_hub(&runtime, &["--json", "operation", "show", id]));
            assert_eq!(output["error"]["code"], "operation_missing", "{output}");
        }
        let logs = json_output(&run_hub(
            &runtime,
            &[
                "--json",
                "process",
                "logs",
                "-w",
                "acme",
                "--operation",
                generation,
            ],
        ));
        // Like any unknown operation ID.
        assert_eq!(logs["error"]["code"], "runtime_log", "{logs}");
        assert!(!generations.join(generation).exists());
    }
    let (_, newest) = kept.last().expect("kept command");
    let logs = run_hub(
        &runtime,
        &["process", "logs", "-w", "acme", "--operation", newest],
    );
    assert_eq!(
        String::from_utf8_lossy(&logs.stdout),
        format!("acme-{}\n", KEPT + 1)
    );
    for (_, generation) in kept {
        assert!(generations.join(generation).is_dir());
    }
    // New command records reference the workspace instead of copying its arguments.
    let operation = runtime.call(&["operation", "show", newest]);
    assert!(
        operation["operation"].get("arguments").is_none(),
        "{operation}"
    );
    runtime.manager.stop();
}
