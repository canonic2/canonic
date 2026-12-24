use super::*;
use canonic_agent_kit::opencode::acp::mcp::declaration;

async fn attach(agent: &mut Process, cwd: &Path, servers: &[Value]) -> String {
    let event = call(agent, |client| {
        client.open(
            Open::New,
            &Session {
                cwd,
                servers,
                additional_directories: Some(&[]),
            },
        )
    })
    .await;
    Menu::opened(&event).unwrap().session().to_owned()
}

// The installed tool registry debounces updates. Observe its actual
// projection at the provider, including after the final owner closes.
async fn expect_tools(agent: &mut Process, observer: &str, expected: &str) {
    for _ in 0..12 {
        let mut op = agent
            .begin(limits(), |client| {
                client.prompt(observer, &[Content::Text("acp-mcp-observe")])
            })
            .unwrap();
        let mut answer = String::new();
        loop {
            match op.next().await.unwrap() {
                Event::Update(item) if item.kind == UpdateKind::Message => {
                    answer.push_str(item.data["content"]["text"].as_str().unwrap_or_default());
                }
                Event::Reply {
                    result: Ok(body), ..
                } => {
                    assert!(body["stopReason"] == "end_turn", "observer stop");
                    break;
                }
                Event::Notification { .. } | Event::Update(_) => {}
                _ => panic!("observer prompt failed"),
            }
        }
        if answer == expected {
            return;
        }
        assert!(matches!(
            answer.as_str(),
            "both" | "shared" | "unique" | "neither" | "remote"
        ));
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    panic!("MCP tools never reached {expected}");
}

pub(super) async fn compare(agent: &mut Process, project: &Path, observer: &str) {
    let program = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_RUNTIME").unwrap());
    assert!(program.is_absolute());
    let program = program.canonicalize().unwrap();
    assert!(!program.starts_with(dirs::home_dir().unwrap().canonicalize().unwrap()));
    let module = project.join("fixture.mjs");
    fs::write(&module, include_bytes!("../fixtures/opencode-mcp-app.mjs")).unwrap();
    let server = |name| {
        declaration(name, &json!({"type":"local","command":[program,module]}))
            .expect("stdio proposal")
    };
    let first = attach(agent, project, &[server("shared"), server("unique")]).await;
    let second = attach(agent, project, &[server("shared")]).await;
    assert!(first != second && first != observer && second != observer);
    expect_tools(agent, observer, "both").await;
    call(agent, |client| client.close(&first)).await;
    expect_tools(agent, observer, "shared").await;
    call(agent, |client| client.close(&second)).await;
    expect_tools(agent, observer, "neither").await;
}

async fn lookup(agent: &mut Process, observer: &str, generation: &str) {
    expect_tools(agent, observer, "remote").await;
    let text = format!("acp-http-{generation}");
    let mut op = agent
        .begin(limits(), |client| {
            client.prompt(observer, &[Content::Text(&text)])
        })
        .unwrap();
    let mut answer = String::new();
    let mut tool = false;
    loop {
        match op.next().await.expect("MCP prompt response") {
            Event::Update(update) if update.kind == UpdateKind::Tool => tool = true,
            Event::Update(update) if update.kind == UpdateKind::Message => {
                answer.push_str(update.data["content"]["text"].as_str().expect("answer"));
            }
            Event::Reply {
                result: Ok(body), ..
            } => {
                assert!(tool && body["stopReason"] == "end_turn");
                assert!(answer == format!("verified {generation}"));
                return;
            }
            Event::Notification { .. } | Event::Update(_) => {}
            _ => panic!("unexpected MCP interaction"),
        }
    }
}

pub(super) async fn remote(agent: &mut Process, project: &Path, observer: &str, config: &Value) {
    let mut url = Url::parse(
        config["providers"]["offline"]["settings"]["baseURL"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    url.set_path("/mcp");
    let server = |generation| {
        declaration(
            "remote",
            &json!({
                "type":"remote","url":url.as_str(),"oauth":false,
                "headers":{"X-Example-Generation":generation}
            }),
        )
        .expect("HTTP proposal")
    };
    let mut unsupported = server("first");
    unsupported["type"] = json!("sse");
    assert!(
        agent
            .begin(limits(), |client| client.open(
                Open::New,
                &Session {
                    cwd: project,
                    servers: &[unsupported],
                    additional_directories: None
                }
            ))
            .is_err()
    );
    let owner = attach(agent, project, &[server("first")]).await;
    // Closing an unused ACP session deletes it. Exercise the owner's grant
    // before closing, and observe the same tool on a separate session.
    lookup(agent, &owner, "first").await;
    expect_tools(agent, observer, "remote").await;
    call(agent, |client| client.close(&owner)).await;
    expect_tools(agent, observer, "neither").await;
    call(agent, |client| {
        client.open(
            Open::Resume(&owner),
            &Session {
                cwd: project,
                servers: &[server("second")],
                additional_directories: None,
            },
        )
    })
    .await;
    lookup(agent, observer, "second").await;
    call(agent, |client| client.close(&owner)).await;
    expect_tools(agent, observer, "neither").await;
}
