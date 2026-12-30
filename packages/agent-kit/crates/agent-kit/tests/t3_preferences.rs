//! User preferences survive driver notifications and unrelated settings edits.
#![cfg(feature = "relay")]

use canonic_agent_kit::{
    dispatch::t3::preferences::{
        Notice, Source, TextGeneration, notice, usage_access, usage_limits,
    },
    usage::quota::access::{Access, Monitor},
};
use serde_json::{Value, json};

#[test]
fn a_running_provider_republishes_consent_without_a_probe_or_stale_warning() {
    let mut instance = json!({"driver":"antigravity"});
    let mut monitor = Monitor::default();
    let access = usage_access(&instance).unwrap();
    assert_eq!(access, Access::Unanswered);
    let unanswered = usage_limits(access, || panic!("unapproved probe"));
    assert_eq!(
        notice(&unanswered, false).unwrap(),
        Some(Notice::RequestAccess)
    );

    instance["usageAccess"] = json!("allowed");
    assert!(monitor.set_access(usage_access(&instance).unwrap()));
    let failure = usage_limits(monitor.access(), || {
        json!({
            "windows":[], "unavailable":{"reason":"probeFailed","message":"private"},
            "needsUsageAccess":true, "usageAccessDenied":true
        })
    });
    assert_eq!(notice(&failure, false).unwrap(), Some(Notice::ProbeFailed));

    instance["usageAccess"] = json!("denied");
    assert!(monitor.set_access(usage_access(&instance).unwrap()));
    let mut denied = usage_limits(monitor.access(), || panic!("revoked probe"));
    assert_eq!(denied, json!({"usageAccessDenied":true,"windows":[]}));
    denied["needsUsageAccess"] = json!(true);
    assert_eq!(notice(&denied, false).unwrap(), None);
    assert!(!monitor.set_access(usage_access(&instance).unwrap()));
    for unknown in [Value::Null, json!(false), json!("private")] {
        instance["usageAccess"] = unknown;
        assert!(usage_access(&instance).is_err());
    }
}

#[test]
fn older_snapshots_distinguish_unreported_windows_from_external_usage_links() {
    assert_eq!(notice(&Value::Null, false).unwrap(), None);
    assert_eq!(
        notice(&json!({"windows":[]}), false).unwrap(),
        Some(Notice::NoWindows)
    );
    assert_eq!(notice(&json!({"windows":[{}]}), false).unwrap(), None);
    let mut limits = json!({"unavailable":{"reason":"unsupported"},"windows":[]});
    assert_eq!(notice(&limits, true).unwrap(), None);
    limits["unavailable"]["message"] = json!("private");
    assert_eq!(notice(&limits, false).unwrap(), Some(Notice::Unsupported));
    limits["externalUsage"] = json!({"url":"https://example.com"});
    assert_eq!(notice(&limits, false).unwrap(), None);
    assert_eq!(notice(&limits, true).unwrap(), Some(Notice::Unsupported));
    limits["usageAccessDenied"] = json!("false");
    assert!(notice(&limits, false).is_err());
}

fn settings() -> Value {
    json!({
        "providerInstances":{"first":{"driver":"codex","enabled":true},
                             "second":{"driver":"claudeAgent","enabled":true}},
        "textGenerators":{"titles":{"kind":"openaiCompatible","enabled":true}},
        "textGenerationModelSelection":{"instanceId":"titles","model":"short"}
    })
}

#[test]
fn only_a_writable_transition_for_the_saved_agent_resets_the_selection() {
    let mut settings = settings();
    settings["textGenerationModelSelection"]["instanceId"] = json!("second");
    let saved = TextGeneration::read(&settings).unwrap().unwrap();
    assert_eq!(saved.source(), Source::Agent);
    assert!(!saved.reset_on_disable("first", true, true));
    assert!(!saved.reset_on_disable("second", false, true));
    assert!(!saved.reset_on_disable("second", true, false));
    assert!(saved.reset_on_disable("second", true, true));
    settings["textGenerationModelSelection"]["model"] = json!(" ");
    assert!(TextGeneration::read(&settings).is_err());
    assert!(TextGeneration::read(&json!({})).unwrap().is_none());
}

#[cfg(feature = "sessions")]
#[test]
fn disabling_the_first_agent_preserves_the_explicit_api_route_through_dispatch() {
    use canonic_agent_kit::sessions::inference::{
        Format,
        generation::{Choice, Requirement, Runner, run},
    };
    let mut settings = settings();
    let saved = TextGeneration::read(&settings).unwrap().unwrap();
    assert!(!saved.reset_on_disable("first", true, true));
    settings["providerInstances"]["first"]["enabled"] = json!(false);
    let reloaded: Value = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
    let saved = TextGeneration::read(&reloaded).unwrap().unwrap();
    assert_eq!(saved.instance(), "titles");
    assert_eq!(saved.model(), "short");
    let options = json!({"temperature":0.2});
    let api = Choice {
        instance: "titles",
        model: "short",
        options: Some(&options),
        runner: Runner::Api(Format::ChatCompletions),
    };
    let fallback = Choice {
        instance: "second",
        runner: Runner::Agent,
        options: None,
        ..api
    };
    let other = Choice {
        model: "long",
        ..api
    };
    let routes = [fallback, other, api];
    assert!(saved.choice(&[api, api]).is_err());
    assert!(saved.choice(&[fallback, other]).unwrap().is_none());
    let selected = saved.choice(&routes).unwrap().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let (_, request) = runtime
        .block_on(run(
            &[selected, fallback],
            Requirement::Text,
            None,
            async |choice| Ok(Some(choice.instance)),
            async |choice, instance| {
                assert_eq!(instance, "titles");
                choice.request(None, "Acme title", 128)
            },
        ))
        .unwrap();
    assert_eq!(request.model(), "short");
    assert_eq!(request.body()["temperature"], json!(0.2));
    assert_eq!(
        request.body()["messages"],
        json!([{"role":"user","content":"Acme title"}])
    );
    settings["textGenerators"]["titles"]["enabled"] = json!(false);
    let disabled = TextGeneration::read(&settings).unwrap().unwrap();
    assert!(!disabled.reset_on_disable("first", true, true));
    assert!(disabled.choice(&routes).unwrap().is_none());
}
