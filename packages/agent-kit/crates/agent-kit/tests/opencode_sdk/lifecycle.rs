use super::{
    inventory::{apply, read},
    recovery::log,
    *,
};
use canonic_agent_kit::opencode::api::session::{
    Action, Compaction, Delivery, Input as Kind, Journal, Outcome, Progress,
};
use serde_json::Value;

pub(super) async fn admit(host: &mut Host, session: &str, kind: Kind, input: Value) -> Journal {
    let (method, fields, journal) = kind.admit(session, input, |_| true).unwrap();
    let receipt = read(host, method, &fields).await;
    journal.check_receipt(&receipt).unwrap();
    journal
}

pub(super) async fn compact(host: &mut Host, location: &Value) {
    let record = read(
        host,
        "session.create",
        &json!({"location":location,"title":"manual summary"}),
    )
    .await;
    let id = record["id"].as_str().unwrap();
    let key = json!({"sessionID":id});
    let input = json!({"sessionID":id,"text":"summary fixture question"});
    offline_call(host, "session.prompt", &input).await;
    apply(host, id, Action::Wait).await;
    let start = read(host, "session.get", &key).await;
    assert!(start["outcome"] == "succeeded" && start.get("revert").is_none());
    let mut journal = admit(
        host,
        id,
        Kind::Compaction,
        json!({"id":"msg_compact","delivery":"steer"}),
    )
    .await;
    apply(host, id, Action::Wait).await;
    log(host, &mut journal, false).await;
    let saved = serde_json::to_vec(&journal).unwrap();
    let restored: Journal = serde_json::from_slice(&saved).unwrap();
    let (method, input) = restored
        .compaction_operation()
        .expect("delivered compaction");
    let message = read(host, method, &input).await;
    let Compaction::Completed {
        summary,
        native: None,
    } = restored.compaction(&message).unwrap()
    else {
        panic!("manual summary did not complete")
    };
    assert!(summary.contains("Retain the offline checkpoint."));
    let context = read(host, "session.context", &key).await;
    assert!(context[0]["type"] == "compaction" && context[0]["id"] == restored.message());
    let report = read(host, "experimental.session.contextUsage", &key).await;
    assert!(report["compacted"] == true && report["compactionCount"] == 1);
    let page = read(host, "session.message.list", &key).await;
    assert!(
        page["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["text"] == "summary fixture question")
    );
}

async fn queued_reference(host: &mut Host, id: &str) {
    use canonic_agent_kit::opencode::mentions::{Pick, Target, expand, reopen};

    let pick = Pick {
        offset: 3,
        target: Target::Model {
            provider: "catalog".into(),
            id: "second".into(),
            name: "Fast".into(),
        },
    };
    let draft = json!({"id":"msg_catalog","text":"💡 @Fast","resume":false,"delivery":"queue"});
    let body = expand(draft, vec![pick.clone()]).unwrap();
    let mut journal = admit(host, id, Kind::User, body).await;
    log(host, &mut journal, false).await;
    let key = json!({"sessionID":id});
    let queue = read(host, "session.inbox.list", &key).await;
    let row = queue
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == journal.message())
        .expect("queued reference");
    assert_eq!(row["payload"]["text"], "💡 @catalog/second");
    let (editor, picks) = reopen(row["payload"].clone()).unwrap();
    assert!(picks == [pick]);
    assert_eq!(editor["text"], "💡 @Fast");
    assert_eq!(
        read(host, "session.get", &key).await["model"]["id"],
        "sample"
    );
    let (op, args) = journal.inbox_operation(None).unwrap();
    offline_call(host, op, &args).await;
    log(host, &mut journal, false).await;
    assert_eq!(journal.progress(), Progress::Cancelled);
}

async fn steer(host: &mut Host, id: &str) {
    let mut journal = admit(
        host,
        id,
        Kind::User,
        json!({"id":"msg_steer","delivery":"queue","resume":false,"text":"steer fixture question"}),
    )
    .await;
    log(host, &mut journal, false).await;
    assert_eq!(journal.progress(), Progress::Pending(Delivery::Queue));
    let (op, args) = journal.inbox_operation(Some(Delivery::Steer)).unwrap();
    assert!(offline_call(host, op, &args).await == Output::Undefined);
    apply(host, id, Action::Wait).await;
    log(host, &mut journal, false).await;
    assert_eq!(journal.progress(), Progress::Finished(Outcome::Succeeded));
    let Output::Json(active) = offline_request(host, "session.active", Input::Omitted).await else {
        panic!("active sessions")
    };
    assert!(!active.as_object().unwrap().contains_key(id));

    let mut notice = admit(
        host,
        id,
        Kind::Synthetic,
        json!({"id":"msg_note","text":"private note","resume":false,"delivery":"queue"}),
    )
    .await;
    log(host, &mut notice, false).await;
    let (op, args) = notice.inbox_operation(None).unwrap();
    offline_call(host, op, &args).await;
    log(host, &mut notice, false).await;
    assert_eq!(notice.progress(), Progress::Cancelled);
}

pub(super) async fn controls(host: &mut Host, location: &Value) {
    let record = read(host, "session.create", &json!({"location":location})).await;
    let id = record["id"].as_str().unwrap();
    let key = json!({"sessionID":id});
    let model = json!({"id":"sample","providerID":"offline"});
    apply(host, id, Action::SwitchModel(model)).await;
    apply(host, id, Action::SwitchAgent("plan")).await;
    let env = std::collections::BTreeMap::from([("EXAMPLE_VAR".into(), "local".into())]);
    apply(host, id, Action::ReplaceEnvironment(&env)).await;
    let edit = json!({"title":"example","metadata":{"tag":"sample"}});
    apply(host, id, Action::Update(edit)).await;
    let selected = read(host, "session.get", &key).await;
    assert!(selected["agent"] == "plan");
    assert!(selected["model"] == json!({"id":"sample","providerID":"offline","variant":"default"}));
    assert!(selected["title"] == "example" && selected["metadata"]["tag"] == "sample");
    queued_reference(host, id).await;
    steer(host, id).await;
    let done = read(host, "session.get", &key).await;
    let idle = done["time"]["idle"].as_u64().expect("idle after steering");
    apply(host, id, Action::MarkViewed(idle)).await;
    assert!(read(host, "session.get", &key).await["time"]["viewed"] == idle);
    let shell = json!({"id":"msg_shell","command":"/usr/bin/printenv EXAMPLE_VAR"});
    apply(host, id, Action::Shell(shell)).await;
    let item = read(
        host,
        "session.message.get",
        &json!({"sessionID":id,"messageID":"msg_shell"}),
    )
    .await;
    assert!(item["type"] == "shell" && item["exit"] == 0 && item["output"]["output"] == "local\n");
    apply(
        host,
        id,
        Action::ReplaceEnvironment(&std::collections::BTreeMap::new()),
    )
    .await;
    for archived in [true, false] {
        apply(host, id, Action::Update(json!({"archived":archived}))).await;
        let current = read(host, "session.get", &key).await;
        assert_eq!(current["time"]["archived"].is_number(), archived);
    }
}
