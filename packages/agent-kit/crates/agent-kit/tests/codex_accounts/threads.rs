use super::{Client, Event, Reply, Value, json, response};
use canonic_agent_kit::codex::threads::{
    Action, Boundary, Call, Failure, Plan, Progress, Report, Rewind, Success,
};

fn begin(plan: Plan) -> Client {
    let mut client = Client::attached().expect("namespace");
    assert!(matches!(client.begin_thread(plan), Ok(Progress::Review)));
    client
}

fn issue(client: &mut Client, action: Action) -> Value {
    let call = client.next_thread_call().expect("next request");
    assert_eq!(call.action(), action);
    let params = call.params().clone();
    let request = client.send_thread().expect("prepare request");
    assert_eq!(request["method"], action.method());
    assert_eq!(request["params"], params);
    assert!(client.next_thread_call().is_none());
    assert!(client.send_thread().is_err());
    assert!(client.decline_thread().is_err());
    request
}

fn receive(client: &mut Client, frame: Value) -> Option<Report> {
    let Event::Reply {
        result: Reply::Thread(step),
        ..
    } = client.receive(frame).expect("response")
    else {
        panic!("expected a thread receipt");
    };
    match step {
        Progress::Review => None,
        Progress::Finished(report) => Some(report),
    }
}

fn accept(client: &mut Client, action: Action, body: Value) -> Option<Report> {
    let request = issue(client, action);
    receive(client, response(&request, body))
}

fn reject(client: &mut Client, action: Action, message: &str) -> Option<Report> {
    let request = issue(client, action);
    receive(
        client,
        json!({"id":request["id"],"error":{"code":-32600,"message":message}}),
    )
}

fn metadata(thread: &str, status: &str) -> Value {
    json!({"thread":{"id":thread,"historyMode":"paginated","status":{"type":status}}})
}

fn page(ids: &[&str], cursor: Option<&str>) -> Value {
    let rows: Vec<_> = ids
        .iter()
        .map(|id| json!({"id":id,"status":"completed"}))
        .collect();
    json!({"data":rows,"nextCursor":cursor,"itemsRevision":"a"})
}

fn scan(target: Rewind) -> Client {
    let mut client = begin(Plan::rewind("source", target, json!({})).expect("target"));
    assert!(accept(&mut client, Action::Read, metadata("source", "idle")).is_none());
    client
}

#[test]
fn start_creates_only_the_reviewed_thread_and_never_sends_a_turn() {
    for options in [
        json!({}),
        json!({"model":"chosen","ephemeral":true,"config":{"custom":1},
            "baseInstructions":"caller", "developerInstructions":"developer"}),
    ] {
        let call = Call::new(Action::Start, options.clone()).expect("start");
        assert!(!call.action().read_only());
        assert_eq!(call.thread(), None);
        let mut client = begin(Plan::single(call));
        let request = issue(&mut client, Action::Start);
        assert_eq!(request["method"], "thread/start");
        assert_eq!(request["params"], options);
        let body = metadata("new", "idle");
        let report = receive(&mut client, response(&request, body.clone())).expect("finished");
        assert_eq!(report.created.as_deref(), Some("new"));
        assert!(
            matches!(report.result, Ok(Success::Native { action:Action::Start,body:actual }) if actual==body)
        );
        assert!(client.next_thread_call().is_none());
    }
}

#[test]
fn start_rejects_imports_and_cannot_claim_an_invalid_or_refused_creation() {
    for key in ["path", "history", "lastTurnId", "forkedFromId", "threadId"] {
        assert!(Call::new(Action::Start, json!({key:null})).is_err());
    }
    let start = || {
        begin(Plan::single(
            Call::new(Action::Start, json!({})).expect("start"),
        ))
    };
    for thread in [
        json!({}),
        json!({"id":""}),
        json!({"id":"a","forkedFromId":"b"}),
    ] {
        let mut client = start();
        let request = issue(&mut client, Action::Start);
        assert!(
            client
                .receive(response(&request, json!({"thread":thread})))
                .is_err()
        );
    }
    let mut client = start();
    let report = reject(&mut client, Action::Start, "private").expect("terminal rejection");
    assert!(matches!(report.result, Err(Failure::Native(Some(-32600)))));
    assert!(report.created.is_none());
    assert!(client.next_thread_call().is_none());
    let report = start().decline_thread().expect("decline");
    assert!(matches!(report.result, Err(Failure::Declined)));
    assert!(report.created.is_none());
}

#[test]
fn fork_checks_inclusive_head_and_exposes_an_unusable_child_for_cleanup() {
    for actual in ["chosen", "later"] {
        let plan = Plan::fork(
            "source",
            Boundary::Through("chosen".into()),
            json!({"config":{"extension":1},"baseInstructions":"caller"}),
        )
        .unwrap();
        let mut client = begin(plan);
        let request = issue(&mut client, Action::Fork);
        assert_eq!(
            request["params"],
            json!({"threadId":"source","lastTurnId":"chosen",
            "excludeTurns":true,"config":{"extension":1},"baseInstructions":"caller"})
        );
        assert!(
            receive(
                &mut client,
                response(
                    &request,
                    json!({
            "thread":{"id":"fork","forkedFromId":"source"},"model":"preserved"})
                )
            )
            .is_none()
        );
        let head = client.next_thread_call().unwrap();
        assert_eq!(head.thread(), Some("fork"));
        assert_eq!(head.params()["limit"], 1);
        let report = accept(&mut client, Action::Turns, page(&[actual], None)).unwrap();
        assert_eq!(report.created.as_deref(), Some("fork"));
        if actual == "chosen" {
            assert!(
                matches!(report.result,Ok(Success::Native {action:Action::Fork,body})
                if body["model"] == "preserved")
            );
        } else {
            assert!(matches!(report.result, Err(Failure::MissingBoundary)));
        }
    }
}

#[test]
fn incomplete_fork_history_and_legacy_children_are_never_shortened() {
    for legacy in [false, true] {
        let plan = Plan::fork("source", Boundary::OmitNewest(3), json!({})).unwrap();
        let mut client = begin(plan);
        assert!(accept(&mut client, Action::Fork, metadata("child", "idle")).is_none());
        let mut body = metadata("child", "idle");
        let report = if legacy {
            body["thread"]["historyMode"] = json!("legacy");
            accept(&mut client, Action::Read, body).unwrap()
        } else {
            assert!(accept(&mut client, Action::Read, body).is_none());
            accept(&mut client, Action::Turns, page(&["only"], None)).unwrap()
        };
        assert_eq!(report.created.as_deref(), Some("child"));
        assert!(matches!(
            report.result,
            Err(Failure::LegacyHistory | Failure::MissingBoundary)
        ));
        assert!(client.next_thread_call().is_none());
    }
}

#[test]
fn a_fork_cannot_redirect_to_a_path_the_source_or_a_different_parent() {
    for options in [
        json!({"path":"/unreviewed"}),
        json!({"history":[]}),
        json!({"lastTurnId":"other"}),
        json!({"threadId":"other"}),
        Value::Null,
    ] {
        assert!(Plan::fork("source", Boundary::Latest, options).is_err());
    }
    for row in [
        json!({"id":"source"}),
        json!({"id":"fork","forkedFromId":"other"}),
    ] {
        let mut client = begin(Plan::fork("source", Boundary::OmitNewest(1), json!({})).unwrap());
        let frame = issue(&mut client, Action::Fork);
        assert!(
            client
                .receive(response(&frame, json!({"thread":row})))
                .is_err()
        );
        assert!(client.next_thread_call().is_none());
    }
}

#[test]
fn archived_resume_retries_only_after_review_and_keeps_the_successful_unarchive() {
    let plan = Plan::resume("source", json!({"model":"saved","cwd":"/approved"})).unwrap();
    let mut client = begin(plan);
    let original = client.next_thread_call().unwrap().params().clone();
    assert!(reject(&mut client, Action::Resume, "session source is archived").is_none());
    assert_eq!(
        client.next_thread_call().unwrap().action(),
        Action::Unarchive
    );
    assert!(accept(&mut client, Action::Unarchive, metadata("source", "idle")).is_none());
    assert_eq!(client.next_thread_call().unwrap().params(), &original);
    let report = reject(&mut client, Action::Resume, "session source is archived").unwrap();
    assert!(matches!(report.result, Err(Failure::Archived)));
    assert_eq!(report.unarchived.as_deref(), Some("source"));
    assert!(client.next_thread_call().is_none());
    for message in [
        "session other is archived",
        "private generic error",
        "try `codex unarchive source-2`",
    ] {
        let mut client = begin(Plan::resume("source", json!({})).unwrap());
        let failure = reject(&mut client, Action::Resume, message).unwrap();
        assert!(matches!(failure.result, Err(Failure::Native(Some(-32600)))));
    }
    let mut client = begin(Plan::resume("source", json!({})).unwrap());
    assert!(reject(&mut client, Action::Resume, "try `codex unarchive source`").is_none());
    let declined = client.decline_thread().unwrap();
    assert!(matches!(declined.result, Err(Failure::Declined)));
    assert_eq!(declined.unarchived, None);
    assert!(client.read(false).is_ok());
}

#[test]
fn closing_recovery_waits_for_the_matching_thread_and_retries_at_most_once() {
    use std::time::Duration;
    for early in [false, true] {
        let mut client = begin(
            Plan::resume("source", json!({}))
                .unwrap()
                .retry_closing(Duration::from_secs(30)),
        );
        let close = |thread| json!({"method":"thread/closed","params":{"threadId":thread}});
        let frame = issue(&mut client, Action::Resume);
        if early {
            client.receive(close("source")).unwrap();
        }
        let error = json!({"id":frame["id"],"error":{"message":"thread source is closing"}});
        assert!(receive(&mut client, error).is_none());
        if !early {
            client.receive(close("other")).unwrap();
            assert!(client.thread_wait().is_some());
            assert!(client.send_thread().is_err());
            client.receive(close("source")).unwrap();
        }
        assert_eq!(client.thread_wait(), None);
        let failure = reject(&mut client, Action::Resume, "thread source is closing").unwrap();
        assert!(matches!(failure.result, Err(Failure::Closing)));
    }
}

#[test]
fn archived_index_requires_an_exact_match_and_evidence_expires_with_the_account() {
    let plan = || Plan::archive_once("source").unwrap();
    let mut client = begin(plan());
    let probe = accept(&mut client, Action::List, json!({"data":[{"id":"source"}]})).unwrap();
    assert!(matches!(probe.result, Ok(Success::AlreadyArchived)));
    assert!(matches!(
        client.begin_thread(plan()),
        Ok(Progress::Finished(_))
    ));
    client
        .receive(json!({"method":"thread/unarchived","params":{"threadId":"source"}}))
        .unwrap();
    assert!(matches!(client.begin_thread(plan()), Ok(Progress::Review)));
    assert!(accept(&mut client, Action::List, json!({"data":[{"id":"other"}]})).is_none());
    let lost = reject(
        &mut client,
        Action::Archive,
        "no rollout found for thread id source",
    )
    .unwrap();
    assert!(matches!(lost.result, Err(Failure::MissingRollout)));
    let Progress::Finished(cached) = client.begin_thread(plan()).unwrap() else {
        panic!("not suppressed")
    };
    assert!(matches!(cached.result, Err(Failure::MissingRollout)));
    client
        .receive(json!({"method":"account/updated","params":{"authMode":null}}))
        .unwrap();
    assert!(matches!(client.begin_thread(plan()), Ok(Progress::Review)));
    assert_eq!(client.next_thread_call().unwrap().action(), Action::List);
}

#[test]
fn resume_then_scan_across_pages_uses_the_first_excluded_turn_and_retry_is_a_noop() {
    let target = || Rewind::After("keep".into());
    let mut client = begin(Plan::rewind("source", target(), json!({"config":{"host":1}})).unwrap());
    assert!(accept(&mut client, Action::Read, metadata("source", "notLoaded")).is_none());
    assert_eq!(
        client.next_thread_call().unwrap().params(),
        &json!({"threadId":"source","excludeTurns":true,"config":{"host":1}})
    );
    assert!(accept(&mut client, Action::Resume, metadata("source", "idle")).is_none());
    assert!(
        accept(
            &mut client,
            Action::Turns,
            page(&["newest", "cut"], Some("older/2"))
        )
        .is_none()
    );
    assert_eq!(
        client.next_thread_call().unwrap().params()["cursor"],
        "older/2"
    );
    assert!(accept(&mut client, Action::Turns, page(&["keep", "older"], None)).is_none());
    let proposed = client.next_thread_call().unwrap();
    assert_eq!(
        proposed.params(),
        &json!({"threadId":"source","beforeTurnId":"cut"})
    );
    let receipt = accept(&mut client, Action::Revert, metadata("source", "idle")).unwrap();
    assert!(matches!(
        receipt.result,
        Ok(Success::Native {
            action: Action::Revert,
            ..
        })
    ));
    let mut retry = scan(target());
    let receipt = accept(&mut retry, Action::Turns, page(&["keep"], None)).unwrap();
    assert!(matches!(receipt.result, Ok(Success::Unchanged)));
}

#[test]
fn known_turn_rewind_skips_removed_turns_and_foreign_threads() {
    let target = || Rewind::FromKnown(vec!["missing".into(), "a".into(), "b".into()]);
    let mut client = scan(target());
    assert!(
        accept(
            &mut client,
            Action::Turns,
            page(&["b", "other"], Some("next"))
        )
        .is_none()
    );
    assert!(accept(&mut client, Action::Turns, page(&["a", "older"], None)).is_none());
    assert_eq!(
        client.next_thread_call().unwrap().params()["beforeTurnId"],
        "a"
    );
    let mut absent = scan(target());
    let report = accept(&mut absent, Action::Turns, page(&["different"], None)).unwrap();
    assert!(matches!(report.result, Ok(Success::Unchanged)));
}

#[test]
fn reverts_refuse_legacy_active_missing_and_changed_histories() {
    let target = || Rewind::After("keep".into());
    for (mode, status, reason) in [
        ("legacy", "idle", Failure::LegacyHistory),
        ("paginated", "active", Failure::Busy),
    ] {
        let mut client = begin(Plan::rewind("source", target(), json!({})).unwrap());
        let mut data = metadata("source", status);
        data["thread"]["historyMode"] = json!(mode);
        let report = accept(&mut client, Action::Read, data).unwrap();
        assert!(matches!(report.result, Err(v) if v == reason));
    }
    let mut client = scan(target());
    let report = accept(&mut client, Action::Turns, page(&["unrelated"], None)).unwrap();
    assert!(matches!(report.result, Err(Failure::MissingBoundary)));
    let mut rotated = page(&["keep"], None);
    rotated["itemsRevision"] = json!("b");
    for data in [rotated, page(&["cut", "keep"], None)] {
        let mut client = scan(target());
        assert!(accept(&mut client, Action::Turns, page(&["cut"], Some("next"))).is_none());
        let report = accept(&mut client, Action::Turns, data).unwrap();
        assert!(matches!(report.result, Err(Failure::Changed)));
    }
    let mut cyclic = scan(target());
    assert!(accept(&mut cyclic, Action::Turns, page(&["cut"], Some("next"))).is_none());
    let request = issue(&mut cyclic, Action::Turns);
    assert!(
        cyclic
            .receive(response(&request, page(&["keep"], Some("next"))))
            .is_err()
    );
}

#[test]
fn notifications_retire_a_proposed_change_and_account_switches_retire_sent_work() {
    let mut client = scan(Rewind::After("keep".into()));
    assert!(accept(&mut client, Action::Turns, page(&["cut", "keep"], None)).is_none());
    for thread in ["other", "source"] {
        let notice = json!({"method":"turn/started","params":{"threadId":thread}});
        client.receive(notice).unwrap();
        assert_eq!(client.next_thread_call().is_some(), thread == "other");
    }
    assert!(client.send_thread().is_err());
    assert!(matches!(
        client.decline_thread().unwrap().result,
        Err(Failure::Changed)
    ));
    let mut client = begin(Plan::resume("source", json!({})).unwrap());
    let request = issue(&mut client, Action::Resume);
    client
        .receive(json!({"method":"account/updated","params":{"authMode":"apikey"}}))
        .unwrap();
    assert!(matches!(
        client.receive(response(&request, metadata("source", "idle"))),
        Ok(Event::Reply {
            result: Reply::Stale,
            ..
        })
    ));
    assert!(client.next_thread_call().is_none());
}

#[test]
fn individual_operations_preserve_native_pages_and_never_initiate_recovery() {
    let params = json!({"cursor":"private","limit":4,"searchTerm":"acme","modelProviders":[]});
    let call = Call::new(Action::List, params.clone()).unwrap();
    assert_eq!(call.params(), &params);
    let mut client = begin(Plan::single(call));
    let body = json!({"data":[{"id":"t","extensions":{"source":1}}],"backwardsCursor":"older"});
    let report = accept(&mut client, Action::List, body.clone()).unwrap();
    assert!(matches!(report.result,Ok(Success::Native{body:raw,..}) if raw == body));
    let mut client = begin(Plan::single(
        Call::new(Action::Fork, json!({"threadId":"t"})).unwrap(),
    ));
    let failure = reject(&mut client, Action::Fork, "session t is archived").unwrap();
    assert!(matches!(failure.result, Err(Failure::Archived)));
    assert!(client.next_thread_call().is_none());
}
