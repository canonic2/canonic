use super::*;
use canonic_agent_kit::opencode::api::session::{Decision, Review};
use serde_json::Value;

async fn query(client: &mut Host, operation: &str, input: &Value) -> Value {
    let Output::Json(value) = offline_call(client, operation, input).await else {
        panic!("expected result from {operation}")
    };
    value
}

async fn decide(client: &mut Host, session: &str, target: Review<'_>, decision: Decision<'_>) {
    let (read, key) = target.operation(session).unwrap();
    let detail = query(client, read, &key).await;
    let reviewed = target.snapshot(session, detail).unwrap();
    let fresh = query(client, read, &key).await;
    let (name, input) = reviewed.reply(&fresh, decision).unwrap();
    assert!(matches!(
        offline_call(client, name, &input).await,
        Output::Undefined
    ));
}

async fn create(client: &mut Host, location: &Value) -> Value {
    let input = json!({"location":location, "permissions":[
        {"action":"fixture","resource":"*","effect":"ask"},
        {"action":"fixture","resource":"blocked","effect":"deny"}
    ]});
    query(client, "session.create", &input).await
}

pub(super) async fn forms(client: &mut Host, location: &Value) {
    let record = create(client, location).await;
    let session = record["id"].as_str().unwrap();
    let input = json!({"sessionID":session, "title":"Choice", "fields":[
        {"key":"region","type":"string","required":true}
    ]});
    for cancel in [false, true] {
        let info = query(client, "session.form.create", &input).await;
        let id = info["id"].as_str().unwrap();
        let target = Review::Form(id);
        let global = query(client, "form.list", &json!({"location":location})).await;
        assert_eq!(global["location"], *location);
        assert_eq!(global["data"][0]["id"], id);
        let list = query(client, "session.form.list", &json!({"sessionID":session})).await;
        assert_eq!(list[0]["id"], id);
        let answer = json!({"region":"west"});
        let (choice, expected) = if cancel {
            (
                Decision::Cancel(Some("later")),
                json!({"status":"cancelled","message":"later"}),
            )
        } else {
            (
                Decision::Answer(&answer),
                json!({"status":"answered","answer":answer}),
            )
        };
        decide(client, session, target, choice).await;
        let (read, key) = target.operation(session).unwrap();
        let settled = query(client, read, &key).await;
        assert_eq!(settled["state"], expected);
        assert!(target.snapshot(session, settled).is_err());
    }
    let list = query(client, "session.form.list", &json!({"sessionID":session})).await;
    assert_eq!(list, json!([]));
    #[cfg(feature = "relay")]
    super::reviews::compare(client, location, session).await;
}

async fn ask(client: &mut Host, session: &str, resource: &str, effect: &str) -> String {
    let input =
        json!({"sessionID":session,"action":"fixture","resources":[resource],"save":[resource]});
    let result = query(client, "session.permission.create", &input).await;
    assert_eq!(result["effect"], effect);
    result["id"].as_str().unwrap().into()
}

pub(super) async fn pending(client: &mut Host, session: &str) -> Value {
    query(
        client,
        "session.permission.list",
        &json!({"sessionID":session}),
    )
    .await
}

async fn parallel_reviews(client: &mut Host, session: &str) {
    let mut ids = Vec::new();
    for (resource, message) in [("manual", "m1"), ("temporary", "m1"), ("later", "m2")] {
        let input = json!({"sessionID":session,"action":"fixture","resources":[resource],"save":[resource],
            "source":{"type":"tool","messageID":message,"id":resource}});
        let response = query(client, "session.permission.create", &input).await;
        assert_eq!(response["effect"], "ask");
        ids.push(response["id"].as_str().expect("permission ID").to_owned());
    }
    let rows = pending(client, session).await;
    let rows = rows.as_array().expect("permission requests");
    assert_eq!(rows.len(), 3);
    let manual = rows.iter().find(|r| r["id"] == ids[0]).expect("required");
    let temporary = rows.iter().find(|r| r["id"] == ids[1]).expect("no saving");
    assert_eq!(manual["metadata"]["required"], true);
    assert!(manual["save"].is_null() && temporary["save"].is_null());
    decide(
        client,
        session,
        Review::Permission(&ids[0]),
        Decision::Reject(Some("revise")),
    )
    .await;
    let remaining = pending(client, session).await;
    assert_eq!(remaining.as_array().expect("remaining").len(), 1);
    assert_eq!(remaining[0]["id"], ids[2]);
    decide(client, session, Review::Permission(&ids[2]), Decision::Once).await;
}

pub(super) async fn permissions(client: &mut Host, location: &Value) {
    let a = create(client, location).await;
    let b = create(client, location).await;
    let one = a["id"].as_str().unwrap();
    let two = b["id"].as_str().unwrap();
    ask(client, one, "blocked", "deny").await;
    parallel_reviews(client, one).await;
    let first = ask(client, one, "document", "ask").await;
    ask(client, one, "related", "ask").await;
    let other = ask(client, two, "document", "ask").await;
    let all = query(
        client,
        "permission.request.list",
        &json!({"location":location}),
    )
    .await;
    assert_eq!(all["data"].as_array().unwrap().len(), 3);
    decide(
        client,
        one,
        Review::Permission(&first),
        Decision::Reject(Some("revise")),
    )
    .await;
    assert_eq!(pending(client, one).await, json!([]));
    assert_eq!(pending(client, two).await[0]["id"], other);
    decide(client, two, Review::Permission(&other), Decision::Once).await;
    let saved = ask(client, one, "document", "ask").await;
    ask(client, two, "document", "ask").await;
    decide(client, one, Review::Permission(&saved), Decision::Always).await;
    assert_eq!(pending(client, two).await, json!([]));
    ask(client, two, "document", "allow").await;
    let scope = json!({"projectID":a["projectID"]});
    let entries = query(client, "permission.saved.list", &scope).await;
    assert_eq!(entries.as_array().unwrap().len(), 1);
    let id = &entries[0]["id"];
    let patch = json!({"id":id, "resource":"revised"});
    let updated = query(client, "permission.saved.update", &patch).await;
    assert_eq!(updated["id"], *id);
    ask(client, two, "revised", "allow").await;
    ask(client, two, "document", "ask").await;
    let removed = offline_call(client, "permission.saved.remove", &json!({"id":id})).await;
    assert!(matches!(removed, Output::Undefined));
    assert_eq!(
        query(client, "permission.saved.list", &scope).await,
        json!([])
    );
    let last = ask(client, two, "revised", "ask").await;
    decide(
        client,
        two,
        Review::Permission(&last),
        Decision::Reject(None),
    )
    .await;
    assert_eq!(pending(client, two).await, json!([]));
}
