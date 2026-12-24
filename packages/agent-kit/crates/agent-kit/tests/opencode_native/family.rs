//! Native child notifications may arrive after the parent prompt reply.
use super::*;
use canonic_agent_kit::{
    acp::native::Connection,
    opencode::acp::children::{Family, Notice, Payload, Status},
};
use serde_json::json;

#[derive(Default)]
struct Seen {
    ids: [String; 2],
    created: [bool; 2],
    running: [bool; 2],
    completed: [bool; 2],
    text: [String; 2],
    tool: bool,
}

impl Seen {
    fn record(&mut self, notice: Notice<'_>) {
        let index = match notice.child.depth {
            Some(1) => 0,
            Some(2) => 1,
            _ => panic!("unexpected subagent depth"),
        };
        let title = ["Review child example", "Review nested example"][index];
        if self.ids[index].is_empty() {
            self.ids[index] = notice.child.id.to_owned();
        }
        assert!(self.ids[index] == notice.child.id);
        if index == 1 {
            assert!(self.ids[0] == notice.child.parent);
        }
        match notice.payload {
            Payload::Status { status, .. } => match status {
                Status::Created => {
                    assert!(notice.child.title == Some(title));
                    self.created[index] = true;
                }
                Status::Running => self.running[index] = true,
                Status::Completed => self.completed[index] = true,
                Status::Failed | Status::Interrupted => {
                    panic!("child stopped with {status:?} at depth {}", index + 1)
                }
            },
            Payload::Update(update) => match update.kind {
                UpdateKind::Message => self.text[index]
                    .push_str(update.data["content"]["text"].as_str().expect("child text")),
                UpdateKind::Tool if index == 0 => self.tool = true,
                _ => {}
            },
        }
    }
}

async fn follow(connection: &mut Connection, session: &str) -> Seen {
    let mut seen = Seen::default();
    let mut family = Family::new(session, 2).unwrap();
    let request = connection
        .request(|client| client.prompt(session, &[Content::Text("acp-tree-root")]))
        .await
        .unwrap();
    let mut replied = false;
    let mut response = String::new();
    while !replied || seen.completed != [true, true] {
        let event = connection.next().await.unwrap_or_else(|_| {
            panic!(
                "family stream ended, reply {replied}, created {:?}, running {:?}, complete {:?}",
                seen.created, seen.running, seen.completed
            )
        });
        if let Some(notice) = family.observe(&event).expect("scoped family") {
            seen.record(notice);
            continue;
        }
        match event {
            Event::Reply {
                id,
                result: Ok(body),
                ..
            } => {
                assert_eq!(id, request);
                assert!(!replied && body["stopReason"] == "end_turn");
                replied = true;
            }
            Event::Update(update) => {
                assert!(update.child().is_none());
                if update.kind == UpdateKind::Message {
                    response.push_str(update.data["content"]["text"].as_str().unwrap());
                }
            }
            Event::Notification { .. } => {}
            _ => panic!("unexpected request or prompt failure"),
        }
    }
    assert_eq!(seen.created, [true, true]);
    assert_eq!(seen.running, [true, true]);
    assert!(seen.tool);
    assert!(response.contains("root reply") && !response.contains("leaf reply"));
    assert!(seen.text[0].contains("branch reply"));
    assert!(seen.text[1].contains("leaf reply"));
    seen
}

async fn verify_list(connection: &mut Connection, dir: &Path, session: &str, seen: &Seen) {
    let mut pages = Pages::new(Some(dir.to_owned()), 1);
    connection
        .request(|client| {
            Ok(pages
                .request(client)
                .expect("start list")
                .expect("first page"))
        })
        .await
        .unwrap();
    let mut restored = Family::new(session, 2).unwrap();
    loop {
        let event = connection.next().await.expect("list response");
        if matches!(event, Event::Update(_) | Event::Notification { .. }) {
            continue;
        }
        let rows = pages.accept(&event).expect("session listings");
        assert_eq!(rows.len(), 3);
        for (index, id) in seen.ids.iter().enumerate() {
            let row = rows
                .iter()
                .find(|row| row.session == id.as_str())
                .expect("same child");
            let parent = if index == 0 {
                session
            } else {
                seen.ids[0].as_str()
            };
            assert!(row.child.is_some_and(|c| c.parent == parent));
            restored.restore(row).expect("known ancestry");
            assert_eq!(restored.status(id), None);
        }
        return;
    }
}

#[test]
#[ignore = "requires an isolated ACP process and a private model on loopback"]
fn isolated_acp_follows_nested_child_notifications() {
    let host = Host::isolated();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (peer, base, token) = prompt::model(&host.root, &host.project, &host.home).await;
            let mut config: Value = serde_json::from_str(&base).unwrap();
            config["providers"]["offline"]["models"]["sample"]["capabilities"] =
                json!({"tools":true});
            config["experimental"] = json!({"full_codemode":false,"subagent_depth":2});
            config["permissions"] = json!([
                {"action":"execute","resource":"*","effect":"deny"},
                {"action":"subagent","resource":"general","effect":"allow"}
            ]);
            let (_log, mut agent) = launch_with_provider(
                &host.root,
                &host.project,
                &host.binary,
                &host.home,
                &config.to_string(),
                &token,
            );
            call(&mut agent, |client| {
                client.initialize(
                    &relay::Client {
                        name: "example",
                        version: "1",
                    },
                    child_updates(Login::Agent.capabilities(false, false))?,
                )
            })
            .await;
            assert!(agent.client().supports_opencode_children());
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
            let mut connection = agent.into_connection(prompt::limits()).unwrap();
            let seen = follow(&mut connection, menu.session()).await;
            verify_list(&mut connection, &host.project, menu.session(), &seen).await;
            assert!(
                connection
                    .shutdown(prompt::limits())
                    .await
                    .unwrap()
                    .success()
            );
            peer.exchange(vec![], InputMode::Once, prompt::limits())
                .unwrap()
                .finish()
                .await
                .unwrap();
        });
}
