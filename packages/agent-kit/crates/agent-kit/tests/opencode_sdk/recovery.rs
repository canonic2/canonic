use super::*;
use canonic_agent_kit::opencode::api::{
    events::Event,
    session::{Delivery, Input as Kind, Journal, Outcome, Progress},
};
use serde_json::Value;

async fn create(client: &mut Host, location: &Value) -> String {
    let input = json!({"location":location, "title":"before"});
    let Output::Json(info) = offline_call(client, "session.create", &input).await else {
        panic!("new session")
    };
    info["id"].as_str().unwrap().into()
}

pub(super) async fn receive(client: &mut Host, ticket: &Ticket, kind: &str) -> Event {
    let Poll::Item(Output::Json(value)) = result(client, ticket).await else {
        panic!("missing {kind} notification")
    };
    let event = Event::parse(value).expect("SDK event envelope");
    assert_eq!(event.kind(), kind);
    event
}

pub(super) async fn events(client: &mut Host, location: &Value) {
    let opened = client
        .start(
            Target::Events(&["session.created"]),
            Input::Omitted,
            &Headers::new(),
        )
        .await
        .unwrap();
    let first = receive(client, &opened, "server.connected").await;
    let renamed = client
        .start(
            Target::Events(&["session.renamed"]),
            Input::Omitted,
            &Headers::new(),
        )
        .await
        .unwrap();
    let second = receive(client, &renamed, "server.connected").await;
    assert_eq!(first.raw()["id"], second.raw()["id"]);
    let id = create(client, location).await;
    let created = receive(client, &opened, "session.created").await;
    assert_eq!(created.raw()["data"]["sessionID"], id);
    client.cancel(&opened).await.unwrap();
    let update = json!({"sessionID":id,"title":"after"});
    offline_call(client, "session.update", &update).await;
    let changed = receive(client, &renamed, "session.renamed").await;
    assert_eq!(changed.raw()["data"], update);
    client.cancel(&renamed).await.unwrap();

    let reconnected = client
        .start(
            Target::Events(&["session.renamed"]),
            Input::Omitted,
            &Headers::new(),
        )
        .await
        .unwrap();
    receive(client, &reconnected, "server.connected").await;
    let key = json!({"sessionID":id});
    let Output::Json(latest) = offline_call(client, "session.get", &key).await else {
        panic!("refresh session")
    };
    assert_eq!(latest["title"], "after");
    let update = json!({"sessionID":id,"title":"new connection"});
    offline_call(client, "session.update", &update).await;
    let current = receive(client, &reconnected, "session.renamed").await;
    assert_eq!(current.raw()["data"], update);
    client.cancel(&reconnected).await.unwrap();
    offline_call(client, "session.remove", &key).await;
}

pub(super) async fn log(client: &mut Host, journal: &mut Journal, interrupt: bool) {
    let (name, key) = journal.log_operation(interrupt).expect("resume cursor");
    let ticket = client
        .start(Target::Operation(name), Input::Json(&key), &Headers::new())
        .await
        .unwrap();
    let mut synced = false;
    loop {
        match result(client, &ticket).await {
            Poll::Item(Output::Json(event)) => {
                assert!(!synced);
                synced = journal.accept(&event, |_, _| true).unwrap_or_else(|_| {
                    let kind = match event["type"].as_str() {
                        Some("session.created") => "creation",
                        Some("log.synced") => "sync",
                        Some(name) if name.starts_with("session.inbox.") => "queue",
                        Some(name) if name.starts_with("session.") => "session",
                        _ => "other",
                    };
                    let stamp = &event["durable"];
                    let seq = stamp["seq"].as_u64().or_else(|| event["seq"].as_u64());
                    let aggregate = stamp["aggregateID"] == journal.session() || event["aggregateID"] == journal.session();
                    let scoped = event["data"]["sessionID"] == journal.session();
                    let valid_id = event["id"].as_str().is_some_and(|s| s.starts_with("evt_"));
                    panic!("rejected {kind}, seq {seq:?} after {:?}, progress {:?}, match {aggregate}/{scoped}/{valid_id}", journal.after(), journal.progress());
                });
                if interrupt {
                    assert!(!synced);
                    client.cancel(&ticket).await.unwrap();
                    return;
                }
            }
            Poll::Complete(_) if synced => break,
            _ => panic!("incomplete session log"),
        }
    }
}

pub(super) async fn recovery(
    command: impl Fn() -> Command,
    module: &Path,
    mode: Mode<'_>,
    project: &Path,
) {
    let mut client = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let id = create(&mut client, &json!({"directory":project})).await;
    let queued = json!({"id":"msg_queued","text":"defer","delivery":"queue","resume":false});
    let mut saved = Vec::new();
    let (op, args, journal) = Kind::User
        .admit(&id, queued, |initial| {
            saved = serde_json::to_vec(initial).unwrap();
            true
        })
        .unwrap();
    let Output::Json(receipt) = offline_call(&mut client, op, &args).await else {
        panic!("inbox receipt")
    };
    journal.check_receipt(&receipt).unwrap();
    assert_eq!(journal.progress(), Progress::Unconfirmed);
    let mut journal: Journal = serde_json::from_slice(&saved).unwrap();
    log(&mut client, &mut journal, true).await;
    let saved = serde_json::to_vec(&journal).unwrap();
    client.close().await.unwrap();

    let mut client = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let mut journal: Journal = serde_json::from_slice(&saved).unwrap();
    log(&mut client, &mut journal, false).await;
    assert_eq!(journal.progress(), Progress::Pending(Delivery::Queue));
    let key = json!({"sessionID":id});
    let Output::Json(items) = offline_call(&mut client, "session.inbox.list", &key).await else {
        panic!("pending queue")
    };
    assert_eq!(items[0]["id"], journal.message());
    let (name, input) = journal.inbox_operation(None).unwrap();
    offline_call(&mut client, name, &input).await;
    log(&mut client, &mut journal, false).await;
    assert_eq!(journal.progress(), Progress::Cancelled);
    let body = json!({"id":"msg_active","text":"fixture question"});
    let (op, args, mut next) = Kind::User.admit(&id, body, |_| true).unwrap();
    offline_call(&mut client, op, &args).await;
    offline_call(&mut client, "experimental.session.wait", &key).await;
    log(&mut client, &mut next, false).await;
    assert_eq!(next.progress(), Progress::Finished(Outcome::Succeeded));
    client.close().await.unwrap();
}
