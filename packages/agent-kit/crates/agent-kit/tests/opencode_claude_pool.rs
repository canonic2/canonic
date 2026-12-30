#![cfg(all(feature = "opencode", feature = "relay", feature = "sessions"))]
use canonic_agent_kit::opencode::{
    claude::{
        Scope,
        pool::{Continuation, Error, Policy, Pool, Request},
        recorder::{Recorder, Stop},
        sync::{Keys, Prompt, Record},
        tools::{Batch, Registry, Reply},
    },
    models::Binding,
};
use serde_json::json;
use std::{path::Path, time::Duration};

#[path = "support/claude_control.rs"]
mod control;

const ACCOUNT: Scope<'static> = Scope {
    profile: "owner/v1",
    binding: Binding::Credential("first"),
};
const NOW: Duration = Duration::ZERO;

fn request(path: &Path) -> Request<'_> {
    Request {
        scope: ACCOUNT,
        session: "local",
        directory: path,
        generation: "settings-1",
    }
}

#[test]
fn private_processes_are_exclusive_and_retire_on_scope_loss_or_timeout() {
    let root = tempfile::tempdir().unwrap();
    let key = request(root.path());
    let mut pool = Pool::new(ACCOUNT, Policy::opencode(1)).unwrap();
    let mut held = pool.acquire(key, NOW).unwrap();
    assert!(matches!(pool.acquire(key, NOW), Err(Error::Busy)));
    assert!(matches!(
        pool.acquire(
            Request {
                session: "other",
                ..key
            },
            NOW
        ),
        Err(Error::Capacity)
    ));
    pool.expire(Duration::from_secs(500));
    held.put(7).unwrap();
    pool.release(held, vec![], Duration::from_secs(500))
        .unwrap();
    let mut resumed = pool.acquire(key, Duration::from_secs(799)).unwrap();
    assert_eq!(resumed.take().unwrap(), Some(7));
    resumed.put(8).unwrap();
    pool.release(resumed, vec![], Duration::from_secs(799))
        .unwrap();
    let later = Duration::from_secs(1099);
    let mut expired = pool.acquire(key, later).unwrap();
    assert_eq!(expired.take().unwrap(), None);
    expired.put(9).unwrap();
    pool.release(expired, vec![], later).unwrap();
    let rotated = Request {
        generation: "settings-2",
        ..key
    };
    let mut fresh = pool.acquire(rotated, later).unwrap();
    assert!(fresh.take().unwrap().is_none());
    drop(fresh);
    let missing = root.path().join("missing");
    assert!(matches!(
        pool.acquire(request(&missing), later),
        Err(Error::Directory)
    ));
    let mut other = key;
    other.scope.profile = "other";
    assert!(matches!(
        pool.acquire(other, later),
        Err(Error::Configuration)
    ));
}

#[test]
fn reload_preserves_busy_turns_until_the_last_owner_and_revokes_stale_checkouts() {
    let temp = tempfile::tempdir().unwrap();
    let key = request(temp.path());
    let mut pool = Pool::new(ACCOUNT, Policy::opencode(1)).unwrap();
    let mut old = pool.acquire(key, NOW).unwrap();
    old.put(1).unwrap();
    let mut signal = old.revocation();
    pool.detach(NOW);
    pool.attach(Duration::from_secs(9));
    pool.expire(Duration::from_secs(11));
    assert!(!signal.retired());
    pool.attach(Duration::from_secs(12));
    pool.detach(Duration::from_secs(13));
    pool.expire(Duration::from_secs(50));
    assert!(!signal.retired());
    pool.detach(Duration::from_secs(51));
    pool.expire(Duration::from_secs(61));
    assert!(signal.retired());
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(signal.cancelled());
    let later = Duration::from_secs(62);
    pool.attach(later);
    let fresh = pool.acquire(key, later).unwrap();
    assert_eq!(pool.release(old, vec![], later), Err(Error::Retired));
    pool.remove("local");
    assert!(fresh.revocation().retired());
}

fn replies(ids: &[&str], aborted: bool) -> Batch {
    let results = ids
        .iter()
        .map(|id| {
            (
                (*id).to_owned(),
                Reply {
                    mcp: json!({"content":[]}),
                    replacement: None,
                },
            )
        })
        .collect();
    Batch {
        results,
        end: 3,
        aborted,
    }
}

#[test]
fn tools_park_until_host_idle_and_incomplete_replies_retire_the_child() {
    let temp = tempfile::tempdir().unwrap();
    let key = request(temp.path());
    let mut pool = Pool::new(ACCOUNT, Policy::opencode(1)).unwrap();
    let mut lease = pool.acquire(key, NOW).unwrap();
    lease.put(1).unwrap();
    let calls = || vec!["b".to_owned(), "a".to_owned()];
    pool.release(lease, calls(), NOW).unwrap();
    let late = Duration::from_secs(800);
    let mut next = pool.acquire(key, late).unwrap();
    assert_eq!(next.waiting(), calls());
    assert_eq!(next.take(), Err(Error::Continuation));
    let Continuation::Deliver {
        end,
        replies: ordered,
    } = next.resume(replies(&["a", "b"], false)).unwrap()
    else {
        panic!("expected delivery")
    };
    assert_eq!(end, 3);
    assert_eq!(ordered[0].0, "b");
    assert_eq!(ordered[1].0, "a");
    pool.release(next, calls(), late).unwrap();
    let mut next = pool.acquire(key, late).unwrap();
    assert!(matches!(
        next.resume(replies(&["a", "b"], true)).unwrap(),
        Continuation::Interrupt
    ));
    pool.release(next, calls(), late).unwrap();
    let mut next = pool.acquire(key, late).unwrap();
    assert!(matches!(
        next.resume(replies(&["a"], false)).unwrap(),
        Continuation::Restart
    ));
    assert!(next.take().unwrap().is_none());
    next.put(2).unwrap();
    pool.release(next, calls(), late).unwrap();
    pool.idle("local", late);
    let mut vacant = pool.acquire(key, Duration::from_secs(1100)).unwrap();
    assert!(vacant.take().unwrap().is_none());
}

#[test]
fn scoped_key_removal_cannot_select_a_neighbor() {
    let keys = Keys::new("session").unwrap();
    assert!(keys.contains(&keys.key(None).unwrap()));
    assert!(keys.contains(&keys.key(Some("/profile")).unwrap()));
    assert!(!keys.contains("sessions/session-other:dir"));
    assert!(!keys.contains("sessions/session:"));
    assert!(Keys::new("session:other").is_err());
}

#[test]
fn checkpoint_recorder_excludes_nested_synthetic_and_unavailable_calls() {
    let tools = Registry::new(&[json!({"name":"find","inputSchema":{"type":"object"}})]).unwrap();
    let mut turn = Recorder::new(&tools);
    assert!(
        turn.observe(&json!({"type":"system","subtype":"init","mcp_servers":[]}))
            .is_err()
    );
    let mut turn = Recorder::new(&tools);
    turn.observe(&json!({"type":"system","subtype":"init","mcp_servers":[{"name":"opencode","status":"connected"}]})).unwrap();
    let mut event = json!({"type":"assistant","uuid":"msg","parent_tool_use_id":null,
        "message":{"model":"<synthetic>","content":[{"type":"text","text":"ok"},
            {"type":"thinking","thinking":"hidden"},
            {"type":"tool_use","id":"a","name":"find","input":{}},
            {"type":"tool_use","id":"b","name":"mcp__opencode__gone","input":{}}]}});
    assert!(turn.observe(&event).unwrap().is_empty());
    event["message"]["model"] = json!("real");
    event["parent_tool_use_id"] = json!("nested");
    assert!(turn.observe(&event).unwrap().is_empty());
    event["parent_tool_use_id"] = serde_json::Value::Null;
    tools.expand_aliases(&mut event);
    assert_eq!(
        event["message"]["content"][2]["name"],
        "mcp__opencode__find"
    );
    let proposals = turn.observe(&event).unwrap();
    assert_eq!(proposals[0].original.as_deref(), Some("find"));
    assert!(proposals[1].original.is_none());
    assert!(turn.observe(&event).unwrap().is_empty());
    assert_eq!(turn.waiting(), ["a"]);
    turn.observe(&json!({"type":"user","uuid":"native-result",
        "message":{"content":[{"type":"tool_result","tool_use_id":"a"}]}}))
        .unwrap();
    let stop =
        json!({"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_stop"}});
    turn.observe(
        &json!({"type":"stream_event","parent_tool_use_id":null,"event":{
        "type":"message_start","message":{"model":"<synthetic>"}}}),
    )
    .unwrap();
    turn.observe(&stop).unwrap();
    assert_eq!(turn.stop(), None);
    turn.observe(&stop).unwrap();
    assert_eq!(turn.stop(), Some(Stop::Tools));
    let captured = turn.capture(Some("user"), false);
    assert_eq!(captured.tool_messages["a"], "native-result");
    assert_eq!(captured.reply.len(), 2);
    let messages = [json!({"role":"user","content":[{"type":"text","text":"go"}]})];
    let record = Record::capture(
        "native",
        Prompt {
            messages: &messages,
            media_marker: None,
        },
        None,
        &captured,
    )
    .unwrap();
    assert_eq!(record.history()[1].message.as_deref(), Some("msg"));
}

#[test]
fn a_private_child_retains_selected_model_across_confirmed_exchanges() {
    use canonic_agent_kit::opencode::claude::discovery::{Setting, change};
    use canonic_agent_kit::sessions::{InputMode, Limits};
    let temp = tempfile::tempdir().unwrap();
    let key = request(temp.path());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut pool = Pool::new(ACCOUNT, Policy::opencode(1)).unwrap();
        let mut lease = pool.acquire(key, NOW).unwrap();
        let child = control::launch(temp.path(), "normal", &["--no-session-persistence"]);
        let limits = Limits {
            record_bytes: 2048,
            output_bytes: 4096,
            timeout: Some(Duration::from_secs(10)),
        };
        let child = change(child, limits, "select", Setting::Model("one"))
            .await
            .unwrap();
        let child = change(child, limits, "effort", Setting::Effort(Some("high")))
            .await
            .unwrap();
        lease.put(child).unwrap();
        pool.release(lease, vec![], NOW).unwrap();
        let mut next = pool.acquire(key, Duration::from_secs(1)).unwrap();
        let resumed = next.take().unwrap().unwrap();
        let usage = canonic_agent_kit::claude::context::Query::new("2")
            .unwrap()
            .frame();
        let mut read = resumed
            .exchange(
                format!("{usage}\n").into_bytes(),
                InputMode::Interactive,
                limits,
            )
            .unwrap();
        let result = read.next_record().await.unwrap();
        assert_eq!(result["response"]["request_id"], "2");
        assert_eq!(result["response"]["response"]["rawMaxTokens"], 200_000);
        next.put(read.finish().await.unwrap().unwrap()).unwrap();
        pool.release(next, vec![], Duration::from_secs(1)).unwrap();
        let mut last = pool.acquire(key, Duration::from_secs(2)).unwrap();
        let child = last.take().unwrap().unwrap();
        assert!(
            change(child, limits, "refusal", Setting::Model("denied"))
                .await
                .is_err()
        );
        assert!(last.take().unwrap().is_none());
        drop(last);
        assert!(
            pool.acquire(key, Duration::from_secs(2))
                .unwrap()
                .take()
                .unwrap()
                .is_none()
        );
    });
}
