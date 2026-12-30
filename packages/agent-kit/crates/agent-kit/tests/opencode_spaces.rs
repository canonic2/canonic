#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::api::{
    Api, Response,
    events::Event,
    spaces::{self, Change, Checkpoint, Follow, Outcome, Replica},
};
use serde_json::{Value, json};

fn schema() -> Value {
    json!({"paths":{
        "/api/experimental/space/write":{"post":{"operationId":"experimental.space.write"}},
        "/api/experimental/space/sync":{"post":{"operationId":"experimental.space.sync"}},
        "/api/experimental/space/subscribe":{"post":{"operationId":"experimental.space.subscribe"}},
        "/api/experimental/space/unsubscribe":{"post":{"operationId":"experimental.space.unsubscribe"}}
    }})
}

fn initial() -> Replica {
    let checkpoint = Checkpoint {
        space: "history".into(),
        epoch: "old".into(),
        revision: 3,
        cursor: "cursor".into(),
        entries: [("extra".into(), "v".into()), ("keep".into(), "y".into())].into(),
    };
    Replica::open("history".into(), Some(checkpoint)).expect("initial state")
}

fn response(value: Value) -> Response {
    Response {
        status: 200,
        body: Some(value),
    }
}

#[test]
fn sync_follows_continuations_retries_omitted_spaces_and_prunes_only_after_snapshot() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let mut views = [initial(), Replica::open("later".into(), None).unwrap()];
    let mut calls = 0;
    spaces::sync(&api,&mut views,2,|request| {
        calls+=1;
        let payload=request.body.unwrap();
        assert_eq!(request.path,"/api/experimental/space/sync");
        assert_eq!(payload["spaces"][1], json!({"space":"later"}));
        let pages = if calls==1 {
            assert_eq!(payload["spaces"][0]["cursor"],"cursor");
            let entries:Vec<_>=(0..500).map(|i|json!({"key":i.to_string(),"value":"hello"})).collect();
            json!([{"space":"history","type":"snapshot","entries":entries,"epoch":"new","cursor":"one","next":"two","revision":500}])
        } else {
            assert_eq!(payload["spaces"][0]["cursor"],"two");
            json!([
                {"space":"history","type":"snapshot","entries":[{"key":"keep","value":"new"}],"epoch":"new","cursor":"all","revision":501},
                {"space":"later","type":"snapshot","entries":[],"epoch":"new","cursor":"end","revision":0}
            ])
        };
        Ok(response(json!({"pages":pages})))
    }).unwrap();
    let saved = views[0].checkpoint().unwrap();
    assert!(!saved.entries.contains_key("extra"));
    assert_eq!(saved.entries.len(), 501);
    assert_eq!(saved.entries["keep"], "new");
    assert_eq!(saved.cursor, "all");
    assert_eq!(views[1].checkpoint().unwrap().cursor, "end");
}

#[test]
fn stale_cursor_and_failed_traversal_preserve_the_previous_checkpoint() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let mut views = [initial()];
    for next in ["cursor", "unread"] {
        assert!(
            spaces::sync(&api, &mut views, 1, |_| Ok(response(json!({"pages":[{
                "type":"snapshot","space":"history","epoch":"other","entries":[],
                "revision":0,"cursor":"start","next":next
            }]}))))
            .is_err()
        );
        assert_eq!(views[0].checkpoint().unwrap().cursor, "cursor");
    }
    spaces::sync(&api, &mut views, 1, |_| {
        Ok(response(json!({"pages":[{
            "space":"history","type":"delta","epoch":"old","revision":4,
            "entries":[],"deleted":["extra"],"cursor":"latest"
        }]})))
    })
    .unwrap();
    let saved = views[0].checkpoint().unwrap();
    assert_eq!(saved.entries.len(), 1);
    assert_eq!(saved.entries["keep"], "y");
}

#[test]
fn following_revisions_rejects_gaps_and_retires_a_disconnected_source() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let mut views = [initial()];
    let ack = || Response {
        status: 204,
        body: None,
    };
    Follow::Subscribe
        .send(&api, &mut views, "stream", |request| {
            assert_eq!(
                request.body.unwrap(),
                json!({"stream":"stream","spaces":[{"space":"history","cursor":"cursor"}]})
            );
            Ok(ack())
        })
        .unwrap();
    let update = |n| {
        Event::parse(
            json!({"id":"evt_one","created":0,"type":"experimental.space.updated",
        "data":{"space":"history","revision":n,"key":"keep","value":"changed"}}),
        )
        .unwrap()
    };
    assert_eq!(
        views[0].event("stale", &update(4)).unwrap(),
        Outcome::Unrelated
    );
    assert_eq!(
        views[0].event("stream", &update(4)).unwrap(),
        Outcome::Applied
    );
    assert_eq!(
        views[0].event("stream", &update(6)).unwrap(),
        Outcome::Resync
    );
    assert_eq!(
        views[0].event("stream", &update(5)).unwrap(),
        Outcome::Unrelated
    );
    let saved = views[0].checkpoint().unwrap();
    assert_eq!(saved.entries["keep"], "changed");
    assert_eq!(saved.revision, 4);
    assert_eq!(saved.cursor, "cursor");
    Follow::Subscribe
        .send(&api, &mut views, "new", |_| Ok(ack()))
        .unwrap();
    Follow::Unsubscribe
        .send(&api, &mut views, "new", |request| {
            assert_eq!(request.body.unwrap()["spaces"], json!(["history"]));
            Ok(ack())
        })
        .unwrap();
    assert_eq!(
        views[0].event("new", &update(5)).unwrap(),
        Outcome::Unrelated
    );
}

#[test]
fn asynchronous_sync_publishes_no_pages_until_every_space_has_finished() {
    let mut views = [initial(), Replica::open("views".into(), None).unwrap()];
    let reply = json!({"pages":[{"type":"delta","space":"history","revision":4,
        "epoch":"old","entries":[],"deleted":["extra"],"cursor":"after"}]});
    let pending = spaces::Sync::begin(&mut views, 2).unwrap();
    assert_eq!(pending.input()["spaces"][0]["cursor"], "cursor");
    let later = pending.accept(reply.clone()).unwrap().unwrap();
    assert_eq!(later.input(), &json!({"spaces":[{"space":"views"}]}));
    assert!(later.accept(reply).is_err());
    assert_eq!(views[0].checkpoint().unwrap().cursor, "cursor");
    assert!(views[0].checkpoint().unwrap().entries.contains_key("extra"));
    assert!(views[1].checkpoint().is_none());
    assert!(
        spaces::invalidate(&mut views, || Err(
            canonic_agent_kit::opencode::api::Error::Response
        ))
        .is_err()
    );
    assert!(views[0].checkpoint().is_some());
    spaces::invalidate(&mut views, || Ok(())).unwrap();
    assert!(views[0].checkpoint().is_none());
}

#[test]
fn an_unconfirmed_change_cannot_continue_on_the_old_stream() {
    let mut views = [initial()];
    Follow::Subscribe
        .begin(&mut views, "first")
        .unwrap()
        .confirm();
    let next = Follow::Subscribe.begin(&mut views, "second").unwrap();
    let (operation, input) = next.operation();
    assert_eq!(operation, "experimental.space.subscribe");
    assert_eq!(input["stream"], "second");
    drop(next);
    for source in ["first", "second"] {
        let event = Event::parse(json!({"type":"experimental.space.resync","id":"evt_retry",
            "created":1,"data":{"space":"history"}}))
        .unwrap();
        assert_eq!(views[0].event(source, &event).unwrap(), Outcome::Unrelated);
    }
}

#[test]
fn write_keys_use_utf16_and_receipts_follow_first_occurrence() {
    let short = "🦊".repeat(512);
    let long = format!("{short}a");
    let change = |key| Change {
        space: "views",
        key,
        value: None,
    };
    assert!(spaces::Transaction::prepare(&[change(&long)]).is_err());
    let transaction = spaces::Transaction::prepare(&[change(&short), change("again")]).unwrap();
    assert_eq!(transaction.input()["changes"][0]["key"], short);
    let wrong = json!({"spaces":[{"space":"other","cursor":"changed","revision":9}]});
    assert!(transaction.confirm(wrong).is_err());
}

#[test]
fn writes_keep_transaction_order_and_count_utf8_bytes_before_calling_the_transport() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let changes = [
        Change {
            space: "a",
            key: "k",
            value: Some("before"),
        },
        Change {
            space: "a",
            key: "k",
            value: None,
        },
    ];
    let receipts = spaces::write(&api, &changes, |req| {
        assert_eq!(req.body.unwrap()["changes"][1]["value"], Value::Null);
        Ok(response(
            json!({"spaces":[{"space":"a","revision":2,"cursor":"new"}]}),
        ))
    })
    .unwrap();
    assert_eq!(receipts[0].revision, 2);
    let large = "é".repeat(524_289);
    assert!(
        spaces::write(
            &api,
            &[Change {
                space: "a",
                key: "k",
                value: Some(&large)
            }],
            |_| panic!()
        )
        .is_err()
    );
}
