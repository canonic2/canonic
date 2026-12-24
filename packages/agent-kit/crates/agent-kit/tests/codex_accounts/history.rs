use super::{Client, Event, Reply, Value, json, reply, response};
use canonic_agent_kit::codex::{
    accounts::{Feedback, Retention},
    history::Injection,
};

fn context() -> Injection {
    Injection::native(
        vec![json!({"type":"message","role":"developer",
        "content":[{"type":"input_text","text":"approved"}]})],
        512,
    )
    .expect("reviewed context")
}

fn marker(thread: &str, turn: &str) -> Value {
    json!({"method":"item/completed","params":{"threadId":thread,"turnId":turn,
        "item":{"type":"contextCompaction","id":"compacted"}}})
}

fn ended(turn: &str, status: &str) -> Value {
    json!({"method":"turn/completed","params":{"threadId":"work","turn":{"id":turn,"status":status}}})
}

#[test]
fn compaction_requires_acceptance_and_a_matching_terminal_before_restoring_once() {
    for early in [true, false] {
        let mut client = Client::attached().unwrap();
        let request = client.compact("work").unwrap();
        assert_eq!(request["method"], "thread/compact/start");
        assert_eq!(request["params"], json!({"threadId":"work"}));
        assert!(client.compact("other").is_err());
        if !early {
            assert!(matches!(
                reply(&mut client, &request, json!({})),
                Reply::CompactStarted
            ));
        }
        client
            .receive(json!({"method":"turn/started","params":{
            "threadId":"work","turn":{"id":"compact"}}}))
            .unwrap();
        assert!(matches!(
            client.receive(marker("work", "compact")),
            Ok(Event::Other(_))
        ));
        client.receive(ended("foreign", "completed")).unwrap();
        assert!(client.take_compaction().is_none());
        assert!(client.inject_history("work", context()).is_err());
        client.receive(ended("compact", "completed")).unwrap();
        if early {
            assert!(client.take_compaction().is_none());
            reply(&mut client, &request, json!({}));
        }
        let receipt = client.take_compaction().unwrap();
        let (thread, restore) = receipt
            .restoration(Retention::codex(0, 170), context())
            .unwrap();
        assert!(client.take_compaction().is_none());
        let frame = client.inject_history(&thread, restore).unwrap();
        assert_eq!(frame["method"], "thread/inject_items");
        assert_eq!(frame["params"]["threadId"], "work");
        assert_eq!(
            frame["params"]["items"][0]["content"][0]["text"],
            "approved"
        );
        assert!(client.inject_history("work", context()).is_err());
        assert!(matches!(
            reply(&mut client, &frame, json!({})),
            Reply::Injected
        ));
    }
}

#[test]
fn retained_context_foreign_markers_and_interrupted_turns_never_restore() {
    for (version, marked, status) in [
        ((0, 171), true, "completed"),
        ((1, 0), true, "completed"),
        ((0, 170), false, "completed"),
        ((0, 170), true, "interrupted"),
    ] {
        let mut client = Client::attached().unwrap();
        client.watch_compaction("work", "active").unwrap();
        client.receive(marker("other", "active")).unwrap();
        client.receive(marker("work", "other")).unwrap();
        if marked {
            client.receive(marker("work", "active")).unwrap();
        }
        client.receive(ended("active", status)).unwrap();
        client.receive(marker("work", "active")).unwrap();
        let receipt = client.take_compaction().unwrap();
        assert_eq!(receipt.saw_compaction, marked);
        assert!(
            receipt
                .restoration(Retention::codex(version.0, version.1), context())
                .is_none()
        );
    }
}

#[test]
fn failed_or_invalidated_operations_cannot_authorize_another_write() {
    let mut client = Client::attached().unwrap();
    let request = client.compact("work").unwrap();
    let rejected = json!({"id":request["id"],"error":{"code":-1,"message":"private"}});
    assert!(matches!(
        client.receive(rejected),
        Ok(Event::Reply {
            result: Reply::Failed { code: Some(-1) },
            ..
        })
    ));
    assert!(client.take_compaction().is_none());
    for operation in 0..3 {
        let request = match operation {
            0 => client.compact("work"),
            1 => client.inject_history("work", context()),
            _ => client.feedback(report(), |_| true),
        }
        .unwrap();
        client
            .receive(json!({"method":"account/updated","params":{"authMode":null}}))
            .unwrap();
        assert!(matches!(
            reply(&mut client, &request, json!({})),
            Reply::Stale
        ));
        assert!(client.take_compaction().is_none());
    }
}

fn report() -> Feedback {
    Feedback {
        thread: "work".into(),
        classification: "bug".into(),
        reason: Some("private reason".into()),
        include_logs: true,
        extra_log_files: vec!["/approved/log".into()],
        tags: [("route".into(), "reviewed".into())].into(),
    }
}

#[test]
fn feedback_requires_review_of_the_exact_log_selection_and_returns_a_private_receipt() {
    let mut client = Client::attached().unwrap();
    let mut reviewed = Value::Null;
    let refused = client
        .feedback(report(), |params| {
            reviewed = params.clone();
            false
        })
        .unwrap_err();
    assert!(!refused.to_string().contains("private"));
    assert_eq!(
        reviewed,
        json!({"classification":"bug","threadId":"work","reason":"private reason",
        "extraLogFiles":["/approved/log"],"includeLogs":true,"tags":{"route":"reviewed"}})
    );
    let mut without_logs = report();
    without_logs.include_logs = false;
    assert!(client.feedback(without_logs, |_| true).is_err());
    let request = client
        .feedback(report(), |params| params == &reviewed)
        .unwrap();
    assert_eq!(request["method"], "feedback/upload");
    assert_eq!(request["params"], reviewed);
    assert!(client.feedback(report(), |_| true).is_err());
    let Reply::Feedback(receipt) = reply(
        &mut client,
        &request,
        json!({"threadId":"receipt","promptHash":"private"}),
    ) else {
        panic!("missing receipt")
    };
    assert_eq!(receipt.id, "receipt");
    assert_eq!(receipt.prompt_hash.as_deref(), Some("private"));
    let request = client.feedback(report(), |_| true).unwrap();
    assert!(
        client
            .receive(response(&request, json!({"threadId":null})))
            .is_err()
    );
}
