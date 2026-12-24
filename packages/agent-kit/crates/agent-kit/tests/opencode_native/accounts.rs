//! Scope every request to the standalone server under test. The private
//! provider returns a different response for each synthetic key.
use super::super::prompt;
use super::*;
use canonic_agent_kit::{
    opencode::{
        api::{
            auth::{Change, Credential},
            generate::Task,
        },
        config::Settings,
    },
    sessions::InputMode,
};

fn routes() -> Value {
    let mut schema = session_routes();
    let paths = schema["paths"].as_object_mut().unwrap();
    let extra = json!({
        "/api/model":{"get":{"operationId":"model.list"}},
        "/api/credential":{"get":{"operationId":"credential.list"},"post":{"operationId":"credential.create"}},
        "/api/credential/{credentialID}":{"patch":{"operationId":"credential.update"},"delete":{"operationId":"credential.remove"}},
        "/api/credential/{credentialID}/activate":{"post":{"operationId":"credential.activate"}},
        "/api/session/{sessionID}/prompt":{"post":{"operationId":"session.prompt"}},
        "/api/session/{sessionID}/command":{"post":{"operationId":"session.command"}},
        "/api/experimental/session/{sessionID}/wait":{"post":{"operationId":"experimental.session.wait"}},
        "/api/session/{sessionID}/message":{"get":{"operationId":"session.message.list"}}
    });
    paths.extend(extra.as_object().unwrap().clone());
    for (path, op) in [
        (
            "/api/experimental/generate",
            "experimental.generate.textLegacy",
        ),
        (
            "/api/experimental/generate/text",
            "experimental.generate.text",
        ),
    ] {
        paths.insert(path.to_owned(),json!({"post":{
            "operationId":op,
            "requestBody":{"required":true,"content":{"application/json":{"schema":{
                "type":"object","required":["prompt"],
                "properties":{"prompt":{"type":"string"},"model":{"type":"object"}}
            }}}},
            "responses":{"200":{"content":{"application/json":{"schema":{"type":"object","required":["data"]}}}}}
        }}));
    }
    schema
}

// Global generation has its own provider service. Wait for its inventory,
// without ever retrying a generation request or logging a response body.
fn available(server: &Server, api: &Api<'_>, project: &Path) {
    let directory = project.parent().unwrap().join("XDG_CONFIG_HOME/opencode");
    let query = vec![(
        "location[directory]".into(),
        directory.to_str().unwrap().to_owned(),
    )];
    let request = api.prepare("model.list", &[], query, None).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = server.call(&request).expect("read global inventory");
        assert_eq!(response.status, 200);
        let body = response.body.unwrap();
        assert!(body["location"]["directory"] == directory.to_str().unwrap());
        if body["data"].as_array().unwrap().iter().any(|entry| {
            entry["id"] == "sample" && entry["providerID"] == "offline" && entry["enabled"] == true
        }) {
            return;
        }
        assert!(Instant::now() < deadline, "global model unavailable");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn command_attachment(server: &Server, api: &Api<'_>, project: &Path) {
    use canonic_agent_kit::opencode::attachments::command::{Draft, PathAttachment, Pending};
    let session = api
        .create_session(
            json!({"location":{"directory":project},"title":"attachment"}),
            |req| server.call(&req),
        )
        .unwrap();
    let mut draft = Some(Draft {
        body: json!({"name":"check-note","text":"command-argument","files":[{"name":"inline.txt","uri":"data:text/plain,inline-note-data"}]}),
        paths: vec![PathAttachment {
            path: "note #1.txt".into(),
            name: "note".into(),
            mime: String::new(),
            mentions: vec![],
        }],
    });
    let pending = Pending::take(
        &mut draft,
        session.id(),
        project.to_str().unwrap(),
        |input| {
            input["files"][1]["uri"]
                .as_str()
                .is_some_and(|uri| uri.ends_with("/note%20%231.txt"))
        },
    )
    .unwrap();
    assert!(draft.is_none());
    let messages = session
        .command_turn(pending.body().clone(), |req| server.call(&req))
        .expect("command delivery");
    assert!(
        messages["data"].as_array().unwrap().iter().any(|item| {
            item["type"] == "assistant"
                && item["content"].as_array().is_some_and(|parts| {
                    parts
                        .iter()
                        .any(|part| part["text"] == "command inputs confirmed")
                })
        }),
        "missing template or attachment at model boundary"
    );
    recent_page(server, api, session.id(), &messages);
    session.remove(|req| server.call(&req)).unwrap();
}

fn recent_page(server: &Server, api: &Api<'_>, id: &str, messages: &Value) {
    use canonic_agent_kit::opencode::api::session::retention::Cache;
    let mut cache = Cache::new(api, std::num::NonZeroUsize::new(2).unwrap());
    let expected: Vec<_> = messages["data"]
        .as_array()
        .unwrap()
        .iter()
        .take(2)
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    for _ in 0..2 {
        let mut read = false;
        let rows = cache
            .newest(id, |req| {
                read = true;
                server.call(&req)
            })
            .expect("read newest page");
        assert!(read);
        assert_eq!(
            rows.iter()
                .map(|row| row["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        cache
            .newest(id, |_| panic!("unexpected cache miss"))
            .unwrap();
        cache.discard(id);
    }
}

fn selected(server: &Server, api: &Api<'_>, project: &Path, account: &Credential, answer: &str) {
    let items = Credential::list(api, |req| server.call(&req)).unwrap();
    let active: Vec<_> = items.iter().filter(|c| c.active).collect();
    assert!(active.len() == 1 && active[0].id == account.id);
    let session = api
        .create_session(
            json!({"location":{"directory":project},"title":"sample"}),
            |r| server.call(&r),
        )
        .expect("fresh session");
    let result = api
        .turn(session.id(), json!({"text":"account-check"}), |r| {
            server.call(&r)
        })
        .expect("prompt, wait and read");
    assert!(
        result.messages["data"].as_array().unwrap().iter().any(|m| {
            m["type"] == "assistant"
                && m["content"]
                    .as_array()
                    .is_some_and(|parts| parts.iter().any(|p| p["text"] == answer))
        }),
        "unexpected provider selection for {answer}"
    );
    session.remove(|r| server.call(&r)).unwrap();
    // Global calls use the server's own configuration directory. Verify
    // each route after the session is gone and after account replacement.
    available(server, api, project);
    for task in [Task::Text, Task::LegacyText] {
        let input =
            json!({"model":{"providerID":"offline","id":"sample"},"prompt":"account-check"});
        let output = api
            .generate(task, input, |r| {
                let response = server.call(&r)?;
                assert_eq!(response.status, 200, "{task:?}");
                Ok(response)
            })
            .expect("global generation");
        assert_eq!(output["text"], answer);
    }
}

#[test]
#[ignore = "requires an isolated server, private runtime and loopback model"]
fn isolated_server_switches_the_active_provider_across_restarts() {
    let program = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").unwrap());
    assert!(program.is_absolute());
    let program = program.canonicalize().unwrap();
    let home = dirs::home_dir().unwrap().canonicalize().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(!root.starts_with(&home) && !program.starts_with(&home));
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    let commands = project.join(".opencode/commands");
    fs::create_dir_all(&commands).unwrap();
    fs::write(
        commands.join("check-note.md"),
        "---\ndescription: Read note\n---\ncheck-note-template $ARGUMENTS",
    )
    .unwrap();
    fs::write(project.join("note #1.txt"), "server-only-note-data").unwrap();
    let schema = routes();
    let api = Api::discover(&schema).unwrap();
    let settings = Settings::resolve([]).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (model, config, token) = runtime.block_on(prompt::model(&root, &project, &home));
    let start = || {
        let mut command = confined(&root, &project, &program, &home, Network::ClientLoopback);
        command.env("OPENCODE_CONFIG_CONTENT", &config);
        Server::start(command, &api, "2.7.0")
    };
    let server = start();
    let register = |label: &str, key: &str, id: Option<&str>| {
        let mut body = json!({"integrationID":"offline","activate":false,"label":label,"value":{"type":"key","key":key}});
        if let Some(id) = id {
            body["id"] = id.into();
        }
        Credential::register(&api, settings.policies(), body, |request| {
            server.call(&request)
        })
        .expect("account registration")
    };
    let first = register("one", &token, None).unwrap();
    let second = register("two", &format!("{token}-next"), None).unwrap();
    assert!(first.active && !second.active && first.id != second.id);
    assert!(register("conflict", &token, Some(&first.id)).is_none());
    selected(&server, &api, &project, &first, "primary selected");
    command_attachment(&server, &api, &project);
    Change::Rename(&second.id, "renamed")
        .apply(&api, |req| server.call(&req))
        .unwrap();
    Change::Activate(&second.id)
        .apply(&api, |req| server.call(&req))
        .unwrap();
    selected(&server, &api, &project, &second, "alternate selected");
    drop(server);

    let replacement = start();
    let reopened = Credential::list(&api, |req| replacement.call(&req)).unwrap();
    assert!(
        reopened.len() == 2
            && reopened
                .iter()
                .any(|item| item.id == second.id && item.label == "renamed" && item.active)
    );
    selected(&replacement, &api, &project, &second, "alternate selected");
    Change::Remove(&second.id)
        .apply(&api, |req| replacement.call(&req))
        .unwrap();
    selected(&replacement, &api, &project, &first, "primary selected");
    Change::Remove(&first.id)
        .apply(&api, |req| replacement.call(&req))
        .unwrap();
    assert!(
        Credential::list(&api, |req| replacement.call(&req))
            .unwrap()
            .is_empty()
    );
    drop(replacement);
    runtime.block_on(async {
        model
            .exchange(vec![], InputMode::Once, prompt::limits())
            .unwrap()
            .finish()
            .await
            .unwrap();
    });
}
