//! Exercise real event ingestion and cancellation without model traffic.
use super::{
    AccountEvent, TcpListener, json, limits, local_command, receive, runtime, signed_out_process,
    start_turn,
};
use canonic_agent_kit::{
    codex::accounts::Process,
    dispatch::{
        Binding, Draft, Entry, Role, Thread,
        journal::stream::{Assistant, Kind, Projection, Root, Status, Step},
    },
};
use std::{io::Write, net::TcpStream, sync::mpsc};

const VISIBLE: &str = "first paragraph\n\n";
const BUFFERED: &str = "second paragraph";

fn partial(listener: &TcpListener) -> TcpStream {
    let (mut socket, _) = receive(listener);
    let mut chunk = String::new();
    for data in [
        json!({"type":"response.created","response":{"id":"resp_stream","status":"in_progress","output":[]}}),
        json!({"type":"response.output_item.added","output_index":0,
            "item":{"type":"message","id":"m_stream","role":"assistant","status":"in_progress","content":[]}}),
        json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"item_id":"m_stream","delta":VISIBLE}),
        json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"item_id":"m_stream","delta":BUFFERED}),
    ] {
        chunk.push_str("data: ");
        chunk.push_str(&data.to_string());
        chunk.push_str("\n\n");
    }
    // Hold the final chunk until the native interrupt completes.
    write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{chunk}\r\n",chunk.len()).expect("local SSE");
    socket
}

async fn read_partial(process: &mut Process, native: &str) -> (String, String, String) {
    let mut text = String::new();
    let mut ids = None;
    loop {
        let AccountEvent::Other(frame) = process.next().await.expect("provider event") else {
            continue;
        };
        let params = &frame["params"];
        assert!(frame["error"].is_null());
        if params["threadId"] != native {
            continue;
        }
        assert_ne!(frame["method"], "turn/completed");
        if frame["method"] != "item/agentMessage/delta" {
            continue;
        }
        let turn = params["turnId"].as_str().expect("turn");
        let item = params["itemId"].as_str().expect("message");
        let pair = (turn.to_owned(), item.to_owned());
        assert_eq!(ids.get_or_insert_with(|| pair.clone()), &pair);
        text.push_str(params["delta"].as_str().expect("delta"));
        if text.ends_with(BUFFERED) {
            return (pair.0, pair.1, text);
        }
    }
}

async fn interrupt(process: &mut Process, native: &str, turn: &str) {
    process
        .send(|_| {
            Ok(json!({"id":"stop-local","method":"turn/interrupt",
        "params":{"threadId":native,"turnId":turn}}))
        })
        .await
        .expect("interrupt");
    let mut ack = false;
    let mut ended = false;
    while !ack || !ended {
        let AccountEvent::Other(frame) = process.next().await.expect("receipt") else {
            continue;
        };
        if frame["id"] == "stop-local" {
            assert!(frame["result"].is_object());
            ack = true;
        } else if frame["method"] == "turn/completed"
            && frame["params"]["threadId"] == native
            && frame["params"]["turn"]["id"] == turn
        {
            assert_eq!(frame["params"]["turn"]["status"], "interrupted");
            ended = true;
        }
    }
}

fn close_receiver(
    thread: &mut Thread<()>,
    owner: &Binding,
    attempt: u64,
    turn: &str,
    item: &str,
    text: &str,
) {
    let (first, second) = text.split_once("\n\n").expect("delivery");
    let (writer, reader) = mpsc::channel();
    writer.send(first).expect("delivery");
    let entry = |text: &str| Entry {
        role: Role::Assistant,
        text: text.into(),
    };
    thread
        .record(attempt, entry(reader.recv().expect("delivery")))
        .expect("delivery");
    let saved = thread.snapshot().interrupted.expect("delivery");
    drop(reader);
    let unsent = writer.send(second).expect_err("receiver closed").0;
    assert_eq!(unsent, BUFFERED);
    thread.record(attempt, entry(unsent)).expect("delivery");
    let root = Root {
        binding: owner,
        provider_turn: turn,
        stored: &saved,
    };
    let stored = Projection {
        steps: vec![Step {
            attempt,
            provider_turn: turn.to_owned(),
            item: item.to_owned(),
            kind: Kind::Reply {
                message: item.to_owned(),
            },
            status: Status::Running,
        }],
        messages: vec![Assistant {
            attempt,
            id: item.to_owned(),
            streaming: true,
        }],
        nodes: Vec::new(),
    };
    let mut failure = thread.stream_failed(&root).expect("current turn");
    failure
        .commit(
            Ok(stored),
            || panic!("open step"),
            |journal, updates| {
                let edits = updates.expect("stored projection");
                assert_eq!(edits.steps.len(), 1);
                assert_eq!(edits.steps[0].item, item);
                assert!(edits.steps[0].status == Status::Interrupted);
                assert_eq!(edits.messages[0].id, item);
                assert!(!edits.messages[0].streaming);
                assert_eq!(journal.history[0].messages.len(), 2);
                Ok(())
            },
        )
        .expect("failed turn settlement");
}

#[test]
#[ignore = "Requires the selected Codex app-server with offline loopback permission on macOS"]
fn offline_codex_closing_the_ingestion_channel_keeps_only_the_committed_paragraph() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let command = local_command(&root, listener.local_addr().unwrap().port());
    let owner = Binding {
        agent: "codex".into(),
        account: "offline".into(),
        workspace: "temporary".into(),
        environment: "local".into(),
    };
    let mut thread = Thread::<()>::default();
    thread.queue().push_back(Draft {
        text: "offline usage".into(),
        ..Draft::default()
    });
    let attempt = thread.begin(owner.clone(), true).unwrap().id;
    std::thread::scope(|scope| {
        let endpoint = scope.spawn(|| partial(&listener));
        runtime().block_on(async {
            let mut process = signed_out_process(command).await;
            let body = start_turn(
                &mut process,
                json!({"cwd":root,"ephemeral":true,"approvalPolicy":"never",
                "modelProvider":"localqa","model":"gpt-5","sandbox":"read-only"}),
            )
            .await;
            let native = body["thread"]["id"].as_str().unwrap();
            let (turn, item, text) = read_partial(&mut process, native).await;
            close_receiver(&mut thread, &owner, attempt, &turn, &item, &text);
            interrupt(&mut process, native, &turn).await;
            assert!(process.shutdown(limits()).await.unwrap().success());
        });
        drop(endpoint.join().unwrap());
    });
    assert_eq!(thread.history()[0].messages[1].text, VISIBLE.trim_end());
    println!(
        "Native delta, rejected second paragraph, interrupted reply, interrupt receipt and terminal event confirmed."
    );
}
