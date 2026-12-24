use super::{
    inventory::{apply, read},
    *,
};
use canonic_agent_kit::opencode::api::session::{Action, Delivery, ReadMarker, Relocation};
use serde_json::Value;

async fn moves(host: &mut Host, location: &Value, next: &Value) -> Value {
    let source = read(host, "session.create", &json!({"location":location})).await;
    let id = source["id"].as_str().unwrap();
    let key = json!({"sessionID":id});
    let destination = read(host, "location.get", &json!({"location":next})).await;
    let plan = Relocation::prepare(&source, &destination, Delivery::Queue, |from, to| {
        from["location"] == *location && to["directory"] == next["directory"]
    })
    .unwrap();

    // Hold the real model request in Rust until after the move receipt.
    let input = json!({"sessionID":id, "text":"move fixture question"});
    offline_call(host, "session.prompt", &input).await;
    let request = loop {
        if let Some(request) = model_request(host).await {
            break request;
        }
    };
    let current = read(host, "session.get", &key).await;
    let (op, input) = plan.operation(&current).unwrap();
    assert!(offline_call(host, op, &input).await == Output::Undefined);
    assert!(
        !plan
            .confirmed(&read(host, "session.get", &key).await)
            .unwrap()
    );
    let queue = read(host, "session.inbox.list", &key).await;
    assert!(queue[0]["type"] == "move" && queue[0]["delivery"] == "queue");
    answer_model(host, &request).await;
    let wait = host
        .start(
            Target::Operation("experimental.session.wait"),
            Input::Json(&key),
            &Headers::new(),
        )
        .await
        .unwrap();
    let mut extra = false;
    pump(host, &wait, &mut extra).await;
    let moved = read(host, "session.get", &key).await;
    assert!(plan.confirmed(&moved).unwrap());
    assert!(read(host, "session.inbox.list", &key).await == json!([]));
    moved
}

async fn mark(host: &mut Host, moved: &Value) {
    let id = moved["id"].as_str().unwrap();
    let key = json!({"sessionID":id});
    let marker = ReadMarker::unread(moved).unwrap().expect("new idle turn");
    let idle = moved["time"]["idle"].as_u64().unwrap();
    apply(host, id, Action::MarkViewed(idle + 1)).await;
    assert!(
        !marker
            .confirmed(&read(host, "session.get", &key).await)
            .unwrap()
    );
    let (op, input) = marker.operation().unwrap();
    assert!(offline_call(host, op, &input).await == Output::Undefined);
    let viewed = read(host, "session.get", &key).await;
    assert!(marker.confirmed(&viewed).unwrap());
    assert!(ReadMarker::unread(&viewed).unwrap().is_none());
    assert_eq!(viewed["time"]["updated"], moved["time"]["updated"]);
}

async fn return_tree(host: &mut Host, parent: &Value, location: &Value) {
    let child = read(host, "session.create", &json!({"parentID":parent["id"]})).await;
    assert_eq!(child["location"], parent["location"]);
    let destination = read(host, "location.get", &json!({"location":location})).await;
    let plan = |from| {
        Relocation::prepare(from, &destination, Delivery::Steer, |_, to| {
            to["directory"] == location["directory"] && child["parentID"] == parent["id"]
        })
        .unwrap()
    };
    let root = plan(parent);
    let linked = plan(&child);
    let get = |info: &Value| json!({"sessionID":info["id"]});
    let (op, input) = root
        .operation(&read(host, "session.get", &get(parent)).await)
        .unwrap();
    assert!(offline_call(host, op, &input).await == Output::Undefined);
    for (change, info) in [(root, parent), (linked, &child)] {
        assert!(
            change
                .confirmed(&read(host, "session.get", &get(info)).await)
                .unwrap()
        );
    }
}

pub(super) async fn compare(host: &mut Host, root: &Path, location: &Value) {
    let directory = root.join("next");
    std::fs::create_dir(&directory).unwrap();
    let next = json!({"directory":directory});
    let moved = tokio::time::timeout(Duration::from_secs(15), moves(host, location, &next))
        .await
        .expect("active move");
    mark(host, &moved).await;
    return_tree(host, &moved, location).await;
}
