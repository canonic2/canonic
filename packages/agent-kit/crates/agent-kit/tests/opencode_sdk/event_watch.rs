//! Create the watch through the actual local tool. A remote automation
//! request has no session invocation and cannot approve the publisher.
use super::{inventory::read, *};
use canonic_agent_kit::opencode::api::{
    automation::{Change, Event, Filter},
    mcp::Status,
};
use serde_json::Value;

pub(super) fn configure(config: &mut Value) {
    config["providers"]["offline"]["models"]["sample"]["capabilities"] = json!({"tools":true});
    config["experimental"] = json!({"full_codemode":true,"codemode_repl":false});
    config["permissions"] = json!([
        {"action":"execute","resource":"*","effect":"allow"},
        {"action":"opencode_watch_mcp_event","resource":"fixture","effect":"allow"}
    ]);
}

async fn delivered(host: &mut Host, key: &Value, run: u64) -> Value {
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let list = read(host, "experimental.automation.list", key).await;
            let rows = list.as_array().unwrap();
            assert_eq!(rows.len(), 1, "local event watch registration");
            let item = &rows[0];
            assert!(item["status"] == "active", "watch paused during delivery");
            // The native scheduler omits the flag when the watch is idle.
            if item["runCount"] == run && item.get("running").is_none() {
                assert!(item["lastOutcome"] == "fired", "event admission");
                break item.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("event delivery {run}"))
}

pub(super) async fn compare(host: &mut Host, project: &Path, program: &Path) {
    let publisher = project.join("watch.mjs");
    std::fs::write(&publisher, include_bytes!("../fixtures/opencode-watch.mjs")).unwrap();
    let payload =
        json!({"summary":"note\u{202e} \n delivered","text":"```\n\u{85}\u{2028}\u{2029}"});
    let timestamp = "2026-01-01T00:00:00.123Z";
    let location = json!({"directory":project});
    let input = json!({"server":"fixture","location":location,"config":{
        "type":"local","command":[program,publisher,timestamp,payload.to_string()],
        "cwd":project,"protocol":"2026-07-28","pool":false
    }});
    let session = read(
        host,
        "session.create",
        &json!({"location":location,"title":"watch"}),
    )
    .await;
    let id = session["id"].as_str().unwrap();
    let key = json!({"sessionID":id});
    offline_call(host, "experimental.mcp.add", &input).await;
    mcp::wait_status(host, &json!({"location":location}), Some(Status::Connected)).await;
    let prompt = json!({"sessionID":id,"text":"watch-event-fixture"});
    offline_call(host, "session.prompt", &prompt).await;
    offline_call(host, "experimental.session.wait", &key).await;

    let scope = Filter {
        session: Some(id),
        directory: Some(project.to_str().unwrap()),
    };
    let first = delivered(host, &key, 1).await;
    let watch = first["id"].as_str().unwrap().to_owned();
    let paused = timers::change(host, scope, first, Change::Pause).await;
    assert!(paused["status"] == "paused" && paused["runCount"] == 1);
    let resumed = timers::change(host, scope, paused, Change::Resume).await;
    assert!(resumed["status"] == "active");
    let second = delivered(host, &key, 2).await;
    let stopped = timers::change(host, scope, second, Change::Pause).await;
    assert!(stopped["id"] == watch && stopped["runCount"] == 2);
    offline_call(host, "experimental.session.wait", &key).await;
    let messages = delegation::chronological(host, id).await;
    let actual: Vec<_> = messages
        .iter()
        .filter(|item| item["metadata"]["automation"]["id"] == watch)
        .collect();
    assert_eq!(actual.len(), 2);
    for (index, event_id) in ["one", "two"].into_iter().enumerate() {
        let message = actual[index];
        let meta = &message["metadata"]["automation"];
        assert!(message["type"] == "synthetic" && meta["trigger"] == "event");
        assert!(meta["server"] == "fixture" && meta["event"] == "updated");
        assert!(meta["run"] == index + 1);
        let event = Event {
            id: event_id,
            timestamp,
            data: &payload,
        };
        let label = event.opencode_description("Watch", "fixture", "updated");
        assert!(message["description"] == label, "native event label");
        let body = event.opencode_prompt("review changes").unwrap();
        assert!(message["text"] == body, "native event envelope");
    }
    let remove = json!({"server":"fixture","location":location});
    offline_call(host, "experimental.mcp.remove", &remove).await;
    mcp::wait_status(host, &json!({"location":location}), None).await;
}
