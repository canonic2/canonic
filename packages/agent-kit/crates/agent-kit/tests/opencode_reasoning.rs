#![cfg(feature = "opencode")]
//! Exercise the same lowering table as the installed AI package.
use canonic_agent_kit::opencode::{
    definitions::Invalid,
    models::reasoning::{ChatReasoning, LEVELS, OPENCODE, Setting, resolve},
};
use serde_json::{Value, json};

#[test]
fn detail_text_stops_at_the_first_scalar_even_when_the_field_is_custom() {
    for key in ["", " ", "role", "content", "refusal", "tool_calls"] {
        assert!(ChatReasoning::with_field(key).is_err());
    }
    let mut display = ChatReasoning::with_field("extra").unwrap();
    let details = json!({"reasoning":"","reasoning_details":[
        {"type":"encrypted","text":"hidden"},
        {"type":"summary","summary":"x"},
        {"type":"reasoning.text","text":"y"},
        {"type":"reasoning.summary","summary":"z"}]});
    assert_eq!(display.push(&details).as_deref(), Some("xyz"));
    assert_eq!(
        display.push(&json!({"reasoning":"a"})).as_deref(),
        Some("a")
    );
    assert_eq!(
        display
            .push(&json!({"extra":"b","reasoning":"c"}))
            .as_deref(),
        Some("b")
    );
    assert_eq!(display.push(&details), None);
    assert_eq!(
        ChatReasoning::default().push(&details).as_deref(),
        Some("xyz")
    );
}

#[test]
fn bedrock_models_lower_effort_and_toggles_to_distinct_body_fields() {
    let cases: Vec<(String, Value, Value)> =
        serde_json::from_str(include_str!("support/opencode-bedrock.json")).unwrap();
    for (model, choice, expected) in cases {
        let setting = match choice {
            Value::Bool(true) => Setting::Enabled,
            Value::Bool(false) => Setting::Disabled,
            Value::String(level) => Setting::Effort(level),
            _ => panic!("unexpected setting"),
        };
        assert_eq!(
            setting.bedrock(&model, true),
            json!({"body":{"additionalModelRequestFields":expected}}),
            "{model}"
        );
    }
    let claude = "us.anthropic.claude";
    assert_eq!(
        Setting::Budget(4096).bedrock(claude, false),
        json!({"settings":{"thinking":{"type":"enabled","budgetTokens":4096}}})
    );
    assert_eq!(
        Setting::Effort("low".into()).bedrock(claude, false)["body"]["additionalModelRequestFields"],
        json!({"output_config":{"effort":"low"}})
    );
}

#[test]
fn protocol_options_match_the_shared_capability_table() -> Result<(), Invalid> {
    let cases: Vec<(String, String, Value, Value)> =
        serde_json::from_str(include_str!("support/opencode-reasoning.json")).unwrap();
    for (protocol, request, capabilities, expected) in cases {
        let result = resolve(&request, &capabilities, &OPENCODE)?
            .and_then(|setting| setting.native(&protocol));
        assert_eq!(result.unwrap_or_default(), expected, "{protocol} {request}");
    }
    Ok(())
}

#[test]
fn product_controls_the_budget_and_malformed_bounds_do_not_select_a_level() -> Result<(), Invalid> {
    let custom = [1, 2, 3, 4, 5, 6];
    for (key, expected) in LEVELS.iter().skip(1).zip(custom) {
        assert!(resolve(key, &json!({"budget":{}}), &custom)? == Some(Setting::Budget(expected)));
    }
    assert!(resolve("high", &json!({"budget":{"min":5,"max":4}}), &custom).is_err());
    assert!(resolve("high", &json!({"effort":false}), &custom).is_err());
    assert!(resolve("", &Value::Null, &custom).is_err());
    assert!(resolve("high", &Value::Null, &custom)? == Some(Setting::Effort("high".into())));
    Ok(())
}
