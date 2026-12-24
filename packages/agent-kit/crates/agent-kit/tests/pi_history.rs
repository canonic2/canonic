//! Native append order is independent of Pi's selected branch.
#![cfg(feature = "relay")]
#[path = "pi_history/checkpoints.rs"]
mod checkpoints;
#[path = "pi_history/rollback.rs"]
mod rollback;
use canonic_agent_kit::{
    dispatch::history::{Error, Limits},
    pi::{
        Client, Progress,
        history::{Log, Refresh},
    },
    relay::Result,
};
use serde_json::{Value, json};

fn state(id: &str) -> Value {
    json!({"sessionId":id,"isStreaming":false,"isCompacting":false,"pendingMessageCount":0})
}

fn reply(request: &Value, data: &Value) -> Value {
    json!({"type":"response","id":request["id"],"command":request["type"],"success":true,"data":data})
}

fn message(id: &str, parent: Option<&str>, role: &str) -> Value {
    json!({"type":"message","id":id,"parentId":parent,"message":{"role":role,"content":id}})
}

fn first() -> Value {
    json!({"entries":[message("initial",None,"user"),message("reply",Some("initial"),"assistant")],
        "leafId":"reply"})
}

fn request(refresh: &mut Refresh<'_>, sent: &Value, data: &Value) -> Value {
    let Progress::Send(next) = refresh.receive(reply(sent, data)).expect("process receipt") else {
        panic!("missing command")
    };
    next
}

fn update(
    log: &mut Log,
    client: &mut Client,
    since: Option<&str>,
    data: &Value,
    finish: &str,
) -> Result<Progress> {
    let (mut refresh, check) = log.refresh(client)?;
    assert_eq!(check["type"], "get_state");
    let read = request(&mut refresh, &check, &state("s"));
    assert_eq!(read["type"], "get_entries");
    assert_eq!(read.get("since").and_then(Value::as_str), since);
    let last = request(&mut refresh, &read, data);
    assert_eq!(last["type"], "get_state");
    refresh.receive(reply(&last, &state(finish)))
}

fn texts(log: &Log) -> Vec<String> {
    log.transcript()
        .expect("visible branch")
        .messages
        .into_iter()
        .map(|m| m.text)
        .collect()
}

#[test]
fn bad_suffixes_leave_the_cursor_title_and_selected_branch_unchanged() {
    let mut client = Client::default();
    let mut log = Log::new(&client, "s", Limits::default()).unwrap();
    assert!(matches!(
        update(&mut log, &mut client, None, &first(), "s"),
        Ok(Progress::Ready)
    ));
    let title = json!({"id":"info","parentId":"reply","type":"session_info","name":"private"});
    for bad in [
        json!({"entries":[title,message("bad",Some("unknown"),"user")],"leafId":"bad"}),
        json!({"entries":[title,message("reply",Some("info"),"assistant")],"leafId":"reply"}),
        json!({"entries":[title],"leafId":"unknown"}),
        json!({"entries":[title]}),
        json!({"entries":[{"type":"session","id":"s","parentId":null}],"leafId":null}),
    ] {
        assert!(update(&mut log, &mut client, Some("reply"), &bad, "s").is_err());
        assert_eq!(texts(&log), ["initial", "reply"]);
        assert_eq!(log.transcript().unwrap().title.as_deref(), Some("initial"));
    }
    let good = json!({"entries":[title],"leafId":"info"});
    update(&mut log, &mut client, Some("reply"), &good, "s").unwrap();
    assert_eq!(log.transcript().unwrap().title.as_deref(), Some("private"));
}

#[test]
fn a_foreign_client_or_changed_session_cannot_attach_a_suffix() {
    let mut client = Client::default();
    let mut log = Log::new(&client, "s", Limits::default()).unwrap();
    assert!(log.refresh(&mut Client::default()).is_err());
    let (mut refresh, check) = log.refresh(&mut client).unwrap();
    assert!(refresh.receive(reply(&check, &state("other"))).is_err());
    assert!(update(&mut log, &mut client, None, &first(), "other").is_err());
    assert!(log.branch(|_| None).is_err());
    assert!(matches!(log.transcript(), Err(Error::Empty)));
    update(&mut log, &mut client, None, &first(), "s").unwrap();
    assert_eq!(texts(&log), ["initial", "reply"]);
    let (mut refresh, check) = log.refresh(&mut client).unwrap();
    let mut moved = state("s");
    moved["sessionFile"] = json!("another.jsonl");
    assert!(refresh.receive(reply(&check, &moved)).is_err());
    let (mut refresh, check) = log.refresh(&mut client).unwrap();
    let mut busy = state("s");
    busy["isStreaming"] = json!(true);
    assert!(refresh.receive(reply(&check, &busy)).is_err());
    assert_eq!(texts(&log), ["initial", "reply"]);
}

#[test]
fn limits_span_refreshes_and_a_null_leaf_does_not_forget_the_append_position() {
    let mut client = Client::default();
    let mut log = Log::new(
        &client,
        "s",
        Limits {
            records: 5,
            messages: 2,
            ..Limits::default()
        },
    )
    .unwrap();
    update(&mut log, &mut client, None, &first(), "s").unwrap();
    let clear = json!({"entries":[],"leafId":null});
    update(&mut log, &mut client, Some("reply"), &clear, "s").unwrap();
    assert_eq!(log.leaf(), None);
    assert!(matches!(log.transcript(), Err(Error::Empty)));
    let more = json!({"entries":[
        message("tool",Some("reply"),"toolResult"),
        message("followup",Some("tool"),"user"),
        message("final",Some("followup"),"assistant")],"leafId":"final"});
    update(&mut log, &mut client, Some("reply"), &more, "s").unwrap();
    assert_eq!(texts(&log), ["initial", "final"]);
    assert_eq!(log.transcript().unwrap().omitted, 2);
    let over = json!({"entries":[message("extra",Some("final"),"user")],"leafId":"extra"});
    assert!(update(&mut log, &mut client, Some("final"), &over, "s").is_err());
    assert_eq!(texts(&log), ["initial", "final"]);
    let change = json!({"entries":[],"leafId":"reply"});
    update(&mut log, &mut client, Some("final"), &change, "s").unwrap();
    assert_eq!(log.leaf(), Some("reply"));
    assert_eq!(texts(&log), ["initial", "reply"]);
}
