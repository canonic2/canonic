use super::*;
use canonic_agent_kit::{
    acp::{Content, Update, UpdateKind},
    opencode::acp::view::{Observation, Turn, Usage},
    sessions::InputMode,
};
use serde_json::json;

pub(super) fn limits() -> Limits {
    Limits {
        timeout: Some(Duration::from_secs(45)),
        ..Limits::default()
    }
}

pub(super) async fn model(
    root: &Path,
    project: &Path,
    home: &Path,
) -> (NativeProcess, String, String) {
    let runtime = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_RUNTIME").unwrap());
    assert!(runtime.is_absolute());
    let runtime = runtime.canonicalize().unwrap();
    assert!(!runtime.starts_with(home));
    let module = root.join("model.mjs");
    fs::write(&module, include_bytes!("../fixtures/opencode-model.mjs")).unwrap();
    let mut command = confined(root, project, &runtime, home, Network::Offline);
    command.arg(module);
    let server = NativeProcess::spawn(command.into()).unwrap();
    let mut ready = server
        .exchange(vec![], InputMode::Interactive, limits())
        .unwrap();
    let address = ready.next_record().await.unwrap();
    let port = address["port"].as_u64().unwrap();
    assert!((1..=65535).contains(&port));
    let token = address["token"].as_str().unwrap().to_owned();
    let mut config: Value =
        serde_json::from_str(include_str!("../fixtures/opencode-offline.json")).unwrap();
    config["providers"]["offline"]["settings"]["baseURL"] =
        json!(format!("http://127.0.0.1:{port}/v1"));
    (
        ready.finish().await.unwrap().unwrap(),
        config.to_string(),
        token,
    )
}

async fn prompt(agent: &mut Process, session: &str, request: &str, reply: &str) -> String {
    let hidden =
        json!({"type":"text","text":"acp-client-only","annotations":{"audience":["user"]}});
    collect(
        agent,
        session,
        &[
            Content::Text(request),
            Content::Context("acp-context"),
            Content::Block(&hidden),
        ],
        reply,
        request == "acp-pause",
    )
    .await
    .1
    .expect("first assistant text ID")
}

pub(super) async fn blocks(
    agent: &mut Process,
    session: &str,
    content: &[Content<'_>],
    reply: &str,
    pause: bool,
) -> Option<Update> {
    collect(agent, session, content, reply, pause).await.0
}

async fn collect(
    agent: &mut Process,
    session: &str,
    content: &[Content<'_>],
    reply: &str,
    pause: bool,
) -> (Option<Update>, Option<String>) {
    let mut first = None;
    let mut commands = None;
    let mut turn = None;
    let mut op = agent
        .begin(limits(), |client| {
            let frame = client.prompt(session, content)?;
            turn = Some(Turn::start(&frame).unwrap());
            Ok(frame)
        })
        .unwrap();
    let mut turn = turn.unwrap();
    let mut answer = String::new();
    let mut cancelled = false;
    loop {
        match op.next().await.expect("ACP prompt event") {
            Event::Update(update) => {
                let observed = turn.observe(&update).expect("scoped update");
                if observed.child.is_none() && update.kind == UpdateKind::Message {
                    if let Some(text) = update.data["content"]["text"].as_str() {
                        if first.is_none() {
                            first = update.data["messageId"].as_str().map(str::to_owned);
                        }
                        answer.push_str(text);
                    }
                    if pause && !cancelled && answer == reply {
                        op.cancel_with_replies().await.unwrap();
                        cancelled = true;
                    }
                } else if observed.child.is_none() && update.kind == UpdateKind::Commands {
                    commands = Some(update);
                }
            }
            event @ Event::Reply { .. } => {
                let usage = turn.finish(&event).expect("matched prompt");
                let Event::Reply { result, .. } = event else {
                    unreachable!()
                };
                let body = result.unwrap_or_else(|error| {
                    panic!(
                        "offline prompt rejected, code {:?}, provider {:?}",
                        error["code"].as_i64(),
                        error["data"]["status"].as_u64()
                    )
                });
                assert!(
                    answer == reply,
                    "unexpected model response for {reply}, bytes {}",
                    answer.len()
                );
                if pause {
                    assert!(cancelled && body["stopReason"] == "cancelled");
                } else {
                    assert!(body["stopReason"] == "end_turn");
                    assert_eq!(
                        usage,
                        Some(Usage {
                            input: 17,
                            output: 3,
                            total: 20
                        })
                    );
                    let report = turn.session_usage().expect("context report");
                    assert_eq!(report.size, 64000);
                    assert!(report.used > 0);
                }
                return (commands, first);
            }
            Event::Request { .. } => panic!("unexpected ACP request"),
            Event::Notification { .. } => {}
        }
    }
}

async fn replay(agent: &mut Process, session: &str, options: &Session<'_>, first: &str) {
    let mut op = agent
        .begin(limits(), |client| client.open(Open::Load(session), options))
        .unwrap();
    let mut user = String::new();
    let mut assistant = String::new();
    loop {
        match op.next().await.unwrap() {
            Event::Update(update) => {
                assert!(update.session == session);
                let observed = Observation::parse(&update).unwrap();
                if observed.child.is_none()
                    && let Some(text) = update.data["content"]["text"].as_str()
                {
                    match update.kind {
                        UpdateKind::User => user.push_str(text),
                        UpdateKind::Message => {
                            assert_eq!(update.data["messageId"], first);
                            assistant.push_str(text);
                        }
                        _ => {}
                    }
                }
            }
            Event::Reply { result: Ok(_), .. } => break,
            Event::Notification { .. } => {}
            _ => panic!("ACP replay failed"),
        }
    }
    assert!(user.contains("acp-start") && !user.contains("acp-context"));
    assert!(assistant.contains("scoped reply"));
}

#[test]
#[ignore = "requires a disposable ACP host, private runtime and local test provider"]
fn isolated_opencode_acp_turn_replays_cancels_and_resumes() {
    let binary = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").unwrap());
    assert!(binary.is_absolute());
    let program = binary.canonicalize().unwrap();
    let home = dirs::home_dir().unwrap().canonicalize().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(!root.starts_with(&home));
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("AGENTS.md"), "acp-project-instruction").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (peer, config, token) = model(&root, &project, &home).await;
        let start = || launch_with_provider(&root, &project, &program, &home, &config, &token);
        let options = Session {
            cwd: &project,
            servers: &[],
            additional_directories: Some(&[]),
        };
        let (first, mut agent) = start();
        initialize(&mut agent).await;
        let opened = call(&mut agent, |client| client.open(Open::New, &options)).await;
        let menu = Menu::opened(&opened).unwrap();
        let Event::Reply {
            result: Ok(body), ..
        } = &opened
        else {
            panic!("missing reply")
        };
        assert_eq!(menu.modes().unwrap().unwrap(), body["modes"]);
        assert!(menu.current("model") == Some("offline/sample"));
        let session = menu.session();
        let message = prompt(&mut agent, session, "acp-start", "scoped reply").await;
        check_roots(&mut agent, &project, "completed", &[(session, &[])]).await;
        assert!(agent.shutdown(limits()).await.unwrap().success());
        drop(first);
        let (_last, mut agent) = start();
        initialize(&mut agent).await;
        replay(&mut agent, session, &options, &message).await;
        prompt(&mut agent, session, "acp-pause", "waiting").await;
        prompt(&mut agent, session, "acp-finish", "resumed reply").await;
        call(&mut agent, |client| client.delete(session)).await;
        assert!(agent.shutdown(limits()).await.unwrap().success());
        peer.exchange(vec![], InputMode::Once, limits())
            .unwrap()
            .finish()
            .await
            .unwrap();
    });
}
