//! Live thread mutations with host admission and both MCP session profiles.
#![cfg(feature = "t3-inbox")]
#[path = "t3_inbox/endpoint.rs"]
mod endpoint;

use canonic_agent_kit::{
    Error,
    dispatch::t3::{
        inbox::{self, Change, Kind, Lane, PENDING, QUEUE, Question, Status, pending, queue},
        policy::Mode,
        remote::{
            Remote,
            access::{Access, Grant},
        },
    },
    mcp::{Connection, Protocol},
};
use endpoint::{Endpoint, context, grant, message, requests};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[test]
fn both_profiles_edit_steer_cancel_and_answer_only_once() {
    for protocol in [Protocol::Initialize, Protocol::Discover] {
        let connection = Connection::open(
            Endpoint::new(),
            protocol,
            &json!({"name":"client","version":"1"}),
            &json!({}),
        )
        .unwrap();
        let mut remote = Remote::connect(connection).unwrap();
        let mut call = |name, args| {
            remote
                .call(name, args)
                .map(|mut v| v["structuredContent"].take())
        };
        let list = json!({"action":"list"});
        let page = call(QUEUE, json!({"action":"list","cursor":0,"limit":1})).unwrap();
        assert_eq!(
            page,
            json!({"items":[{"queuedRunId":"first","text":"original","truncated":false}],"nextCursor":1})
        );
        assert_eq!(
            call(
                QUEUE,
                json!({"action":"edit","queuedRunId":"second","text":"revised"})
            )
            .unwrap(),
            json!({"sequence":21})
        );
        call(
            QUEUE,
            json!({"action":"reorder","queuedRunId":"second","beforeRunId":"first"}),
        )
        .unwrap();
        assert_eq!(
            call(QUEUE, list.clone()).unwrap()["items"][0]["text"],
            "revised"
        );
        let steer =
            json!({"action":"promote_to_steer","queuedRunId":"second","targetRunId":"active"});
        call(QUEUE, steer.clone()).unwrap();
        assert!(call(QUEUE, steer).is_err());
        call(QUEUE, json!({"action":"cancel","queuedRunId":"first"})).unwrap();
        assert_eq!(
            call(QUEUE, list.clone()).unwrap(),
            json!({"items":[],"nextCursor":null})
        );
        assert_eq!(
            call(PENDING, list.clone()).unwrap(),
            json!({"requestIds":["ask"]})
        );
        assert!(
            call(
                PENDING,
                json!({"action":"respond","requestId":"allow","answers":{"0":"yes"}})
            )
            .is_err()
        );
        let item = call(PENDING, json!({"action":"read","requestId":"ask"})).unwrap();
        assert_eq!(item["questions"][0]["options"][0]["preview"], "sample");
        assert!(item["questions"][0].get("private").is_none());
        let answer = json!({"action":"respond","requestId":"ask","answers":{"\"0\"":"green"}});
        assert_eq!(
            call(PENDING, answer.clone()).unwrap(),
            json!({"sequence":22})
        );
        assert!(call(PENDING, answer).is_err());
        assert_eq!(call(PENDING, list).unwrap(), json!({"requestIds":[]}));
    }
}

#[test]
fn delivery_compares_lane_heads_and_respects_requeued_notifications() {
    let mut rows = vec![
        message("note", 1, 1, Lane::Notification),
        message("later", 2, 5, Lane::Message),
        message("earlier", 3, 2, Lane::Message),
        message("requeued", 4, 5, Lane::Notification),
        message("done", 5, 5, Lane::Completion),
    ];
    rows[0].position = Some(2);
    rows[3].position = Some(1);
    let ids = |rows: &[inbox::Message]| {
        inbox::delivery_order(rows)
            .iter()
            .map(|m| m.run.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&rows), ["done", "requeued", "note", "later", "earlier"]);
    let auth = grant(Access::Write(Mode::Auto));
    let scope = auth.scope(Instant::now(), None, None).unwrap();
    let ctx = context(&scope);
    for args in [
        json!({"action":"reorder","queuedRunId":"earlier","beforeRunId":"note"}),
        json!({"action":"reorder","queuedRunId":"note","beforeRunId":null}),
        json!({"action":"reorder","queuedRunId":"later"}),
        json!({"action":"reorder","queuedRunId":"later","beforeRunId":"later"}),
    ] {
        assert!(queue(&ctx, &mut rows, None, &args, |_| panic!()).is_err());
    }
    queue(
        &ctx,
        &mut rows,
        None,
        &json!({"action":"reorder","queuedRunId":"later","beforeRunId":null}),
        |change| {
            assert!(matches!(change, Change::Reorder { before: None, .. }));
            Ok(3)
        },
    )
    .unwrap();
    assert_eq!(ids(&rows), ["earlier", "done", "requeued", "note", "later"]);
    assert_eq!(rows[3].position, Some(1));
}

#[test]
fn queue_previews_and_reads_keep_whole_clusters_and_bound_cursors() {
    let auth = grant(Access::ReadOnly);
    let scope = auth.scope(Instant::now(), None, None).unwrap();
    let ctx = context(&scope);
    let mut rows = vec![message("r", 1, 0, Lane::Message)];
    for suffix in ["🇺🇸", "ကါ", "e\u{301}", "👩‍💻"] {
        rows[0].text = "a".repeat(999) + suffix;
        let page = queue(
            &ctx,
            &mut rows,
            None,
            &json!({"action":"list"}),
            |_| panic!(),
        )
        .unwrap();
        assert_eq!(page["items"][0]["text"], "a".repeat(999));
        assert_eq!(page["items"][0]["truncated"], true);
        rows[0].text = "🎈".repeat(15_999) + suffix;
        let read = queue(
            &ctx,
            &mut rows,
            None,
            &json!({"action":"read","queuedRunId":"r"}),
            |_| panic!(),
        )
        .unwrap();
        assert_eq!(read["text"], "🎈".repeat(15_999));
        assert_eq!(read["truncated"], true);
    }
    for suffix in [
        "ก\u{0e4d}\u{0e32}",
        "ກ\u{0ecd}\u{0eb2}",
        "ක\u{0dca}\u{200d}ක",
        "ක\u{200d}\u{0dca}ක",
    ] {
        let base = "a".repeat(1001 - suffix.chars().count());
        rows[0].text = base.clone() + suffix;
        let page = queue(
            &ctx,
            &mut rows,
            None,
            &json!({"action":"list"}),
            |_| panic!(),
        )
        .unwrap();
        assert_eq!(page["items"][0]["text"], base);
    }
    rows[0].text = "b".repeat(1000);
    let page = queue(
        &ctx,
        &mut rows,
        None,
        &json!({"action":"list","limit":0}),
        |_| panic!(),
    )
    .unwrap();
    assert_eq!(page["items"][0]["truncated"], false);
    assert_eq!(
        queue(
            &ctx,
            &mut rows,
            None,
            &json!({"action":"list","cursor":u64::MAX}),
            |_| panic!()
        )
        .unwrap(),
        json!({"items":[],"nextCursor":null})
    );
}

#[test]
fn refusal_or_stale_steering_preserves_original_text_and_attachment_ownership() {
    let auth = grant(Access::Write(Mode::Auto));
    let scope = auth.scope(Instant::now(), None, None).unwrap();
    let ctx = context(&scope);
    let mut rows = vec![message("r", 1, 1, Lane::Message)];
    let logout = json!({"action":"edit","queuedRunId":"r","text":"\u{feff}/LoGout \t"});
    let steer = json!({"action":"promote_to_steer","queuedRunId":"r","targetRunId":"now"});
    for args in [
        logout.clone(),
        steer.clone(),
        json!({"action":"edit","queuedRunId":"r","text":"🎈".repeat(50_001)}),
    ] {
        assert!(queue(&ctx, &mut rows, Some("old"), &args, |_| panic!()).is_err());
    }
    rows[0].attachments.push(json!({"id":"keep"}));
    assert!(
        queue(&ctx, &mut rows, None, &logout, |_| Err(Error::invalid(
            "busy"
        )))
        .is_err()
    );
    assert_eq!(rows[0].text, "original");
    queue(&ctx, &mut rows, None, &logout, |change| {
        assert!(matches!(change, Change::Edit{message,..} if message.attachments[0]["id"]=="keep"));
        Ok(2)
    })
    .unwrap();
    rows[0].held = true;
    assert!(queue(&ctx, &mut rows, Some("now"), &steer, |_| panic!()).is_err());
    rows[0].held = false;
    assert!(
        queue(&ctx, &mut rows, Some("now"), &steer, |_| Err(
            Error::invalid("busy")
        ))
        .is_err()
    );
    queue(&ctx, &mut rows, Some("now"), &steer, |change| {
        let Change::Steer { message, target } = change else {
            panic!()
        };
        assert_eq!(message.text, logout["text"]);
        assert_eq!(message.attachments, [json!({"id":"keep"})]);
        assert_eq!(target, "now");
        Ok(3)
    })
    .unwrap();
    assert!(queue(&ctx, &mut rows, None, &logout, |_| panic!()).is_err());
}

#[test]
fn quoted_ids_only_change_for_one_unambiguous_match() {
    let normalize = |keys: &[&str], mut input: Value| {
        let questions: Vec<Question> = keys
            .iter()
            .map(|id| {
                serde_json::from_value(json!({
                    "id":id,"header":"A","question":"B","options":[]
                }))
                .expect("question")
            })
            .collect();
        let map = std::mem::take(input.as_object_mut().expect("answers"));
        Value::Object(inbox::normalize(&questions, map))
    };
    for key in ["\"a\\\"b\"", "\"a\"b\""] {
        assert_eq!(
            normalize(&["a\"b"], json!({(key):["green"]})),
            json!({"a\"b":["green"]})
        );
    }
    for (ids, input) in [
        (vec!["\"0\"", "0"], json!({"\"0\"":"literal"})),
        (vec!["0"], json!({"0":"first","\"0\"":"second"})),
        (
            vec!["a\"b"],
            json!({"\"a\\\"b\"":"first","\"a\"b\"":"second"}),
        ),
        (vec!["0"], json!({"\"99\"":{"custom":true}})),
    ] {
        assert_eq!(normalize(&ids, input.clone()), input);
    }
}

#[test]
fn only_current_input_items_reach_the_host_and_a_failed_commit_can_retry() {
    let auth = grant(Access::Write(Mode::Auto));
    let scope = auth.scope(Instant::now(), None, None).unwrap();
    let ctx = context(&scope);
    let mut rows = requests();
    let args = json!({"action":"respond","requestId":"ask","answers":{"\"0\"":"green"}});
    for input in [
        json!({"action":"respond","requestId":"ask","answers":{},"answeredBy":"spoof"}),
        json!({"action":"respond","requestId":"ask","decision":"allow","answers":{}}),
        json!({"action":"respond","requestId":"allow","answers":{}}),
        json!({"action":"read","requestId":"old"}),
    ] {
        assert!(pending(&ctx, &mut rows, &input, |_| panic!()).is_err());
    }
    assert!(pending(&ctx, &mut rows, &args, |_| Err(Error::invalid("busy"))).is_err());
    pending(&ctx,&mut rows,&args,|reply|{
        assert_eq!(reply.command("123"),json!({
            "threadId":"one","type":"runtime-request.respond","commandId":"123","requestId":"ask",
            "answers":{"0":"green"},"answeredBy":{"threadId":"one"},"createdBy":"agent","creationSource":"mcp"
        }));
        Ok(1)
    }).unwrap();
    assert!(rows[0].status == Status::Pending);
    assert!(pending(&ctx, &mut rows, &args, |_| panic!()).is_err());
    rows[1].status = Status::Withdrawn;
    assert!(pending(&ctx, &mut rows, &args, |_| panic!()).is_err());
    rows[1].status = Status::Pending;
    let Kind::UserInput {
        item_request_id, ..
    } = &mut rows[1].kind
    else {
        panic!()
    };
    *item_request_id = "allow".into();
    assert!(pending(&ctx, &mut rows, &args, |_| panic!()).is_err());
    rows.push(requests().remove(1));
    assert!(pending(&ctx, &mut rows, &args, |_| panic!()).is_err());
}

#[test]
fn multi_select_limits_survive_read_and_admission_after_key_repair() {
    let auth = grant(Access::Write(Mode::Auto));
    let scope = auth.scope(Instant::now(), None, None).unwrap();
    let ctx = context(&scope);
    let mut rows = requests();
    let Kind::UserInput { questions, .. } = &mut rows[1].kind else {
        panic!()
    };
    questions[0] = serde_json::from_value(json!({
        "id":"0","header":"Targets","question":"Select two",
        "options":[{"label":"A","description":""},{"label":"B","description":""},{"label":"C","description":""}],
        "multiSelect":true,"minSelections":2,"maxSelections":2
    })).unwrap();
    let read = json!({"action":"read","requestId":"ask"});
    let item = pending(&ctx, &mut rows, &read, |_| panic!()).unwrap();
    assert_eq!(item["questions"][0]["maxSelections"], 2);
    let answer =
        |values: Value| json!({"action":"respond","requestId":"ask","answers":{"\"0\"":values}});
    for invalid in [json!(["A"]), json!(["A", "B", "C"])] {
        assert!(pending(&ctx, &mut rows, &answer(invalid), |_| panic!()).is_err());
        assert!(rows[1].status == Status::Pending);
    }
    pending(&ctx, &mut rows, &answer(json!(["A", "C"])), |reply| {
        assert_eq!(reply.answers["0"], json!(["A", "C"]));
        Ok(9)
    })
    .unwrap();
    assert!(rows[1].status == Status::Resolved);
}

#[test]
fn read_only_wrong_origin_and_stale_targets_cannot_commit() {
    let readonly = grant(Access::ReadOnly);
    let linked = Grant::new(
        Access::Write(Mode::Auto),
        Some("paired".into()),
        Instant::now() + Duration::from_secs(60),
    );
    let local = grant(Access::Write(Mode::Auto));
    let args = json!({"action":"cancel","queuedRunId":"r","threadId":"one"});
    for (auth, archived) in [(&readonly, false), (&linked, false), (&local, true)] {
        let scope = auth.scope(Instant::now(), None, None).unwrap();
        let mut ctx = context(&scope);
        ctx.origin = Some("foreign");
        ctx.archived = archived;
        let mut rows = vec![message("r", 1, 1, Lane::Message)];
        assert!(queue(&ctx, &mut rows, None, &args, |_| panic!()).is_err());
        assert!(
            pending(
                &ctx,
                &mut requests(),
                &json!({"threadId":"one","action":"respond","requestId":"ask","answers":{}}),
                |_| panic!()
            )
            .is_err()
        );
    }
    let scope = local.scope(Instant::now(), None, None).unwrap();
    let ctx = context(&scope);
    for input in [
        json!({"threadId":"other","action":"list"}),
        json!({"environmentId":"linked","threadId":"one","action":"list"}),
    ] {
        assert!(pending(&ctx, &mut requests(), &input, |_| panic!()).is_err());
    }
}
