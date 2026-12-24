//! Exercise Claude Code's own task manager with a private loopback model.
use super::{
    Exchange, FIRST, SESSION, Selection, TcpListener, Value, input, json, limits, request, respond,
    response, runtime, send, start,
};
use canonic_agent_kit::claude::tasks::{
    Background, BackgroundReply, Change, Location, Outcome, Report, StopReply, Tracker,
};
use std::{path::PathBuf, time::Duration};
use tokio::sync::oneshot;

const MODEL: &str = "claude-sonnet-4-6";

fn command() -> Value {
    json!({"command":"sleep 12","run_in_background":false,"description":"Wait for fixture stop"})
}

fn serve(listener: &TcpListener, launched: oneshot::Sender<()>) {
    let (stream, body) = request(listener);
    assert!(body["messages"].to_string().contains("background fixture"));
    let block = json!({"type":"tool_use","id":"toolu_sleep","name":"Bash","input":{}});
    let delta = json!({"type":"input_json_delta","partial_json":command().to_string()});
    respond(stream, &response("sleep", MODEL, block, delta, "tool_use"));
    let (stream, body) = request(listener);
    let result = body["messages"]
        .as_array()
        .expect("model messages")
        .iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == "toolu_sleep")
        .expect("Bash result");
    assert_ne!(
        result["is_error"], true,
        "Claude failed to launch the foreground command"
    );
    launched.send(()).expect("connected task supervisor");
    let block = json!({"type":"text","text":""});
    let delta = json!({"type":"text_delta","text":"fixture complete"});
    respond(stream, &response("done", MODEL, block, delta, "end_turn"));
}

async fn approve(child: &mut Exchange, frame: &Value) {
    let tool = &frame["request"];
    assert_eq!(tool["subtype"], "can_use_tool");
    assert_eq!(tool["tool_name"], "Bash");
    assert_eq!(tool["input"], command());
    send(
        child,
        json!({"type":"control_response","response":{"subtype":"success",
        "request_id":frame["request_id"],
        "response":{"behavior":"allow","updatedInput":command()}}}),
    )
    .await;
}

async fn late_ack(child: &mut Exchange, report: &mut Report<'_>) -> bool {
    let mut complete = false;
    loop {
        let next = child.next_record().await.expect("reply after stop");
        if next["type"] == "control_response" {
            assert!(matches!(
                report.stop_reply(&next),
                Ok(StopReply::Accepted(_))
            ));
            return complete;
        }
        if next["type"] == "result" {
            assert_eq!(next["subtype"], "success");
            complete = true;
        }
    }
}

async fn promote(child: &mut Exchange, tracker: &mut Tracker) -> String {
    let request = Background::tool("move", "toolu_sleep").expect("fixture tool");
    let mut control = Some(request);
    let mut started = None;
    loop {
        let frame = child.next_record().await.expect("native command launch");
        match frame["type"].as_str() {
            Some("control_response") if frame["response"]["request_id"] == "init" => {
                assert_eq!(frame["response"]["subtype"], "success");
                send(child, input(FIRST, "background fixture")).await;
            }
            Some("control_request") => approve(child, &frame).await,
            Some("control_response") => {
                let request = control.take().expect("one background request");
                assert_eq!(
                    request.finish(&frame).expect("move response"),
                    BackgroundReply::Moved
                );
                println!("Claude accepted the move to background.");
            }
            Some("system") => {
                if let Change::Task(id) = tracker.observe(&frame).expect("native task start") {
                    let job = tracker.get(id).expect("live task");
                    if job.tool.as_deref() == Some("toolu_sleep") && started.is_none() {
                        assert_eq!(job.task_type.as_deref(), Some("local_bash"));
                        assert_eq!(job.location, Location::Foreground);
                        started = Some(id.to_owned());
                        send(child, control.as_ref().expect("pending move").frame()).await;
                        println!("Requested background for the observed foreground tool.");
                    }
                }
            }
            Some("result") => panic!("turn ended before promotion"),
            _ => {}
        }
        if let Some(id) = &started
            && control.is_none()
            && tracker
                .get(id)
                .is_some_and(|task| task.location == Location::Background)
        {
            return id.clone();
        }
    }
}

async fn run(mut child: Exchange, launched: oneshot::Receiver<()>) {
    let mut tracker = Tracker::new(SESSION).expect("test session");
    send(
        &mut child,
        json!({"type":"control_request","request_id":"init",
        "request":{"subtype":"initialize","perTaskStopAffordance":true}}),
    )
    .await;
    let target = promote(&mut child, &mut tracker).await;
    // If stopped before the blocking Bash call has returned to the model,
    // Claude can legitimately report a cancelled tool result for that call.
    tokio::time::timeout(Duration::from_secs(5), launched)
        .await
        .expect("model received the tool result")
        .expect("successful tool return");
    println!("The command returned to the model while running in the background.");
    let job = tracker
        .get(&target)
        .expect("observed background command")
        .clone();
    let stop = tracker.request_stop(&job).expect("live command");
    send(&mut child, stop).await;
    println!("Requested stop for the observed background command.");
    let mut accepted = false;
    let mut stopped = false;
    let mut complete = false;
    while !(accepted && stopped && complete) {
        let frame = child.next_record().await.expect("native stop event");
        match frame["type"].as_str() {
            Some("control_response") => {
                let StopReply::Accepted(id) =
                    tracker.stop_reply(&frame).expect("matching stop reply")
                else {
                    panic!("Claude refused stop");
                };
                assert_eq!(target, id);
                accepted = true;
                println!("Claude accepted the native task stop.");
            }
            Some("result") => {
                assert_eq!(frame["subtype"], "success");
                complete = true;
            }
            Some("system") => match tracker.observe(&frame).expect("native task frame") {
                Change::Task(id) => {
                    let job = tracker.get(id).expect("observed native task");
                    if id == target && job.outcome.is_some() {
                        assert_eq!(job.outcome, Some(Outcome::Stopped));
                        println!("Claude reported a killed task patch.");
                    }
                }
                Change::Finished(mut report) => {
                    assert_eq!(target, report.task.id);
                    assert_eq!(report.outcome, Outcome::Stopped);
                    stopped = true;
                    println!("Claude delivered a stopped notification.");
                    if !accepted {
                        complete |= late_ack(&mut child, &mut report).await;
                        accepted = true;
                        println!("Claude acknowledged the stop after its notification.");
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    let process = child
        .finish()
        .await
        .expect("close input")
        .expect("native child");
    let (status, _) = process.capture(Vec::new(), limits()).await.expect("exit");
    assert!(status.success());
}

#[test]
#[ignore = "Requires the selected macOS Claude Code binary with local loopback access"]
fn offline_claude_stops_one_native_background_command() {
    let program = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").expect("provider"));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let selection = Selection::explicit(MODEL, None).unwrap();
    std::thread::scope(|scope| {
        let (notify, launched) = oneshot::channel();
        scope.spawn(|| serve(&listener, notify));
        runtime().block_on(async {
            run(
                start(&root, &program, port, &selection, "Bash", false),
                launched,
            )
            .await;
        });
    });
}
