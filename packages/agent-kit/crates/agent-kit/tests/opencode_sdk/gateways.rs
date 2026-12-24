use super::{inventory::read, *};
use canonic_agent_kit::opencode::{
    models::{
        Binding,
        gateway::{Connection, Gateway, Reply, Status},
    },
    policy::Policies,
};
use serde_json::Value;
use std::{collections::BTreeSet, fs};

const PROVIDERS: [&str; 3] = ["kong", "bifrost", "portkey"];

fn routes() -> Value {
    json!({
        "/kong/v1/models":{"data":[{"id":"acme-converse"},{"id":"acme-converse"},{}]},
        "/bifrost/v1/models":{"data":[{"id":"test/acme-write"},{"id":"acme-audio"}],"next_page_token":"x&y"},
        "/bifrost/v1/models?page_token=x%26y":{"data":[
            {"id":"test/acme-write","context_length":8192,"max_input_tokens":7300,"max_output_tokens":512,
                "pricing":{"prompt":"0.00000123","completion":"0.00000299","input_cache_read":"0.00000017"},
                "architecture":{"input_modalities":["image","pdf"]}},
            {"id":"test/claude-acme","max_input_tokens":4096},
            {"id":"acme-paint","architecture":{"output_modalities":["image"]}}
        ]},
        "/portkey/v1/models":{"data":[null,{"id":"@sample/acme-vision"},{"id":"acme-tts"}],"total":3},
        "/portkey/v1/models?offset=3":{"data":[
            {"id":"@sample/acme-vision","slug":"claude-acme"},
            {"id":"@sample/acme-plan"}
        ],"total":3}
    })
}

fn settings(id: &str) -> Value {
    let suffix = if id == "kong" {
        "v1/chat/completions"
    } else {
        "v1"
    };
    json!({"settings":{
        "baseURL":format!("https://catalog.invalid/{id}/{suffix}/"),
        "apiKey":format!("synthetic-{id}")
    }})
}

pub(super) fn configure(config: &mut Value, root: &Path) {
    config["experimental"] = json!({"bifrost":true,"portkey":true});
    fs::write(root.join("catalogs.json"), routes().to_string()).unwrap();
    for id in PROVIDERS {
        config["providers"][id] = settings(id);
    }
}

fn expected(routes: &Value) -> Vec<Value> {
    let connection = Connection {
        binding: Binding::Anonymous,
        account: None,
        revision: 1,
    };
    let policy = Policies::default();
    let mut models = Vec::new();
    for id in PROVIDERS {
        let mut gateway = Gateway::opencode(id, &settings(id)).unwrap();
        let status = gateway
            .refresh(
                Duration::ZERO,
                connection,
                &policy,
                |req| {
                    let url = req
                        .url
                        .as_str()
                        .strip_prefix("https://catalog.invalid/")
                        .unwrap();
                    let route = format!("/{url}");
                    Ok(Reply {
                        status: 200,
                        body: routes.get(&route).unwrap().to_string(),
                    })
                },
                |_| None,
            )
            .unwrap();
        assert_eq!(status, Status::Ready);
        let catalog = gateway.catalog(Some(connection), &policy).unwrap();
        models.extend_from_slice(catalog["models"].as_array().unwrap());
    }
    assert_eq!(models.len(), 5);
    models
}

fn compare_model(actual: &Value, expected: &Value) {
    let id = expected["id"].as_str().unwrap();
    for field in [
        "/name",
        "/modelID",
        "/limit/context",
        "/limit/input",
        "/limit/output",
        "/capabilities/tools",
        "/capabilities/input",
        "/capabilities/output",
        "/compatibility/cacheFormat",
    ] {
        assert!(
            actual.pointer(field) == expected.pointer(field),
            "model {id} field {field}"
        );
    }
    for field in [
        "/cost/0/input",
        "/cost/0/output",
        "/cost/0/cache/read",
        "/cost/0/cache/write",
    ] {
        let rate = |row: &Value| row.pointer(field).and_then(Value::as_f64);
        assert!(rate(actual) == rate(expected), "model {id} field {field}");
    }
}

pub(super) async fn compare(host: &mut Host, location: &Value, root: &Path) {
    let routes = routes();
    let expected = expected(&routes);
    let query = json!({"location":location});
    let trace = || fs::read_to_string(root.join("catalogs.log")).unwrap_or_default();
    let selected = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let page = read(host, "model.list", &query).await;
            let rows: Vec<_> = page["data"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| {
                    row["providerID"]
                        .as_str()
                        .is_some_and(|id| PROVIDERS.contains(&id))
                })
                .cloned()
                .collect();
            if rows.len() >= expected.len() {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("gateway discovery, routes {:?}", trace()));
    assert_eq!(selected.len(), expected.len());
    let log = trace();
    let calls: BTreeSet<_> = log.lines().collect();
    assert_eq!(
        calls,
        routes
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect()
    );
    for item in expected {
        let actual = selected
            .iter()
            .find(|row| row["id"] == item["id"] && row["providerID"] == item["providerID"])
            .expect("same deployment");
        compare_model(actual, &item);
    }
}
