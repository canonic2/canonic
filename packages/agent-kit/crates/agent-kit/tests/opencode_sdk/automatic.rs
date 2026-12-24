use super::{
    inventory::{apply, read},
    *,
};
use canonic_agent_kit::{
    opencode::{
        api::session::{Action, Compaction},
        compaction::{Policy, Window},
        config::{Layer, Settings},
        models::pricing::InputPrice,
        policy::Source,
    },
    sessions::NativeProcess,
};
use serde_json::Value;

pub(super) async fn ceilings(mut command: Command, module: &Path) {
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    for buffer in [
        Value::Null,
        json!(0),
        json!(512),
        json!(32_000),
        json!("12.5%"),
        json!("33.333%"),
        json!("99.99%"),
    ] {
        let policy = if buffer.is_null() {
            Policy::preset()
        } else {
            let input = json!({"compaction":{"buffer":buffer}});
            let layer = Layer::parse(Source::Global, &input.to_string()).unwrap();
            Policy::configured(&Settings::resolve([layer]).unwrap()).unwrap()
        };
        for (input, context) in [
            (0, 0),
            (1, 0),
            (0, 99),
            (100, 500),
            (31_999, 64_000),
            (32_000, 0),
            (64_000, 32_001),
            (0, 128_000),
            (1_000_000, 0),
        ] {
            cases.push(json!({"limit":{"input":input,"context":context},"buffer":buffer}));
            expected.push(policy.threshold(Window {
                input: Some(input),
                context: Some(context),
            }));
        }
    }
    warming_probe::timings(&mut cases, &mut expected);
    for cost in [
        json!([]),
        json!([{"input":0,"output":0}]),
        json!([{"input":0,"output":2}]),
        json!([{"input":1,"output":0}]),
        json!([
            {"input":0,"output":0},
            {"input":2,"output":4,"tier":{"type":"context","size":8192}}
        ]),
    ] {
        cases.push(json!({"cost":cost}));
        expected.push(Some(u64::from(
            InputPrice::classify(&cost).unwrap() == InputPrice::Free,
        )));
    }
    command.arg(module);
    let (status, bytes) = NativeProcess::spawn(command.into())
        .unwrap()
        .capture(serde_json::to_vec(&cases).unwrap(), limits())
        .await
        .unwrap();
    assert!(status.success());
    let observed: Vec<Option<u64>> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(observed.len(), cases.len());
    for ((actual, expected), case) in observed.iter().zip(&expected).zip(&cases) {
        assert_eq!(actual, expected, "model policy {case}");
    }
}

pub(super) async fn compare(host: &mut Host, location: &Value, trigger: &str) {
    let session = read(
        host,
        "session.create",
        &json!({"location":location,"title":"automatic summary"}),
    )
    .await;
    let id = session["id"].as_str().unwrap();
    let key = json!({"sessionID":id});
    let seed = format!("{trigger} seed fixture question");
    let next = format!("{trigger} continuation fixture question");
    for text in [&seed, &next] {
        let prompt = json!({"sessionID":id,"text":text});
        offline_call(host, "session.prompt", &prompt).await;
        apply(host, id, Action::Wait).await;
        let info = read(host, "session.get", &key).await;
        assert_eq!(info["outcome"], "succeeded", "automatic turn");
    }
    let context = read(host, "session.context", &key).await;
    let Compaction::Completed {
        summary,
        native: None,
    } = Compaction::automatic(&context[0]).expect("automatic checkpoint")
    else {
        panic!("summary not completed")
    };
    assert!(summary.contains("Retain the offline checkpoint."));
    let answer = context
        .as_array()
        .unwrap()
        .iter()
        .rfind(|row| row["type"] == "assistant")
        .expect("assistant message after checkpoint");
    let parts = answer["content"].as_array().expect("assistant content");
    assert!(
        parts
            .iter()
            .any(|part| part["text"] == "checkpoint resumed"),
        "response did not confirm checkpoint replay (ordinary answer: {}, parts: {})",
        parts.iter().any(|part| part["text"] == "offline answer"),
        parts.len()
    );
    let report = read(host, "experimental.session.contextUsage", &key).await;
    assert!(report["compacted"] == true && report["compactionCount"] == 1);
    let all = read(host, "session.message.list", &key).await;
    assert!(
        all["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == answer["id"] && row["content"] == answer["content"])
    );
    for text in [&seed, &next] {
        assert_eq!(
            all["data"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["type"] == "user" && r["text"] == text.as_str())
                .count(),
            1
        );
    }
}
