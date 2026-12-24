//! Child and parent views must settle before a terminal event can close a stream.
use canonic_agent_kit::{
    events::{
        codex::{Change, Child, outcomes},
        codex_spawn,
    },
    usage::Outcome,
};
use serde_json::{Value, json};

fn spawn() -> Value {
    json!({"threadId":"parent","turnId":"source","item":{
        "type":"collabAgentToolCall","tool":"spawnAgent","id":"call",
        "senderThreadId":"parent","receiverThreadIds":["worker"],"status":"completed",
        "agentsStates":{"worker":{"status":"running","message":"private"}}
    }})
}

fn activity(kind: &str, child: &str) -> Value {
    json!({"threadId":"parent","turnId":"source","item":{
        "type":"subAgentActivity","kind":kind,"agentThreadId":child,"id":"event"
    }})
}

fn started() -> Value {
    json!({"method":"turn/started","params":{"threadId":"worker","turn":{"id":"job"}}})
}

fn terminal(thread: &str, turn: &str, status: &str) -> Value {
    json!({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":status}}})
}

#[test]
fn a_parent_can_finish_first_and_the_listener_can_close_at_the_child_terminal() {
    for launch in [spawn(), activity("started", "worker")] {
        let mut child = Child::start("parent", &launch, &started()).unwrap();
        let notice = json!({"method":"item/completed","params":activity("interrupted","worker")});
        let end = terminal("worker", "job", "interrupted");
        let mut open = true;
        let mut written = Vec::new();
        for frame in [
            terminal("parent", "source", "completed"),
            json!({"method":"turn/interrupt","params":{"threadId":"worker","turnId":"job"}}),
            terminal("worker", "previous", "completed"),
            notice.clone(),
            notice,
            end.clone(),
            end,
        ] {
            child
                .receive(&frame, |link, change| {
                    assert!(open);
                    assert_eq!(link.parent_turn, "source");
                    assert_eq!(link.child_turn, "job");
                    written.push(change);
                    open = !matches!(change, Change::Terminal(_));
                    Ok::<(), ()>(())
                })
                .unwrap();
        }
        assert!(!open);
        assert_eq!(
            written,
            [
                Change::Task(Outcome::Interrupted),
                Change::ChildRoot(Outcome::Interrupted),
                Change::ChildIdle,
                Change::ParentNode(Outcome::Interrupted),
                Change::Terminal(Outcome::Interrupted),
            ]
        );
    }
}

#[test]
fn retry_only_the_missing_writes_and_keep_the_first_terminal_result() {
    let mut child = Child::start("parent", &spawn(), &started()).unwrap();
    let end = terminal("worker", "job", "failed");
    let mut saved = Vec::new();
    let result = child.receive(&end, |_, change| {
        if matches!(change, Change::ParentNode(_)) {
            return Err("store unavailable");
        }
        saved.push(change);
        Ok(())
    });
    assert_eq!(result, Err("store unavailable"));
    assert_eq!(
        saved,
        [Change::ChildRoot(Outcome::Failed), Change::ChildIdle]
    );
    assert_eq!(
        child.receive(&terminal("worker", "job", "completed"), |_, _| panic!(
            "conflicting result"
        )),
        Ok::<_, ()>(false)
    );
    assert_eq!(
        child.receive(&end, |_, change| {
            saved.push(change);
            Ok(())
        }),
        Ok::<_, ()>(true)
    );
    assert_eq!(
        &saved[2..],
        [
            Change::ParentNode(Outcome::Failed),
            Change::Terminal(Outcome::Failed)
        ]
    );
}

#[test]
fn the_latest_child_evidence_masks_older_reports_and_ignores_foreign_parents() {
    let mut foreign = activity("completed", "worker");
    foreign["threadId"] = json!("another");
    let mut states = spawn();
    states["item"]["agentsStates"] = json!({
        "worker":{"status":"completed"}, "two":{"status":"notFound"},
        "three":{"status":"shutdown"}, "four":{"status":"errored"},
        "five":{"status":"pendingInit"}, "parent":{"status":"completed"},
        "bad id":{"status":"interrupted"}
    });
    let rows = [
        foreign,
        activity("interacted", "worker"),
        activity("interrupted", "worker"),
        activity("started", "three"),
        states,
        spawn(),
    ];
    let latest = outcomes("parent", &rows);
    assert_eq!(latest.len(), 5);
    assert_eq!(latest["worker"], Outcome::Interrupted);
    assert_eq!(latest["two"], Outcome::Failed);
    assert_eq!(latest["three"], Outcome::Incomplete);
    assert_eq!(latest["four"], Outcome::Failed);
    assert_eq!(latest["five"], Outcome::Incomplete);
    assert!(Child::start("parent", &rows[1], &started()).is_none());
    let mut foreign = spawn();
    foreign["threadId"] = json!("elsewhere");
    assert!(codex_spawn(&foreign, "parent").is_none());
    assert!(Child::start("parent", &foreign, &started()).is_none());
    let mut circular = spawn();
    circular["item"]["receiverThreadIds"] = json!(["parent"]);
    assert_eq!(
        codex_spawn(&circular, "parent").unwrap().receivers,
        [] as [&str; 0]
    );
    let mut oversized = spawn();
    oversized["item"]["agentsStates"] = Value::Object(
        (0..33)
            .map(|index| (format!("worker-{index}"), json!({"status":"completed"})))
            .collect(),
    );
    assert!(outcomes("parent", &[oversized]).is_empty());
}
