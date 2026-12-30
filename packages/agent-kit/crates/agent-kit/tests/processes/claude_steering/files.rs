//! Let the installed CLI perform both reads. The loopback endpoint sees
//! only the caller's link until the corresponding tool has actually run.
use super::{
    FIRST, Selection, TcpListener, input, json, limits, request, respond, response, runtime, send,
    start,
};
use canonic_agent_kit::dispatch::context::files::{Bundle, Paths};
use std::path::{Path, PathBuf};

const MODEL: &str = "claude-sonnet-4-6";
const FACTS: &str = "fixture-server-status-stale-041";
const PLAYBOOK: &str = "fixture-approved-investigation-092";
const WITHHELD: &str = "fixture-withheld-guest-713";

fn reply(listener: &TcpListener, index: usize, expected: &str, next: Option<&Path>) {
    let (stream, body) = request(listener);
    assert!(!body.to_string().contains(WITHHELD));
    let messages = body["messages"].to_string();
    assert!(messages.contains(expected));
    assert_eq!(messages.contains(PLAYBOOK), index >= 1);
    assert_eq!(messages.contains(FACTS), index == 2);
    let (block, delta, reason) = if let Some(path) = next {
        let args = json!({"file_path":path});
        (
            json!({"type":"tool_use","id":format!("toolu_read_{index}"),"name":"Read","input":{}}),
            json!({"type":"input_json_delta","partial_json":args.to_string()}),
            "tool_use",
        )
    } else {
        (
            json!({"type":"text","text":""}),
            json!({"type":"text_delta","text":"fixture complete"}),
            "end_turn",
        )
    };
    let data = response(&index.to_string(), MODEL, block, delta, reason);
    respond(stream, &data);
}

async fn read_files(program: &Path, root: &Path, port: u16, paths: &Paths, message: &str) {
    let selection = Selection::explicit(MODEL, None).unwrap();
    let mut child = start(root, program, port, &selection, "Read", false);
    send(
        &mut child,
        json!({"type":"control_request","request_id":"init",
        "request":{"subtype":"initialize"}}),
    )
    .await;
    loop {
        let event = child.next_record().await.expect("native reply");
        match event["type"].as_str() {
            Some("control_response") if event["response"]["request_id"] == "init" => {
                assert_eq!(event["response"]["subtype"], "success");
                send(&mut child, input(FIRST, message)).await;
            }
            Some("control_request") => {
                let tool = &event["request"];
                assert_eq!(tool["subtype"], "can_use_tool");
                assert_eq!(tool["tool_name"], "Read");
                let path = Path::new(tool["input"]["file_path"].as_str().unwrap());
                assert!(path == paths.context || Some(path) == paths.prompt.as_deref());
                send(
                    &mut child,
                    json!({"type":"control_response","response":{"subtype":"success",
                        "request_id":event["request_id"],
                        "response":{"behavior":"allow","updatedInput":tool["input"]}}}),
                )
                .await;
            }
            Some("result") => {
                assert_eq!(event["subtype"], "success");
                assert_eq!(event["result"], "fixture complete");
                break;
            }
            _ => {}
        }
    }
    let process = child.finish().await.unwrap().unwrap();
    let (status, _) = process.capture(Vec::new(), limits()).await.unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "Requires the selected macOS Claude Code binary with local loopback access"]
fn offline_claude_reads_only_the_linked_prompt_then_its_context() {
    let program = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").expect("provider"));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let bundle = Bundle::prepare_named(&root, 8192, FACTS, "instructions", |context| {
        Ok(Some(format!("{PLAYBOOK}\n{}", context.display())))
    })
    .unwrap();
    let paths = bundle.verify().unwrap();
    let prompt = paths.prompt.as_deref().unwrap();
    let message = format!("Local prompt fixture {}", prompt.display());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            reply(&listener, 0, &message, Some(prompt));
            reply(
                &listener,
                1,
                paths.context.to_str().unwrap(),
                Some(&paths.context),
            );
            reply(&listener, 2, FACTS, None);
        });
        runtime().block_on(read_files(&program, &root, port, paths, &message));
    });
    let folder = prompt.parent().unwrap().to_owned();
    drop(bundle);
    assert!(!folder.exists());
    println!("Native Claude read the supplied prompt, then the context. Both files were released.");
}

#[test]
#[ignore = "Requires the selected macOS Claude Code binary with local loopback access"]
fn offline_claude_reads_only_the_approved_synthetic_answer() {
    use canonic_agent_kit::dispatch::{
        runs::{Phase, Run, Source},
        secrets::{Answer, Delivery, Owner, Request, Secret, Values},
    };
    let program = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").expect("provider"));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let owner = Owner {
        project: "acme".into(),
        thread: super::SESSION.into(),
        item: FIRST.into(),
        run: Run {
            session: 1,
            ordinal: 1,
            source: Source::Task(1),
            phase: Phase::Waiting,
        },
    };
    let mut private = owner.clone();
    private.item = "unshared".into();
    let open = |user: &Owner, mode, text: &str| {
        let mut card = Request::open(user.clone(), vec![], mode, 100).expect("request");
        let value = Secret::new(text.into()).expect("synthetic value");
        card.answer(user, 1, 60, Answer::Save(Values::Single(value)))
            .expect("approve");
        card
    };
    let mut hidden = open(&private, Delivery::Private, WITHHELD);
    assert!(hidden.files(&private, 2, &root).is_err());
    let mut approved = open(&owner, Delivery::Files, FACTS);
    let files = approved.files(&owner, 2, &root).unwrap();
    let paths = Paths {
        context: files.paths().unwrap().remove(&None).unwrap(),
        prompt: None,
    };
    let message = format!("{PLAYBOOK} {}", paths.context.display());
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            reply(&listener, 1, &message, Some(&paths.context));
            reply(&listener, 2, FACTS, None);
        });
        runtime().block_on(read_files(&program, &root, port, &paths, &message));
    });
    assert!(approved.files(&owner, 3, &root).is_err());
    assert!(hidden.consume(&private, 3).is_ok());
    drop(files);
    assert!(!paths.context.exists());
}

#[test]
#[ignore = "Requires the selected macOS Claude Code binary with local loopback access"]
fn offline_claude_receives_only_the_reviewed_guest_message_and_file() {
    use super::{Instant, Thread, binding};
    use canonic_agent_kit::dispatch::guest::{File, Limits, Message};

    let program = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").expect("provider"));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut thread = Thread::<()>::default();
    let link = thread
        .invite_guest(Limits::t3(512, 3), Instant::now())
        .unwrap();
    let browser = thread.claim_guest(link, Instant::now()).unwrap();
    let guest = |text: &str, data: &str| Message {
        text: text.into(),
        files: Box::new([File::read("status.txt", "text/plain", data.as_bytes(), 8192).unwrap()]),
    };
    thread
        .submit_guest(browser, guest(WITHHELD, WITHHELD), Instant::now())
        .unwrap();
    let chosen = thread
        .submit_guest(browser, guest(PLAYBOOK, FACTS), Instant::now())
        .unwrap();
    assert!(thread.begin(binding(), false).is_err());
    let (_, review) = thread
        .guest_requests(Instant::now())
        .find(|(key, _)| *key == chosen)
        .unwrap();
    assert_eq!(&*review.text, PLAYBOOK);
    let context = std::str::from_utf8(&review.files[0].bytes).unwrap();
    assert_eq!(context, FACTS);
    let bundle = Bundle::prepare(&root, 8192, context, |_| Ok(None)).unwrap();
    let paths = bundle.verify().unwrap();
    thread
        .approve_guest(chosen, vec![json!(paths.context)], Instant::now())
        .unwrap();
    let delivery = thread.begin(binding(), false).unwrap();
    let message = format!(
        "{} {}",
        delivery.draft.text,
        delivery.draft.attachments[0].as_str().unwrap()
    );
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            reply(&listener, 1, &message, Some(&paths.context));
            reply(&listener, 2, FACTS, None);
        });
        runtime().block_on(read_files(&program, &root, port, paths, &message));
    });
    thread.finish(delivery.id, None, None).unwrap();
    assert_eq!(thread.guest_requests(Instant::now()).count(), 1);
    assert!(thread.revoke_guest(link));
    assert!(thread.queue().is_empty());
    println!("Claude read the approved guest context. The other request stayed private.");
}
