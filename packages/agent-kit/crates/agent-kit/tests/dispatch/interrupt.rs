use super::{Thread, draft, json, target};
use canonic_agent_kit::{
    codex::threads::interrupt::{Pending, completed, started},
    dispatch::{
        archive::{Group, Request},
        interrupt::{Policy, Reason, Reply, Status, Target, Watch},
    },
};
use serde_json::Value;
use std::time::{Duration, Instant};

fn root() -> Target<'static> {
    Target {
        attempt: 1,
        thread: "native",
        turn: "first",
    }
}

fn launch() -> Value {
    json!({"id":1,"method":"turn/start","params":{"threadId":"native"}})
}

fn receipt() -> Value {
    json!({"id":1,"result":{"turn":{"id":"first","status":"inProgress"}}})
}

fn end(turn: &str) -> Value {
    json!({"method":"turn/completed","params":{"threadId":"native","turn":{"id":turn,"status":"interrupted"}}})
}

fn idle(watch: &mut Watch, now: Instant) {
    assert!(
        watch
            .claim(now, |_| panic!("not authorized yet"))
            .expect("no work due")
            .is_none()
    );
}

#[test]
fn a_late_start_after_archive_needs_the_original_receipt_and_terminal_event() {
    let now = Instant::now();
    let mut thread = Thread::<()>::default();
    thread.queue().push_back(draft("first"));
    let attempt = thread.begin(target("acme"), true).unwrap().id;
    let group = Group::new().unwrap();
    let withdrawn = thread
        .begin_archive(group, Request::Stop(attempt), None)
        .unwrap();
    let mut watch = started(attempt, &launch(), &receipt(), Policy::t3()).unwrap();
    let request = watch
        .claim(now, |root| {
            let stop = thread.archive_status().unwrap();
            assert!(stop.ticket == withdrawn.ticket && !stop.confirmed);
            Ok((stop.turn == Some(root.attempt)).then_some(Reason::Stop { restart: true }))
        })
        .unwrap()
        .unwrap();
    assert!(request.restart());
    let pending = Pending::new(&request, "interrupt").unwrap();
    assert_eq!(
        pending.frame(),
        json!({"method":"turn/interrupt","id":"interrupt","params":{"threadId":"native","turnId":"first"}})
    );
    idle(&mut watch, now);
    assert!(
        !pending
            .receive(&mut watch, &json!({"id":1,"result":{}}), now, |_| panic!())
            .unwrap()
    );
    let ack = json!({"id":"interrupt","result":{}});
    assert!(
        pending
            .receive(&mut watch, &ack, now, |_| panic!())
            .unwrap()
    );
    assert_eq!(watch.status(), Status::Acknowledged);
    assert!(thread.restore_archive(group, None).is_err());
    assert!(!completed(&mut watch, &end("later")).unwrap());
    assert_eq!(watch.status(), Status::Acknowledged);
    assert!(completed(&mut watch, &end("first")).unwrap());
    assert_eq!(watch.status(), Status::Completed);
    thread.confirm_archive(withdrawn.ticket).unwrap();
    thread.restore_archive(group, None).unwrap();
    thread.queue().push_back(draft("next"));
    let successor = thread.begin(target("acme"), true).unwrap().id;
    assert!(successor > attempt);
    assert!(
        watch
            .observe(
                Target {
                    attempt: successor,
                    ..root()
                },
                false
            )
            .is_err()
    );
    idle(&mut watch, now);
    thread.check_attempt(successor).unwrap();
}

#[test]
fn a_start_event_alone_cannot_interrupt_an_unaccepted_or_rejected_prompt() {
    let now = Instant::now();
    for accepted in [true, false] {
        let mut watch = Watch::new(1, "native", Policy::default()).unwrap();
        for other in [
            Target {
                attempt: 0,
                ..root()
            },
            Target {
                thread: "child",
                ..root()
            },
            Target { turn: "", ..root() },
        ] {
            assert!(watch.observe(other, false).is_err());
        }
        watch.observe(root(), false).unwrap();
        assert!(
            watch
                .observe(
                    Target {
                        turn: "later",
                        ..root()
                    },
                    true
                )
                .is_err()
        );
        assert!(watch.prompt(0, true).is_err());
        idle(&mut watch, now);
        watch.prompt(1, accepted).unwrap();
        assert!(watch.prompt(1, !accepted).is_err());
        if accepted {
            assert!(watch.claim(now, |_| Ok(None)).unwrap().is_none());
            let request = watch
                .claim(now, |_| Ok(Some(Reason::Superseded)))
                .unwrap()
                .unwrap();
            assert!(!request.restart());
            watch.resolve(&request, Reply::Uncertain, now).unwrap();
            idle(&mut watch, now + Duration::from_secs(60));
        } else {
            assert_eq!(watch.status(), Status::Refused);
            idle(&mut watch, now);
        }
    }
}

#[test]
fn retries_follow_refusals_and_recheck_scope_without_replaying_a_send() {
    let mut now = Instant::now();
    let mut watch = started(1, &launch(), &receipt(), Policy::t3()).unwrap();
    let mut calls = 0;
    for step in 0..3 {
        let request = watch
            .claim(now, |root| {
                calls += 1;
                assert_eq!(root.attempt, 1);
                Ok(Some(Reason::Stop { restart: false }))
            })
            .unwrap()
            .unwrap();
        let key = format!("stop-{step}");
        let pending = Pending::new(&request, &key).unwrap();
        let refusal = json!({"id":key,"error":{"code":17,"message":"private"}});
        assert!(
            pending
                .receive(&mut watch, &refusal, now, |code| code == 17)
                .unwrap()
        );
        assert!(
            pending
                .receive(&mut watch, &refusal, now, |_| panic!("stale"))
                .is_err()
        );
        if step < 2 {
            idle(&mut watch, now + Duration::from_millis(14_999));
            now += Duration::from_secs(15);
            assert_eq!(watch.status(), Status::RetryAt(now));
            assert!(watch.claim(now, |_| Ok(None)).unwrap().is_none());
        }
    }
    assert_eq!(calls, 3);
    assert_eq!(watch.status(), Status::Exhausted);
    idle(&mut watch, now + Duration::from_secs(30));
}

#[test]
fn completion_retires_pending_and_scheduled_interrupts_even_with_equal_native_ids() {
    let now = Instant::now();
    let mut first = started(1, &launch(), &receipt(), Policy::t3()).unwrap();
    let mut second = started(1, &launch(), &receipt(), Policy::t3()).unwrap();
    let claim = |watch: &mut Watch| {
        watch
            .claim(now, |_| Ok(Some(Reason::Superseded)))
            .unwrap()
            .unwrap()
    };
    let a = claim(&mut first);
    let b = claim(&mut second);
    assert!(first.resolve(&b, Reply::Acknowledged, now).is_err());
    assert!(completed(&mut first, &end("first")).unwrap());
    assert!(first.resolve(&a, Reply::Retryable, now).is_err());
    second.resolve(&b, Reply::Retryable, now).unwrap();
    assert!(completed(&mut second, &end("first")).unwrap());
    for mut watch in [first, second] {
        watch.observe(root(), false).unwrap();
        assert_eq!(watch.status(), Status::Completed);
        idle(&mut watch, now + Duration::from_secs(60));
    }
}

#[test]
fn invalid_start_and_early_completion_cannot_redirect_an_interrupt() {
    for invalid in [
        json!({"id":2,"result":receipt()["result"]}),
        json!({"id":1,"error":{"code":17}}),
        json!({"id":1,"result":{"turn":{"id":"first","status":"unexpected"}}}),
        json!({"id":1,"result":{"turn":{"id":"","status":"inProgress"}}}),
    ] {
        assert!(started(1, &launch(), &invalid, Policy::t3()).is_err());
    }
    let mut watch = Watch::new(1, "native", Policy::t3()).unwrap();
    watch.observe(root(), true).unwrap();
    watch.prompt(1, true).unwrap();
    idle(&mut watch, Instant::now());
    let mut reply = receipt();
    reply["result"]["turn"]["status"] = json!("failed");
    let mut finished = started(1, &launch(), &reply, Policy::t3()).unwrap();
    idle(&mut finished, Instant::now());
}
