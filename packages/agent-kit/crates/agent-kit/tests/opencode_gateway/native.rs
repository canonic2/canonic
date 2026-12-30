use super::{
    Authentication, Duration, Gateway, Invalid, Policies, REFRESH, Status, Value, connection,
    failure, json, page,
};
use canonic_agent_kit::opencode::models::gateway::{Database, Query};

#[test]
fn snapshots_bind_aliases_to_their_own_catalog_provider() -> Result<(), Invalid> {
    let item = source("alias", "openai", "upstream");
    let provider = json!({"info":{"id":"openai"},"models":[item]});
    let snapshots = [provider.clone()];
    let index = Database::from_snapshots(&snapshots)?;
    let result = index.lookup(Query {
        id: "alias",
        prefix: Some("openai"),
        gateway: Some(Authentication::Bifrost),
    });
    assert_eq!(result, Some(&item));
    assert!(Database::from_snapshots(&[provider.clone(), provider]).is_err());
    let mixed = json!({"info":{"id":"other"},"models":[item]});
    assert!(Database::from_snapshots(&[mixed]).is_err());
    Ok(())
}

fn source(id: &str, provider: &str, target: &str) -> Value {
    json!({
        "id":id,"providerID":provider,"modelID":target,"enabled":true,"name":provider,"type":"chat",
        "capabilities":{"input":["text","image","audio"],"output":["text","audio"],"tools":false,"temperature":true},
        "limit":{"context":4096,"output":1024},"cost":[{"input":1,"output":2}],
        "headers":{"secret":"private"},"variants":[{"id":"max","body":{"unsafe":"private"}}]
    })
}

fn run(
    kind: &str,
    config: &Value,
    known: &[Value],
    pages: &[Value],
) -> Result<(Vec<String>, Value), Invalid> {
    let refs = Database::new(known)?;
    let mut gateway = Gateway::opencode(kind, config)?;
    let policy = Policies::default();
    let mut urls = Vec::new();
    let status = gateway.refresh_with(
        Duration::ZERO,
        connection(),
        &policy,
        |req| {
            let response = page(&pages[urls.len()]);
            urls.push(req.url.to_string());
            Ok(response)
        },
        |query| refs.lookup(query),
    )?;
    assert_eq!(status, Status::Ready);
    let snapshot = gateway.catalog(Some(connection()), &policy)?;
    assert!(!snapshot.to_string().contains("private"));
    Ok((urls, snapshot))
}

#[test]
fn portkey_counts_raw_rows_and_resolves_final_aliases_by_upstream_priority() -> Result<(), Invalid>
{
    let models = [
        source("a", "opencode", "claude-real"),
        source("b", "anthropic", "claude-real"),
        source("c", "openai", "gpt"),
        source("d", "portkey", "gpt"),
    ];
    let pages = [
        json!({"total":5,"data":[{"id":"@team/a","slug":"old"},null,{"id":"@team/tts"}]}),
        json!({"total":5,"data":[{"id":"@team/a","canonical_slug":"claude-real"},{"id":"@test/gpt"},
            {"id":"invalid","slug":true},{"id":"custom","slug":"embedding"}]}),
        json!({"total":5,"data":[{"id":"@test/gpt"}]}),
    ];
    let (urls, catalog) = run(
        "portkey",
        &json!({"settings":{"baseURL":"https://example.com"}}),
        &models,
        &pages,
    )?;
    assert_eq!(
        urls,
        [
            "https://example.com/v1/models",
            "https://example.com/v1/models?offset=3",
            "https://example.com/v1/models?offset=7"
        ]
    );
    let items = catalog["models"].as_array().ok_or(Invalid)?;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["name"], "anthropic (@team)");
    assert_eq!(items[0]["modelID"], "@team/a");
    assert_eq!(items[0]["compatibility"]["cacheFormat"], "anthropic");
    assert_eq!(items[0]["cost"][0]["output"], 2);
    assert_eq!(items[0]["variants"], json!([]));
    assert_eq!(items[1]["name"], "openai (@test)");
    assert_eq!(
        items[1]["variants"][1],
        json!({"id":"medium","settings":{"reasoningEffort":"medium"}})
    );
    assert_eq!(
        catalog["providers"][0]["info"]["settings"]["baseURL"],
        "https://example.com/v1"
    );
    Ok(())
}

#[test]
fn bifrost_prefers_enabled_provider_aliases_and_prices_the_last_record() -> Result<(), Invalid> {
    let mut off = source("sample", "google", "hoisted");
    off["enabled"] = false.into();
    let models = [
        source("chat", "openai", "one"),
        source("chat", "google", "two"),
        off,
        source("sample", "openai", "base"),
    ];
    let pages = [
        json!({"data":[{"id":"gemini/chat"},{"id":"gemini/sample"},{"id":"realtime"}],"next_page_token":"x&y=/ a"}),
        json!({"data":[
            {"id":"bad","pricing":{"prompt":2}},{"id":"paint","architecture":{"output_modalities":["image"]}},
            {"id":"gemini/chat","max_input_tokens":6200,"max_output_tokens":123.9,
                "pricing":{"prompt":"0.0000031212345","completion":"0.000005","input_cache_read":"0","input_cache_write":"-3"},
                "architecture":{"output_modalities":["audio"]}},
            {"id":"custom/claude","architecture":{"input_modalities":["pdf","image"]}}
        ]}),
    ];
    let (urls, catalog) = run(
        "bifrost",
        &json!({"settings":{"baseURL":"https://example.com/path/v1/"}}),
        &models,
        &pages,
    )?;
    assert_eq!(
        urls[1],
        "https://example.com/path/v1/models?page_token=x%26y%3D%2F+a"
    );
    let items = catalog["models"].as_array().ok_or(Invalid)?;
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["name"], "google (gemini)");
    assert_eq!(
        items[0]["limit"],
        json!({"context":6200,"input":6200,"output":123})
    );
    assert_eq!(
        items[0]["cost"],
        json!([{"input":3.121_235,"output":5.0,"cache":{"read":0.0,"write":3.121_235}}])
    );
    assert_eq!(items[1]["name"], "openai (gemini)");
    assert_eq!(items[1]["cost"], models[3]["cost"]);
    assert_eq!(items[2]["capabilities"]["input"], json!(["text", "image"]));
    assert_eq!(items[2]["compatibility"]["cacheFormat"], "anthropic");
    Ok(())
}

#[test]
fn kong_strips_only_the_chat_suffix_and_projects_the_configured_target() -> Result<(), Invalid> {
    let models = [
        source("anthropic/one", "openai", "first"),
        source("one", "anthropic", "second"),
    ];
    let mut config = json!({"settings":{"baseURL":"https://example.com/proxy/v1/chat/completions/"},
        "models":{"local":{"modelID":"anthropic/one","limit":{"output":3}}}});
    let (urls, catalog) = run(
        "kong",
        &config,
        &models,
        &[json!({"data":[{"id":"unknown"},{"id":"unknown"}],"has_more":true})],
    )?;
    assert_eq!(urls, ["https://example.com/proxy/v1/models"]);
    let model = &catalog["models"][1];
    assert_eq!(model["id"], "local");
    assert_eq!(model["modelID"], "anthropic/one");
    assert_eq!(model["name"], "openai");
    assert_eq!(model["cost"], json!([]));
    assert_eq!(model["limit"], json!({"context":4096,"output":3}));
    assert_eq!(model["capabilities"]["input"], json!(["text", "image"]));
    assert_eq!(model["capabilities"]["output"], json!(["text"]));
    assert_eq!(
        model["variants"],
        json!([{"id":"max","settings":{"reasoningEffort":"max"}}])
    );
    assert_eq!(
        catalog["providers"][0]["info"]["settings"]["baseURL"],
        "https://example.com/proxy/v1"
    );
    config["package"] = "chosen".into();
    let mut gateway = Gateway::opencode("kong", &config)?;
    gateway.refresh(
        Duration::ZERO,
        connection(),
        &Policies::default(),
        |request| {
            assert_eq!(request.authentication, Authentication::Bearer);
            Ok(page(&json!({"data":[]})))
        },
        |_| None,
    )?;
    assert!(Gateway::opencode("litellm", &config).is_err());
    assert!(Database::new(&[models[0].clone(), models[0].clone()]).is_err());
    Ok(())
}

#[test]
fn invalid_second_page_and_exhaustion_never_expose_a_partial_replacement() -> Result<(), Invalid> {
    for (kind, last) in [("portkey", 50), ("bifrost", 20)] {
        let mut gateway =
            Gateway::opencode(kind, &json!({"settings":{"baseURL":"https://example.com"}}))?;
        let policy = Policies::default();
        let status = gateway.refresh(
            Duration::ZERO,
            connection(),
            &policy,
            |_| Ok(page(&json!({"data":[{"id":"stable"}]}))),
            |_| None,
        )?;
        assert_eq!(status, Status::Ready);
        for round in 1..=3 {
            let mut n = 0;
            let status = gateway.refresh(REFRESH * round, connection(), &policy, |_| {
                n += 1;
                let mut reply = json!({"data":[{"id":format!("item-{n}")}],"total":80,"next_page_token":n.to_string()});
                if n == 2 && round == 1 {
                    reply["total"] = "invalid".into();
                    reply["next_page_token"] = "1".into();
                }
                if n == 2 && round == 3 { return Ok(failure(403)); }
                Ok(page(&reply))
            }, |_| None)?;
            assert_eq!(n, if round == 2 { last } else { 2 });
            let snapshot = gateway.catalog(Some(connection()), &policy)?;
            if round == 3 {
                assert_eq!(status, Status::Rejected);
                assert_eq!(snapshot["models"], json!([]));
            } else {
                assert_eq!(status, Status::Invalid);
                assert_eq!(snapshot["models"][0]["id"], "stable");
            }
        }
    }
    Ok(())
}
