use super::{
    decisions::pending,
    delegation::chronological,
    inventory::{apply, read},
    *,
};
use canonic_agent_kit::opencode::api::session::{
    Action, Decision, Review,
    side::{self, Action as Side, Metadata},
};
use serde_json::Value;

async fn call(host: &mut Host, session: &str, action: Side<'_>) -> Value {
    let (name, input) = action.operation(session).unwrap();
    read(host, name, &input).await
}

async fn approve_handoff(host: &mut Host, id: &str) {
    let request = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let items = pending(host, id).await;
            if let Some(item) = items.as_array().unwrap().first() {
                break item.clone();
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("pending handoff");
    assert!(request["action"] == "handoff" && request["sessionID"] == id);
    assert!(
        request["metadata"]["required"] == true
            && side::handoff_message(&request, &Value::Null, &Value::Null)
                == Some("reviewed side suggestion")
    );
    let target = Review::Permission(request["id"].as_str().unwrap());
    let (name, input) = target.operation(id).unwrap();
    let reviewed = target.snapshot(id, request.clone()).unwrap();
    let current = read(host, name, &input).await;
    let (name, input) = reviewed.reply(&current, Decision::Once).unwrap();
    assert!(matches!(
        offline_call(host, name, &input).await,
        Output::Undefined
    ));
}

fn reports(rows: &[Value]) -> Vec<&Value> {
    rows.iter()
        .filter(|row| row["type"] == "synthetic" && row["metadata"]["source"] == "btw")
        .collect()
}

pub(super) async fn compare(host: &mut Host, location: &Value) {
    let parent = read(
        host,
        "session.create",
        &json!({"location":location,"model":{"providerID":"offline","id":"sample"}}),
    )
    .await;
    let main = parent["id"].as_str().unwrap();
    offline_call(
        host,
        "session.prompt",
        &json!({"sessionID":main,"text":"side-parent-case"}),
    )
    .await;
    apply(host, main, Action::Wait).await;
    let initial = chronological(host, main).await;
    assert!(reports(&initial).is_empty());
    let question = side::question("/side side-first-case").unwrap();
    let info = call(host, main, Side::Create(question)).await;
    side::validate(main, &info).unwrap();
    assert!(info["title"] == side::title(question) && info["projectID"] == parent["projectID"]);
    let id = info["id"].as_str().unwrap();
    apply(host, id, Action::Wait).await;
    let binding = call(host, id, Side::Metadata).await;
    let meta = Metadata::confirm(&info, &binding).unwrap().unwrap();
    let mut index = side::Index::new(std::num::NonZeroUsize::MIN);
    let lookup = index.begin(&info).unwrap().unwrap();
    assert!(index.finish(lookup, &binding).unwrap());
    assert!(
        index.listed(&parent, None) && !index.listed(&info, None) && index.listed(&info, Some(id))
    );
    assert_eq!(meta.main(), main);
    assert!(meta.model().unwrap()["id"] == "sample");
    let list = call(host, main, Side::List).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert!(list[0]["id"] == id);
    let rows = chronological(host, id).await;
    assert_eq!(meta.questions(id, &rows).unwrap(), [question]);
    let display = side::window(id, &rows, None, true).unwrap();
    assert!(display.offset > 0 && !display.older);
    assert!(
        !display
            .messages
            .iter()
            .any(|r| r["text"] == "side-parent-case")
    );
    assert!(display.messages.iter().any(|r| r["text"] == question));
    assert!(
        display
            .messages
            .iter()
            .any(|r| side::text_finished(r, None))
    );
    assert!(
        rows.iter()
            .any(|row| row["type"] == "user" && row["text"] == "side-parent-case")
    );
    assert!(
        rows.iter()
            .any(|row| row["type"] == "assistant" && row["content"][0]["text"] == "side answer")
    );
    let follow = "side-follow-case";
    offline_call(
        host,
        "session.prompt",
        &json!({"sessionID":id,"text":follow}),
    )
    .await;
    approve_handoff(host, id).await;
    apply(host, id, Action::Wait).await;
    apply(host, main, Action::Wait).await;
    let rows = chronological(host, id).await;
    assert_eq!(meta.questions(id, &rows).unwrap(), [question, follow]);
    let parent_rows = chronological(host, main).await;
    let sent = reports(&parent_rows);
    assert_eq!(sent.len(), 1);
    assert!(sent[0]["metadata"]["sideID"] == id);
    let text = sent[0]["text"].as_str().unwrap();
    assert!(
        text.contains(question)
            && text.contains(follow)
            && text.contains("reviewed side suggestion")
    );
    assert!(!text.contains("side-parent-case"));
}
