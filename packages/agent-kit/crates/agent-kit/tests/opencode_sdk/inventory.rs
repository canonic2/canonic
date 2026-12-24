use super::*;
use canonic_agent_kit::opencode::{
    api::{Api, Response, catalog::Inventory, session::Action},
    config::Settings,
    models::{Binding, Selection},
};
use serde_json::Value;

pub(super) fn seed(project: &Path) {
    for (file, data) in [
        (
            "agents/inspector.md",
            "---\ndescription: Inspect a sample\nmode: subagent\n---\nReview the supplied sample.",
        ),
        (
            "commands/inspect-example.md",
            "---\ndescription: Inspect the example\n---\nReview $ARGUMENTS.",
        ),
        (
            "skills/example-notes/SKILL.md",
            "---\nname: example-notes\ndescription: Read the example notes\n---\nExample skill text.",
        ),
        (
            "skills/example-notes/references/note.txt",
            "private example",
        ),
    ] {
        let path = project.join(".opencode").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }
}

pub(super) async fn read(host: &mut Host, operation: &str, input: &Value) -> Value {
    let Output::Json(item) = offline_call(host, operation, input).await else {
        panic!("missing {operation} result")
    };
    item
}

fn response(data: Value) -> Response {
    Response {
        status: 200,
        body: Some(data),
    }
}

pub(super) async fn compare(host: &mut Host, location: &Value) {
    let input = json!({"location":location});
    let mut routes = json!({"paths":{}});
    for (path, name) in [
        ("/api/location", "location.get"),
        ("/api/integration", "integration.list"),
        ("/api/provider", "provider.list"),
        ("/api/model", "model.list"),
        ("/api/model/default", "model.default"),
    ] {
        routes["paths"][path] = json!({"get":{"operationId":name,
            "parameters":[{"in":"query","name":"location"}]}});
    }
    let api = Api::discover(&routes).unwrap();
    let resolved = read(host, "location.get", &input).await;
    let directory = location["directory"].as_str().unwrap();
    let scope = api
        .location(Some(directory), |_| Ok(response(resolved)))
        .unwrap();
    assert!(scope.directory() == directory);
    // Configuration is provided by a location plugin. The available list
    // can precede its first publication and integration discovery.
    let providers = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let list = read(host, "provider.list", &input).await;
            let entries = list["data"].as_array().expect("provider records");
            if entries.iter().any(|v| v["id"] == "offline") {
                break list;
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    })
    .await
    .expect("offline provider activated");
    let (_requests, discovery) = scope.prepare_catalog(&["chat"]).unwrap();
    let models = read(
        host,
        "model.list",
        &json!({"location":location,"types":["chat"]}),
    )
    .await;
    let integrations = read(host, "integration.list", &input).await;
    let inventory = Inventory {
        providers: response(providers),
        integrations: response(integrations),
        models: response(models),
    };
    let catalog = discovery
        .finish(&["offline"], inventory)
        .expect("consistent inventory");
    let preferred = read(host, "model.default", &input).await;
    let model = scope
        .default_model(|_| Ok(response(preferred)))
        .unwrap()
        .unwrap();
    assert!(model["providerID"] == "offline" && model["modelID"] == "sample");
    let selection = Selection {
        provider: "offline",
        model: "sample",
        variant: None,
        binding: Binding::Environment("FIXTURE_PROVIDER_TOKEN"),
    };
    let settings = Settings::resolve([]).unwrap();
    let target = catalog
        .select(&selection, "chat", settings.policies())
        .expect("environment binding");
    assert!(target.reference().unwrap() == json!({"providerID":"offline","id":"sample"}));
    let provider = read(
        host,
        "provider.get",
        &json!({"location":location,"providerID":"offline"}),
    )
    .await;
    assert!(scope.data(response(provider)).unwrap() == *target.provider);
    for (op, key, name) in [
        ("agent.list", "id", "inspector"),
        ("command.list", "name", "inspect-example"),
        ("skill.list", "id", "example-notes"),
    ] {
        let data = scope
            .data(response(read(host, op, &input).await))
            .expect("scoped assets");
        assert!(
            data.as_array()
                .unwrap()
                .iter()
                .any(|item| item[key] == name),
            "missing {op} entry"
        );
    }
    let agent = read(
        host,
        "agent.get",
        &json!({"location":location,"agentID":"inspector"}),
    )
    .await;
    let agent = scope.data(response(agent)).unwrap();
    assert!(agent["id"] == "inspector" && agent["mode"] == "subagent");
    scope.invalidate();
    assert!(catalog.snapshot().is_err());
}

pub(super) async fn apply(host: &mut Host, session: &str, action: Action<'_>) {
    let (name, input) = action.operation(session).unwrap();
    assert!(
        offline_call(host, name, &input).await == Output::Undefined,
        "expected empty {name} result"
    );
}

pub(super) async fn activate(host: &mut Host, location: &Value) {
    let create = json!({"location":location,"title":"project assets"});
    let record = read(host, "session.create", &create).await;
    assert!(record["location"] == *location);
    let session = record["id"].as_str().unwrap();
    let key = json!({"sessionID":session});
    let list = "experimental.session.instructions.entry.list";
    let value = json!({"text":"example only"});
    apply(
        host,
        session,
        Action::PutInstruction("example", value.clone()),
    )
    .await;
    let entries = read(host, list, &key).await;
    assert!(
        entries
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["key"] == "example" && e["value"] == value)
    );
    apply(host, session, Action::RemoveInstruction("example")).await;
    let entries = read(host, list, &key).await;
    assert!(
        entries
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["key"] != "example")
    );

    apply(host, session, Action::ActivateSkill("example-notes", false)).await;
    let args = json!({"name":"inspect-example","text":"fixture question"});
    apply(host, session, Action::Command(args)).await;
    apply(host, session, Action::Wait).await;
    let context = read(host, "session.context", &key).await;
    let rows = context.as_array().unwrap();
    assert!(rows.iter().any(|r| r["type"] == "skill"
        && r["skill"] == "example-notes"
        && r["text"].as_str().unwrap().contains("Example skill text.")));
    let user = rows
        .iter()
        .find(|r| r["type"] == "user" && r["text"] == "Review fixture question.")
        .expect("expanded command");
    assert!(rows.iter().any(|r| {
        r["type"] == "assistant"
            && r["content"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["text"] == "offline answer")
    }));

    verify_reports(host, session, user).await;
}

async fn verify_reports(host: &mut Host, session: &str, user: &Value) {
    let key = json!({"sessionID":session});
    let usage = read(host, "experimental.session.contextUsage", &key).await;
    assert!(usage["sessionID"] == session && usage["estimatedTotal"].as_u64().unwrap() > 0);
    let query = json!({"sessionID":session,"includePrompt":true});
    let raw = read(host, "experimental.session.contextRaw", &query).await;
    assert!(raw["sessionID"] == session && raw["throughSeq"] == usage["throughSeq"]);
    // Even an authorized prompt index keeps message bodies separate.
    let part = raw["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| {
            part["slot"] == "messages"
                && part["role"] == "user"
                && part["category"] == "chat"
                && part["ref"]["messageID"] == user["id"]
        })
        .expect("command in the wire index");
    assert!(part.get("text").is_none() && part["tokens"].as_u64().unwrap() > 0);
    let request = json!({"sessionID":session,"messageID":part["ref"]["messageID"]});
    let message = read(host, "session.message.get", &request).await;
    assert!(message == *user, "message body resolved by reference");
    #[cfg(feature = "relay")]
    {
        use canonic_agent_kit::opencode::api::session::inspect::{ContextView, Disclosure};
        ContextView::Raw
            .check(session, Disclosure::Prompt, &raw)
            .unwrap();
        ContextView::Usage { top: None }
            .check(session, Disclosure::Metadata, &usage)
            .unwrap();
    }
    let stats = read(
        host,
        "experimental.session.stats",
        &json!({"tools":"summary"}),
    )
    .await;
    assert!(stats["sessions"] == 1 && stats["prompts"] == 1);
    assert!(
        stats["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["model"]["id"] == "sample")
    );
}
