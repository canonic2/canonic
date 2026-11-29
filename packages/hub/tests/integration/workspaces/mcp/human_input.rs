//! Hub protocol regressions for retained selections and approvals.

use super::*;

fn fixture() -> (TempDir, Client) {
    let temp = setup_fixture();
    let project = temp.path().canonicalize().unwrap();
    fs::create_dir_all(project.join(".hub/mcp")).unwrap();
    fs::create_dir(project.join("home")).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(
        project.join(".hub/mcp/acme.yml"),
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n",
    )
    .unwrap();
    let client = connect(&project);
    (temp, client)
}

fn connect(project: &Path) -> Client {
    let mut client = Client::launch(
        &project.join("absent-state"),
        project,
        Some(&project.join("home")),
    );
    client.initialize("2025-11-25", json!({"elicitation":{"form":{}}}));
    client
}

fn destination(project: &TempDir) -> PathBuf {
    project.path().join(".codex/config.toml")
}

fn expect_form(reply: &Value) {
    assert_eq!(reply["method"], "elicitation/create", "{reply}");
}

fn pending(client: &mut Client, arguments: &Value) -> Value {
    let reply = client.modern("tools/call", json!({"name":"setup","arguments":arguments}));
    assert_eq!(reply["result"]["resultType"], "input_required", "{reply}");
    reply["result"]["requestState"].clone()
}

fn setup_retry(arguments: &Value, state: &Value, responses: Value) -> Value {
    let mut retry = json!({"name":"setup","arguments":arguments,"requestState":state});
    retry["inputResponses"] = responses;
    retry
}

fn waits_past_former_limit() {
    // This ignored check crosses Hub's former five-minute store expiry on an
    // actual monotonic clock. No clock or timeout override is needed in Hub.
    std::thread::sleep(Duration::from_secs(301));
}

fn legacy_answers_after_former_limit() {
    let (guided_project, mut guided) = fixture();
    let (direct_project, mut direct) = fixture();
    let guided_id = guided.request("setup", json!({"select":true}));
    let selection = guided.recv();
    expect_form(&selection);
    let direct_id = direct.request("setup", json!({"agents":["codex"]}));
    let confirmation = direct.recv();
    expect_form(&confirmation);

    waits_past_former_limit();

    guided.send(&json!({"jsonrpc":"2.0","id":selection["id"],"result":{
        "action":"accept","content":{"agents":["codex"]}
    }}));
    let reviewed = guided.recv();
    expect_form(&reviewed);
    assert!(!destination(&guided_project).exists());
    assert!(!destination(&direct_project).exists());

    direct.answer(&confirmation, "accept");
    let applied = direct.result(direct_id);
    assert_eq!(applied["ok"], true, "{applied}");
    guided.answer(&reviewed, "accept");
    let applied = guided.result(guided_id);
    assert_eq!(applied["ok"], true, "{applied}");
    for project in [&guided_project, &direct_project] {
        assert!(
            fs::read_to_string(destination(project))
                .unwrap()
                .contains("acme-mcp")
        );
    }
    assert!(guided.close().success());
    assert!(direct.close().success());
}

fn modern_answers_after_former_limit() {
    let (guided_project, mut guided) = fixture();
    let (direct_project, mut direct) = fixture();
    let guided_args = json!({"select":true});
    let direct_args = json!({"agents":["codex"]});
    let selection = pending(&mut guided, &guided_args);
    let confirmation = pending(&mut direct, &direct_args);

    waits_past_former_limit();

    let reviewed = guided.modern(
        "tools/call",
        setup_retry(
            &guided_args,
            &selection,
            json!({"selection":{"action":"accept","content":{"agents":["codex"]}}}),
        ),
    );
    assert_eq!(
        reviewed["result"]["resultType"], "input_required",
        "{reviewed}"
    );
    assert!(!destination(&guided_project).exists());
    assert!(!destination(&direct_project).exists());

    let accepted = json!({"confirmation":{"action":"accept"}});
    let direct_retry = setup_retry(&direct_args, &confirmation, accepted.clone());
    let applied = direct.modern("tools/call", direct_retry.clone());
    assert_eq!(
        applied["result"]["structuredContent"]["ok"], true,
        "{applied}"
    );
    assert_eq!(
        direct.modern("tools/call", direct_retry)["error"]["code"],
        -32602
    );

    let applied = guided.modern(
        "tools/call",
        setup_retry(&guided_args, &reviewed["result"]["requestState"], accepted),
    );
    assert_eq!(
        applied["result"]["structuredContent"]["ok"], true,
        "{applied}"
    );
    for project in [&guided_project, &direct_project] {
        assert!(
            fs::read_to_string(destination(project))
                .unwrap()
                .contains("acme-mcp")
        );
    }
    assert!(guided.close().success());
    assert!(direct.close().success());
}

#[test]
#[ignore = "holds disposable legacy and modern MCP prompts past their former five-minute limits"]
fn human_input_lifetime_hub_answers_after_the_former_five_minute_limit() {
    std::thread::scope(|scope| {
        let legacy = scope.spawn(legacy_answers_after_former_limit);
        modern_answers_after_former_limit();
        legacy.join().unwrap();
    });
}

#[test]
fn human_input_lifetime_selection_capacity_is_reusable_and_connection_bound() {
    let (project, mut client) = fixture();
    let args = json!({"select":true});
    let first = pending(&mut client, &args);
    let original_id = client.next;
    for _ in 1..32 {
        pending(&mut client, &args);
    }
    let refused = client.modern("tools/call", json!({"name":"setup","arguments":args}));
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"], "selection_capacity",
        "{refused}"
    );

    // The old RPC already returned its form. This notification cannot revoke
    // the separate selection, so its explicit cancel must still settle it.
    client.send(&json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":original_id}}));
    let cancelled = client.modern(
        "tools/call",
        setup_retry(&args, &first, json!({"selection":{"action":"cancel"}})),
    );
    assert_eq!(
        cancelled["result"]["structuredContent"]["error"]["code"], "cancelled",
        "{cancelled}"
    );
    let accepted = json!({"selection":{"action":"accept","content":{"agents":["codex"]}}});
    let replay = client.modern("tools/call", setup_retry(&args, &first, accepted.clone()));
    assert_eq!(replay["error"]["code"], -32602, "{replay}");
    let open_at_disconnect = pending(&mut client, &args);
    assert!(client.close().success());

    let mut replacement = connect(project.path());
    let foreign = replacement.modern(
        "tools/call",
        setup_retry(&args, &open_at_disconnect, accepted),
    );
    assert_eq!(foreign["error"]["code"], -32602, "{foreign}");
    pending(&mut replacement, &args);
    assert!(!destination(&project).exists());
    assert!(replacement.close().success());
}

#[test]
fn human_input_lifetime_a_late_legacy_answer_cannot_publish_after_cancellation() {
    let (project, mut client) = fixture();
    let id = client.request("setup", json!({"select":true}));
    let selection = client.recv();
    expect_form(&selection);
    client.send(&json!({"jsonrpc":"2.0","id":selection["id"],"result":{
        "action":"accept","content":{"agents":["codex"]}
    }}));
    let approval = client.recv();
    expect_form(&approval);
    client.send(
        &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}}),
    );
    let withdrawn = client.recv();
    assert_eq!(
        withdrawn["method"], "notifications/cancelled",
        "{withdrawn}"
    );
    assert_eq!(
        withdrawn["params"]["requestId"], approval["id"],
        "{withdrawn}"
    );
    client.answer(&approval, "accept");
    client.send(&json!({"jsonrpc":"2.0","id":"after-cancel","method":"ping"}));
    let ping = client.recv();
    assert_eq!(ping["id"], "after-cancel", "{ping}");
    assert!(!destination(&project).exists());

    let fresh_id = client.request("setup", json!({"agents":["codex"]}));
    let fresh = client.recv();
    expect_form(&fresh);
    client.answer(&fresh, "accept");
    let applied = client.result(fresh_id);
    assert_eq!(applied["ok"], true, "{applied}");
    assert!(
        fs::read_to_string(destination(&project))
            .unwrap()
            .contains("acme-mcp")
    );
    assert!(client.close().success());
}
