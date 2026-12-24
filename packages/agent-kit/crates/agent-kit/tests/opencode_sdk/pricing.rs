use super::{inventory::read, *};
use canonic_agent_kit::opencode::models::pricing::{
    MissingCache, Prices, Usage, configured_limits, opencode_limits,
};
use serde_json::Value;

const CAPPED: [&str; 3] = ["gpt-6.1-sol", "gpt-6.1-terra-fast", "gpt-6.1"];

fn original_limits() -> Value {
    json!({"context":1_000_000,"input":900_000,"output":64_000})
}

pub(super) fn configure(config: &mut Value) {
    config["providers"]["offline"]["models"]["sample"]["cost"] = json!([
        {"input":1,"output":2,"cache":{"read":0.25,"write":1.25}},
        {"input":2,"output":4,"cache":{"read":0.5,"write":2.5},"tier":{"type":"context","size":4096}}
    ]);
    let models = &mut config["providers"]["offline"]["models"];
    for id in CAPPED {
        models[id] = json!({"name":id,"limit":original_limits(),"cost":models["sample"]["cost"]});
    }
}

// The global generation handler uses the configuration directory's
// model service, independently of the project's model list.
pub(super) async fn available(host: &mut Host, root: &Path, kind: &str, id: &str) -> Value {
    let location = json!({"directory":root.join("XDG_CONFIG_HOME/opencode")});
    let query = json!({"location":location,"types":[kind]});
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let reply = read(host, "model.list", &query).await;
            assert_eq!(reply["location"], location);
            if let Some(item) = reply["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["id"] == id && v["providerID"] == "offline")
            {
                break item.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("configured model")
}

pub(super) async fn generate(
    host: &mut Host,
    root: &Path,
    operation: &str,
    input: &Value,
) -> Output {
    let mapper = root.join("generation-error.mjs");
    std::fs::write(
        &mapper,
        include_bytes!("../fixtures/opencode-generation-error.mjs"),
    )
    .unwrap();
    let ticket = host
        .start(
            Target::Operation(operation),
            Input::Json(input),
            &Headers::new(),
        )
        .await
        .unwrap();
    let (result, class) = host
        .poll_with_failure(&ticket, 12_000, &mapper)
        .await
        .unwrap();
    observe(&ticket, &result);
    let Poll::Complete(output) = result else {
        panic!("{operation} failed {class:?}")
    };
    output
}

pub(super) async fn plugin(mut command: Command, entry: &Path) {
    use canonic_agent_kit::sessions::NativeProcess;
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    for (provider, id, method) in [
        ("offline", "gpt-6.1-sol", None),
        ("offline", "region.gpt-6.1-terra-fast", None),
        ("offline", "gpt-6.1", None),
        ("offline", "sample", None),
        ("openai", "gpt-6", Some("chatgpt-headless")),
        ("openai", "gpt-6.1", Some("chatgpt-browser")),
        ("openai", "gpt-6.2-astra", Some("chatgpt-token-sharing")),
    ] {
        let model = json!({
            "id":id,"providerID":provider,"limit":original_limits(),
            "cost":[
                {"input":1,"output":2,"cache":{"read":0.25,"write":1.25}},
                {"input":2,"output":4,"cache":{"read":0.5,"write":2.5},"tier":{"type":"context","size":4096}}
            ]
        });
        expected.push(opencode_limits(&model, method).unwrap());
        cases.push(json!({"model":model,"method":method}));
    }
    gateway(&mut cases, &mut expected);
    cases.push(json!({"catalog":true}));
    command.arg(entry);
    let (status, response) = NativeProcess::spawn(command.into())
        .unwrap()
        .capture(serde_json::to_vec(&cases).unwrap(), limits())
        .await
        .unwrap();
    assert!(status.success(), "provider plugin");
    let mut observed: Vec<Value> = serde_json::from_slice(&response).unwrap();
    check_catalog(&observed.pop().expect("catalog response"));
    assert_eq!(observed, expected);
}

fn gateway(cases: &mut Vec<Value>, expected: &mut Vec<Value>) {
    use canonic_agent_kit::opencode::{
        models::{
            Binding,
            gateway::{Connection, Database, Gateway, Reply},
        },
        policy::Policies,
    };
    let known = json!({
        "providerID":"anthropic","id":"claude-example","type":"chat","name":"Example",
        "variants":[],"enabled":true,"status":"active","time":{"released":100},
        "capabilities":{"input":["text","image"],"tools":true},"limit":{"context":9000,"output":900}
    });
    let data = json!([
        {"model_name":"deployment","litellm_params":{"model":"anthropic/claude-example"},
            "model_info":{"max_input_tokens":8000,"supports_function_calling":true,
                "reasoning_effort_levels":["default","low","high"],"default_reasoning_effort":"high"}},
        {"model_name":"deployment","model_info":{"max_input_tokens":6000,"supports_vision":true,
            "reasoning_effort_levels":["high"],"default_reasoning_effort":"high"}},
        {"model_name":"non-chat","model_info":{"mode":"embedding"}}
    ]);
    cases.push(json!({"gateway":{"data":data,"known":known}}));
    let db = Database::new(std::slice::from_ref(&known)).unwrap();
    let mut proxy = Gateway::litellm(
        "test",
        &json!({
            "canonical":"litellm","settings":{"baseURL":"https://example.com/proxy"}
        }),
    )
    .unwrap();
    let connection = Connection {
        binding: Binding::Anonymous,
        account: None,
        revision: 1,
    };
    let policy = Policies::default();
    let mut url = String::new();
    proxy
        .refresh_with(
            Duration::ZERO,
            connection,
            &policy,
            |request| {
                url = request.url.to_string();
                Ok(Reply {
                    status: 200,
                    body: json!({"data":data}).to_string(),
                })
            },
            |query| db.lookup(query),
        )
        .unwrap();
    let catalog = proxy.catalog(Some(connection), &policy).unwrap();
    let mut models = catalog["models"].clone();
    for model in models.as_array_mut().unwrap() {
        model.as_object_mut().unwrap().remove("enabled");
    }
    expected.push(json!({"url":url,"models":models}));
}

fn check_catalog(views: &Value) {
    use canonic_agent_kit::opencode::models::{
        gateway::{Authentication, Database, Query},
        pricing::InputPrice,
    };
    let views = views.as_array().unwrap();
    assert_eq!(views.len(), 2);
    for (snapshot, expected) in views.iter().zip([3.0, 4.0]) {
        let db = Database::from_snapshots(snapshot.as_array().unwrap()).unwrap();
        let model = |id| {
            db.lookup(Query {
                id,
                prefix: Some("sample"),
                gateway: Some(Authentication::Bifrost),
            })
            .expect("catalog model")
        };
        let fast = model("basic-fast");
        assert_eq!(fast["experimental"]["speed"]["base"], "basic");
        let prices = Prices::parse(&fast["cost"], MissingCache::Unknown).unwrap();
        assert!((prices.at(4096).input - expected).abs() < f64::EPSILON);
        assert!((prices.at(4097).input - 5.0).abs() < f64::EPSILON);
        let other = model("unknown");
        assert_eq!(
            InputPrice::classify(&other["cost"]).unwrap(),
            InputPrice::Unpriced
        );
    }
}

pub(super) async fn compare(host: &mut Host, root: &Path) {
    for id in CAPPED {
        let published = available(host, root, "chat", id).await;
        let mut original = published.clone();
        original["limit"] = original_limits();
        let expected = opencode_limits(&original, None).unwrap();
        assert_eq!(
            expected["input"],
            if id == "gpt-6.1" { 4096 } else { 500_000 }
        );
        // The post-provider configuration plugin restores explicitly
        // supplied fields. Check both the policy and the published view.
        let configured = configured_limits(&original, None, &original_limits()).unwrap();
        assert_eq!(configured, original_limits());
        assert_eq!(published["limit"], configured);
    }
    let model = json!({"id":"sample","providerID":"offline"});
    let item = available(host, root, "chat", "sample").await;
    let prices = Prices::parse(&item["cost"], MissingCache::Unknown).unwrap();
    assert_eq!(prices.first_increase(), Some(4096));
    let tokens = Usage {
        input: 4000,
        read: 96,
        output: 2,
        reasoning: 3,
        write: 0,
    };
    let higher = Usage { write: 1, ..tokens };
    assert!((prices.estimate(tokens).unwrap() - 4034.0 / 1_000_000.0).abs() < 1e-12);
    assert!((prices.estimate(higher).unwrap() - 8070.5 / 1_000_000.0).abs() < 1e-12);
    let args = json!({"prompt":"global fixture question","model":model});
    let Output::Json(reply) = generate(host, root, "experimental.generate.text", &args).await
    else {
        panic!("text response")
    };
    assert!(reply["text"] == "offline answer");
}
