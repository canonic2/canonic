use super::*;
use canonic_agent_kit::opencode::models::gateway::Database;

fn named() -> Value {
    json!({"canonical":"litellm","settings":{"baseURL":"https://example.com/proxy"}})
}

#[test]
fn named_routes_use_their_own_discovery_format_and_keep_the_chat_base() -> Result<(), Invalid> {
    let mut def = named();
    def["discovery"] = json!({"format":"openai","path":"/catalog"});
    let mut proxy = Gateway::litellm("lab", &def)?;
    let policy = Policies::default();
    let mut paths = Vec::new();
    proxy.refresh(
        Duration::ZERO,
        connection(),
        &policy,
        |request| {
            paths.push(request.url.to_string());
            assert_eq!(request.format, Format::OpenAi);
            Ok(page(&json!({"data":[{"id":"one"}],"has_more":true})))
        },
        |_| None,
    )?;
    assert_eq!(
        paths,
        [
            "https://example.com/catalog",
            "https://example.com/catalog?after=one"
        ]
    );
    let data = proxy.catalog(Some(connection()), &policy)?;
    assert_eq!(data["models"][0]["capabilities"]["tools"], true);
    assert_eq!(data["providers"][0]["info"]["settings"]["provider"], "lab");
    assert_eq!(
        data["providers"][0]["info"]["settings"]["baseURL"],
        "https://example.com/proxy/v1"
    );
    let next = Connection {
        revision: 2,
        ..connection()
    };
    assert_eq!(proxy.catalog(Some(next), &policy)?["models"], json!([]));
    def["discovery"]["path"] = json!("//outside.example.com");
    assert!(Gateway::litellm("lab", &def).is_err());
    assert!(Gateway::litellm("example", &config("openai")).is_err());
    Ok(())
}

#[test]
fn router_cursor_takes_the_first_unique_model_and_honors_configured_overrides()
-> Result<(), Invalid> {
    let mut def = named();
    def["discovery"] = json!({"format":"openrouter"});
    def["models"] = json!({"one":{"limit":{"output":300}}});
    let mut proxy = Gateway::litellm("lab", &def)?;
    let policy = Policies::default();
    proxy.refresh(Duration::ZERO, connection(), &policy, |request| {
        assert_eq!(request.url.path(), "/proxy/models");
        Ok(page(&if let Some(query) = request.url.query() {
            assert_eq!(query,"page_token=a%26b");
            json!({"data":[{"id":"one","context_length":100},{"id":"two"}]})
        } else {
            json!({"data":[{"id":"one","context_length":32000,"max_output_tokens":1000,
                "architecture":{"input_modalities":["text","file"]},"supported_parameters":["tools"]}],
                "next_page_token":"a&b"})
        }))
    }, |_| None)?;
    let rows = &proxy.catalog(Some(connection()), &policy)?["models"];
    assert_eq!(rows[0]["limit"], json!({"context":32000,"output":300}));
    assert_eq!(rows[0]["capabilities"]["input"], json!(["text", "pdf"]));
    assert_eq!(rows[1]["id"], "two");
    Ok(())
}

#[test]
fn deployments_share_tools_efforts_and_limits_without_importing_routes() -> Result<(), Invalid> {
    let mut proxy = Gateway::litellm("lab", &named())?;
    let policy = Policies::default();
    let models = [
        json!({"id":"claude","providerID":"anthropic","name":"Claude","enabled":true,
        "headers":{"key":"private"},"capabilities":{"tools":true,"input":["image","audio","text"]}}),
    ];
    let db = Database::new(&models)?;
    proxy.refresh_with(Duration::ZERO, connection(), &policy, |request| {
        assert_eq!(request.url.path(), "/proxy/v1/model/info");
        Ok(page(&json!({"data":[
            {"model_name":"deployment","litellm_params":{"model":"anthropic/claude","api_key":"private"},
                "model_info":{"supports_function_calling":true,"max_input_tokens":9000,
                "reasoning_effort_levels":["default","high","low"],"default_reasoning_effort":"high"}},
            {"model_name":"deployment","model_info":{"max_input_tokens":3000,
                "reasoning_effort_levels":["high"],"default_reasoning_effort":"high"}},
            {"model_name":"image","model_info":{"mode":"image_generation"}},{"model_name":"image"}
        ]})))
    }, |query| db.lookup(query))?;
    let rows = &proxy.catalog(Some(connection()), &policy)?["models"];
    assert!(!rows.to_string().contains("private"));
    assert_eq!(rows.as_array().unwrap().len(), 1);
    let model = &rows[0];
    assert_eq!(model["name"], "Claude (deployment)");
    assert_eq!(model["modelID"], "deployment");
    assert_eq!(model["capabilities"]["tools"], false);
    assert_eq!(model["capabilities"]["input"], json!(["text", "image"]));
    assert_eq!(model["limit"]["context"], 3000);
    assert_eq!(model["compatibility"]["cacheFormat"], "anthropic");
    assert_eq!(
        model["variants"],
        json!([{"id":"high","settings":{"reasoningEffort":"high"}}])
    );
    assert_eq!(model["settings"]["reasoningEffort"], "high");
    Ok(())
}

#[test]
fn listed_models_cannot_inject_deployment_capabilities_or_malformed_limits() -> Result<(), Invalid>
{
    let mut proxy = Gateway::litellm("litellm", &config("openai"))?;
    let policy = Policies::default();
    let list =
        |request: canonic_agent_kit::opencode::models::gateway::Request<'_>| match request.format {
            Format::LiteLlm => Ok(failure(404)),
            Format::OpenAi => Ok(page(&json!({"data":[{"id":"basic","max_input_tokens":40,
                "model_info":{"supports_function_calling":true,"supports_reasoning":true}}]}))),
            Format::OpenRouter => panic!("unexpected format"),
        };
    proxy.refresh(Duration::ZERO, connection(), &policy, list, |_| None)?;
    let model = &proxy.catalog(Some(connection()), &policy)?["models"][0];
    assert_eq!(model["capabilities"]["tools"], false);
    assert_eq!(model["variants"], json!([]));
    let malformed = json!({"id":"basic","limit":42});
    let status = proxy.refresh(REFRESH, connection(), &policy, list, |_| Some(&malformed))?;
    assert_eq!(status, Status::Invalid);
    assert_eq!(
        proxy.catalog(Some(connection()), &policy)?["models"][0],
        *model
    );
    Ok(())
}

#[test]
fn explicit_info_fallback_and_rejection_never_mix_accounts() -> Result<(), Invalid> {
    let mut def = named();
    def["discovery"] = json!({"format":"litellm","path":"/custom"});
    let mut proxy = Gateway::litellm("lab", &def)?;
    let policy = Policies::default();
    let mut calls = Vec::new();
    proxy.refresh(
        Duration::ZERO,
        connection(),
        &policy,
        |request| {
            calls.push(request.url.path().to_owned());
            match request.format {
                Format::LiteLlm => Ok(failure(403)),
                Format::OpenAi => Ok(page(&json!({"data":[{"id":"plain"}]}))),
                Format::OpenRouter => panic!("unexpected format"),
            }
        },
        |_| None,
    )?;
    assert_eq!(calls, ["/custom", "/proxy/models"]);
    assert_eq!(
        proxy.refresh(
            REFRESH,
            connection(),
            &policy,
            |req| {
                assert_eq!(req.url.path(), "/custom");
                Ok(failure(503))
            },
            |_| None
        )?,
        Status::Unavailable
    );
    assert_eq!(
        proxy.catalog(Some(connection()), &policy)?["models"][0]["id"],
        "plain"
    );
    let next = Connection {
        account: Some("new"),
        ..connection()
    };
    assert_eq!(
        proxy.refresh(REFRESH, next, &policy, |_| Ok(failure(401)), |_| None)?,
        Status::Rejected
    );
    for selected in [next, connection()] {
        assert_eq!(proxy.catalog(Some(selected), &policy)?["models"], json!([]));
    }
    Ok(())
}
