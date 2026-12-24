use super::{DynamicTool, Value, base, json};
use canonic_agent_kit::dispatch::t3::tools::turn::{Caller, MESSAGE};

fn displayed(name: &str, output: &Value) -> Option<String> {
    let mut row = base();
    row["type"] = json!("dynamic_tool");
    row["toolName"] = json!(name);
    row["status"] = json!("completed");
    row["output"] = output.clone();
    DynamicTool::try_from(row).expect("item").sent_message()
}

#[test]
fn provider_envelopes_retain_only_the_first_successful_draft() {
    let data = json!({"sentMessage":"# Review\n\n> Draft","message":"private note"});
    let encoded = data.to_string();
    for envelope in [
        data.clone(),
        json!({"structuredContent":data}),
        json!({"content":[{"text":encoded}]}),
        json!([{"text":{"text":encoded}}]),
        json!({"output":format!("status\nCommand output:\n{encoded}")}),
        json!(encoded),
    ] {
        for name in [
            MESSAGE,
            "t3-code.send_to_user",
            "mcp__t3_code__send_to_user",
            "t3-code-direct:send_to_user",
            "t3-code · send_to_user completed",
            "execute",
            "t3-code-thread_2_send_to_user",
        ] {
            assert_eq!(
                displayed(name, &envelope).as_deref(),
                Some("# Review\n\n> Draft")
            );
        }
    }
    for name in ["other.send_to_user", "mcp__foreign__send_to_user", "shell"] {
        assert_eq!(displayed(name, &data), None);
    }
    for envelope in [
        json!({"is_error":true,"structuredContent":data}),
        json!({"content":{"error":"refused","sentMessage":"private"}}),
        json!([{"text":encoded},{"text":"{\"isError\":true}"}]),
        json!({"sentMessage":" "}),
        json!(vec![json!({"text":encoded}); 33]),
        json!([{"text":encoded},{"text":"x".repeat(16_384)}]),
        json!({"content":{"content":{"content":{"content":{"content":data}}}}}),
    ] {
        assert_eq!(displayed(MESSAGE, &envelope), None);
    }
}

#[test]
fn verified_callers_can_publish_a_complete_draft_within_the_utf16_budget() {
    let caller = Caller {
        thread: "one",
        provider: "local",
        owner: "local",
        active: true,
    };
    let longest = "界".repeat(4000);
    let data = caller.message(&json!({"message":longest}), "sent").unwrap();
    assert_eq!(
        displayed(MESSAGE, &json!([{"text":data.to_string()}])),
        Some(longest)
    );
    for input in [
        json!({"message":"🐕".repeat(2001)}),
        json!({"message":"ok","threadId":"foreign"}),
        json!({"message":""}),
    ] {
        assert!(caller.message(&input, "sent").is_err());
    }
    let inactive = Caller {
        active: false,
        ..caller
    };
    assert!(inactive.message(&json!({"message":"ok"}), "sent").is_err());
}
