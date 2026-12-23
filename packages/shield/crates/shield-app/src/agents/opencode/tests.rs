use super::*;
use std::collections::BTreeMap;

fn envelope(tool: &str, arguments: Value) -> Value {
    let mut host = json!({"protocol_version":1,"hook_event_name":"tool.execute.before","cwd":std::env::temp_dir(),"tool":tool,"sessionID":"opencode-session","callID":"fixture-call","shell":"bash"});
    host["arguments"] = arguments;
    host
}

#[test]
fn opencode_v1_input_keeps_workdir_session_call_and_shell_evidence() {
    let host = envelope(
        "bash",
        json!({"command":"pwd","description":"Print current directory","workdir":"nested"}),
    );
    let request = OpenCode.request(&host).unwrap();
    assert_eq!(request.tool_id, Some("fixture-call"));
    assert_eq!(request.session, "opencode-session");
    assert_eq!(
        request.cwd,
        std::env::temp_dir().join("nested").to_str().unwrap()
    );
    assert!(!request.context_complete);
    assert_eq!(request.operation.unwrap()["unmodeled"], true);
    let mut unknown = host.clone();
    unknown["shell"] = Value::Null;
    let request = OpenCode.request(&unknown).unwrap();
    assert!(!request.context_complete);
    assert_eq!(request.operation.unwrap()["unmodeled"], true);
    let mut completed = host;
    completed["hook_event_name"] = json!("tool.execute.after");
    assert!(matches!(
        OpenCode.request(&completed).unwrap().event,
        Event::Completed
    ));
    completed["protocol_version"] = json!(2);
    assert!(OpenCode.request(&completed).is_none());
}

#[test]
fn opencode_v1_mapped_arguments_refuse_unmodeled_fields_and_patch_input() {
    assert_eq!(
        OpenCode
            .request(&envelope("shield_status", json!({})))
            .unwrap()
            .shield_tool,
        Some("status")
    );
    assert!(
        OpenCode
            .request(&envelope("shield_unknown", json!({})))
            .is_none()
    );
    assert!(
        OpenCode
            .request(&envelope("multiedit", json!({})))
            .is_none()
    );
    let listing = OpenCode
        .request(&envelope("list", json!({"path":"src"})))
        .unwrap()
        .operation
        .unwrap();
    assert_eq!(listing["action"], "read");
    assert_eq!(listing["recursive"], true);
    for arguments in [
        json!({"command":"pwd","description":"Print folder","cwd":"elsewhere"}),
        json!({"command":"pwd","description":"Print folder","timeout":-1}),
    ] {
        assert!(OpenCode.request(&envelope("bash", arguments)).is_none());
    }
    assert!(
        OpenCode
            .request(&envelope("apply_patch", json!({"patchText":"anything"})))
            .is_none()
    );
    for pattern in ["../secret", "{..,safe}/secret", "@(..)/secret"] {
        assert!(
            OpenCode
                .request(&envelope("glob", json!({"pattern":pattern})))
                .is_none()
        );
    }
    assert_eq!(
        OpenCode
            .request(&envelope("read", json!({"filePath":"file.txt"})))
            .unwrap()
            .operation
            .unwrap()["path"],
        json!(std::env::temp_dir().join("file.txt"))
    );
    assert!(
        OpenCode
            .request(&envelope(
                "read",
                json!({"filePath":"file.txt","offset":"1"})
            ))
            .is_none()
    );
}

#[test]
fn opencode_v1_plugin_ownership_preserves_other_plugins_and_removes_exact_source() {
    let group = OpenCode.hook_group("ignored");
    let desired = BTreeMap::from([
        ("tool.execute.before".into(), group.clone()),
        ("tool.execute.after".into(), group),
    ]);
    let source = OpenCode
        .merge_hooks(None, &BTreeMap::new(), &desired)
        .unwrap();
    assert!(source.contains("binary:'shield'"));
    assert!(source.contains("protocol_version"));
    assert!(!source.contains("import { transport }"));
    assert_eq!(source.matches("export ").count(), 1);
    // Hub bundles this exact plugin; update its copy and digest together.
    assert_eq!(
        OpenCode.published_hook("").unwrap()["plugin"],
        json!({"adapter":"shield-opencode-v2","sha256":"6b28063ee73677f004e52ea45fd15ef6871dc3c4c023894cac63849c1bbc7100"})
    );
    assert_eq!(
        OpenCode.capture_hooks(Some(&source), &desired).unwrap(),
        desired
    );
    assert!(
        OpenCode
            .merge_hooks(
                Some("export default async()=>({})"),
                &BTreeMap::new(),
                &desired
            )
            .is_err()
    );
    assert_eq!(
        OpenCode
            .merge_hooks(Some(&source), &desired, &BTreeMap::new())
            .unwrap(),
        ""
    );
    let before =
        json!({"plugin":["user-plugin"],"mcp":{"acme":{"type":"local","command":["acme"]}}})
            .to_string();
    let entry = OpenCode.mcp_entry(Path::new("ignored"), Path::new("ignored"), &[]);
    let installed = OpenCode
        .merge_mcp(Some(&before), None, Some(&entry))
        .unwrap();
    assert!(OpenCode.has_mcp_entry(&installed).unwrap());
    assert_eq!(
        serde_json::from_str::<Value>(
            &OpenCode
                .merge_mcp(Some(&installed), Some(&entry), None)
                .unwrap()
        )
        .unwrap(),
        serde_json::from_str::<Value>(&before).unwrap()
    );
    // OpenCode 2 reads this entry beside its own server map and settings.
    let version_2 = json!({"plugins":[],"permissions":[],"mcp":{"servers":{"acme":{"type":"local","command":["acme"]}}}});
    let installed: Value = serde_json::from_str(
        &OpenCode
            .merge_mcp(Some(&version_2.to_string()), None, Some(&entry))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(installed["mcp"]["servers"], version_2["mcp"]["servers"]);
    assert_eq!(installed["mcp"]["shield"]["type"], "local");
}

fn envelope_v2(tool: &str, arguments: Value) -> Value {
    let mut host = envelope(tool, arguments);
    host["host_version"] = json!(2);
    host
}

#[test]
fn opencode_2_calls_map_to_the_shared_operations_and_can_prompt() {
    let cwd = std::env::temp_dir();
    for (tool, arguments, expected) in [
        (
            "read",
            json!({"path":"a.txt","offset":1,"limit":2}),
            json!({"kind":"file","action":"read","path":cwd.join("a.txt"),"recursive":true}),
        ),
        (
            "write",
            json!({"path":"a.txt","content":""}),
            json!({"kind":"file","action":"write","path":cwd.join("a.txt"),"recursive":false}),
        ),
        (
            "edit",
            json!({"path":"a.txt","oldString":"a","newString":"b","replaceAll":true}),
            json!({"kind":"file","action":"write","path":cwd.join("a.txt"),"recursive":false}),
        ),
        (
            "glob",
            json!({"pattern":"*.rs","path":"src","hidden":true,"limit":5}),
            json!({"kind":"file","action":"read","path":cwd.join("src"),"recursive":true}),
        ),
        (
            "grep",
            json!({"pattern":"acme","include":"*.rs","literal":true,"caseSensitive":false,"limit":5}),
            json!({"kind":"file","action":"read","path":cwd,"recursive":true}),
        ),
        (
            "webfetch",
            json!({"url":"https://example.com"}),
            json!({"kind":"web","action":"fetch","url":"https://example.com","query":null}),
        ),
        (
            "websearch",
            json!({"query":"acme"}),
            json!({"kind":"web","action":"search","query":"acme","url":null}),
        ),
    ] {
        let host = envelope_v2(tool, arguments);
        let request = OpenCode.request(&host).unwrap();
        assert_eq!(request.operation, Some(expected), "{tool}");
        assert!(matches!(request.approval, NativeApproval::Prompt));
        assert!(request.context_complete);
        let mut unknown = host.clone();
        unknown["arguments"]["extra"] = json!(true);
        assert!(OpenCode.request(&unknown).is_none(), "{tool}");
    }

    let host = envelope_v2(
        "shell",
        json!({"command":"pwd","workdir":"nested","background":true}),
    );
    let request = OpenCode.request(&host).unwrap();
    assert_eq!(request.cwd, cwd.join("nested").to_str().unwrap());
    assert!(!request.context_complete);
    assert_eq!(
        request.operation,
        Some(json!({"kind":"shell","source":"pwd","dialect":"bash"}))
    );
    // The host expands a leading `~`, but not a user name or variable.
    let home = std::env::home_dir().unwrap();
    for (path, expected) in [
        ("~/a.txt", home.join("a.txt")),
        ("~acme/a.txt", cwd.join("~acme/a.txt")),
        ("$HOME/a.txt", cwd.join("$HOME/a.txt")),
    ] {
        let host = envelope_v2("write", json!({"path":path,"content":""}));
        let operation = OpenCode.request(&host).unwrap().operation.unwrap();
        assert_eq!(operation["path"], expected.to_str().unwrap(), "{path}");
    }
    let host = envelope_v2("shell", json!({"command":"pwd","workdir":"~"}));
    assert_eq!(OpenCode.request(&host).unwrap().cwd, home.to_str().unwrap());

    // Version 1 names keep their version 1 meaning, and other versions refuse.
    let mut other = envelope_v2("read", json!({"path":"a.txt"}));
    other["host_version"] = json!(3);
    assert!(OpenCode.request(&other).is_none());
    assert!(
        OpenCode
            .request(&envelope("read", json!({"path":"a.txt"})))
            .is_none()
    );
}

#[test]
fn opencode_2_leaves_host_tools_to_the_host_and_names_mcp_servers() {
    for tool in ["question", "skill", "subagent", "future_tool", "bash"] {
        let host = envelope_v2(tool, json!({"command":"pwd"}));
        assert!(
            OpenCode.request(&host).unwrap().operation.is_none(),
            "{tool}"
        );
    }
    let mcp = |alias: &str, tool: &str| {
        let mut host = envelope_v2(&format!("{alias}_{tool}"), json!({"text":"hello"}));
        host["mcp"] = json!({"alias":alias,"tool":tool});
        host
    };
    let host = mcp("acme", "echo");
    let request = OpenCode.request(&host).unwrap();
    assert_eq!(
        request.operation,
        Some(json!({"kind":"mcp","alias":"acme","tool":"echo","arguments":{"text":"hello"}}))
    );
    assert!(!request.context_complete);
    assert_eq!(
        OpenCode
            .request(&mcp("shield", "status"))
            .unwrap()
            .shield_tool,
        Some("status")
    );
    assert!(OpenCode.request(&mcp("shield", "unknown")).is_none());
    // The encoded name alone does not make a version 2 call a Shield tool.
    let encoded = envelope_v2("shield_status", json!({}));
    assert!(OpenCode.request(&encoded).unwrap().shield_tool.is_none());

    let mut failed = envelope_v2("read", json!({"path":"a.txt"}));
    failed["hook_event_name"] = json!("tool.execute.after");
    failed["failed"] = json!(true);
    assert!(matches!(
        OpenCode.request(&failed).unwrap().event,
        Event::Failed
    ));
}

#[test]
fn opencode_recognizes_the_plugin_earlier_releases_published() {
    let reference = |adapter: &str, sha256: &str| json!({"adapter":adapter,"sha256":sha256});
    let earlier = "53dbf512adbf8c2dcd26ece837b7c4d50008cef0bbf02fcfde56656f359b031d";
    assert!(generated_plugin(&reference("shield-opencode-v1", earlier)));
    assert!(generated_plugin(&OpenCode.hook_group("")["source"]));
    assert!(!generated_plugin(&reference(
        "shield-opencode-v1",
        "edited"
    )));
    assert!(!generated_plugin(&json!("export default async()=>({})")));
}

#[test]
fn opencode_setup_refuses_a_shield_server_that_would_win_over_its_own() {
    let taken = r#"{"mcp":{"servers":{"shield":{"type":"local","command":["other"]}}}}"#;
    let entry = r#"{"type":"local"}"#;
    assert!(setup::merge_mcp(Some(taken), None, Some(entry)).is_err());
    let other = taken.replace("\"shield\"", "\"acme\"");
    let merged = setup::merge_mcp(Some(&other), None, Some(entry)).unwrap();
    let merged: Value = serde_json::from_str(&merged).unwrap();
    assert_eq!(
        merged["mcp"]["servers"]["acme"]["command"],
        json!(["other"])
    );
    assert_eq!(merged["mcp"]["shield"]["type"], "local");

    // One added after setup is reported.
    for (source, expected) in [(taken, 1), (other.as_str(), 0)] {
        let mut diagnostics = Vec::new();
        setup::diagnose_mcp(source, &mut diagnostics);
        assert_eq!(diagnostics.len(), expected, "{source}");
    }
}

#[test]
fn opencode_v1_standing_ask_defaults_to_deny_without_native_prompt() {
    assert!(matches!(
        OpenCode.initial_legacy_default_mode(),
        crate::review::integrations::DefaultMode::DenyAsks
    ));
    assert!(matches!(
        OpenCode.approval(Event::Before),
        NativeApproval::Fallback
    ));
    let value = OpenCode.reply(
        Event::Before,
        &Reply {
            decision: Decision::Deny,
            reason: "Fixture denied".into(),
            agent_context: None,
        },
    );
    assert_eq!(
        value,
        json!({"protocol_version":1,"event":"tool.execute.before","decision":"deny","reason":"Fixture denied"})
    );
    assert_eq!(
        OpenCode.completion("tool.execute.after", None)["decision"],
        "observed"
    );
}
