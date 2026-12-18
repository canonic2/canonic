use super::*;
use crate::{Catalog, Tool};
use serde_json::json;
use std::collections::BTreeMap;

fn catalog() -> Catalog {
    let schema = json!({"type":"object"});
    Catalog::new(vec![
        Tool::new("acme_read", "Read.", schema.clone()),
        Tool::new("acme_push", "Push.", schema.clone()).with_approval(ToolApproval::Ask),
        Tool::new("acme_remove", "Remove.", schema.clone()).with_approval(ToolApproval::Review),
        Tool::new("acme_setup", "Set up.", schema).with_approval(ToolApproval::Required),
    ])
    .unwrap()
}

#[test]
fn built_in_approvals_apply_until_configuration_overrides_them() {
    let catalog = catalog();
    assert!(!catalog.asks("acme_read"));
    assert!(catalog.asks("acme_push") && catalog.driver_asks("acme_push"));
    assert!(catalog.asks("acme_remove") && !catalog.driver_asks("acme_remove"));
    assert!(catalog.asks("acme_setup") && !catalog.driver_asks("acme_setup"));
    assert!(!catalog.asks("acme_unknown"));

    let configured = catalog
        .with_approvals([
            ("acme_read", Approval::Ask),
            ("acme_push", Approval::Allow),
            ("acme_remove", Approval::Allow),
            ("acme_setup", Approval::Ask),
        ])
        .unwrap();
    assert!(configured.driver_asks("acme_read"));
    assert!(!configured.asks("acme_push"));
    assert!(!configured.asks("acme_remove"));
    assert!(configured.asks("acme_setup"));
}

#[test]
fn configuration_cannot_name_unknown_tools_or_allow_required_ones() {
    assert_eq!(
        catalog().with_approvals([("acme_unknown", Approval::Ask)]),
        Err(ApprovalError::UnknownTool("acme_unknown".into()))
    );
    assert_eq!(
        catalog().with_approvals([("acme_setup", Approval::Allow)]),
        Err(ApprovalError::Required("acme_setup".into()))
    );
}

#[test]
fn settings_parse_from_configuration_files() {
    let settings: BTreeMap<String, Approval> =
        serde_json::from_value(json!({"acme_push":"ask","acme_remove":"allow"})).unwrap();
    assert_eq!(settings["acme_push"], Approval::Ask);
    assert_eq!(settings["acme_remove"], Approval::Allow);
    assert!(serde_json::from_value::<Approval>(json!("always")).is_err());
}

#[test]
fn questions_name_the_tool_and_bound_its_arguments() {
    let call = |arguments| ToolCall {
        name: "acme_push".into(),
        arguments,
        progress_token: None,
    };
    assert_eq!(message(&call(json!({}))), "Run acme_push?");
    let shown = message(&call(json!({"branch":"main"})));
    assert!(shown.starts_with("Run acme_push with these arguments?\n\n"));
    assert!(shown.contains("\"branch\": \"main\""));
    let long = message(&call(json!({"note":"é".repeat(5000)})));
    assert!(long.ends_with('…'));
    assert!(long.chars().count() < ARGUMENT_PREVIEW_CHARS + 100);
}
