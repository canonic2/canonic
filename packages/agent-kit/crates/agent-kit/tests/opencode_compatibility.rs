//! Direct request adaptation must preserve policy, identity and input ownership.
#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    decision::{Layout, Part},
    definitions::Invalid,
    models::{
        Resolved,
        compatibility::{Adapter, CacheFormat, MediaInput, Protocol, ToolUpdate, Wire},
    },
};
use serde_json::{Value, json};

fn adapter(provider: &Value, model: &Value, base: &Value) -> Result<Adapter, Invalid> {
    Adapter::resolve(
        &Resolved {
            provider,
            model,
            variant: None,
            request: Value::Null,
        },
        base,
    )
}

#[test]
fn native_model_update_detection_matches_overrides_versions_and_request_gates()
-> Result<(), Invalid> {
    let table: Vec<Value> =
        serde_json::from_str(include_str!("support/opencode-updates.json")).unwrap();
    let empty = json!({});
    for row in table {
        let protocol = match row["api"].as_str().unwrap() {
            "messages" => Protocol::Messages,
            "mantle" => Protocol::MantleMessages,
            "converse" => Protocol::Converse,
            "responses" => Protocol::OpenAiResponses,
            "open-responses" => Protocol::OpenResponses,
            "interactions" => Protocol::GoogleInteractions,
            _ => panic!("unknown protocol"),
        };
        let field = |name: &str| row.get(name).unwrap_or(&empty);
        let choice = adapter(&empty, &row, &empty)?;
        let plan = choice.options().updates(
            protocol,
            row["id"].as_str().unwrap(),
            field("capabilities"),
            field("native"),
            field("body"),
        )?;
        assert_eq!(
            json!([plan.system, plan.effort, plan.thinking_binding, plan.reset]),
            row["expect"],
            "{}",
            row["id"]
        );
    }
    let choice = adapter(&empty, &empty, &empty)?;
    for invalid in [
        json!({"systemUpdates":"no"}),
        json!({"reasoning":{"blockBinding":1}}),
        json!({"reasoning":{"updates":[]}}),
    ] {
        assert!(
            choice
                .options()
                .updates(Protocol::Messages, "custom", &invalid, &empty, &empty)
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn decision_inputs_match_the_installed_provider_envelopes() -> Result<(), Invalid> {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/opencode-decision-placement.json")).unwrap();
    for case in cases {
        let layout = match case["provider"].as_str().unwrap() {
            "typesafeAI" => Layout::Standard(MediaInput::Assets),
            "openrouter" => Layout::Standard(MediaInput::State),
            "openaiCompatible" => Layout::Standard(MediaInput::Root),
            "baseten" => Layout::Baseten,
            _ => panic!("unknown provider"),
        };
        let parts: Vec<_> = case["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                if let Some(text) = item["text"].as_str() {
                    Part::Text(text)
                } else if let Some(value) = item.get("json") {
                    Part::Json(value)
                } else {
                    Part::Media {
                        mime: item["mime"].as_str().unwrap(),
                        bytes: &[1, 2, 3],
                        filename: item["filename"].as_str(),
                    }
                }
            })
            .collect();
        assert_eq!(layout.fields(&parts)?, case["fields"]);
    }
    Ok(())
}

#[test]
fn media_settings_override_the_provider_and_refuse_ambiguous_or_unsupported_inputs()
-> Result<(), Invalid> {
    let empty = json!({});
    let base = adapter(&empty, &empty, &empty)?;
    assert_eq!(
        base.options().decision_layout(Layout::Baseten),
        Layout::Baseten
    );
    assert!(adapter(&empty, &empty, &json!({"mediaInput":"state.messages"})).is_err());
    let model = json!({"compatibility":{"mediaInput":"assets"}});
    let resolved = adapter(&empty, &model, &json!({"mediaInput":"state"}))?;
    let layout = resolved.options().decision_layout(Layout::Baseten);
    assert_eq!(layout, Layout::Standard(MediaInput::Assets));
    let binary = |mime| Part::Media {
        mime,
        bytes: &[1],
        filename: None,
    };
    let png = binary("Image/PNG");
    for value in [
        json!({"note":"alias <image-1>"}),
        json!(9_007_199_254_740_993_u64),
    ] {
        assert!(layout.fields(&[Part::Json(&value), png]).is_err());
    }
    assert!(layout.fields(&[png, Part::Text("<image-1>")]).is_err());
    assert_eq!(
        layout.fields(&[png])?["assets"]["<image-1>"]["format"],
        "png"
    );
    assert!(layout.fields(&[binary("image/png;base64")]).is_err());
    for target in [layout, Layout::Baseten, Layout::Standard(MediaInput::Root)] {
        assert!(target.fields(&[binary("application/pdf")]).is_err());
    }
    let large = vec![0; 7 * 1024 * 1024];
    let media = Part::Media {
        mime: "image/png",
        bytes: &large,
        filename: None,
    };
    assert!(layout.fields(&[media, media]).is_err());
    Ok(())
}

#[test]
fn tool_update_capabilities_are_explicit_and_replace_provider_defaults() -> Result<(), Invalid> {
    let provider = json!({"compatibility":{"supportsToolUpdates":["add","replace"]}});
    let empty = json!({});
    let resolved = adapter(&provider, &empty, &empty)?;
    assert_eq!(
        resolved.options().supports_tool_updates.as_deref(),
        Some([ToolUpdate::Add, ToolUpdate::Replace].as_slice())
    );
    let off = adapter(
        &provider,
        &json!({"compatibility":{"supportsToolUpdates":[]}}),
        &empty,
    )?;
    assert_eq!(off.options().supports_tool_updates, Some(vec![]));
    assert!(
        adapter(
            &provider,
            &empty,
            &json!({"supportsToolUpdates":["remove"]})
        )
        .is_ok()
    );
    assert!(adapter(&empty, &empty, &json!({"supportsToolUpdates":["rename"]})).is_err());
    Ok(())
}

#[test]
fn chat_history_requires_explicit_bridge_and_never_emits_implicit_text() -> Result<(), Invalid> {
    let policy = adapter(
        &json!({"compatibility":{"requireAssistantAfterTool":true,"streamUsage":false,"reasoningField":"reasoning"}}),
        &json!({"compatibility":{"reasoningField":"analysis_text","requireFinishReason":false}}),
        &json!({"mediaInput":"state","maxTokensField":"max_tokens","streamUsage":true}),
    )?;
    assert_eq!(policy.options().media_input, Some(MediaInput::State));
    assert_eq!(
        policy
            .options()
            .reasoning(&json!({"analysis_text":"first","reasoning_content":"other"})),
        Some("first")
    );
    policy.options().finish(None)?;
    let original = json!({"messages":[{"role":"assistant","content":"result","reasoning":"private"},
        {"role":"tool","content":"ok"},{"role":"user","content":"follow-up"}],
        "max_completion_tokens":64,"stream":true,"prompt_cache_key":"unsupported",
        "stream_options":{"include_usage":true,"vendor":1}});
    assert!(policy.prepare(Wire::Chat, &original, None).is_err());
    let body = policy.prepare(Wire::Chat, &original, Some("host supplied"))?;
    assert_eq!(body["messages"][0]["analysis_text"], "private");
    assert!(body["messages"][0].get("reasoning").is_none());
    assert_eq!(
        body["messages"][2],
        json!({"role":"assistant","content":"host supplied","analysis_text":""})
    );
    assert_eq!(body["messages"][3], original["messages"][2]);
    assert_eq!(body["max_tokens"], 64);
    assert!(body.get("max_completion_tokens").is_none());
    assert!(body.get("prompt_cache_key").is_none());
    assert_eq!(body["stream_options"], json!({"vendor":1}));
    assert_eq!(original["max_completion_tokens"], 64);
    assert_eq!(original["messages"].as_array().expect("original").len(), 3);
    Ok(())
}

#[test]
fn endpoint_defaults_and_conflicting_fields_are_visible() -> Result<(), Invalid> {
    let empty = json!({});
    let default = adapter(&empty, &empty, &empty)?;
    assert!(default.options().finish(None).is_err());
    let input = json!({"stream":true,"max_tokens":10,"prompt_cache_key":"session"});
    let chat = default.prepare(Wire::Chat, &input, None)?;
    assert_eq!(chat["stream_options"]["include_usage"], true);
    assert_eq!(chat["max_completion_tokens"], 10);
    assert!(chat.get("prompt_cache_key").is_none());
    assert_eq!(default.prepare(Wire::Responses, &input, None)?, input);
    assert_eq!(default.prepare(Wire::Automatic, &input, None)?, input);
    let conflict = json!({"max_tokens":1,"max_completion_tokens":2});
    assert!(default.prepare(Wire::Chat, &conflict, None).is_err());
    for name in ["role", "content", "tool_calls", "refusal", ""] {
        assert!(adapter(&empty, &empty, &json!({"reasoningField":name})).is_err());
    }
    Ok(())
}

#[test]
fn signed_thinking_and_explicit_cache_breakpoints_are_idempotent() -> Result<(), Invalid> {
    let provider = json!({"settings":{"cache":{"ttl":"5m"}}});
    let model = json!({"settings":{"cache":{"ttl":"1h"}}});
    let policy = adapter(&provider, &model, &json!({}))?;
    assert_eq!(policy.ttl(), Some("1h"));
    for ttl in ["5e3ms", "1.2h", "+5m", "0s", "1 minute"] {
        let invalid = json!({"settings":{"cache":{"ttl":ttl}}});
        assert!(adapter(&provider, &invalid, &json!({})).is_err());
    }
    let request = json!({"system":"instructions","tools":[{"name":"a"},{"name":"b"}],
        "messages":[{"role":"assistant","content":[{"type":"thinking","thinking":"unsigned"},
         {"type":"thinking","thinking":"signed","signature":"proof"},{"type":"text","text":"answer"}]},
         {"role":"user","content":"next"}]});
    let body = policy.prepare(Wire::Messages, &request, None)?;
    let marker = json!({"type":"ephemeral","ttl":"1h"});
    assert_eq!(body["system"][0]["cache_control"], marker);
    assert_eq!(body["messages"][1]["content"][0]["cache_control"], marker);
    assert_eq!(body["tools"][1]["cache_control"], marker);
    assert!(body["tools"][0].get("cache_control").is_none());
    assert_eq!(body["messages"][0]["content"][0]["thinking"], "signed");
    assert_eq!(policy.prepare(Wire::Messages, &body, None)?, body);
    assert!(
        adapter(&provider, &json!({}), &json!({}))?
            .prepare(Wire::Messages, &body, None)
            .is_err()
    );
    let relaxed = adapter(
        &provider,
        &json!({"compatibility":{"requireSignature":false,"cacheFormat":"alibaba"}}),
        &json!({}),
    )?;
    let bypass = relaxed.prepare(Wire::Messages, &request, None)?;
    assert_eq!(bypass["messages"][0]["content"][0]["signature"], "");
    assert_eq!(bypass["tools"], request["tools"]);
    assert_eq!(relaxed.options().cache_format, Some(CacheFormat::Alibaba));
    Ok(())
}

#[test]
fn cache_lifetime_uses_the_selected_wire_and_preserves_provider_extensions() -> Result<(), Invalid>
{
    let model = json!({"settings":{"cache":{"ttl":"24h"}}});
    let policy = adapter(
        &json!({}),
        &model,
        &json!({"supportsPromptCacheKey":true,"cacheFormat":"anthropic"}),
    )?;
    let chat = json!({"prompt_cache_key":"session","messages":[{"role":"system","content":"host"},{"role":"user","content":"hello"}]});
    let prepared = policy.prepare(Wire::Chat, &chat, None)?;
    assert_eq!(prepared["prompt_cache_key"], "session");
    assert_eq!(prepared["prompt_cache_retention"], "24h");
    for item in prepared["messages"].as_array().expect("marked messages") {
        assert_eq!(
            item["content"][0]["cache_control"],
            json!({"type":"ephemeral"})
        );
    }
    let short = adapter(
        &json!({}),
        &json!({"settings":{"cache":{"ttl":"30m"}}}),
        &json!({}),
    )?;
    let responses = short.prepare(
        Wire::Responses,
        &json!({"prompt_cache_options":{"other":true}}),
        None,
    )?;
    assert_eq!(
        responses["prompt_cache_options"],
        json!({"other":true,"ttl":"30m"})
    );
    assert!(policy.prepare(Wire::Responses, &responses, None).is_err());
    let bedrock = json!({"system":[{"text":"host"}],"toolConfig":{"tools":[{"toolSpec":{"name":"lookup"}}]},
        "messages":[{"role":"user","content":[{"text":"hello"}]}]});
    let marked = short.prepare(Wire::Converse, &bedrock, None)?;
    let point = json!({"cachePoint":{"type":"default","ttl":"30m"}});
    assert_eq!(marked["system"][1], point);
    assert_eq!(marked["messages"][0]["content"][1], point);
    assert_eq!(marked["toolConfig"]["tools"][1], point);
    assert_eq!(short.prepare(Wire::Converse, &marked, None)?, marked);
    Ok(())
}
