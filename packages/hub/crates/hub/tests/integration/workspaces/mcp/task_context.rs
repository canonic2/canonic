//! Current task discovery through the actual MCP connection, without a model turn.

use super::*;

#[test]
fn large_task_import_previews_are_compact_and_inspectable_on_cli_and_mcp() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let project = temp.path().join("project");
    let root = project_dir(&project);
    let checkout = temp.path().join("checkout");
    fs::create_dir(&checkout).unwrap();
    let attached = call(
        &root,
        &[
            "workspace",
            "attach",
            "fixture-task",
            checkout.to_str().unwrap(),
        ],
    );
    assert_eq!(attached["ok"], true, "{attached}");
    let mut client = Client::start(&root, &checkout, json!({}));
    let large_note = format!("Prior note {}", "\t".repeat(10_000));
    let mut changes = vec![json!({"op":"note_add","key":"first","fields":{"text":large_note}})];
    changes
        .extend((1..32).map(|_| json!({"op":"note_add","fields":{"text":"old ".repeat(1_500)}})));
    let old = client.call("task_import", json!({"if_revision":0,"changes":changes}));
    assert_eq!(old["ok"], true, "{old}");
    let id = old["data"]["created_ids"]["first"].as_str().unwrap();
    let before = fs::read(root.join("journal.jsonl")).unwrap();
    let notes: Vec<_> = (1..=32)
        .map(|index| {
            json!({
                "id":format!("{index:032x}"),"text":"new ".repeat(1_500)
            })
        })
        .collect();
    let document = json!({"schema_version":2,"workspace_id":"d".repeat(32),"goal":"Replace fixture notes","notes":notes});
    let args = json!({"if_revision":1,"mode":"replace","document":document});
    let preview = client.call("task_import_preview", args.clone());
    assert_eq!(preview["ok"], true, "{preview}");
    assert!(preview.to_string().len() < 4_096, "{preview}");
    let data = &preview["data"];
    assert_eq!(data["preview_summary"]["added"], 32);
    assert_eq!(data["preview_summary"]["removed"], 32);
    assert_eq!(data["preview_summary"]["changed"], 1);
    let digest = data["preview_digest"].as_str().unwrap();

    let file = temp.path().join("task.json");
    fs::write(&file, serde_json::to_vec(&document).unwrap()).unwrap();
    let cli = call(
        &root,
        &[
            "task",
            "import",
            "--file",
            file.to_str().unwrap(),
            "--workspace",
            "fixture-task",
            "--mode",
            "replace",
            "--if-revision",
            "1",
            "--dry-run",
            "--inspect",
            "change:0",
        ],
    );
    assert_eq!(cli["ok"], true, "{cli}");
    assert_eq!(cli["data"]["preview_digest"], digest);
    assert_eq!(cli["data"]["item"]["value"]["op"], "note_remove");

    let mut inspection = args.clone();
    inspection["preview_digest"] = json!(digest);
    inspection["inspect"] = json!(format!("record:{id}"));
    let first = client.call("task_import_preview", inspection.clone());
    assert_eq!(first["ok"], true, "{first}");
    inspection["offset"] = first["data"]["item"]["next_offset"].clone();
    assert!(inspection["offset"].is_number(), "{first}");
    let rest = client.call("task_import_preview", inspection);
    assert_eq!(rest["ok"], true, "{rest}");
    assert!(rest["data"]["item"]["next_offset"].is_null());
    let record: Value = serde_json::from_str(&format!(
        "{}{}",
        first["data"]["item"]["text"].as_str().unwrap(),
        rest["data"]["item"]["text"].as_str().unwrap()
    ))
    .unwrap();
    assert_eq!(record["text"], large_note);
    assert_eq!(fs::read(root.join("journal.jsonl")).unwrap(), before);

    let mut apply = args;
    apply["preview_digest"] = json!(digest);
    let mut changed_source = apply.clone();
    changed_source["document"]["goal"] = json!("Different input");
    assert_eq!(
        client.call("task_import", changed_source)["error"]["code"],
        "task_conflict"
    );
    assert_eq!(fs::read(root.join("journal.jsonl")).unwrap(), before);
    let applied = client.call("task_import", apply.clone());
    assert_eq!(applied["ok"], true, "{applied}");
    assert_eq!(applied["data"]["revision"], 2);
    assert_eq!(
        client.call("task_import_preview", apply)["error"]["code"],
        "task_conflict"
    );
    assert!(client.close().success());
}

fn snapshot(reply: &Value) -> Value {
    let instructions = reply["result"]["instructions"].as_str().unwrap();
    let line = instructions
        .lines()
        .find(|line| line.starts_with('{'))
        .unwrap();
    serde_json::from_str(line).unwrap()
}

/// Adds four notes through the CLI, starting at `revision`.
fn add_notes(root: &std::path::Path, workspace: &str, revision: u64) {
    for (revision, text) in
        (revision..).zip(["First note", "Second note", "Third note", "Fourth note"])
    {
        let noted = call(
            root,
            &[
                "task",
                "note",
                "add",
                "-w",
                workspace,
                "--if-revision",
                &revision.to_string(),
                "--text",
                text,
            ],
        );
        assert_eq!(noted["ok"], true, "{noted}");
    }
}

#[test]
fn current_task_is_present_on_both_connection_paths_and_refreshes_through_tools() {
    for version in ["2025-06-18", "2025-11-25"] {
        let temp = TempDir::new_in(short_parent()).unwrap();
        let project = temp.path().join("project");
        let root = project_dir(&project);
        let checkout = temp.path().join("audit");
        let nested = checkout.join("backend");
        fs::create_dir_all(&nested).unwrap();
        let attached = call(
            &root,
            &[
                "workspace",
                "attach",
                "audit",
                checkout.to_str().unwrap(),
                "--goal",
                "Resolve dependency audit issues",
                "--description",
                "Make the smallest compatible dependency changes",
                "--check",
                "Focused verification passes",
            ],
        );
        assert_eq!(attached["ok"], true, "{attached}");
        let changed = call(
            &root,
            &[
                "task",
                "update",
                "-w",
                "main",
                "--if-revision",
                "0",
                "--goal",
                "Unrelated root workspace task",
            ],
        );
        assert_eq!(changed["ok"], true, "{changed}");
        add_notes(&root, "audit", 1);
        let before = fs::read(root.join("journal.jsonl")).unwrap();
        let mut client = Client::uninitialized(&root, &nested);
        let discovery = client.modern("server/discover", json!({}));
        let discovered = snapshot(&discovery);
        let initialized = client.initialize(version, json!({}));
        assert_eq!(snapshot(&initialized), discovered);
        assert_eq!(discovered["goal"], "Resolve dependency audit issues");
        assert!(discovered.to_string().len() < 512);
        assert!(discovered.get("notes").is_none());
        assert!(discovered.get("description").is_none());
        let fresh = client.call("task_show", json!({"section":"summary"}));
        assert_eq!(fresh["ok"], true, "{fresh}");
        assert_eq!(
            fresh["data"]["description"],
            "Make the smallest compatible dependency changes"
        );
        assert_eq!(
            fresh["data"]["pending_checks"][0]["text"],
            "Focused verification passes"
        );
        assert_eq!(fresh["data"]["next"]["state"], "no_steps");
        assert_eq!(fresh["data"]["runtime_observation"], "saved");
        assert_eq!(fresh["data"]["notes"][0]["text"], "Fourth note");
        assert_eq!(fresh["data"]["notes"].as_array().unwrap().len(), 3);
        assert_eq!(fresh["data"]["workspace_id"], discovered["workspace_id"]);
        assert_eq!(fresh["data"]["revision"], discovered["revision"]);
        assert_eq!(fs::read(root.join("journal.jsonl")).unwrap(), before);
        assert!(!endpoints(&root).join("manager.sock").exists());
        let changed = client.call(
            "task_update",
            json!({
                "if_revision":fresh["data"]["revision"],
                "description":"Updated scope after connection"
            }),
        );
        assert_eq!(changed["ok"], true, "{changed}");
        let fresh = client.call("task_show", json!({"section":"summary"}));
        assert_eq!(
            fresh["data"]["description"],
            "Updated scope after connection"
        );
        // Discovery is a startup observation; tools always read current content.
        assert_eq!(
            snapshot(&client.modern("server/discover", json!({}))),
            discovered
        );
        assert!(client.close().success());
    }
}

#[test]
fn startup_reads_committed_task_without_contacting_unresponsive_manager_endpoints() {
    use std::os::unix::net::UnixListener;
    let temp = TempDir::new_in(short_parent()).unwrap();
    let project = temp.path().join("project");
    let root = project_dir(&project);
    let checkout = temp.path().join("audit");
    fs::create_dir(&checkout).unwrap();
    let attached = call(
        &root,
        &[
            "workspace",
            "attach",
            "audit",
            checkout.to_str().unwrap(),
            "--goal",
            "Inspect the saved task",
        ],
    );
    assert_eq!(attached["ok"], true, "{attached}");
    let runtime = canonic_supervisor_kit::endpoint::Root::explicit(endpoints(&root)).unwrap();
    runtime.prepare().unwrap();
    let listeners: Vec<_> = [true, false]
        .into_iter()
        .map(|control| {
            let listener = UnixListener::bind(runtime.socket(control)).unwrap();
            listener.set_nonblocking(true).unwrap();
            listener
        })
        .collect();
    let before = fs::read(root.join("journal.jsonl")).unwrap();
    let mut client = Client::uninitialized(&root, &checkout);
    let discovery = client.modern("server/discover", json!({}));
    assert_eq!(snapshot(&discovery)["goal"], "Inspect the saved task");
    assert!(client.close().success());
    for listener in listeners {
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    assert_eq!(fs::read(root.join("journal.jsonl")).unwrap(), before);
}

#[test]
fn offline_task_summary_uses_one_snapshot_with_or_without_a_selector() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let root = project_dir(&temp.path().join("project"));
    let checkout = temp.path().join("audit");
    fs::create_dir(&checkout).unwrap();
    call(
        &root,
        &["workspace", "attach", "audit", checkout.to_str().unwrap()],
    );

    for (name, selector) in [("explicit", &["-w", "audit"][..]), ("implicit", &[][..])] {
        let trace = temp.path().join(name);
        let output = command(&root)
            .current_dir(&checkout)
            .env("HUB_TRACE", &trace)
            .args(["task", "show", "--section", "summary"])
            .args(selector)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(summary["data"]["runtime_observation"], "saved", "{summary}");
        let trace: Value = serde_json::from_slice(&fs::read(trace).unwrap()).unwrap();
        let reads: u64 = trace["phases"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|phase| phase["phase"].as_str().unwrap().ends_with("state.snapshot"))
            .map(|phase| phase["calls"].as_u64().unwrap())
            .sum();
        assert_eq!(reads, 1, "{name}: {trace}");
    }
    assert!(!endpoints(&root).join("manager.sock").exists());
}

#[test]
fn removed_task_summary_uses_the_committed_tombstone() {
    let mut manager = Manager::new();
    manager.attach();
    let removed = call(&manager.root, &keep_all("acme"));
    let id = removed["data"]["workspace"]["id"].as_str().unwrap();
    let args = ["task", "show", "--section", "summary", "-w", id];
    let online = call(&manager.root, &args);
    assert_eq!(online["data"]["runtime_state"], "removed", "{online}");
    assert_eq!(online["data"]["runtime_observation"], "saved", "{online}");
    manager.stop();
    assert_eq!(call(&manager.root, &args), online);
}

#[test]
fn task_summary_keeps_the_workspace_id_when_another_workspace_uses_it_as_a_name() {
    let manager = Manager::new();
    manager.attach();
    let workspace = call(&manager.root, &["workspace", "show", "-w", "acme"]);
    let id = workspace["data"]["id"].as_str().unwrap();
    let goal = "Keep the original workspace";
    call(
        &manager.root,
        &[
            "task",
            "update",
            "-w",
            "acme",
            "--if-revision",
            "0",
            "--goal",
            goal,
        ],
    );
    let neighbor = manager.checkout.with_file_name("neighbor");
    fs::create_dir(&neighbor).unwrap();
    call(
        &manager.root,
        &["workspace", "attach", id, neighbor.to_str().unwrap()],
    );

    let mut client = Client::uninitialized(&manager.root, &manager.checkout);
    let started = snapshot(&client.initialize("2025-11-25", json!({})));
    assert_eq!(started["workspace_id"], id, "{started}");
    assert_eq!(started["goal"], goal, "{started}");
    for arguments in [
        json!({"section":"summary", "workspace":"acme"}),
        json!({"section":"summary"}),
    ] {
        let summary = client.call("task_show", arguments);
        assert_eq!(summary["data"]["workspace_id"], id, "{summary}");
        assert_eq!(summary["data"]["goal"], goal, "{summary}");
        assert_eq!(summary["data"]["runtime_observation"], "live", "{summary}");
    }
    assert!(client.close().success());
}

#[test]
fn absent_project_keeps_discovery_and_docs_available_without_creating_state() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let mut client = Client::uninitialized(&temp.path().join("state"), temp.path());
    let discovery = client.modern("server/discover", json!({}));
    let instructions = discovery["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("project_required"), "{instructions}");
    assert!(instructions.contains("task_show"));
    client.initialize("2025-11-25", json!({}));
    assert_eq!(client.call("docs_list", json!({}))["ok"], true);
    assert!(!temp.path().join(".hub").exists());
    assert!(client.close().success());
}
