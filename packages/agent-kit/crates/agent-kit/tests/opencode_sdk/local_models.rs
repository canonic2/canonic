use super::{inventory::read, *};
use canonic_agent_kit::opencode::{
    config::{Layer, Settings},
    models::{
        Binding,
        gateway::{
            Connection, Reply, Status,
            local::{Discovery, Provider},
        },
    },
    policy::Source,
};
use serde_json::Value;
use std::{collections::BTreeSet, fs};

fn routes() -> Value {
    let tag = |id: &str, label: &str| {
        json!({
            "name":label,"model":id,"digest":format!("sample-{id}"),
            "modified_at":"2026-01-01T00:00:00Z","size":123,
            "details":{"format":"gguf","family":"acme","parameter_size":"1B","quantization_level":"Q4"}
        })
    };
    json!({
        "/ollama/api/tags":{"models":[tag("note:1","Notes"),tag("vector","Embedding")]},
        "/ollama/api/show/note:1":{"capabilities":["completion","vision","tools"],"model_info":{"acme.context_length":4096}},
        "/ollama/api/show/vector":{"capabilities":["embedding"]},
        "/lmstudio/api/v1/models":{"models":[
            {"type":"llm","key":"example","display_name":"Chat","architecture":"acme",
                "loaded_instances":[{"config":{"context_length":8192}},{"config":{"context_length":4096}}],
                "max_context_length":16384,"capabilities":{"vision":false,"trained_for_tool_use":true}},
            {"type":"decision","key":"route","display_name":"Router","has_vision_adapter":true,
                "loaded_instances":[],"max_context_length":8192}
        ]},
        "/vllm/health":{},
        "/vllm/v1/models":{"data":[
            {"id":"owned","owned_by":"vllm","max_model_len":32768},
            {"id":"foreign","owned_by":"other","max_model_len":null}
        ]}
    })
}

pub(super) fn configure(config: &mut Value, root: &Path) {
    fs::write(root.join("models.json"), routes().to_string()).unwrap();
    for (provider, suffix) in [("ollama", "api"), ("lmstudio", "api/v1"), ("vllm", "v1")] {
        let url = format!("https://local.invalid/{provider}/{suffix}/");
        config["providers"][provider] =
            json!({"settings":{"baseURL":url,"apiKey":"synthetic-local"}});
    }
}

fn expected(options: &Value) -> Vec<Value> {
    let layer = Layer::parse(
        Source::Global,
        options["config"]["content"].as_str().unwrap(),
    )
    .unwrap();
    let settings = Settings::resolve([layer]).unwrap();
    let binding = Connection {
        binding: Binding::Anonymous,
        account: None,
        revision: 1,
    };
    let routes = routes();
    let mut models = Vec::new();
    for provider in [Provider::Ollama, Provider::LmStudio, Provider::Vllm] {
        let mut inventory = provider
            .plan_with_base(&settings, None)
            .unwrap()
            .unwrap()
            .with_discovery(Discovery::OpenCode);
        let status = inventory
            .refresh(
                Duration::ZERO,
                Duration::ZERO,
                binding,
                settings.policies(),
                |req| {
                    assert_eq!(req.url.host_str(), Some("local.invalid"));
                    let mut key = req.url.path().to_owned();
                    if let Some(body) = req.body {
                        key.push('/');
                        key.push_str(body["model"].as_str().unwrap());
                    }
                    Ok(Reply {
                        status: 200,
                        body: routes.get(&key).unwrap().to_string(),
                    })
                },
            )
            .unwrap();
        assert_eq!(status, Status::Ready);
        let data = inventory
            .catalog(Some(binding), settings.policies())
            .unwrap();
        models.extend_from_slice(data["models"].as_array().unwrap());
    }
    assert_eq!(models.len(), 4);
    models
}

pub(super) async fn compare(host: &mut Host, location: &Value, options: &Value, root: &Path) {
    let expected = expected(options);
    let query = json!({"location":location,"types":["chat","decision"]});
    let log = || fs::read_to_string(root.join("models.log")).unwrap_or_default();
    let actual = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let listing = read(host, "model.list", &query).await;
            let mut selected = Vec::new();
            for row in listing["data"].as_array().unwrap() {
                if matches!(
                    row["providerID"].as_str(),
                    Some("ollama" | "lmstudio" | "vllm")
                ) {
                    selected.push(row.clone());
                }
            }
            if selected.len() >= expected.len() {
                break selected;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("discovery did not finish, observed routes {:?}", log()));
    assert_eq!(actual.len(), expected.len());
    let seen = log();
    let calls: BTreeSet<_> = seen.lines().collect();
    let replies = routes();
    let expected_calls: BTreeSet<_> = replies
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(calls, expected_calls);
    for model in expected {
        let id = model["id"].as_str().unwrap();
        let found = actual
            .iter()
            .find(|row| row["id"] == id && row["providerID"] == model["providerID"])
            .expect("same model");
        for field in [
            "/name",
            "/modelID",
            "/family",
            "/limit/context",
            "/capabilities/tools",
            "/capabilities/input",
            "/capabilities/output",
        ] {
            assert!(
                found.pointer(field) == model.pointer(field),
                "model {id} field {field}"
            );
        }
        if model["type"] == "decision" {
            assert_eq!(found["type"], "decision");
            assert!(found["package"] == model["package"]);
        }
    }
}
