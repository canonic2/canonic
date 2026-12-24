#![cfg(feature = "relay")]
use canonic_agent_kit::claude::models::{Catalog, Query, Selection};
use serde_json::{Value, json};

fn row(name: &str, wire: &str) -> Value {
    json!({"value":name,"resolvedModel":wire,"displayName":name,"description":"private catalog",
        "supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"],
        "supportsAdaptiveThinking":true})
}

#[test]
fn an_exact_wire_model_and_effort_survive_discovery_and_launch() {
    let opus = "claude-opus-4-7";
    let sonnet = "claude-sonnet-4-6";
    let query = Query::new("read").unwrap();
    assert_eq!(query.frame()["request"]["subtype"], "list_models");
    let reply = json!({"type":"control_response","response":{"request_id":"read",
        "subtype":"success","response":{"models":[row("opus",opus),row("sonnet",sonnet)]}}});
    assert!(Query::new("other").unwrap().finish(&reply).is_err());
    let catalog = query.finish(&reply).unwrap();
    assert_eq!(catalog.models()[0].supports_adaptive_thinking, Some(true));
    assert_eq!(catalog.models()[0].supports_fast_mode, None);
    for (model, effort) in [(opus, "xhigh"), (sonnet, "max"), ("sonnet", "high")] {
        let choice = catalog.select(model, Some(effort)).unwrap();
        assert_eq!(choice.arguments(), ["--model", model, "--effort", effort]);
    }
    assert_eq!(
        catalog.select("opus", None).unwrap().arguments(),
        ["--model", "opus"]
    );
}

#[test]
fn ambiguous_aliases_unsupported_and_malformed_values_never_pick_another_level() {
    let a = row("first", "wire");
    let mut b = row("second", "wire");
    b["supportsEffort"] = json!(false);
    let catalog = Catalog::read(&json!([a, b])).unwrap();
    assert!(catalog.select("wire", Some("low")).is_err());
    assert!(catalog.select("second", Some("low")).is_err());
    assert!(catalog.select("first", Some("other")).is_err());
    let exact = Catalog::read(&json!([a, b, row("wire", "other")])).unwrap();
    assert!(exact.select("wire", Some("xhigh")).is_ok());
    assert!(Catalog::read(&json!([a, a])).is_err());
    assert!(Selection::explicit("acme", Some("--resume")).is_err());
    assert!(Selection::explicit("custom[1m]", Some("future")).is_ok());
}

#[cfg(feature = "sessions")]
#[test]
fn applying_a_selection_preserves_host_options_and_refuses_overrides_atomically() {
    use canonic_agent_kit::sessions::{ClaudeOptions, SystemPrompt};
    let mut options = ClaudeOptions {
        arguments: vec!["--effort=low".into()],
        system_prompt: SystemPrompt::Append("host text".into()),
        ..ClaudeOptions::default()
    };
    let selection = Selection::explicit("acme", Some("max")).unwrap();
    assert!(selection.apply(&mut options).is_err());
    assert!(options.model.is_none());
    options.arguments = vec!["--verbose".into()];
    selection.apply(&mut options).unwrap();
    assert_eq!(options.model.as_deref(), Some("acme"));
    assert_eq!(options.arguments, ["--verbose", "--effort", "max"]);
    assert!(selection.apply(&mut options).is_err());
    assert!(matches!(options.system_prompt,SystemPrompt::Append(s) if s=="host text"));
}
