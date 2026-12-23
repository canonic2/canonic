use super::*;
use serde_json::json;

#[test]
fn only_client_tools_and_validated_results_leave_the_turn() {
    let tools=Tools::parse(&json!({"tools":[{"name":"read"},{"name":"write"}],"tool_choice":{"type":"tool","name":"read"}})).unwrap();
    let mut record = json!({"type":"result","subtype":"success","is_error":false,"session_id":"local","usage":{"input_tokens":4,"private":"value"},"structured_output":{"kind":"tool","name":"read","arguments":"{\"file\":\"a\"}"}});
    let Event::Done {
        block: Some(block),
        usage,
    } = tools.result(&record, false).unwrap()
    else {
        panic!()
    };
    assert_eq!(
        block,
        json!({"type":"tool_use","name":"read","input":{"file":"a"}})
    );
    assert_eq!(usage["input_tokens"], 4);
    assert!(usage.get("private").is_none());
    record["structured_output"]["name"] = "write".into();
    assert!(tools.result(&record, false).is_err());
    record["structured_output"]["name"] = "read".into();
    record["structured_output"]["arguments"] = "[]".into();
    assert!(tools.result(&record, false).is_err());
    record["structured_output"] = json!({"kind":"text","text":"answer"});
    assert!(tools.result(&record, false).is_err());
    record["is_error"] = true.into();
    assert!(
        Tools::parse(&json!({}))
            .unwrap()
            .result(&record, false)
            .is_err()
    );
}

#[test]
fn cloud_modes_use_only_the_selected_environment() {
    for (connection, flag) in [
        (Connection::Bedrock, "CLAUDE_CODE_USE_BEDROCK"),
        (Connection::Vertex, "CLAUDE_CODE_USE_VERTEX"),
        (Connection::Foundry, "CLAUDE_CODE_USE_FOUNDRY"),
    ] {
        assert!(connection.endpoint().is_none());
        assert!(!connection.accepts_key("sk-ant-api-fake-key-for-connection-checks"));
        let profile =
            ClaudeCode::from_environment(connection, Path::new("acme"), |_| Some("acme".into()))
                .unwrap();
        {
            let cmd = profile.command(Path::new(".")).unwrap();
            let names: Vec<_> = cmd
                .as_std()
                .get_envs()
                .map(|(k, _)| k.to_str().unwrap())
                .collect();
            assert!(names.contains(&flag));
            assert_eq!(
                names
                    .iter()
                    .filter(|k| k.starts_with("CLAUDE_CODE_USE_"))
                    .count(),
                1
            );
            assert!(!names.contains(&"ANTHROPIC_API_KEY"));
            assert!(!names.contains(&"HTTPS_PROXY"));
            assert_eq!(
                names.contains(&"AWS_SECRET_ACCESS_KEY"),
                connection == Connection::Bedrock
            );
            assert_eq!(
                names.contains(&"GOOGLE_APPLICATION_CREDENTIALS"),
                connection == Connection::Vertex
            );
            assert_eq!(
                names.contains(&"ANTHROPIC_FOUNDRY_API_KEY"),
                connection == Connection::Foundry
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn initialization_selects_resolved_ids_without_a_turn() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("acme");
    fs::write(&exe,r#"#!/bin/sh
set -eu
read -r first
case "$first" in *control_request*initialize*) ;; *) exit 1 ;; esac
echo '{"type":"control_response","response":{"request_id":"other","subtype":"error"}}'
echo '{"type":"control_response","response":{"request_id":"models","subtype":"success","response":{"models":[{"resolvedModel":"claude-acme","value":"alias"},{"value":"claude-other"}]}}}'
"#).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    let cli = ClaudeCode::new(Connection::Claude, &exe).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    assert_eq!(
        rt.block_on(cli.model_ids()).unwrap(),
        ["claude-acme", "claude-other"]
    );
}
