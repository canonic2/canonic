//! Real ACP v1 prompts, with a local synthetic provider.
use super::{
    prompt::{blocks, limits, model},
    *,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use canonic_agent_kit::{
    acp::{Content, Update, UpdateKind},
    opencode::acp::commands::{Commands, Route},
    sessions::InputMode,
};
use serde_json::json;
use url::Url;

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

async fn open(agent: &mut Process, project: &Path) -> (Menu, Option<Update>) {
    open_for(agent, project, "offline/sample").await
}

async fn open_for(agent: &mut Process, project: &Path, expected: &str) -> (Menu, Option<Update>) {
    let mut op = agent
        .begin(limits(), |client| {
            client.open(
                Open::New,
                &Session {
                    cwd: project,
                    servers: &[],
                    additional_directories: Some(&[]),
                },
            )
        })
        .unwrap();
    let mut commands = None;
    loop {
        match op.next().await.unwrap() {
            Event::Update(update) if update.kind == UpdateKind::Commands => commands = Some(update),
            event @ Event::Reply { result: Ok(_), .. } => {
                let menu = Menu::opened(&event).unwrap();
                assert_eq!(menu.current("model"), Some(expected));
                return (menu, commands);
            }
            Event::Update(_) | Event::Notification { .. } => {}
            _ => panic!("unexpected ACP session response"),
        }
    }
}

async fn resources(agent: &mut Process, project: &Path, session: &str) {
    let caps = &agent.capabilities().unwrap()["promptCapabilities"];
    assert!(caps["embeddedContext"] == true && caps["image"] == true && caps["audio"] != true);
    assert!(
        agent
            .begin(limits(), |client| client.prompt(
                session,
                &[Content::Audio {
                    mime: "audio/wav",
                    data: "AA=="
                }]
            ))
            .is_err()
    );
    let file = |name: &str| Url::from_file_path(project.join(name)).unwrap();
    let local = file("local notes.txt");
    let missing = file("missing.txt");
    let mut editor = Url::parse("zed://file").unwrap();
    editor
        .query_pairs_mut()
        .append_pair("path", project.join("editor.txt").to_str().unwrap());
    let hidden = json!({"type":"resource","resource":{"uri":"example://notes/private","text":"acp-client-only"},"annotations":{"audience":["user"]}});
    let links = [
        Content::Text("acp-resources"),
        Content::Block(&hidden),
        Content::Resource {
            uri: "example://notes/item",
            text: "inline-payload",
        },
        Content::Link {
            uri: local.as_str(),
            name: "local",
        },
        Content::Link {
            uri: editor.as_str(),
            name: "editor",
        },
        Content::Link {
            uri: missing.as_str(),
            name: "missing",
        },
        Content::Link {
            uri: "https://example.invalid/spec",
            name: "spec",
        },
    ];
    blocks(agent, session, &links, "resources delivered", false).await;
    let linked = json!({"type":"image","uri":file("linked.png").as_str(),"mimeType":"image/png"});
    let resource = file("linked.png");
    let wire = canonic_agent_kit::opencode::acp::prompt::image_link(&linked, "linked.png").unwrap();
    let inferred =
        json!({"type":"resource","resource":{"uri":"example://notes/inferred.png","blob":PNG}});
    let hidden_image = json!({"type":"image","mimeType":"image/png","data":PNG,"annotations":{"audience":["user"]}});
    for (label, item) in [
        (
            "acp-inline-picture",
            Content::Image {
                mime: "image/png",
                data: PNG,
            },
        ),
        (
            "acp-blob-picture",
            Content::Blob {
                uri: "example://notes/explicit.png",
                mime: "image/png",
                data: PNG,
            },
        ),
        ("acp-inferred-picture", Content::Block(&inferred)),
        (
            "acp-file-picture",
            Content::Link {
                uri: resource.as_str(),
                name: "linked.png",
            },
        ),
        ("acp-linked-picture", Content::Block(&wire)),
    ] {
        let (settings, _) = open(agent, project).await;
        let id = settings.session().to_owned();
        eprintln!("checking {label}");
        blocks(
            agent,
            &id,
            &[Content::Text(label), Content::Block(&hidden_image), item],
            "image delivered",
            false,
        )
        .await;
        call(agent, |client| client.delete(&id)).await;
    }
    // Pin the v2.6.7 wire discrepancy separately. Never silently retry
    // a user prompt after any provider or transport failure.
    let mut raw = agent
        .begin(limits(), |client| {
            client.prompt(session, &[Content::Block(&linked)])
        })
        .unwrap();
    loop {
        match raw.next().await.unwrap() {
            Event::Reply {
                result: Err(error), ..
            } => {
                assert!(error["code"] == -32602 && error["data"].get("status").is_none());
                break;
            }
            Event::Notification { .. } | Event::Update(_) => {}
            _ => panic!("unexpected URI-only image behavior"),
        }
    }
}

async fn slash(agent: &mut Process, project: &Path, session: &str, initial: Option<Update>) {
    let later = blocks(
        agent,
        session,
        &[Content::Text("/acp-unknown extra")],
        "plain prompt",
        false,
    )
    .await;
    let update = later.or(initial).expect("command discovery");
    let menu = Commands::parse(&update, session, 256).expect("session menu");
    assert!(matches!(menu.route("/compact"), Route::Compact));
    assert!(matches!(
        menu.route("/acp-unknown extra"),
        Route::Message(_)
    ));
    for text in [COMMAND, "/example-notes explain"] {
        assert!(matches!(menu.route(text), Route::Invoke { .. }));
    }
    assert!(matches!(
        menu.route(COMMAND),
        Route::Invoke {
            arguments: "  detail\n    second",
            ..
        }
    ));
    let (settings, _) = open(agent, project).await;
    let id = settings.session().to_owned();
    blocks(
        agent,
        &id,
        &[Content::Text("/example-notes explain")],
        "skill attached",
        false,
    )
    .await;
    call(agent, |client| client.delete(&id)).await;
}

const COMMAND: &str = "/inspect-example\n  detail\n    second";

async fn command(agent: &mut Process, session: &str) {
    // A command can finish before its answer is delivered to this
    // client. Check both messages in order across the reply boundary.
    let mut answer = String::new();
    {
        let mut op = agent
            .begin(limits(), |client| {
                client.prompt(session, &[Content::Text(COMMAND)])
            })
            .unwrap();
        loop {
            match op.next().await.expect("command update") {
                Event::Update(item) if item.kind == UpdateKind::Message => {
                    assert!(item.session == session);
                    answer.push_str(item.data["content"]["text"].as_str().unwrap_or_default());
                }
                Event::Reply {
                    result: Ok(body), ..
                } => {
                    assert!(body["stopReason"] == "end_turn", "command stop");
                    break;
                }
                Event::Notification { .. } | Event::Update(_) => {}
                _ => panic!("command prompt failed"),
            }
        }
    }
    let expected = "command expandedcommand confirmed";
    let remaining = expected.strip_prefix(&answer).expect("command prefix");
    assert!(remaining.ends_with("command confirmed"));
    blocks(
        agent,
        session,
        &[Content::Text("acp-verify-history")],
        remaining,
        false,
    )
    .await;
}

#[path = "compact.rs"]
mod compact;
#[path = "review.rs"]
mod review;
#[path = "settings.rs"]
mod settings;
#[path = "shared.rs"]
mod shared;

enum Case {
    Remote,
    Settings,
    Pinned,
    Shared,
    Compact,
    Commands,
    History,
    Resources,
    Permissions,
    Concurrent,
    Questions,
}

fn prepare(case: &Case, project: &Path) {
    if matches!(case, Case::Commands | Case::History) {
        for (name, data) in [
            (
                "commands/inspect-example.md",
                "---\ndescription: Inspect sample\n---\ncommand-template $ARGUMENTS",
            ),
            (
                "skills/inspect-example/SKILL.md",
                "---\nname: inspect-example\ndescription: Shadowed\n---\nshadowed-payload",
            ),
            (
                "skills/example-notes/SKILL.md",
                "---\nname: example-notes\ndescription: Sample notes\n---\nskill-payload",
            ),
        ] {
            let path = project.join(".opencode").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
    } else if matches!(case, Case::Resources) {
        fs::write(project.join("local notes.txt"), "local-payload").unwrap();
        fs::write(project.join("editor.txt"), "editor-payload").unwrap();
        fs::write(project.join("linked.png"), STANDARD.decode(PNG).unwrap()).unwrap();
    }
}

fn run(case: Case) {
    let binary = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").unwrap());
    assert!(binary.is_absolute());
    let program = binary.canonicalize().unwrap();
    let home = dirs::home_dir().unwrap().canonicalize().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(!root.starts_with(&home));
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    prepare(&case, &project);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (peer, base, token) = model(&root, &project, &home).await;
        let mut config: Value = serde_json::from_str(&base).unwrap();
        if matches!(case, Case::Settings | Case::Pinned) {
            settings::configure(&mut config);
        }
        if matches!(case, Case::Pinned) {
            config["default_agent"] = json!("build");
            config["agents"] = json!({"build":{"model":{"providerID":"offline","model":"alternate","variant":"deep"}}});
        }
        if matches!(case, Case::Permissions | Case::Concurrent | Case::Questions | Case::Shared | Case::Remote) {
            config["providers"]["offline"]["models"]["sample"]["capabilities"] =
                json!({"tools":true});
            config["experimental"] = json!({"full_codemode":false});
            config["permissions"] = if matches!(case, Case::Remote) {
                json!([
                    {"action":"execute","resource":"*","effect":"deny"},
                    {"action":"remote_lookup","resource":"*","effect":"allow"}
                ])
            } else if matches!(case, Case::Shared) {
                // MCP names are direct only when Code Mode is unavailable.
                json!([{"action":"execute","resource":"*","effect":"deny"}])
            } else {
                json!([
                    {"action":"edit","resource":"*","effect":"ask"},
                    {"action":"question","resource":"*","effect":"allow"}
                ])
            };
        } else {
            config["providers"]["offline"]["models"]["sample"]["capabilities"] =
                json!({"input":["text","image"]});
        }
        let (_log, agent) = launch_with_provider(
            &root,
            &project,
            &program,
            &home,
            &config.to_string(),
            &token,
        );
        exercise(case, agent, &project, &config).await;
        peer.exchange(vec![], InputMode::Once, limits())
            .unwrap()
            .finish()
            .await
            .unwrap();
    });
}

async fn exercise(case: Case, mut agent: Process, project: &Path, config: &Value) {
    initialize(&mut agent).await;
    let (settings, menu) = if matches!(case, Case::Pinned) {
        open_for(&mut agent, project, "offline/alternate").await
    } else {
        open(&mut agent, project).await
    };
    let session = settings.session().to_owned();
    match case {
        Case::Compact => compact::compare(&mut agent, project, &session).await,
        Case::Settings => settings::compare(&mut agent, project, settings).await,
        Case::Pinned => settings::pinned(&mut agent, &settings).await,
        Case::Remote => shared::remote(&mut agent, project, &session, config).await,
        Case::Shared => shared::compare(&mut agent, project, &session).await,
        Case::Commands => slash(&mut agent, project, &session, menu).await,
        Case::History => command(&mut agent, &session).await,
        Case::Resources => resources(&mut agent, project, &session).await,
        Case::Permissions => review::permissions(&mut agent, project, &session).await,
        Case::Concurrent => return review::concurrent(agent, project, &session).await,
        Case::Questions => review::questions(&mut agent, project, &session).await,
    }
    call(&mut agent, |client| client.delete(&session)).await;
    assert!(agent.shutdown(limits()).await.unwrap().success());
}

#[test]
#[ignore = "requires disposable ACP and private loopback"]
fn isolated_acp_resolves_resources_and_images() {
    run(Case::Resources);
}

#[test]
#[ignore = "requires disposable ACP and private loopback"]
fn isolated_acp_lists_commands_and_routes_slash_input() {
    run(Case::Commands);
}

#[test]
#[ignore = "requires isolated ACP with a synthetic model"]
fn isolated_acp_command_supersedes_the_same_named_skill() {
    run(Case::History);
}

#[test]
#[ignore = "requires isolated ACP and a private model on loopback"]
fn isolated_acp_permission_diffs_and_saved_grants() {
    run(Case::Permissions);
}

#[test]
#[ignore = "requires isolated ACP and a private model on loopback"]
fn isolated_acp_cancel_keeps_a_sibling_permission_live() {
    run(Case::Concurrent);
}

#[test]
#[ignore = "requires isolated ACP and a private model on loopback"]
fn isolated_acp_question_includes_reviewed_custom_choices() {
    run(Case::Questions);
}

#[test]
#[ignore = "requires isolated ACP and a private model on loopback"]
fn isolated_acp_model_and_effort_survive_reload_and_reset() {
    run(Case::Settings);
}

#[test]
#[ignore = "requires isolated ACP and a private model on loopback"]
fn isolated_acp_uses_the_primary_agent_model_and_effort() {
    run(Case::Pinned);
}

#[test]
#[ignore = "requires isolated ACP with a private model and HTTP MCP on loopback"]
fn isolated_acp_replaces_http_grants_and_retires_tools_on_close() {
    run(Case::Remote);
}

#[test]
#[ignore = "requires isolated ACP, two local MCP servers and a private model"]
fn isolated_acp_releases_shared_tools_only_after_the_last_close() {
    run(Case::Shared);
}

#[test]
#[ignore = "requires isolated ACP and a private model on loopback"]
fn isolated_acp_compaction_and_replay_keep_one_summary() {
    run(Case::Compact);
}
