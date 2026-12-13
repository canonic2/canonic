//! Lanes, keys, capacity, deadlines, cancellation and progress.

use crate::fixture::{Events, Host, Latch, Script, arguments, result_text, text, tool_name};
use canonic_mcp_kit::stdio::{BudgetStart, Direction, Lane, Observer, Options};
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// Records `start <message>` and `end <message>`, waiting on `latch` for `acme_probe`
/// and `acme_change`.
fn recording(events: &Events, latch: &Latch) -> Script {
    let events = events.clone();
    let latch = latch.clone();
    Script::new(move |request, context| {
        let message = arguments(&request)["message"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        events.record(format!("start {message}"));
        let finished = tool_name(&request) == "acme_echo" || latch.wait(context);
        events.record(format!(
            "{} {message}",
            if finished { "end" } else { "stopped" }
        ));
        text(&message)
    })
}

fn lanes(workers: usize, capacity: usize) -> Options {
    Options {
        lanes: vec![Lane::new("tools", workers, capacity)],
        ..Options::default()
    }
}

#[test]
fn requests_with_one_key_run_in_order_while_other_keys_proceed() {
    let events = Events::new();
    let latch = Latch::default();
    let host = Host::ready(recording(&events, &latch), lanes(2, 8), json!({}));
    host.call(1, "acme_change", json!({"message":"a1","key":"a"}));
    assert_eq!(events.next(), "start a1");
    host.call(2, "acme_change", json!({"message":"a2","key":"a"}));
    host.call(3, "acme_echo", json!({"message":"b1","key":"b"}));
    assert_eq!(events.next(), "start b1");
    assert_eq!(events.next(), "end b1");
    assert_eq!(host.recv()["id"], 3);
    assert_eq!(events.none_within(Duration::from_millis(50)), None);
    latch.release();
    assert_eq!(events.next(), "end a1");
    assert_eq!(events.next(), "start a2");
    assert_eq!(events.next(), "end a2");
    let mut ids = [host.recv()["id"].clone(), host.recv()["id"].clone()];
    ids.sort_by_key(serde_json::Value::as_u64);
    assert_eq!(ids, [json!(1), json!(2)]);
}

#[test]
fn a_full_lane_refuses_new_requests() {
    let events = Events::new();
    let latch = Latch::default();
    let host = Host::ready(recording(&events, &latch), lanes(1, 1), json!({}));
    host.call(1, "acme_change", json!({"message":"first"}));
    assert_eq!(events.next(), "start first");
    host.call(2, "acme_change", json!({"message":"second"}));
    let refused = host.recv();
    assert_eq!(refused["id"], 2);
    assert_eq!(refused["error"]["code"], -32000);
    latch.release();
    assert_eq!(result_text(&host.recv()), "first");
}

#[test]
fn a_queued_request_expires_without_running() {
    let events = Events::new();
    let latch = Latch::default();
    let host = Host::ready(recording(&events, &latch), lanes(1, 8), json!({}));
    host.call(1, "acme_change", json!({"message":"slow"}));
    assert_eq!(events.next(), "start slow");
    host.call(2, "acme_change", json!({"message":"late","timeoutMs":30}));
    let expired = host.recv();
    assert_eq!(expired["id"], 2);
    assert_eq!(expired["error"]["code"], -32001);
    assert_eq!(
        expired["error"]["message"],
        "Request deadline exceeded before dispatch"
    );
    latch.release();
    assert_eq!(events.next(), "end slow");
    assert_eq!(host.recv()["id"], 1);
    assert_eq!(events.none_within(Duration::from_millis(50)), None);
}

#[test]
fn an_explicit_budget_counts_queue_time_without_a_default_for_other_calls() {
    let events = Events::new();
    let latch = Latch::default();
    let options = Options {
        timeout: Duration::from_millis(10),
        budget_start: BudgetStart::Explicit,
        ..lanes(1, 8)
    };
    let host = Host::ready(recording(&events, &latch), options, json!({}));
    host.call(1, "acme_change", json!({"message":"slow"}));
    assert_eq!(events.next(), "start slow");
    host.call(2, "acme_echo", json!({"message":"no default"}));
    host.call(3, "acme_echo", json!({"message":"late","timeoutMs":30}));
    let expired = host.recv();
    assert_eq!(expired["id"], 3);
    assert_eq!(expired["error"]["code"], -32001);
    assert_eq!(
        expired["error"]["message"],
        "Request deadline exceeded before dispatch"
    );
    latch.release();
    assert_eq!(events.next(), "end slow");
    assert_eq!(events.next(), "start no default");
    assert_eq!(result_text(&host.recv()), "slow");
    assert_eq!(result_text(&host.recv()), "no default");
}

#[test]
fn dispatch_started_budgets_let_queued_requests_wait_in_order_and_still_bound_running_work() {
    let events = Events::new();
    let latch = Latch::default();
    let options = Options {
        budget_start: BudgetStart::Dispatch,
        ..lanes(1, 8)
    };
    let host = Host::ready(recording(&events, &latch), options, json!({}));
    host.call(1, "acme_change", json!({"message":"slow"}));
    assert_eq!(events.next(), "start slow");
    host.call(2, "acme_echo", json!({"message":"second","timeoutMs":30}));
    host.call(3, "acme_echo", json!({"message":"third","timeoutMs":30}));
    // Far past both queued budgets, neither has been refused or started.
    host.assert_quiet();
    assert_eq!(events.none_within(Duration::from_millis(100)), None);
    latch.release();
    for (id, message) in [(1, "slow"), (2, "second"), (3, "third")] {
        let reply = host.recv();
        assert_eq!(reply["id"], id, "{reply}");
        assert_eq!(result_text(&reply), message);
    }
    // A running request's own budget is still enforced.
    let stuck = Latch::default();
    let host = Host::ready(
        recording(&Events::new(), &stuck),
        Options {
            budget_start: BudgetStart::Dispatch,
            ..lanes(1, 8)
        },
        json!({}),
    );
    host.call(4, "acme_change", json!({"message":"stuck","timeoutMs":30}));
    assert_eq!(host.recv()["error"]["code"], -32001);
}

#[test]
fn dispatch_budget_waits_for_a_timed_out_worker_to_return() {
    let events = Events::new();
    let started = events.clone();
    let (release, blocked) = std::sync::mpsc::sync_channel(1);
    let blocked = std::sync::Mutex::new(blocked);
    let script = Script::new(move |request, _| {
        let name = tool_name(&request);
        started.record(name.to_owned());
        if name == "acme_change" {
            // Simulate native blocking I/O by waiting without a checkpoint.
            let _ = blocked.lock().unwrap().recv_timeout(crate::fixture::WAIT);
        }
        text(name)
    });
    let host = Host::ready(
        script,
        Options {
            budget_start: BudgetStart::Dispatch,
            ..lanes(1, 8)
        },
        json!({}),
    );
    host.call(1, "acme_change", json!({"timeoutMs":40}));
    assert_eq!(events.next(), "acme_change");
    host.call(2, "acme_echo", json!({"timeoutMs":40}));
    let expired = host.recv();
    assert_eq!(expired["id"], 1);
    assert_eq!(expired["error"]["code"], -32001);
    assert_eq!(events.none_within(Duration::from_millis(100)), None);
    host.assert_quiet();
    release.send(()).unwrap();
    assert_eq!(events.next(), "acme_echo");
    let finished = host.recv();
    assert_eq!(finished["id"], 2);
    assert_eq!(result_text(&finished), "acme_echo");
}

#[test]
fn the_handler_words_deadline_errors_for_queued_and_running_requests() {
    let events = Events::new();
    let latch = Latch::default();
    let host = Host::ready(recording(&events, &latch), lanes(1, 8), json!({}));
    host.call(
        1,
        "acme_change",
        json!({"message":"stuck","timeoutMs":60,"deadlineMessage":"check acme_status"}),
    );
    assert_eq!(events.next(), "start stuck");
    host.call(
        2,
        "acme_change",
        json!({"message":"late","timeoutMs":30,"deadlineMessage":"nothing ran"}),
    );
    let mut replies = [host.recv(), host.recv()];
    replies.sort_by_key(|reply| reply["id"].as_u64());
    assert_eq!(replies[0]["error"]["code"], -32001);
    assert_eq!(replies[0]["error"]["message"], "running: check acme_status");
    assert_eq!(replies[1]["error"]["message"], "queued: nothing ran");
}

#[test]
fn a_running_request_past_its_deadline_is_answered_and_stopped() {
    let events = Events::new();
    let latch = Latch::default();
    let host = Host::ready(recording(&events, &latch), lanes(1, 8), json!({}));
    host.call(1, "acme_change", json!({"message":"stuck","timeoutMs":30}));
    let expired = host.recv();
    assert_eq!(expired["id"], 1);
    assert_eq!(expired["error"]["message"], "Request deadline exceeded");
    assert_eq!(events.next(), "start stuck");
    assert_eq!(events.next(), "stopped stuck");
    host.assert_quiet();
}

#[test]
fn cancellation_stops_work_and_sends_no_reply() {
    let events = Events::new();
    let latch = Latch::default();
    let host = Host::ready(recording(&events, &latch), lanes(1, 8), json!({}));
    host.call(1, "acme_change", json!({"message":"running"}));
    assert_eq!(events.next(), "start running");
    host.call(2, "acme_change", json!({"message":"queued"}));
    host.cancel(2);
    host.cancel(1);
    assert_eq!(events.next(), "stopped running");
    host.assert_quiet();
    assert_eq!(events.none_within(Duration::from_millis(50)), None);
}

#[test]
fn oversized_progress_notifications_are_dropped_without_error_replies() {
    for oversized_token in [true, false] {
        let events = Events::new();
        let recorded = events.clone();
        let latch = Latch::default();
        let blocked = latch.clone();
        let script = Script::new(move |_, context| {
            let message = (!oversized_token).then(|| "x".repeat(2048));
            assert!(context.progress(1.0, None, message.as_deref()));
            recorded.record("progress queued");
            blocked.wait(context);
            text("done")
        });
        let options = Options {
            max_output_bytes: 1024,
            ..Options::default()
        };
        let host = Host::ready(script, options, json!({}));
        let token = if oversized_token {
            "x".repeat(2048)
        } else {
            "acme".into()
        };
        host.send(
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"acme_change","_meta":{"progressToken":token}}}),
        );
        assert_eq!(events.next(), "progress queued");
        host.assert_quiet();
        latch.release();
        assert_eq!(result_text(&host.recv()), "done");
    }
}

#[test]
fn progress_reaches_the_caller_before_the_reply() {
    let script = Script::new(|_, context| {
        assert!(context.progress(1.0, Some(2.0), Some("Acme step one")));
        text("done")
    });
    let host = Host::ready(script, Options::default(), json!({}));
    host.send(
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"acme_change","arguments":{},"_meta":{"progressToken":"acme-1"}}}),
    );
    let progress = host.recv();
    assert_eq!(progress["method"], "notifications/progress");
    assert_eq!(
        progress["params"],
        json!({"progressToken":"acme-1","progress":1.0,"total":2.0,"message":"Acme step one"})
    );
    assert_eq!(result_text(&host.recv()), "done");

    let silent = Script::new(|_, context| {
        assert!(!context.progress(1.0, None, None));
        text("done")
    });
    let host = Host::ready(silent, Options::default(), json!({}));
    host.call(1, "acme_change", json!({}));
    assert_eq!(result_text(&host.recv()), "done");
}

#[test]
fn owned_progress_reporter_keeps_the_originating_token_and_cancellation() {
    let (sent, received) = std::sync::mpsc::sync_channel(1);
    let latch = Latch::default();
    let worker_latch = latch.clone();
    let script = Script::new(move |_, context| {
        let reporter = context.progress_reporter();
        sent.send(reporter).unwrap();
        worker_latch.wait(context);
        text("done")
    });
    let host = Host::ready(script, Options::default(), json!({}));
    host.send(
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"acme_change","arguments":{},"_meta":{"progressToken":73}}}),
    );
    let reporter = received
        .recv_timeout(crate::fixture::WAIT)
        .unwrap()
        .unwrap();
    assert!(
        reporter
            .clone()
            .progress(1.0, None, Some("Acme acquisition"))
    );
    let progress = host.recv();
    assert_eq!(progress["params"]["progressToken"], 73);
    assert_eq!(progress["params"]["message"], "Acme acquisition");
    host.send(
        &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}),
    );
    // Ping is a dispatcher barrier: cancellation has reached the original control.
    host.send(&json!({"jsonrpc":"2.0","id":2,"method":"ping","params":{}}));
    assert_eq!(host.recv()["id"], 2);
    assert!(!reporter.progress(2.0, None, Some("late")));
    latch.release();
    host.assert_quiet();
}

#[test]
fn owned_progress_reporter_never_routes_late_updates_to_another_rpc() {
    let (sent, received) = std::sync::mpsc::sync_channel(1);
    let script = Script::new(move |_, context| {
        sent.send(context.progress_reporter()).unwrap();
        text("done")
    });
    let host = Host::ready(script, Options::default(), json!({}));
    host.send(
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"acme_change","arguments":{},"_meta":{"progressToken":"acme-old"}}}),
    );
    let reporter = received
        .recv_timeout(crate::fixture::WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(host.recv()["id"], 1);
    // The reply is written after the dispatcher collects the run, which ends its control.
    assert!(!reporter.progress(1.0, None, Some("late")));
    host.send(&json!({"jsonrpc":"2.0","id":2,"method":"ping","params":{}}));
    assert_eq!(host.recv()["id"], 2);
    host.call(3, "acme_change", json!({}));
    assert!(
        received
            .recv_timeout(crate::fixture::WAIT)
            .unwrap()
            .is_none()
    );
    assert_eq!(host.recv()["id"], 3);
    host.assert_quiet();
}

#[test]
fn a_reply_finished_while_output_blocks_is_still_sent() {
    let events = Events::new();
    let first = Latch::default();
    let second = Latch::default();
    let finished = Arc::new(AtomicBool::new(false));
    let script = {
        let (events, first, second) = (events.clone(), first.clone(), second.clone());
        let finished = Arc::clone(&finished);
        Script::new(move |request, context| {
            let message = arguments(&request)["message"].as_str().unwrap().to_owned();
            events.record(message.clone());
            if message == "first" {
                first.wait(context);
            } else {
                second.wait(context);
                finished.store(true, Ordering::SeqCst);
            }
            text(&message)
        })
    };
    // Stands in for a writer that parks, as a full bounded channel does. The
    // second call finishes meanwhile, and this park takes its thread wakeup.
    let observer: Observer = Arc::new(move |direction, frame: &[u8]| {
        if matches!(direction, Direction::Output)
            && serde_json::from_slice::<serde_json::Value>(frame).unwrap()["id"] == 1
        {
            second.release();
            while !finished.load(Ordering::SeqCst) {
                thread::park_timeout(Duration::from_millis(5));
            }
            thread::park_timeout(Duration::from_millis(100));
        }
    });
    let options = Options {
        budget_start: BudgetStart::Never,
        observer: Some(observer),
        ..lanes(2, 8)
    };
    let host = Host::ready(script, options, json!({}));
    host.call(1, "acme_change", json!({"message":"first"}));
    assert_eq!(events.next(), "first");
    host.call(2, "acme_change", json!({"message":"second"}));
    assert_eq!(events.next(), "second");
    first.release();
    assert_eq!(host.recv()["id"], 1);
    assert_eq!(host.recv()["id"], 2);
}
