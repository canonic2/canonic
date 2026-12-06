//! Workspace inference, log following, doctor and drift without side effects.

use super::*;

pub(super) fn run_hub(runtime: &Runtime) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hub"));
    command
        .envs(scope_env(&runtime.manager.root))
        .current_dir(project_of(&runtime.manager.root));
    command
}

/// An independent base64 decoder for checking machine output.
fn decode(text: &str) -> Vec<u8> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => panic!("invalid base64"),
    };
    let mut bytes = Vec::new();
    for chunk in text.as_bytes().chunks(4) {
        let digits: Vec<u32> = chunk
            .iter()
            .filter(|c| **c != b'=')
            .map(|c| u32::from(value(*c)))
            .collect();
        let joined = digits
            .iter()
            .enumerate()
            .fold(0, |acc, (i, d)| acc | (d << (18 - 6 * i)));
        for i in 0..digits.len().saturating_sub(1) {
            bytes.push(u8::try_from((joined >> (16 - 8 * i)) & 255).unwrap());
        }
    }
    bytes
}

fn noisy() -> Value {
    json!({"version":2,"services":{"noisy":{"kind":"process",
        "command":[node(),"-e","let i=0;setInterval(()=>{for(let j=0;j<50;j++)process.stdout.write('line '+(i++)+' '+'x'.repeat(200)+'\\n')},10)"]}}})
}

#[test]
fn process_list_pages_history_and_filters_running_work_before_paging() {
    let runtime = Runtime::new(json!({"version": 2,
        "commands": {"check": {"command": ["/usr/bin/true"]}},
        "services": {"worker": {"kind": "process", "command": ["/bin/sleep", "300"]}}
    }));
    let completed: Vec<_> = (0..4)
        .map(|_| runtime.call(&["process", "run", "check", "-w", "acme"]))
        .collect();
    let active = runtime.start();
    assert_eq!(active["operation"]["phase"], "succeeded");
    let all = runtime.call(&["process", "list", "-w", "acme"]);
    assert_eq!(all["items"].as_array().unwrap().len(), 10);
    let next = all["next_cursor"].as_str().unwrap();
    let remainder = runtime.call(&["process", "list", "-w", "acme", "--cursor", next]);
    let mut execution_ids: Vec<_> = completed
        .iter()
        .chain([&active])
        .map(|run| run["execution"]["id"].as_str().unwrap())
        .collect();
    execution_ids.sort_unstable();
    for (page, records, kind) in [
        (&all, 0..5, "execution"),
        (&all, 5..10, "instance"),
        (&remainder, 0..5, "generation"),
    ] {
        let rows = &page["items"].as_array().unwrap()[records];
        assert!(rows.iter().all(|row| row["kind"] == kind), "{page}");
        assert!(
            rows.windows(2)
                .all(|pair| pair[0]["id"].as_str() < pair[1]["id"].as_str())
        );
    }
    assert_eq!(
        all["items"].as_array().unwrap()[..5]
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        execution_ids
    );
    assert_eq!(remainder["items"].as_array().unwrap().len(), 5);
    assert!(remainder["next_cursor"].is_null());

    let mut client = super::super::mcp::Client::start(
        &runtime.manager.root,
        &runtime.manager.checkout,
        json!({}),
    );
    let first = client.call("process_list", json!({"running":true,"limit":1}));
    assert_eq!(first["ok"], true, "{first}");
    assert!(client.close().success());
    let first = &first["data"];
    assert_eq!(first["items"][0]["id"], active["execution"]["id"]);
    let cursor = first["next_cursor"].as_str().unwrap();
    let rest = runtime.call(&[
        "process",
        "list",
        "--running",
        "-w",
        "acme",
        "--cursor",
        cursor,
    ]);
    let generation = node_id(&active, "worker");
    assert_eq!(rest["items"].as_array().unwrap().len(), 2, "{rest}");
    assert_eq!(rest["items"][0]["kind"], "instance");
    assert_eq!(rest["items"][1]["kind"], "generation");
    assert!(
        rest["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["id"] == generation)
    );
    assert!(rest["next_cursor"].is_null());

    let wrong_filter = command(&runtime.manager.root)
        .args(["process", "list", "-w", "acme", "--cursor", cursor])
        .output()
        .unwrap();
    let response: Value = serde_json::from_slice(&wrong_filter.stdout).unwrap();
    assert_eq!(response["error"]["code"], "invalid_cursor", "{response}");
    runtime.stop();
    let stopped = runtime.call(&["process", "list", "--running", "-w", "acme"]);
    assert_eq!(stopped["items"], json!([]), "{stopped}");
}

#[cfg(debug_assertions)]
#[test]
fn process_list_running_reports_an_older_manager_without_interrupting_its_service() {
    let mut runtime = Runtime::new(json!({"version": 2,
        "services": {"worker": {"kind": "process", "command": ["/bin/sleep", "300"]}}
    }));
    runtime.manager.stop();
    fs::write(
        user_dir(&runtime.manager.root).join("manager-fixture-legacy-process-list"),
        "",
    )
    .unwrap();
    runtime.manager.start();
    let active = runtime.start();
    assert_eq!(active["operation"]["phase"], "succeeded", "{active}");
    let generation = node_id(&active, "worker");
    let original = runtime.saved_node(&active, "worker");

    let output = command(&runtime.manager.root)
        .args(["process", "list", "--running", "-w", "acme"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
    let mut client = super::super::mcp::Client::start(
        &runtime.manager.root,
        &runtime.manager.checkout,
        json!({}),
    );
    let mcp = client.call("process_list", json!({"running": true}));
    assert!(client.close().success());
    for response in [cli, mcp] {
        let error = &response["error"];
        assert_eq!(error["code"], "manager_upgrade_required", "{response}");
        assert_eq!(error["context"]["request_sent"], false, "{response}");
        assert_eq!(error["context"]["manager_id"], original["manager_id"]);
        assert!(
            error["context"]["message"]
                .as_str()
                .unwrap()
                .contains("without --running")
        );
    }

    let all = runtime.call(&["process", "list", "-w", "acme"]);
    assert!(
        all["items"].as_array().unwrap().iter().any(|row| {
            row["id"] == generation && row["kind"] == "generation" && row["state"] == "running"
        }),
        "{all}"
    );
    let still_running = runtime.saved_node(&active, "worker");
    assert_eq!(still_running["manager_id"], original["manager_id"]);
    assert_eq!(
        still_running["services"]["worker"]["guard"],
        original["services"]["worker"]["guard"]
    );
}

#[test]
fn selectors_infer_the_containing_checkout_and_refuse_outside_it() {
    let runtime = Runtime::new(json!({"version":2}));
    let nested = runtime.manager.checkout.join("nested");
    fs::create_dir(&nested).unwrap();
    let inferred = run_hub(&runtime)
        .args(["--json", "workspace", "show"])
        .current_dir(&nested)
        .output()
        .unwrap();
    let inferred: Value = serde_json::from_slice(&inferred.stdout).unwrap();
    assert_eq!(inferred["data"]["name"], "acme", "{inferred}");
    let root = run_hub(&runtime)
        .args(["--json", "workspace", "show"])
        .current_dir(&runtime.manager.project)
        .output()
        .unwrap();
    let root: Value = serde_json::from_slice(&root.stdout).unwrap();
    assert_eq!(root["data"]["name"], "main", "{root}");
    let outside = run_hub(&runtime)
        .args(["--json", "--project"])
        .arg(&runtime.manager.project)
        .args(["workspace", "show"])
        .current_dir(runtime.manager.project.parent().unwrap())
        .output()
        .unwrap();
    let outside: Value = serde_json::from_slice(&outside.stdout).unwrap();
    assert_eq!(outside["error"]["code"], "workspace_selection");
    let exec = run_hub(&runtime)
        .args(["process", "exec", "--", "/bin/pwd"])
        .current_dir(&nested)
        .output()
        .unwrap();
    assert_eq!(
        Path::new(String::from_utf8_lossy(&exec.stdout).trim())
            .canonicalize()
            .unwrap(),
        runtime.manager.checkout.canonicalize().unwrap()
    );
}

#[test]
fn followed_logs_are_lossless_ndjson_and_a_stalled_reader_never_blocks_lifecycle() {
    let runtime = Runtime::new(noisy());
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    // A follower whose output nobody reads fills its pipe and stalls itself only.
    let mut stalled = run_hub(&runtime)
        .args([
            "process",
            "logs",
            "-w",
            "acme",
            "--service",
            "noisy",
            "--follow",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = run_hub(&runtime)
        .args([
            "--json",
            "process",
            "logs",
            "-w",
            "acme",
            "--service",
            "noisy",
            "--follow",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let started = Instant::now();
    let stopped = runtime.stop();
    assert_eq!(stopped["state"], "stopped");
    assert!(started.elapsed() < Duration::from_secs(12));
    // The JSON follower was itself unread until now; it must still finish.
    let mut stdout = reader.stdout.take().unwrap();
    let collected = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut stdout, &mut bytes).unwrap();
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    while reader.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "follower did not finish after stop"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = std::process::Output {
        status: reader.wait().unwrap(),
        stdout: collected.join().unwrap(),
        stderr: Vec::new(),
    };
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let end = lines.last().unwrap();
    assert_eq!(
        (end["event"].clone(), end["reason"].clone()),
        (json!("end"), json!("finished"))
    );
    let mut previous = 0;
    let mut text = Vec::new();
    for line in &lines[..lines.len() - 1] {
        let sequence = line["sequence"].as_u64().unwrap();
        assert!(sequence > previous);
        previous = sequence;
        assert_eq!(line["version"], 1);
        let bytes = line["data"]["bytes"].as_str().unwrap();
        text.extend_from_slice(&decode(bytes));
    }
    let text = String::from_utf8(text).unwrap();
    for (index, line) in text.lines().enumerate() {
        assert!(line.starts_with(&format!("line {index} ")), "{line}");
    }
    assert!(text.lines().count() > 100);
    let _ = stalled.kill();
    let _ = stalled.wait();
}

#[test]
fn doctor_status_drift_and_command_inventory_are_read_only() {
    let runtime = Runtime::new(noisy());
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    let status = runtime.status();
    assert_eq!(status["configuration_changed"], false);
    // A request ID records the exec, so it appears in the command inventory.
    let mut long = run_hub(&runtime)
        .args([
            "process",
            "exec",
            "--workspace",
            "acme",
            "--request-id",
            "0000000000000000000000000000105e",
            "--",
            "/bin/sleep",
            "30",
        ])
        .spawn()
        .unwrap();
    let active = runtime.wait(|s| {
        s["commands"]["active"]
            .as_array()
            .is_some_and(|active| !active.is_empty())
    });
    assert_eq!(active["commands"]["active"][0]["kind"], "exec");
    assert!(!active.to_string().contains("/bin/sleep"));
    fs::write(
        runtime.manager.checkout.join("hub.yml"),
        serde_json::to_vec(&json!({"version":2})).unwrap(),
    )
    .unwrap();
    assert_eq!(runtime.status()["configuration_changed"], true);
    let doctor: Value = serde_json::from_slice(
        &run_hub(&runtime)
            .args(["--json", "--project"])
            .arg(&runtime.manager.checkout)
            .arg("doctor")
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(doctor["data"]["hub_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(doctor["data"]["native_runtime"]["supported"], true);
    assert_eq!(doctor["data"]["git"]["installed"], true);
    assert_eq!(doctor["data"]["configuration"]["valid"], true);
    assert!(doctor["data"]["agent_hosts"].is_array());
    assert_eq!(doctor["data"]["docker"]["required"], false);
    assert_eq!(doctor["data"]["project"]["manager"]["running"], true);
    assert_eq!(runtime.stop()["state"], "stopped");
    assert_eq!(long.wait().unwrap().code(), Some(130));
}
