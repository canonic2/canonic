use super::oauth;
use canonic_agent_kit::opencode::{
    api::session::failure::Provider,
    attachments::command::{Draft, Mention, PathAttachment},
};
use serde_json::{Value, json};

fn cases() -> Vec<Value> {
    let mut reasons = [
        "RateLimit",
        "QuotaExceeded",
        "ContextOverflow",
        "PayloadTooLarge",
        "MediaLimit",
        "InvalidReasoning",
        "InvalidRequest",
        "Authentication",
        "ContentFilter",
        "InvalidOutput",
        "Timeout",
    ]
    .map(|tag| json!({"_tag":tag}))
    .to_vec();
    reasons.extend(
        ["internal", "unknown", "incomplete-stream"]
            .map(|problem| json!({"_tag":"Provider","problem":problem})),
    );
    reasons.extend(
        [
            "length",
            "content-filter",
            "error",
            "stop",
            "tool-calls",
            "unknown",
        ]
        .map(|value| json!({"_tag":"Incomplete","finish":{"reason":value}})),
    );
    reasons.extend([
        json!({"_tag":"Timeout","scope":"poll"}),
        json!({"_tag":"Network","operation":"read","transport":"http","code":"ENOTFOUND"}),
        json!({"_tag":"Unsupported","operation":"compact"}),
        json!({"_tag":"ProviderConfiguration","provider":"fixture"}),
        json!({"_tag":"JobIncomplete","jobId":"demo","state":"expired"}),
        json!({"_tag":"Authentication","http":{"url":"https://provider.invalid","status":403,"headers":{}},
            "body":json!({"metadata":{"reason":"lapsed","workspace":"wrk_demo"}}).to_string()}),
        json!({"_tag":"RateLimit","retryAfterMs":50,"body":"subscription_sharing_usage_limit_exceeded"}),
        json!({"_tag":"Provider","problem":"unknown","body":"subscription_sharing_workplace_individual_usage_limit_exceeded"}),
    ]);
    for name in [
        "BudgetLimitError",
        "FreeUsageLimitError",
        "GoUsageLimitError",
        "FreeLimitGoActiveError",
    ] {
        reasons.push(json!({"_tag":"QuotaExceeded","body":name}));
    }
    reasons.push(json!({"_tag":"QuotaExceeded","body":json!({"name":"BudgetLimitError","metadata":{"coverage":"models"}}).to_string()}));
    reasons
        .into_iter()
        .map(|mut reason| {
            reason["message"] = json!("private");
            let report = Provider::resolve(&reason).expect("known SDK reason");
            let wire = report
                .diagnostic
                .render("", report.diagnostic.body.as_deref());
            json!({"reason":reason,"trace":report.trace,"wire":wire})
        })
        .collect()
}

#[test]
#[ignore = "requires installed session error and prompt schemas under offline confinement"]
fn isolated_provider_failures_and_command_file_mentions() {
    let command = Draft {
        body: json!({"name":"review","text":"🦀 @a @a"}),
        paths: vec![PathAttachment {
            path: "a #1.txt".into(),
            name: "a".into(),
            mime: String::new(),
            mentions: [3, 6]
                .map(|start| Mention {
                    start,
                    end: start + 2,
                    text: "@a".into(),
                })
                .into(),
        }],
    }
    .command("/demo")
    .unwrap();
    let input = json!({"cases":cases(),"command":command,"channel":channel()});
    oauth::exercise_input(
        "AGENT_KIT_LIVE_DIAGNOSTICS",
        serde_json::to_vec(&input).unwrap(),
    );
}

fn channel() -> Value {
    use canonic_agent_kit::opencode::responses::{Channel, Mode};
    let initial = json!({"type":"response.create","model":"review","input":[{"role":"user","content":"one"}]});
    let done = json!({"type":"response.completed","response":{"id":"saved"}});
    let mut next = initial.clone();
    next["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"user","content":"two"}));
    let mut channel = Channel::default();
    channel
        .prepare("scope", initial.clone(), true)
        .unwrap()
        .observe(&done, false)
        .unwrap();
    let attempt = channel.prepare("scope", next.clone(), true).unwrap();
    assert_eq!(attempt.mode(), Mode::Append);
    json!({"initial":initial,"event":done,"next":next,"wire":attempt.frame()})
}
