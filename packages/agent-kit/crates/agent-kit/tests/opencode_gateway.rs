//! Host-driven gateway refreshes, credential changes and proxy-style listing formats.
#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    config::{Layer, Settings},
    definitions::Invalid,
    models::{
        Binding, Selection,
        gateway::{Authentication, Connection, Format, Gateway, REFRESH, Reply, Status},
    },
    policy::{Policies, Source},
};
use serde_json::{Value, json};
use std::time::Duration;

#[path = "opencode_gateway/native.rs"]
mod native;
#[path = "opencode_gateway/proxy.rs"]
mod proxy;

fn connection() -> Connection<'static> {
    Connection {
        binding: Binding::Credential("local-key"),
        account: Some("acme"),
        revision: 1,
    }
}

fn config(format: &str) -> Value {
    json!({
        "identity":"company",
        "settings":{"baseURL":"https://example.com/proxy/v1/"},
        "headers":{"x-acme":"team"},
        "discovery":{"format":format},
        "models":{"manual":{"modelID":"upstream/group"}}
    })
}

fn page(value: &Value) -> Reply {
    Reply {
        status: 200,
        body: value.to_string(),
    }
}

fn failure(status: u16) -> Reply {
    Reply {
        status,
        body: "private provider body".into(),
    }
}

#[test]
fn pagination_preserves_order_and_ignores_untrusted_request_fields() -> Result<(), Invalid> {
    let mut provider = config("openai");
    provider["discovery"]["path"] = "/list".into();
    let mut gateway = Gateway::new("gateway", &provider)?;
    let policies = Policies::default();
    let known = json!({"type":"chat","limit":{"context":4096},"cost":{"input":4,"output":5},
        "settings":{"baseURL":"https://other.example.com"}});
    let excluded = json!({"type":"embedding"});
    let mut urls = Vec::new();
    let status = gateway.refresh(Duration::ZERO,connection(),&policies,|request| {
        urls.push(request.url.to_string());
        assert_eq!(request.identity, Some("company"));
        assert_eq!(request.headers, provider.get("headers"));
        Ok(if urls.len()==1 {
            page(&json!({"data":[{"id":"vendor/z","settings":{"apiKey":"private"}}],"has_more":true,"last_id":"a&b"}))
        } else {
            page(&json!({"data":[{"id":"a"},{"id":"embed"}],"has_more":false}))
        })
    },|key| match key {"z"=>Some(&known),"embed"=>Some(&excluded),_=>None})?;
    assert_eq!(status, Status::Ready);
    assert_eq!(
        urls,
        [
            "https://example.com/list",
            "https://example.com/list?after=a%26b"
        ]
    );
    let catalog = gateway.catalog(Some(connection()), &policies)?;
    let models = &catalog["models"];
    assert_eq!(models[0]["id"], "vendor/z");
    assert_eq!(models[0]["limit"]["context"], 4096);
    assert!(models[0].get("cost").is_none());
    assert!(models[0].get("settings").is_none());
    assert_eq!(models[1]["id"], "a");
    assert_eq!(models[1]["capabilities"]["tools"], true);
    assert_eq!(models[1]["capabilities"]["input"], json!(["text"]));
    assert_eq!(models[2]["id"], "manual");
    assert!(models.get(3).is_none());
    Ok(())
}

#[test]
fn outages_and_bad_pages_preserve_only_the_current_accounts_last_complete_list()
-> Result<(), Invalid> {
    let mut gateway = Gateway::new("gw", &config("openai"))?;
    let policy = Policies::default();
    let live = connection();
    let mut rotated = live;
    rotated.revision += 1;
    let ready = gateway.refresh(
        Duration::ZERO,
        live,
        &policy,
        |_| Ok(page(&json!({"data":[{"id":"private"}]}))),
        |_| None,
    )?;
    let initial = gateway.catalog(Some(live), &policy)?;
    assert_eq!(ready, Status::Ready);
    assert_eq!(
        gateway.refresh(
            Duration::from_secs(1),
            live,
            &policy,
            |_| panic!("cache miss"),
            |_| None
        )?,
        Status::Ready
    );
    assert_eq!(
        gateway.refresh(REFRESH, live, &policy, |_| Ok(failure(503)), |_| None)?,
        Status::Unavailable
    );
    assert_eq!(gateway.catalog(Some(live), &policy)?, initial);
    let bad = gateway.refresh(
        REFRESH * 2,
        live,
        &policy,
        |_| Ok(page(&json!({"data":[],"has_more":true,"last_id":"loop"}))),
        |_| None,
    )?;
    assert_eq!(bad, Status::Invalid);
    assert_eq!(gateway.catalog(Some(live), &policy)?, initial);
    let inactive = gateway.catalog(Some(rotated), &policy)?;
    assert_eq!(inactive["models"][0]["id"], "manual");
    assert_eq!(inactive["active"], json!([]));
    assert_eq!(
        gateway.refresh(
            REFRESH * 2,
            rotated,
            &policy,
            |_| Ok(failure(401)),
            |_| None
        )?,
        Status::Rejected
    );
    assert_eq!(gateway.catalog(Some(rotated), &policy)?, inactive);
    assert_eq!(
        gateway.refresh(
            REFRESH * 5,
            rotated,
            &policy,
            |_| panic!("reused rejected key"),
            |_| None
        )?,
        Status::Rejected
    );
    gateway.disconnect();
    assert_eq!(gateway.status(), Status::SignedOut);
    assert_eq!(gateway.catalog(None, &policy)?, inactive);
    Ok(())
}

#[test]
fn policy_is_rechecked_on_cache_hits_and_before_dispatch() -> Result<(), Invalid> {
    let mut gateway = Gateway::new("gw", &config("openai"))?;
    let policy = Policies::default();
    let blocked = Settings::resolve([Layer::parse(
        Source::Managed,
        r#"{"policies":[
        {"action":"integration.use","resource":"company#acme","effect":"deny"}]}"#,
    )?])?;
    gateway.refresh(
        Duration::ZERO,
        connection(),
        &policy,
        |_| Ok(page(&json!({"data":[{"id":"secret"}]}))),
        |_| None,
    )?;
    let snapshot = gateway.catalog(Some(connection()), &policy)?;
    let pick = Selection {
        provider: "gw",
        binding: connection().binding,
        model: "secret",
        variant: None,
    };
    pick.resolve_as(&snapshot, &policy, Some("acme"))?;
    assert!(
        pick.resolve_as(&snapshot, blocked.policies(), Some("acme"))
            .is_err()
    );
    assert!(
        gateway
            .catalog(Some(connection()), blocked.policies())
            .is_err()
    );
    assert_eq!(
        gateway.refresh(
            Duration::ZERO,
            connection(),
            blocked.policies(),
            |_| panic!("denied"),
            |_| None
        )?,
        Status::Denied
    );
    assert_eq!(
        gateway.catalog(Some(connection()), &policy)?["active"],
        json!([])
    );
    Ok(())
}

#[test]
fn router_metadata_uses_token_prices_safe_projections_and_configured_overrides()
-> Result<(), Invalid> {
    let mut provider = config("openrouter");
    provider["models"]["coder"] =
        json!({"limit":{"output":700},"name":"Local","body":{"test":true}});
    provider["models"]["off"] = json!({"disabled":true});
    let mut gateway = Gateway::new("gw", &provider)?;
    let policy = Policies::default();
    let data = json!({"data":[
        {"id":"coder","name":"Cloud","context_length":32000,"top_provider":{"max_completion_tokens":2048},
        "architecture":{"input_modalities":["text","image"],"output_modalities":["text"]},
        "supported_parameters":["tools","reasoning_effort"],
        "pricing":{"prompt":"0.000002","completion":"0.000008","input_cache_read":"0.000001"},
        "headers":{"secret":"private"}},{"id":"off"},
        {"id":"picture","architecture":{"output_modalities":["image"]}}
    ]});
    gateway.refresh(
        Duration::ZERO,
        connection(),
        &policy,
        |req| {
            assert_eq!(req.url.as_str(), "https://example.com/proxy/v1/models");
            Ok(page(&data))
        },
        |_| None,
    )?;
    let snapshot = gateway.catalog(Some(connection()), &policy)?;
    let model = &snapshot["models"][0];
    assert_eq!(model["name"], "Local");
    assert_eq!(model["limit"], json!({"context":32000,"output":700}));
    assert_eq!(model["capabilities"]["reasoning"]["supported"], true);
    assert_eq!(
        model["cost"],
        json!({"input":2.0,"output":8.0,"cache":{"read":1.0,"write":2.0}})
    );
    assert!(model.get("headers").is_none());
    assert_eq!(snapshot["models"][1]["enabled"], false);
    assert_eq!(snapshot["models"][2]["id"], "manual");
    Ok(())
}

#[test]
fn restricted_lite_info_falls_back_without_erasing_configured_tools() -> Result<(), Invalid> {
    let mut provider = config("openai");
    provider["canonical"] = "litellm".into();
    provider["models"]["manual"]["capabilities"] = json!({"tools":true});
    let mut gateway = Gateway::new("staging", &provider)?;
    let policy = Policies::default();
    let mut calls = 0;
    gateway.refresh(
        Duration::ZERO,
        connection(),
        &policy,
        |request| {
            calls += 1;
            match request.format {
                Format::LiteLlm => {
                    assert_eq!(request.url.path(), "/proxy/v1/model/info");
                    Ok(failure(403))
                }
                Format::OpenAi => {
                    assert_eq!(request.url.path(), "/proxy/v1/models");
                    Ok(page(
                        &json!({"data":[{"id":"manual","max_input_tokens":3000}]}),
                    ))
                }
                Format::OpenRouter => panic!("wrong endpoint"),
            }
        },
        |_| None,
    )?;
    assert_eq!(calls, 2);
    let snapshot = gateway.catalog(Some(connection()), &policy)?;
    assert_eq!(snapshot["models"][0]["capabilities"]["tools"], true);
    assert_eq!(snapshot["models"][0]["limit"]["context"], 3000);
    Ok(())
}

fn deployment(name: &str) -> Value {
    json!({
        "model_name":name,
        "litellm_params":{"model":"vendor/claude-example","api_key":"never-forward","reasoning_effort":"other"},
        "model_info":{"mode":"chat","supports_reasoning":true,"supports_function_calling":true,
            "supports_vision":true,"supports_pdf_input":true,
            "max_input_tokens":8192,"max_output_tokens":2000,
            "reasoning_effort_levels":["off","high","max"],"default_reasoning_effort":"high",
            "input_cost_per_token":0.000_002,"output_cost_per_token":0.000_006}
    })
}

#[test]
fn lite_groups_deployments_and_selects_only_shared_efforts() -> Result<(), Invalid> {
    let mut gateway = Gateway::new("gw", &config("litellm"))?;
    let policy = Policies::default();
    let mut second = deployment("review");
    second["model_info"]["max_tokens"] = 4096.into();
    second["model_info"]
        .as_object_mut()
        .expect("metadata")
        .remove("max_input_tokens");
    second["model_info"]["reasoning_effort_levels"] = json!(["high", "off"]);
    let data = json!({"data":[deployment("review"),second,{"model_name":"omit","model_info":{"mode":"embedding"}}]});
    gateway.refresh(
        Duration::ZERO,
        connection(),
        &policy,
        |_| Ok(page(&data)),
        |_| None,
    )?;
    let snapshot = gateway.catalog(Some(connection()), &policy)?;
    let model = &snapshot["models"][0];
    assert_eq!(model["limit"], json!({"context":4096,"output":2000}));
    assert_eq!(
        model["capabilities"]["input"],
        json!(["text", "image", "pdf"])
    );
    assert_eq!(model["cost"]["cache"]["read"], 2.0);
    assert_eq!(model["compatibility"]["cacheFormat"], "anthropic");
    assert_eq!(model["settings"]["reasoningEffort"], "high");
    assert_eq!(snapshot["models"][1]["id"], "manual");
    assert!(!snapshot.to_string().contains("never-forward"));
    let selection = Selection {
        provider: "gw",
        model: "review",
        binding: connection().binding,
        variant: Some("off"),
    };
    let resolved = selection.resolve_as(&snapshot, &policy, Some("acme"))?;
    assert_eq!(resolved.variant_ids()?, ["off", "high"]);
    assert_eq!(resolved.request["settings"]["reasoningEffort"], "off");
    Ok(())
}

#[test]
fn partially_declared_or_conflicting_levels_never_generate_an_unsupported_default()
-> Result<(), Invalid> {
    let known = json!({"capabilities":{"reasoning":{"supported":true,"effort":["thinking"]}}});
    let policy = Policies::default();
    for (levels, expected) in [
        (Value::Null, json!([])),
        (json!([]), json!([])),
        (json!(["other"]), json!([])),
        (json!(["high"]), json!(["high"])),
    ] {
        let mut other = deployment("review");
        other["model_info"]["default_reasoning_effort"] = "other".into();
        other["model_info"]["reasoning_effort_levels"] = levels;
        let mut gateway = Gateway::new("gw", &config("litellm"))?;
        let reply = json!({"data":[deployment("review"),other]});
        gateway.refresh(
            Duration::ZERO,
            connection(),
            &policy,
            |_| Ok(page(&reply)),
            |id| (id == "claude-example").then_some(&known),
        )?;
        let snapshot = gateway.catalog(Some(connection()), &policy)?;
        let model = &snapshot["models"][0];
        assert_eq!(model["capabilities"]["reasoning"]["effort"], expected);
        assert!(model["settings"].get("reasoningEffort").is_none());
    }
    Ok(())
}

#[test]
fn discovery_paths_and_key_placement_do_not_change_the_reviewed_host() -> Result<(), Invalid> {
    for path in [
        "//other.example.com",
        "https://other.example.com",
        "/\\other",
        "/foo#x",
        "/path?key=1",
        "/a b",
    ] {
        let mut provider = config("openrouter");
        provider["discovery"]["path"] = path.into();
        assert!(Gateway::new("gw", &provider).is_err());
    }
    let policy = Policies::default();
    for (name, auth, header) in [
        ("bifrost", Authentication::Bifrost, "x-bf-vk"),
        ("portkey", Authentication::Portkey, "x-portkey-api-key"),
        ("kong", Authentication::Kong, "apikey"),
    ] {
        let mut provider = config("litellm");
        provider
            .as_object_mut()
            .expect("provider")
            .remove("identity");
        let mut gateway = Gateway::new(name, &provider)?;
        gateway.refresh(
            Duration::ZERO,
            connection(),
            &policy,
            |req| {
                assert_eq!(req.url.as_str(), "https://example.com/proxy/v1/models");
                assert_eq!(req.authentication, auth);
                assert_eq!(auth.headers("test")?[header], "test");
                assert!(auth.headers("test\nheader").is_err());
                Ok(page(&json!({"data":[]})))
            },
            |_| None,
        )?;
    }
    Ok(())
}
