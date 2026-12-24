use super::{
    delegation::chronological,
    inventory::{apply, read},
    *,
};
use canonic_agent_kit::opencode::{api::session::Action, workers};
use serde_json::Value;

pub(super) fn configure(config: &mut Value) {
    config["providers"]["offline"]["models"]["sample"]["capabilities"] = json!({"tools":true});
    config["experimental"] =
        json!({"full_codemode":true,"codemode_agents":true,"codemode_repl":false});
    config["agents"] = json!({"general":{"steps":1}});
    config["permissions"] = json!([
        {"action":"subagent","resource":"general","effect":"allow"},
        {"action":"execute","resource":"*","effect":"allow"}
    ]);
}

pub(super) async fn compare(host: &mut Host, location: &Value, reuse: bool) {
    let parent=read(host,"session.create",&json!({"location":location,"title":"structured result","model":{"providerID":"offline","id":"sample"}})).await;
    let id = parent["id"].as_str().unwrap();
    let prompt = if reuse {
        "worker-root-fixture-reuse"
    } else {
        "worker-root-fixture"
    };
    offline_call(
        host,
        "session.prompt",
        &json!({"sessionID":id,"text":prompt}),
    )
    .await;
    apply(host, id, Action::Wait).await;
    let history = chronological(host, id).await;
    let parts = history
        .iter()
        .filter(|row| row["type"] == "assistant")
        .flat_map(|row| row["content"].as_array().unwrap())
        .collect::<Vec<_>>();
    let tools = parts
        .iter()
        .filter(|part| part["type"] == "tool")
        .collect::<Vec<_>>();
    assert_eq!(tools.len(), 1, "one script");
    assert!(tools[0]["name"] == "execute", "script tool");
    if tools[0]["state"]["status"] != "completed" {
        let error = tools[0]["state"].to_string().to_lowercase();
        let hints = [
            "permission",
            "unavailable",
            "timeout",
            "not defined",
            "subagent",
            "output",
            "model",
            "schema",
            "unknown",
            "denied",
            "unsupported",
            "invalid",
        ]
        .into_iter()
        .filter(|word| error.contains(word))
        .collect::<Vec<_>>();
        panic!("script did not complete, matched {hints:?}");
    }
    let page = read(host, "session.list", &json!({"parentID":id})).await;
    let children = page["data"].as_array().unwrap();
    assert_eq!(children.len(), 1, "one child");
    let child = children[0]["id"].as_str().unwrap();
    let info = read(host, "session.get", &json!({"sessionID":child})).await;
    assert!(info["parentID"] == id && info["agent"] == "general");
    let closed = if reuse {
        workers::closed_worker(child)
    } else {
        workers::closed(child)
    }
    .unwrap();
    assert!(
        info["metadata"]["codemodeAgent"] == closed["codemodeAgent"],
        "closed marker"
    );
    let rows = chronological(host, child).await;
    let answers = rows
        .iter()
        .filter(|row| row["type"] == "assistant")
        .collect::<Vec<_>>();
    assert_eq!(answers.len(), 1 + usize::from(reuse), "one step per ask");
    let after = if reuse {
        Some(answers[0]["id"].as_str().unwrap())
    } else {
        None
    };
    let output = workers::Output::new(json!({"type":"array","items":{"type":"integer"}})).unwrap();
    assert!(
        output.recorded(child, &rows, after).unwrap() == Some(&json!([17, 23])),
        "child output"
    );
    assert!(
        parts
            .iter()
            .any(|part| part["type"] == "text" && part["text"] == "worker-returned"),
        "parent reply"
    );
}
