//! Standalone ACP comparisons in the disposable macOS job.
use super::*;
use canonic_agent_kit::{
    acp::{
        Content, SteerEnd, UpdateKind,
        opencode::{Delivery, child_updates},
    },
    opencode::acp::sessions::Pages,
    sessions::InputMode,
};
use std::collections::BTreeSet;

#[path = "family.rs"]
mod family;

struct Host {
    _temp: tempfile::TempDir,
    root: PathBuf,
    project: PathBuf,
    binary: PathBuf,
    home: PathBuf,
}
impl Host {
    fn isolated() -> Self {
        let binary = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").unwrap());
        assert!(binary.is_absolute());
        let binary = binary.canonicalize().unwrap();
        let home = dirs::home_dir().unwrap().canonicalize().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert!(!root.starts_with(&home));
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        Self {
            _temp: temp,
            root,
            project,
            binary,
            home,
        }
    }
    fn launch(&self) -> (Diagnostics, Process) {
        launch(&self.root, &self.project, &self.binary, &self.home)
    }
}

async fn refuse(agent: &mut Process, request: impl FnOnce(&mut Client) -> relay::Result<Value>) {
    let mut op = agent.begin(prompt::limits(), request).unwrap();
    loop {
        match op.next().await.unwrap() {
            Event::Reply { result: Err(_), .. } => return,
            Event::Notification { .. } | Event::Update(_) => {}
            _ => panic!("expected a refusal without further interaction"),
        }
    }
}

#[test]
#[ignore = "requires an isolated standalone process, no external login"]
fn isolated_acp_login_negotiates_three_fresh_handshakes() {
    let host = Host::isolated();
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async{
        for (login,args) in [
            (Login::Terminal,Some(["acp","--login"])),
            (Login::LegacyTerminal,Some(["auth","login"])),
            (Login::Agent,None),
        ]{
            let (_diagnostics,mut agent)=host.launch();
            let reply=call(&mut agent,|client|client.initialize(&relay::Client{name:"test",version:"1"},
                child_updates(login.capabilities(false,false))?
            )).await;
            let Event::Reply{result:Ok(body),..}=reply else {panic!("no handshake")};
            let selected=login.negotiate(&body).unwrap();
            assert_eq!(selected.terminal_args(),args);
            assert!(agent.client().supports_opencode_children());
            assert!(agent.client().supports_opencode_steering());
            if args.is_none(){
                refuse(&mut agent,|client|client.authenticate("unknown")).await;
                // This peer acknowledges the method locally. No account is configured.
                let event=call(&mut agent,|client|Ok(selected.authenticate(client).unwrap())).await;
                assert!(matches!(event, Event::Reply{result:Ok(body),..} if body==serde_json::json!({})));
            }
            assert!(agent.shutdown(prompt::limits()).await.unwrap().success());
        }
    });
}

async fn remember(agent: &mut Process, cwd: &Path) -> String {
    let options = Session {
        cwd,
        servers: &[],
        additional_directories: None,
    };
    let opened = call(agent, |client| client.open(Open::New, &options)).await;
    let mut menu = Menu::opened(&opened).unwrap();
    choose_agent(agent, &mut menu, "plan").await;
    call(agent, |client| client.close(menu.session())).await;
    menu.session().to_owned()
}

async fn listed(agent: &mut Process, dir: &Path) -> (Vec<usize>, BTreeSet<String>) {
    let mut pages = Pages::new(Some(dir.to_owned()), 3);
    let mut ids = BTreeSet::new();
    let mut sizes = Vec::new();
    while let Some(n) = pages
        .next_native(
            agent,
            prompt::limits(),
            |_| {},
            |rows| {
                for row in rows {
                    assert_eq!(row.cwd, dir);
                    assert!(row.title().is_some_and(|s| !s.is_empty()));
                    assert!(row.updated_at().is_some_and(|s| s.ends_with('Z')));
                    assert!(ids.insert(row.session.to_owned()));
                }
                rows.len()
            },
        )
        .await
        .unwrap()
    {
        sizes.push(n);
    }
    (sizes, ids)
}

#[test]
#[ignore = "requires a disposable ACP project and database"]
fn isolated_acp_scopes_two_pages_and_rejects_stale_attachments() {
    let host = Host::isolated();
    let other = host.root.join("other");
    fs::create_dir(&other).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (_diagnostics, mut agent) = host.launch();
            initialize(&mut agent).await;
            let mut expected = BTreeSet::new();
            for _ in 0..101 {
                assert!(expected.insert(remember(&mut agent, &host.project).await));
            }
            let foreign = remember(&mut agent, &other).await;
            let (sizes, ids) = listed(&mut agent, &host.project).await;
            // The last populated page still carries a cursor in 2.7.0.
            // Only the empty page that follows ends traversal.
            assert_eq!(sizes, [100, 1, 0]);
            assert!(ids == expected);
            let options = Session {
                cwd: &host.project,
                servers: &[],
                additional_directories: None,
            };
            refuse(&mut agent, |client| {
                client.open(Open::Resume(&foreign), &options)
            })
            .await;
            let old = expected.pop_first().unwrap();
            call(&mut agent, |client| client.delete(&old)).await;
            refuse(&mut agent, |client| client.open(Open::Load(&old), &options)).await;
            assert!(listed(&mut agent, &host.project).await.1 == expected);
            assert!(listed(&mut agent, &other).await.1 == BTreeSet::from([foreign]));
            assert!(agent.shutdown(prompt::limits()).await.unwrap().success());
        });
}

async fn inject(agent: &mut Process, session: &str, peer: NativeProcess) -> NativeProcess {
    let mut op = agent
        .begin(prompt::limits(), |client| {
            client.prompt_opencode(session, &[Content::Text("acp-hold")])
        })
        .unwrap();
    let watch = op.steer_watch().unwrap();
    let mut follow = None;
    let mut held = Some(peer);
    let mut released = None;
    let mut text = String::new();
    while !op.complete() {
        match op.next().await.expect("steering event") {
            Event::Update(update)
                if update.kind == UpdateKind::Message && update.session == session =>
            {
                text.push_str(update.data["content"]["text"].as_str().unwrap());
                if follow.is_none() && text == "holding" {
                    follow = Some(
                        op.steer_opencode(&[
                            Content::Text("acp-redirect"),
                            Content::Text("reviewed-detail"),
                        ])
                        .await
                        .unwrap(),
                    );
                }
            }
            event @ Event::Reply {
                method: "_session/steering",
                ..
            } => {
                assert_eq!(
                    Delivery::read(&event, session, follow.unwrap()).unwrap(),
                    Delivery::Injected
                );
                let mut io = held
                    .take()
                    .unwrap()
                    .exchange(
                        b"release\n".to_vec(),
                        InputMode::Interactive,
                        prompt::limits(),
                    )
                    .unwrap();
                assert_eq!(io.next_record().await.unwrap()["released"], true);
                released = io.finish().await.unwrap();
            }
            Event::Reply {
                method: "session/prompt",
                result: Ok(body),
                ..
            } => assert_eq!(body["stopReason"], "end_turn"),
            Event::Notification { .. } | Event::Update(_) => {}
            _ => panic!("unexpected redirect reply or host request"),
        }
    }
    assert_eq!(watch.end(), Some(SteerEnd::Finished));
    assert!(text == "holdingredirected", "unexpected assistant updates");
    released.unwrap()
}

#[test]
#[ignore = "requires the disposable binary and private deterministic model"]
fn isolated_acp_injects_reviewed_blocks_during_an_active_turn() {
    let host = Host::isolated();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (peer, config, token) = prompt::model(&host.root, &host.project, &host.home).await;
            let (_diagnostics, mut agent) = launch_with_provider(
                &host.root,
                &host.project,
                &host.binary,
                &host.home,
                &config,
                &token,
            );
            initialize(&mut agent).await;
            let opened = call(&mut agent, |client| {
                client.open(
                    Open::New,
                    &Session {
                        cwd: &host.project,
                        servers: &[],
                        additional_directories: None,
                    },
                )
            })
            .await;
            let menu = Menu::opened(&opened).unwrap();
            let peer = inject(&mut agent, menu.session(), peer).await;
            assert!(agent.shutdown(prompt::limits()).await.unwrap().success());
            peer.exchange(vec![], InputMode::Once, prompt::limits())
                .unwrap()
                .finish()
                .await
                .unwrap();
        });
}
