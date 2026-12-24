//! Native model listings through private, application-owned transports.
#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    config::{Layer, Settings},
    definitions::Invalid,
    models::{
        Binding, Selection,
        gateway::{
            Connection, Reply, Status,
            local::{Discovery, Inventory, Provider, REFRESH},
        },
    },
    policy::{Policies, Source},
};
use serde_json::{Value, json};
use std::time::Duration;

fn connection() -> Connection<'static> {
    Connection {
        binding: Binding::Anonymous,
        account: None,
        revision: 1,
    }
}

fn settings(values: &Value) -> Result<Settings, Invalid> {
    Settings::resolve([Layer::parse(Source::Global, &values.to_string())?])
}

fn inventory(provider: Provider, values: &Value) -> Result<Inventory, Invalid> {
    provider.plan(&settings(values)?)?.ok_or(Invalid)
}

fn reply(value: &Value) -> Reply {
    Reply {
        status: 200,
        body: value.to_string(),
    }
}

#[test]
fn ollama_fetches_each_model_by_post_without_replaying_private_metadata() -> Result<(), Invalid> {
    let mut client = inventory(
        Provider::Ollama,
        &json!({"providers":{"ollama":{
        "identity":"internal","settings":{"baseURL":"https://example.com/runtime/v1/"},
        "headers":{"x-team":"red"}}}}),
    )?;
    let policy = Policies::default();
    let mut paths = vec![];
    let status=client.refresh(Duration::ZERO,Duration::ZERO, connection(),&policy,|request|{
        paths.push(request.url.to_string());
        assert_eq!(request.identity, Some("internal"));
        assert_eq!(request.headers,Some(&json!({"x-team":"red"})));
        match request.body {
            None => Ok(reply(&json!({"models":[{"name":"vendor/model:1"},{"name":"embed"}]}))),
            Some(body) if body["model"] == "vendor/model:1" => {
assert_eq!(body,&json!({"model":"vendor/model:1"}));
Ok(reply(&json!({
                "capabilities":["vision","thinking","tools","completion"],"template":"private",
                "model_info":{"vision.context_length":32,"general.architecture":"acme","acme.context_length":8192}
            })))},
            Some(body) if body["model"] == "embed" => Ok(reply(&json!({"capabilities":["embedding"]}))),
            _=>Err(Invalid),
        }
    })?;
    assert_eq!(status, Status::Ready);
    assert_eq!(
        paths,
        [
            "https://example.com/runtime/api/tags",
            "https://example.com/runtime/api/show",
            "https://example.com/runtime/api/show"
        ]
    );
    let snapshot = client.catalog(Some(connection()), &policy)?;
    assert!(!snapshot.to_string().contains("private"));
    assert!(snapshot["models"].get(1).is_none());
    let selected = Selection {
        provider: "ollama",
        model: "vendor/model:1",
        binding: Binding::Anonymous,
        variant: None,
    }
    .resolve_as(&snapshot, &policy, None)?;
    assert_eq!(selected.model["limit"]["context"], 8192);
    assert_eq!(
        selected.model["capabilities"],
        json!({
            "input":["text","image"],"output":["text"],"tools":true,"reasoning":{"supported":true}
        })
    );
    Ok(())
}

#[test]
fn studio_limits_loaded_models_and_preserves_explicit_overrides() -> Result<(), Invalid> {
    let mut client = inventory(
        Provider::LmStudio,
        &json!({"providers":{"lmstudio":{
            "models":{"manual":{"capabilities":{"tools":true}}}
        }}}),
    )?;
    let policy = Policies::default();
    let status=client.refresh(Duration::ZERO,Duration::ZERO,connection(),&policy,|request|{
        assert_eq!(request.url.as_str(),"http://127.0.0.1:1234/api/v1/models");
        assert!(request.body.is_none());
        Ok(reply(&json!({"models":[
            {"type":"embedding","key":"embed"},
            {"type":"llm","key":"group/chat","display_name":"Chat",
             "max_context_length":32768,"loaded_instances":[{"config":{"context_length":4096}},{"config":{"context_length":8192}}],
             "capabilities":{"vision":true,"trained_for_tool_use":true}},
            {"type":"llm","key":"manual","max_context_length":2048,"loaded_instances":[]}
        ]})))
    })?;
    assert_eq!(status, Status::Ready);
    let snapshot = client.catalog(Some(connection()), &policy)?;
    let models = &snapshot["models"];
    assert_eq!(models[0]["name"], "Chat");
    assert_eq!(models[0]["limit"]["context"], 4096);
    assert_eq!(models[0]["capabilities"]["input"], json!(["text", "image"]));
    assert_eq!(models[0]["capabilities"]["tools"], true);
    assert_eq!(models[1]["id"], "manual");
    assert_eq!(models[1]["limit"]["context"], 2048);
    assert_eq!(models[1]["capabilities"]["tools"], true);
    assert!(models.get(2).is_none());
    Ok(())
}

#[test]
fn vllm_checks_health_before_publishing_owned_text_models() -> Result<(), Invalid> {
    let mut client = inventory(
        Provider::Vllm,
        &json!({"providers":{"vllm":{
        "settings":{"baseURL":"https://example.com/proxy/v1"}}}}),
    )?;
    let policy = Policies::default();
    let mut paths = vec![];
    let interval = Duration::from_secs(10);
    client.refresh(Duration::ZERO, interval, connection(), &policy, |request| {
        assert!(request.body.is_none());
        paths.push(request.url.to_string());
        if paths.len() == 1 {
            return Ok(Reply {
                status: 200,
                body: String::new(),
            });
        }
        Ok(reply(&json!({"data":[
            {"id":"skip","owned_by":"system"},
            {"id":"team/chat","owned_by":"vllm","max_model_len":16384,"tools":true,"vision":true}
        ]})))
    })?;
    assert_eq!(
        paths,
        [
            "https://example.com/proxy/health",
            "https://example.com/proxy/v1/models"
        ]
    );
    assert_eq!(
        client.refresh(
            Duration::from_secs(9),
            interval,
            connection(),
            &policy,
            |_| Err(Invalid)
        )?,
        Status::Ready
    );
    let snapshot = client.catalog(Some(connection()), &policy)?;
    let model = &snapshot["models"][0];
    assert_eq!(model["id"], "team/chat");
    assert_eq!(model["limit"]["context"], 16384);
    assert_eq!(
        model["capabilities"],
        json!({"input":["text"],"output":["text"],"tools":false})
    );
    let status = client.refresh(interval, interval, connection(), &policy, |request| {
        assert_eq!(request.url.path(), "/proxy/health");
        Ok(Reply {
            status: 403,
            body: String::new(),
        })
    })?;
    assert_eq!(status, Status::Rejected);
    assert_eq!(
        client.catalog(Some(connection()), &policy)?["models"],
        json!([])
    );
    Ok(())
}

#[test]
fn duplicate_and_incomplete_ollama_listings_never_publish_partial_state() -> Result<(), Invalid> {
    let mut client = inventory(Provider::Ollama, &json!({}))?;
    let policy = Policies::default();
    for (second, expected) in [("one", Status::Invalid), ("two", Status::Unavailable)] {
        let mut count = 0;
        let result = client.refresh(
            Duration::ZERO,
            Duration::ZERO,
            connection(),
            &policy,
            |request| {
                assert_eq!(request.url.port(), Some(11434));
                count += 1;
                match count {
                    1 => Ok(reply(&json!({"models":[{"name":"one"},{"name":second}]}))),
                    2 => Ok(reply(&json!({"capabilities":["completion"]}))),
                    _ => Err(Invalid),
                }
            },
        )?;
        assert_eq!(result, expected);
        assert_eq!(count, if second == "one" { 2 } else { 3 });
        assert_eq!(
            client.catalog(Some(connection()), &policy)?["models"],
            json!([])
        );
    }
    client.disconnect();
    assert_eq!(client.status(), Status::SignedOut);
    Ok(())
}

#[test]
fn inspection_cache_tracks_real_ids_digests_and_authority() -> Result<(), Invalid> {
    let source = settings(
        &json!({"providers":{"ollama":{"settings":{"baseURL":"https://example.com/prefix/api/"}}}}),
    )?;
    let mut client = Provider::Ollama
        .plan_with_base(&source, None)?
        .ok_or(Invalid)?
        .with_discovery(Discovery::OpenCode);
    let policies = source.policies();
    let mut binding = connection();
    let inspect = |client: &mut Inventory,
                   binding: Connection<'_>,
                   digest: &str,
                   label: &str,
                   expected: usize| {
        let mut inspected = 0;
        let status = client.refresh(Duration::ZERO,Duration::ZERO,binding,policies,|request|{
            match request.url.path() {
                "/prefix/api/tags"=>Ok(reply(&json!({"models":[
                    {"model":"a","name":label,"digest":digest,"details":{"family":"fallback"}},
                    {"model":"missing","name":"Missing","digest":"same"},
                    {"model":"","name":"no-identifier"}
                ]}))),
                "/prefix/api/show" if request.body.ok_or(Invalid)?["model"]=="a"=>{
                    inspected+=1;
                    Ok(reply(&json!({"capabilities":["completion","tools"],"details":{"family":"active"},
                        "model_info":{"first.context_length":128,"general.architecture":"last","last.context_length":256},
                        "template":"hidden"})))
                }
                "/prefix/api/show" if request.body.ok_or(Invalid)?["model"]=="missing"=>Err(Invalid),
                _=>panic!("unexpected discovery request"),
            }
        })?;
        assert_eq!(status, Status::Ready);
        assert_eq!(inspected, expected);
        let catalog = client.catalog(Some(binding), policies)?;
        assert!(!catalog.to_string().contains("hidden"));
        assert_eq!(catalog["models"].as_array().ok_or(Invalid)?.len(), 1);
        let model = &catalog["models"][0];
        assert_eq!(model["modelID"], "a");
        assert_eq!(model["name"], label);
        assert_eq!(model["family"], "active");
        assert_eq!(model["limit"]["context"], 128);
        Ok::<_, Invalid>(())
    };
    inspect(&mut client, binding, "one", "First", 1)?;
    inspect(&mut client, binding, "one", "Renamed", 0)?;
    inspect(&mut client, binding, "two", "Changed", 1)?;
    binding.revision += 1;
    inspect(&mut client, binding, "two", "New key", 1)?;
    let removed = client.refresh(Duration::ZERO, Duration::ZERO, binding, policies, |_| {
        Ok(reply(&json!({"models":[]})))
    })?;
    assert_eq!(removed, Status::Ready);
    inspect(&mut client, binding, "two", "Restored", 1)?;
    client.disconnect();
    inspect(&mut client, binding, "two", "Reconnected", 1)?;
    let rejected = client.refresh(
        Duration::ZERO,
        Duration::ZERO,
        binding,
        policies,
        |request| {
            if request.body.is_none() {
                return Ok(reply(&json!({"models":[{"model":"different"}]})));
            }
            Ok(Reply {
                status: 401,
                body: String::new(),
            })
        },
    )?;
    assert_eq!(rejected, Status::Rejected);
    assert_eq!(
        client.catalog(Some(binding), policies)?["models"],
        json!([])
    );
    Ok(())
}

#[test]
fn remote_hosts_require_explicit_servers_and_decisions_keep_their_output_type()
-> Result<(), Invalid> {
    let policy = settings(&json!({}))?;
    for provider in [Provider::LmStudio, Provider::Vllm, Provider::Ollama] {
        assert!(provider.plan_with_base(&policy, None)?.is_none());
    }
    let mut studio = Provider::LmStudio
        .plan_with_base(&policy, Some("https://example.com/studio/api/v1/"))?
        .ok_or(Invalid)?
        .with_discovery(Discovery::OpenCode);
    let policies = policy.policies();
    studio.refresh(Duration::ZERO,REFRESH,connection(),policies,|request|{
        assert_eq!(request.url.as_str(),"https://example.com/studio/api/v1/models");
        Ok(reply(&json!({"models":[
            {"type":"decision","key":"route","architecture":"sample","has_vision_adapter":true,
                "max_context_length":64,"loaded_instances":[{"config":{"context_length":4096}},{"config":{"context_length":2048}}]},
            {"type":"llm","key":"text","capabilities":{"vision":false},"has_vision_adapter":true}
        ]})))
    })?;
    let data = studio.catalog(Some(connection()), policies)?;
    let route = &data["models"][0];
    assert_eq!(route["id"], "route");
    assert_eq!(route["type"], "decision");
    assert_eq!(
        route["package"],
        "@opencode/ai/providers/openai-compatible/decisions"
    );
    assert_eq!(route["family"], "sample");
    assert_eq!(route["limit"]["context"], 2048);
    assert_eq!(route["capabilities"]["input"], json!(["text", "image"]));
    assert_eq!(route["capabilities"]["output"], json!(["decision"]));
    assert_eq!(data["models"][1]["capabilities"]["input"], json!(["text"]));
    assert_eq!(
        data["providers"][0]["info"]["package"],
        "@opencode/ai/providers/openai-compatible"
    );
    assert_eq!(
        data["providers"][0]["info"]["settings"]["provider"],
        "lmstudio"
    );
    Ok(())
}

#[test]
fn disabled_plugins_invalid_origins_and_denied_providers_have_no_requests() -> Result<(), Invalid> {
    for provider in [Provider::Ollama, Provider::LmStudio, Provider::Vllm] {
        let controls =
            settings(&json!({"plugins":[format!("-opencode.provider.{}",provider.id())]}))?;
        assert!(provider.plan(&controls)?.is_none());
    }
    assert!(
        inventory(
            Provider::Vllm,
            &json!({"providers":{"vllm":{
        "settings":{"baseURL":"https://user@example.com/v1"}}}})
        )
        .is_err()
    );
    let mut client = inventory(Provider::Vllm, &json!({}))?;
    let managed = Settings::resolve([Layer::parse(
        Source::Managed,
        r#"{"policies":[{"action":"integration.use","resource":"vllm","effect":"deny"}]}"#,
    )?])?;
    let status = client.refresh(
        Duration::ZERO,
        Duration::ZERO,
        connection(),
        managed.policies(),
        |_| Err(Invalid),
    )?;
    assert_eq!(status, Status::Denied);
    Ok(())
}
