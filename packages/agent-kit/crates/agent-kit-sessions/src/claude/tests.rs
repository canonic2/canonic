use super::*;
use crate::Conversation;
#[cfg(unix)]
use crate::{InputMode, Limits};

#[test]
fn native_messages_separate_client_instructions_from_conversation_data() {
    let chat = Conversation::new().unwrap();
    let mut request = serde_json::json!({"model":"claude-acme", "max_tokens":17, "messages":[{"role":"user","content":"  hello\n"}]});
    let prepare = |value: &Value| {
        ClaudeRequest::from_messages(&chat, &serde_json::to_vec(value).unwrap()).unwrap()
    };
    let plain = prepare(&request);
    assert!(matches!(plain.options.system_prompt, SystemPrompt::None));
    assert_eq!(plain.input, b"  hello\n");
    request["system"] =
        serde_json::json!([{"type":"text","text":"one"},{"type":"text","text":"two"}]);
    request["tools"] = serde_json::json!([{"name":"read","input_schema":{"type":"object"}}]);
    let native = prepare(&request);
    assert!(
        matches!(native.options.system_prompt, SystemPrompt::Replace(ref s) if s == "one\n\ntwo")
    );
    assert!(native.decoder.has_tools());
    let body: Value = serde_json::from_slice(&native.input).unwrap();
    assert!(body.get("system").is_none());
    assert_eq!(body["tools"], request["tools"]);
    let bytes = serde_json::to_vec(&request).unwrap();
    let preset = ClaudeRequest::json_conversation(&chat, &bytes).unwrap();
    assert_eq!(preset.input, bytes);
    assert!(
        matches!(preset.options.system_prompt, SystemPrompt::Replace(ref text) if text.contains("StructuredOutput"))
    );
}

#[cfg(unix)]
fn fixture(script: &str) -> (tempfile::TempDir, ClaudeCode, tokio::runtime::Runtime) {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    let exe = root.path().join("acme");
    fs::write(&exe, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    let cli = ClaudeCode::from_environment(Connection::Bedrock, &exe, |_| None).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    (root, cli, rt)
}

#[cfg(unix)]
#[test]
fn editable_launch_and_raw_records_survive_a_selected_reuse() {
    let (_root, cli, rt) = fixture(
        r#"
[ "$ACME" = "custom" ]
[ -z "${CLAUDE_CODE_MAX_RETRIES+x}" ]
[ "$CLAUDE_CODE_MAX_OUTPUT_TOKENS" = 17 ]
case "$*" in *--restricted*|*--no-session-persistence*|*acme-instruction*) exit 1 ;; esac
case "$*" in *--extra*"--tools Read,Write"*"--input-format stream-json"*"--max-turns 4"*) ;; *) exit 2 ;; esac
while [ "$1" != "--append-system-prompt-file" ]; do shift; done
file="$2"
IFS= read -r instruction < "$file"
[ "$instruction" = "acme-instruction" ]
read -r first
[ "$first" = '{"type":"user","message":{"role":"user","content":"first"},"parent_tool_use_id":null}' ]
echo '{"type":"control_request","parent_tool_use_id":"child","private":42}'
read -r answer
[ "$answer" = "answer" ]
echo '{"type":"result","subtype":"success","is_error":false,"result":"one"}'
read -r second
[ "$second" = '{"type":"user","message":{"role":"user","content":"second"},"parent_tool_use_id":null}' ]
[ ! -e "$file" ]
echo '{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"two"}}}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"two"}'
"#,
    );
    rt.block_on(async {
        let options = ClaudeOptions {
            arguments: vec!["--extra".into()],
            tools: Some(vec!["Read".into(), "Write".into()]),
            system_prompt: SystemPrompt::Append("acme-instruction\n".into()),
            environment: vec![("ACME".into(), Some("custom".into())), ("CLAUDE_CODE_MAX_RETRIES".into(), None)],
            max_turns: Some(4),
            max_output_tokens: Some(17),
            stream_input: true,
            ..ClaudeOptions::default()
        };
        let process = cli.launch(&options).await.unwrap();
        let frame = |text: &str| format!(
            r#"{{"type":"user","message":{{"role":"user","content":"{text}"}},"parent_tool_use_id":null}}
"#
        ).into_bytes();
        let mut first = process.exchange(frame("first"), InputMode::Interactive, Limits::default()).unwrap();
        let record = first.next_record().await.unwrap();
        assert_eq!(record["private"], 42);
        assert!(ClaudeDecoder::default().decode(&record).unwrap().is_none());
        first.send(b"answer\n").await.unwrap();
        let mut turn = Turn::new(first, ClaudeDecoder::default());
        assert!(matches!(turn.next_event().await.unwrap(), Event::Done{block:Some(v), ..} if v["text"]=="one"));
        let mut process = turn.into_process().unwrap();
        assert!(process.is_running());
        let next = process.exchange(frame("second"), InputMode::Once, Limits::default()).unwrap();
        let mut turn = Turn::new(next, ClaudeDecoder::default());
        assert!(matches!(turn.next_event().await.unwrap(), Event::Text(text) if text == "two"));
        assert!(matches!(turn.next_event().await.unwrap(), Event::Done { block: None, .. }));
        assert!(turn.into_process().is_none());
    });
}

#[cfg(unix)]
#[test]
fn native_start_uses_private_system_file_and_checks_successful_exit() {
    let (_root, cli, rt) = fixture(
        r#"
case "$*" in *--restricted*--no-session-persistence*) ;; *) exit 1 ;; esac
case "$*" in *acme-instruction*) exit 2 ;; esac
while [ "$1" != "--system-prompt-file" ]; do shift; done
read -r system < "$2"
[ "$system" = "acme-instruction" ]
read -r input
[ "$input" = "hello" ]
echo '{"type":"result","subtype":"success","is_error":false,"result":"ok"}'
"#,
    );
    rt.block_on(async {
        let chat = Conversation::new().unwrap();
        let request = br#"{"model":"anthropic.claude-acme","max_tokens":8,"system":"acme-instruction\n","messages":[{"role":"user","content":"hello\n"}]}"#;
        let mut turn = cli.start(&chat, request).await.unwrap();
        assert!(matches!(turn.next_event().await.unwrap(), Event::Done{block:Some(v), ..} if v["text"]=="ok"));
        assert!(turn.next_event().await.is_err());
    });
}

#[cfg(unix)]
#[test]
fn an_isolated_conversation_keeps_one_process_without_tools_or_ambient_context() {
    let (_root, cli, rt) = fixture(
        r#"
case "$*" in *--safe-mode*--restricted*--strict-mcp-config*"--model sonnet"*"--tools "*--no-session-persistence*"--input-format stream-json"*) ;; *) exit 1 ;; esac
case "$*" in *--max-turns*|*acme-instruction*) exit 2 ;; esac
[ "$(ls -A | wc -l)" -eq 1 ]
tools=unset
for argument in "$@"; do
  if [ "${previous:-}" = "--tools" ]; then tools="$argument"; fi
  if [ "${previous:-}" = "--system-prompt-file" ]; then system="$(cat "$argument")"; fi
  previous="$argument"
done
[ -z "$tools" ]
[ "$system" = "acme-instruction" ]
read -r first
case "$first" in *'"content":"one\ntwo"'*) ;; *) exit 3 ;; esac
echo '{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"fi"}}}'
echo '{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"rst"}}}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"first"}'
read -r second
echo '{"type":"result","subtype":"success","is_error":false,"result":"second"}'
read -r third
echo '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"private"}'
"#,
    );
    rt.block_on(async {
        let wait = Duration::from_secs(30);
        let mut chat = cli
            .open_isolated("acme-instruction", Some("sonnet"))
            .await
            .unwrap();
        assert_eq!(chat.ask("one\ntwo", wait).await.unwrap(), "first");
        assert_eq!(chat.ask("again", wait).await.unwrap(), "second");
        assert!(matches!(chat.ask("fail", wait).await, Err(Error::Response)));
        assert!(matches!(chat.ask("late", wait).await, Err(Error::Process)));

        let mut expired = cli
            .open_isolated("acme-instruction", Some("sonnet"))
            .await
            .unwrap();
        assert!(matches!(
            expired.ask("never sent", Duration::ZERO).await,
            Err(Error::Timeout)
        ));
    });
}

#[cfg(unix)]
#[test]
fn an_isolated_conversation_refuses_a_model_that_could_be_an_option() {
    let (_root, cli, rt) = fixture("exit 1");
    for model in ["", "--tools", "sonnet --tools", "Sonnet"] {
        assert!(matches!(
            rt.block_on(cli.open_isolated("", Some(model))),
            Err(Error::Configuration)
        ));
    }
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
