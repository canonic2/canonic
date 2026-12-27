use super::*;
use crate::{
    Inbound, ModernOptions, ServerInfo, Session, SessionOptions, Tool, ToolResult, modern,
};
use serde_json::json;

pub(super) fn fixture() -> (Store, Arc<RequestContext>) {
    let policy = TaskOptions {
        max_records: 1,
        max_bytes: RECORD_BYTES,
        max_running: 1,
        max_input_rounds: 1,
        execution_timeout: Some(Duration::from_secs(30)),
    };
    let catalog = Arc::new(
        Catalog::new(vec![
            Tool::new("work", "Start work", json!({"type":"object"}))
                .with_output_schema(json!({"type":"null"})),
        ])
        .expect("tool"),
    );
    let store = Store::memory(policy.clone(), catalog.clone()).expect("store");
    let mut session = Session::new(
        catalog,
        SessionOptions {
            tasks: Some(policy),
            modern: Some(ModernOptions::new(ServerInfo::new("acme", "1"))),
            ..SessionOptions::default()
        },
    );
    let Inbound::Tool { id,.. } = session.receive_value(rpc::request(json!(1),"tools/call",json!({
        "name":"work","_meta":{modern::VERSION_KEY:modern::PROTOCOL_VERSION,modern::CAPABILITIES_KEY:{
            "extensions":{task::EXTENSION:{}},"elicitation":{"form":{}}
        }}
    }))) else {panic!("tool")};
    (store, session.request_context(&id).expect("context"))
}

#[test]
fn invalid_output_fails_and_only_expired_terminal_records_are_reclaimed() {
    let (store, context) = fixture();
    let future = Timestamp::from_unix_millis(253_402_300_799_999).expect("future");
    let work = store.create("alice", &context, 60_000).expect("admitted");
    let id = work.id().clone();
    let page = page::Request::from_mcp(&json!({}), page::Limits::STANDARD).expect("page");
    assert_eq!(
        store.list("alice", &page).expect("own").items[0]["taskId"],
        id.as_str()
    );
    assert_eq!(
        store.list("bob", &page).expect("foreign").items,
        Vec::<serde_json::Value>::new()
    );
    store.reclaim(&future).expect("active slot");
    assert!(store.create("alice", &context, 60_000).is_err());
    let result = work
        .finish(State::Completed(ToolResult::structured(
            json!("invalid"),
            false,
        )))
        .expect("settled");
    assert_eq!(result.status(), "failed");
    assert!(store.create("alice", &context, 60_000).is_err());
    assert!(matches!(store.record("alice",&id,&future), Err(e) if e == task::not_found()));
    store.reclaim(&future).expect("reclaimed");
    let job = store
        .create("alice", &context, 60_000)
        .expect("new capacity");
    let question = task::Question::new(&context, "confirm", "Continue?").expect("input");
    let parked = job.finish(State::InputRequired(question)).expect("suspend");
    store.reclaim(&future).expect("retained");
    assert!(
        store
            .record("alice", parked.metadata().id(), &future)
            .is_ok()
    );
    store
        .cancel("alice", parked.metadata().id())
        .expect("retire pending");
    assert_eq!(
        store
            .get("alice", parked.metadata().id())
            .expect("retained")
            .status(),
        "cancelled"
    );
}
