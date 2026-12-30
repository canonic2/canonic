use super::{
    inventory::{apply, read},
    lifecycle::admit,
    recovery::log,
    *,
};
use canonic_agent_kit::opencode::{
    api::session::{Action, CheckpointRoute, Input as Kind, NativeWindow},
    compaction::Binding,
};
use serde_json::Value;

pub(super) fn configure(config: &mut Value, provider: &str) {
    let settings = &mut config["providers"]["offline"];
    settings["package"] = format!("@opencode/ai/providers/{provider}").into();
    settings["settings"]["transport"] = "http".into();
    let models = &mut settings["models"];
    models["other"] = models["sample"].clone();
    models["sample"]["settings"] = json!({"compaction":{"type":"native"}});
}

pub(super) async fn ask(client: &mut Host, id: &str, text: &str, expected: &str) {
    let input = json!({"sessionID":id,"text":text});
    offline_call(client, "session.prompt", &input).await;
    apply(client, id, Action::Wait).await;
    let key = json!({"sessionID":id});
    let info = read(client, "session.get", &key).await;
    let rows = read(client, "session.message.list", &key).await;
    if info["outcome"] != "succeeded" {
        let mut status = None;
        let mut tagged = 0;
        for row in rows["data"].as_array().unwrap() {
            if row["type"] == "assistant" {
                status = row["error"]["status"].as_u64();
            }
            if row["metadata"].get("openai.persistent-reminder").is_some() {
                tagged += 1;
            }
        }
        panic!("{text} failed, provider status {status:?}, reminders {tagged}");
    }
    assert!(
        rows["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["type"] == "assistant"
                && item["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|part| part["text"] == expected)),
        "missing answer to {text}"
    );
}

pub(super) async fn restart(
    command: impl Fn() -> Command,
    module: &Path,
    mode: Mode<'_>,
    project: &Path,
    provider: &str,
) {
    let mut client = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let input = json!({"location":{"directory":project},"title":"native checkpoint"});
    let session = read(&mut client, "session.create", &input).await;
    let id = session["id"].as_str().unwrap();
    ask(&mut client, id, "seed fixture question", "original reply").await;
    let mut journal = admit(
        &mut client,
        id,
        Kind::Compaction,
        json!({"id":"msg_native","delivery":"steer"}),
    )
    .await;
    apply(&mut client, id, Action::Wait).await;
    log(&mut client, &mut journal, false).await;
    let (method, input) = journal.compaction_operation().unwrap();
    client.close().await.unwrap();

    let mut second = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let message = read(&mut second, method, &input).await;
    assert_eq!(message["status"], "completed", "native compaction");
    assert_eq!(message["summary"], "");
    let binding = Binding {
        provider: "offline".into(),
        model: "sample".into(),
        scope: "fixture".into(),
    };
    let route = CheckpointRoute {
        binding: &binding,
        canonical: "offline",
        api: "responses",
        credential: None,
    };
    let window = NativeWindow::recover(route, &message, Some(&journal)).unwrap();
    let history = window.replay(route, |_| true).unwrap();
    assert_eq!(
        history.iter().any(|m| m["role"] == "user"),
        provider == "openai"
    );
    assert!(history.last().unwrap()["content"][0]["encrypted"] == "opaque");
    ask(
        &mut second,
        id,
        "resume fixture question",
        "resumed checkpoint",
    )
    .await;
    apply(
        &mut second,
        id,
        Action::SwitchModel(json!({"providerID":"offline","id":"other"})),
    )
    .await;
    ask(
        &mut second,
        id,
        "switch fixture question",
        "original history",
    )
    .await;
    second.close().await.unwrap();
}
