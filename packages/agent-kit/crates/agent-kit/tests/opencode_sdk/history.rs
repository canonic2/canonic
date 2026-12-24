use super::{inventory::read, *};
use canonic_agent_kit::opencode::api::session::{Action, RevertSnapshot, Settlement};
use serde_json::Value;

async fn messages(host: &mut Host, session: &str) -> Vec<Value> {
    let key = json!({"sessionID":session});
    let page = read(host, "session.message.list", &key).await;
    page["data"].as_array().unwrap().clone()
}

fn user<'a>(rows: &'a [Value], text: &str) -> Option<&'a Value> {
    rows.iter()
        .find(|m| m["type"] == "user" && m["text"] == text)
}

async fn settle(host: &mut Host, session: &str, message: &str, mode: Settlement) {
    let available = host
        .inspect(&[
            "session.revert.clear",
            "session.revert.commit",
            "session.get",
        ])
        .await
        .unwrap();
    assert!(available.values().all(Option::is_some));
    let (op, args) = RevertSnapshot::stage(session, message, false).unwrap();
    let staged = read(host, op, &args).await;
    assert!(staged["messageID"] == message && staged["files"] == json!([]));
    let key = json!({"sessionID":session});
    let detail = read(host, "session.get", &key).await;
    let review = RevertSnapshot::from_info(&detail).unwrap().unwrap();
    assert!(review.detail() == &staged);
    if matches!(mode, Settlement::Clear) {
        // Ask the installed server to choose its default full-fork boundary.
        let fork = read(host, "session.fork", &key).await;
        assert_eq!(
            fork["fork"]["boundary"],
            json!({"type":"before","messageID":message})
        );
        let copied = messages(host, fork["id"].as_str().unwrap()).await;
        assert!(user(&copied, "first fixture question").is_some());
        assert!(user(&copied, "second fixture question").is_none());
        let remove = json!({"sessionID":fork["id"]});
        offline_call(host, "session.remove", &remove).await;
    }
    let latest = read(host, "session.get", &key).await;
    let (op, args) = review.settle(mode, &latest).unwrap();
    assert!(offline_call(host, op, &args).await == Output::Undefined);
    let current = read(host, "session.get", &key).await;
    assert!(RevertSnapshot::from_info(&current).unwrap().is_none());
}

pub(super) async fn compare(host: &mut Host, location: &Value) {
    let input = json!({"title":"history","location":location});
    let origin = read(host, "session.create", &input).await;
    let session = origin["id"].as_str().unwrap();
    let key = json!({"sessionID":session});
    for text in ["first fixture question", "second fixture question"] {
        let input = json!({"sessionID":session,"text":text});
        offline_call(host, "session.prompt", &input).await;
        let (op, args) = Action::Wait.operation(session).unwrap();
        offline_call(host, op, &args).await;
        let state = read(host, "session.get", &key).await;
        assert!(state["outcome"] == "succeeded");
    }
    let rows = messages(host, session).await;
    let second = user(&rows, "second fixture question").unwrap();
    let message = second["id"].as_str().unwrap();
    let query = json!({"sessionID":session,"messageID":message});
    assert!(&read(host, "session.message.get", &query).await == second);
    assert!(read(host, "session.diff", &key).await == json!([]));
    let branch = json!({"sessionID":session,"before":message});
    let fork = read(host, "session.fork", &branch).await;
    assert!(fork["id"] != session && fork["fork"]["sessionID"] == session);
    assert!(fork["fork"]["boundary"] == json!({"type":"before","messageID":message}));
    let copied = messages(host, fork["id"].as_str().unwrap()).await;
    assert!(user(&copied, "first fixture question").is_some());
    assert!(user(&copied, "second fixture question").is_none());

    let query = json!({"sessionID":session,"prompt":"transient fixture question"});
    let generated = read(host, "session.generate", &query).await;
    assert!(generated["text"] == "offline answer");
    assert!(messages(host, session).await == rows);
    settle(host, session, message, Settlement::Clear).await;
    assert!(messages(host, session).await == rows);
    settle(host, session, message, Settlement::Commit).await;
    let after = messages(host, session).await;
    assert!(user(&after, "first fixture question").is_some());
    assert!(user(&after, "second fixture question").is_none());
    assert!(messages(host, fork["id"].as_str().unwrap()).await == copied);
    let page = read(
        host,
        "session.list",
        &json!({"directory":location["directory"],"limit":1}),
    )
    .await;
    assert!(page["data"].as_array().unwrap().len() == 1);
    let cursor = page["cursor"]["next"].as_str().unwrap();
    let next = read(host, "session.list", &json!({"cursor":cursor,"limit":1})).await;
    assert!(next["data"].as_array().unwrap().len() == 1);
    assert!(next["data"][0]["id"] != page["data"][0]["id"]);
    for id in [&page["data"][0]["id"], &next["data"][0]["id"]] {
        assert!(id == session || *id == fork["id"]);
    }
}
