//! Synthetic records only. No installed agent or profile is consulted.
#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::{
    Binding, Draft, Role, Thread,
    history::{Error, Format, Limits, Transcript, read},
};
use serde_json::{Value, json};
use std::{io::BufReader, path::Path};

fn lines(records: &[Value]) -> Vec<u8> {
    records
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\r\n")
        .into_bytes()
}

fn parse(format: Format, records: &[Value]) -> Transcript {
    let bytes = lines(records);
    read(
        format,
        BufReader::with_capacity(3, bytes.as_slice()),
        None,
        Limits::default(),
    )
    .expect("bounded native import")
}

fn texts(transcript: &Transcript) -> Vec<&str> {
    transcript
        .messages
        .iter()
        .map(|m| m.text.as_str())
        .collect()
}

#[test]
fn claude_keeps_typed_and_queued_prompts_without_importing_hook_or_tool_data() {
    let records = [
        json!({"type":"user","sessionId":"session-a","cwd":"/acme/with space ",
            "message":{"content":[{"type":"text","text":"<ide_selection>private selection</ide_selection>\nExplain the build"},
                {"type":"image","source":{"data":"private"}}]}}),
        json!({"type":"user","isMeta":true,"message":{"content":"injected"}}),
        json!({"type":"user","isMeta":"true","message":{"content":"malformed flag"}}),
        json!({"type":"assistant","isSidechain":true,"sessionId":"other","message":{"content":"child"}}),
        json!({"type":"user","isCompactSummary":true,"message":{"content":"summary"}}),
        json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","prompt":"Also lint"}}),
        json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","isMeta":true,"prompt":"private"}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","text":"tool output"}]}}),
        json!({"type":"assistant","timestamp":"2026-01-01T12:31:15Z","message":{"model":"model-a","content":[
            {"type":"thinking","text":"hidden"},{"type":"tool_use","input":{"text":"hidden"}},
            {"type":"text","text":"Done"},{"type":"text","text":"Ready"}]}}),
    ];
    let transcript = parse(Format::ClaudeCode, &records);
    assert_eq!(transcript.session, "session-a");
    assert_eq!(
        transcript.cwd.as_deref(),
        Some(Path::new("/acme/with space "))
    );
    assert_eq!(transcript.title.as_deref(), Some("Explain the build"));
    assert_eq!(transcript.model.as_deref(), Some("model-a"));
    assert_eq!(
        texts(&transcript),
        [
            "<ide_selection>private selection</ide_selection>\nExplain the build",
            "Also lint",
            "Done\nReady"
        ]
    );
    assert_eq!(transcript.messages[2].role, Role::Assistant);
    assert_eq!(
        transcript.messages[2].timestamp.as_deref(),
        Some("2026-01-01T12:31:15Z")
    );
    assert_eq!(transcript.omitted, 0);
}

#[test]
fn claude_renames_override_automatic_titles_and_shell_output_is_not_an_answer() {
    let mut records = vec![
        json!({"type":"user","sessionId":"a","message":{"content":"<command-name>/review</command-name><command-args>one file</command-args>"}}),
        json!({"type":"user","message":{"content":"<local-command-stdout>secret</local-command-stdout>"}}),
        json!({"type":"user","message":{"content":"<bash-input>pwd</bash-input>"}}),
        json!({"type":"user","message":{"content":"<bash-stdout>output</bash-stdout>"}}),
        json!({"type":"user","message":{"content":"<task-notification>not a prompt</task-notification>"}}),
        json!({"type":"user","message":{"content":"[Request interrupted by user]"}}),
        json!({"type":"custom-title","customTitle":"Chosen"}),
        json!({"type":"ai-title","aiTitle":"Generated"}),
    ];
    let chosen = parse(Format::ClaudeCode, &records);
    assert_eq!(chosen.title.as_deref(), Some("Chosen"));
    assert_eq!(texts(&chosen), ["/review one file", "!pwd"]);
    records.push(json!({"type":"custom-title","customTitle":""}));
    assert_eq!(
        parse(Format::ClaudeCode, &records).title.as_deref(),
        Some("Generated")
    );
    records.push(
        json!({"type":"assistant","message":{"model":"<synthetic>","content":"local error"}}),
    );
    assert!(matches!(
        read(
            Format::ClaudeCode,
            lines(&records).as_slice(),
            None,
            Limits::default()
        ),
        Err(Error::Empty)
    ));
}

#[test]
fn claude_import_reuses_the_last_real_message_and_offers_compaction_after_cache_expiry() {
    use canonic_agent_kit::dispatch::{
        history::Context,
        queue::{
            Schedule,
            compact::{Policy, Usage},
        },
    };
    let input = json!({"type":"user","sessionId":"large","message":{"content":"start"}});
    let reply = json!({"type":"assistant","message":{"content":"result","usage":{
    "input_tokens":300_000,"output_tokens":400,"iterations":[
        {"type":"message","input_tokens":180_000,"cache_read_input_tokens":30_000,
            "cache_creation_input_tokens":300,"output_tokens":20},
        {"type":"advisor","input_tokens":100}
    ]}}});
    let transcript = parse(
        Format::ClaudeCode,
        &[
            input,
            reply,
            json!({"type":"assistant","message":{"content":"error","usage":{"input_tokens":0,"output_tokens":0}}}),
            json!({"type":"assistant","message":{"model":"<synthetic>","usage":{"input_tokens":4}}}),
            json!({"type":"assistant","isSidechain":true,"message":{"usage":{"input_tokens":5}}}),
            json!({"type":"assistant","message":{"usage":{"input_tokens":u64::MAX,"output_tokens":1}}}),
            json!({"type":"assistant","isApiErrorMessage":true,"message":{"usage":{"input_tokens":3}}}),
        ],
    );
    assert_eq!(transcript.context, Some(Context::Reply(210_320)));
    let active = Usage {
        tokens: 3,
        warm_until_ms: None,
    };
    let retained = transcript
        .imported_usage(Some(active), true, Some(20))
        .unwrap();
    assert_eq!(retained.tokens, 3);
    assert!(retained.warm_until_ms.is_none());
    let imported = transcript.imported_usage(Some(active), false, Some(20));
    let thread = Thread::<()>::import(transcript.into_records()).unwrap();
    let mut queue = Schedule::default();
    assert!(
        queue
            .compact_on_return(&thread, Policy::t3(), imported, 19)
            .unwrap()
            .is_none()
    );
    assert!(
        queue
            .compact_on_return(&thread, Policy::t3(), imported, 20)
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_terminal_boundary_replaces_earlier_usage_even_when_the_summary_is_hidden() {
    use canonic_agent_kit::dispatch::{history::Context, queue::compact::Usage};
    let mut records = vec![
        json!({"type":"user","sessionId":"session","message":{"content":"start"}}),
        json!({"type":"assistant","message":{"content":"answer","usage":{"input_tokens":300_000}}}),
        json!({"type":"system","subtype":"compact_boundary","compactMetadata":{"postTokens":1200}}),
        json!({"type":"user","isCompactSummary":true,"message":{"content":"private"}}),
    ];
    let transcript = parse(Format::ClaudeCode, &records);
    assert_eq!(transcript.context, Some(Context::Compacted(Some(1200))));
    assert_eq!(texts(&transcript), ["start", "answer"]);
    records[2]["compactMetadata"] = json!({"preTokens":300_000});
    let unknown = parse(Format::ClaudeCode, &records);
    assert_eq!(unknown.context, Some(Context::Compacted(None)));
    let previous = Usage {
        tokens: 300_000,
        warm_until_ms: None,
    };
    assert!(
        unknown
            .imported_usage(Some(previous), false, None)
            .is_none()
    );
    records.push(
        json!({"type":"assistant","message":{"usage":{"input_tokens":400,
        "cache_creation_input_tokens":500,"output_tokens":64},"content":[{"type":"tool_use"}]}}),
    );
    assert_eq!(
        parse(Format::ClaudeCode, &records).context,
        Some(Context::Reply(964))
    );
    let missing = parse(Format::ClaudeCode, &records[..1]);
    assert_eq!(missing.context, None);
    assert_eq!(
        missing
            .imported_usage(Some(previous), false, None)
            .unwrap()
            .tokens,
        300_000
    );
}

fn response(role: &str, text: &str, turn: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"message","role":role,
        "internal_chat_message_metadata_passthrough":{"turn_id":turn},
        "content":[{"type":"text","text":text}]}})
}

#[test]
fn codex_request_preview_leaves_quoted_markup_and_original_history_intact() {
    use canonic_agent_kit::dispatch::history::codex_request_text;
    let setup = "<environment_context>workspace</environment_context>";
    let input = "# AGENTS.md instructions for Acme\n<INSTRUCTIONS>local</INSTRUCTIONS>\n\
        <image id=\"one\">caption</image>\n## My request for Codex:\n  Explain <image>this</image>";
    let transcript = parse(
        Format::Codex,
        &[
            json!({"type":"session_meta","payload":{"id":"one","cwd":"/project"}}),
            response("user", setup, "one"),
            response("user", input, "two"),
            response("assistant", "Done", "two"),
        ],
    );
    assert_eq!(texts(&transcript), [setup, input, "Done"]);
    assert_eq!(
        transcript.title.as_deref(),
        Some("Explain <image>this</image>")
    );
    assert_eq!(codex_request_text(setup), None);
    assert_eq!(
        codex_request_text(input),
        Some("  Explain <image>this</image>")
    );
    for literal in [
        "<environment_context>unclosed",
        "Please quote <image>a</image>",
        "<unknown>note</unknown>",
    ] {
        assert_eq!(codex_request_text(literal), Some(literal));
    }
}

#[test]
fn codex_matches_prompt_copies_in_either_order_and_preserves_repeat_requests() {
    let event = json!({"type":"event_msg","payload":{"type":"user_message","message":"Build"}});
    let transcript = parse(
        Format::Codex,
        &[
            json!({"type":"session_meta","payload":{"session_id":"thread","cwd":"/project"}}),
            json!({"type":"turn_context","payload":{"model":"codex-model"}}),
            response("user", "generated context", "a"),
            response("user", "Build", "a"),
            event.clone(),
            response("assistant", "first", "a"),
            event.clone(),
            event,
            response("user", "Build", "b"),
            response("user", "separate input", "c"),
            response("developer", "hidden", "d"),
            json!({"type":"response_item","payload":{"type":"reasoning","text":"hidden"}}),
            response("assistant", "second", "c"),
            response("user", "Build", "d"),
        ],
    );
    assert_eq!(transcript.session, "thread");
    assert_eq!(transcript.model.as_deref(), Some("codex-model"));
    assert_eq!(transcript.title.as_deref(), Some("Build"));
    assert_eq!(
        texts(&transcript),
        [
            "Build",
            "first",
            "Build",
            "Build",
            "separate input",
            "second",
            "Build"
        ]
    );
}

#[test]
fn codex_requires_primary_session_metadata_and_never_trusts_a_filename() {
    let prompt = response("user", "question", "one");
    assert!(matches!(
        read(
            Format::Codex,
            lines(std::slice::from_ref(&prompt)).as_slice(),
            Some("rollout"),
            Limits::default()
        ),
        Err(Error::Identity)
    ));
    for source in [
        json!({"subagent":{"thread_spawn":{}}}),
        json!({"subAgent":"compact"}),
    ] {
        let child = json!({"type":"session_meta","payload":{"id":"child","source":source}});
        assert!(matches!(
            read(
                Format::Codex,
                lines(&[child, prompt.clone()]).as_slice(),
                None,
                Limits::default()
            ),
            Err(Error::Subagent)
        ));
    }
}

fn pi(id: &str, parent: Option<&str>, role: &str, text: &str) -> Value {
    json!({"type":"message","id":id,"parentId":parent,"message":{"role":role,"content":text}})
}

#[test]
fn pi_walks_the_active_branch_across_tool_and_model_entries() {
    let transcript = parse(
        Format::Pi,
        &[
            json!({"type":"session","version":3,"id":"pi-one","cwd":"/root"}),
            pi("a", None, "user", "First"),
            pi("b", Some("a"), "assistant", "Discarded reply"),
            pi("c", Some("b"), "user", "Discarded prompt"),
            json!({"type":"session_info","id":"d","parentId":"c","name":"Renamed"}),
            json!({"type":"model_change","id":"e","parentId":"a","modelId":"selected"}),
            pi("f", Some("e"), "toolResult", "private"),
            json!({"type":"message","id":"g","parentId":"f","message":{"role":"assistant","content":[
            {"type":"thinking","text":"hidden"},{"type":"toolCall","text":"hidden"},{"type":"text","text":"Final"}]}}),
        ],
    );
    assert_eq!(transcript.title.as_deref(), Some("Renamed"));
    assert_eq!(transcript.model.as_deref(), Some("selected"));
    assert_eq!(texts(&transcript), ["First", "Final"]);
    assert_eq!(transcript.omitted, 0);
}

#[test]
fn legacy_pi_is_linear_but_invalid_links_never_mix_branches() {
    let header = json!({"type":"session","id":"pi"});
    let original = pi("1", None, "user", "question");
    for link in [
        pi("1", Some("1"), "assistant", "duplicate"),
        pi("2", Some("missing"), "assistant", "dangling"),
    ] {
        let data = lines(&[header.clone(), original.clone(), link]);
        assert!(matches!(
            read(Format::Pi, data.as_slice(), None, Limits::default()),
            Err(Error::Malformed)
        ));
    }
    let old = parse(
        Format::Pi,
        &[
            header,
            json!({"type":"message","message":{"role":"user","content":"hello"}}),
            json!({"type":"message","message":{"role":"assistant","content":"world"}}),
        ],
    );
    assert_eq!(texts(&old), ["hello", "world"]);
}

#[test]
fn eviction_keeps_the_original_prompt_and_tail_without_resuming_a_native_agent() {
    let rows: Vec<_> = (1..=204).map(|index| {
        json!({"type":if index%2 == 1 {"user"} else {"assistant"},"message":{"content":format!("message {index}")}})
    }).collect();
    let data = lines(&rows);
    let transcript = read(
        Format::ClaudeCode,
        data.as_slice(),
        Some("from-file"),
        Limits::default(),
    )
    .unwrap();
    assert_eq!(transcript.session, "from-file");
    assert_eq!(transcript.omitted, 4);
    assert_eq!(transcript.messages.len(), 200);
    assert_eq!(transcript.messages[0].text, "message 1");
    assert_eq!(transcript.messages[1].text, "message 6");
    let mut thread = Thread::<String>::import(transcript.into_records()).unwrap();
    assert_eq!(thread.history()[199].id, 204);
    thread.queue().push_back(Draft::default());
    let claim = thread
        .begin(
            Binding {
                agent: "claude".into(),
                account: "one".into(),
                workspace: "acme".into(),
                environment: "local".into(),
            },
            false,
        )
        .unwrap();
    assert_eq!(claim.id, 205);
    assert!(claim.resume.is_none());
}

#[test]
fn file_line_count_and_retention_caps_reject_without_partial_success() {
    let data = lines(&[
        json!({"type":"user","sessionId":"a","message":{"content":"hello"}}),
        json!({"type":"assistant","message":{"content":"world"}}),
    ]);
    let full = Limits {
        bytes: data.len() as u64,
        records: 2,
        ..Limits::default()
    };
    assert!(read(Format::ClaudeCode, data.as_slice(), None, full).is_ok());
    for limit in [
        Limits {
            bytes: full.bytes - 1,
            ..full
        },
        Limits { records: 1, ..full },
        Limits {
            record_bytes: 10,
            ..full
        },
        Limits {
            retained_bytes: 5,
            ..full
        },
        Limits {
            messages: 0,
            ..full
        },
    ] {
        assert!(matches!(
            read(Format::ClaudeCode, data.as_slice(), None, limit),
            Err(Error::Limit)
        ));
    }
    let mut malformed = data;
    malformed.extend_from_slice(b"\n{\"private\":");
    let error = read(
        Format::ClaudeCode,
        malformed.as_slice(),
        None,
        Limits::default(),
    )
    .err()
    .unwrap();
    assert_eq!(error, Error::Malformed);
    assert!(!error.to_string().contains("private"));
}
