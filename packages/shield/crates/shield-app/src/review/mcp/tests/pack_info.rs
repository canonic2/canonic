//! Available-pack review stays small while exact evidence remains accessible.
use super::*;

fn available(context: &Context, root: &assert_fs::TempDir) -> assert_fs::TempDir {
    let source = assert_fs::TempDir::new().unwrap();
    let directory = source.path().canonicalize().unwrap();
    let rules: Vec<_> = (0..120).map(|index| json!({
        "id":format!("inspect-{index:03}"),"reason":"Inspect Acme metadata.",
        "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":[format!("inspect-{index}")]}},
        "decision":"ask"
    })).chain([json!({"id":"install","reason":"Trust Acme local dependency installation.",
        "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["install"]}},
        "decision":"allow",
        "requirements":{"cwd":{"within":{"root":"project"}}},
        "on_unmet":{"decision":"deny","message":"Use the project directory."}})]).collect();
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/runtime","version":"1.0.0",
        "description":"Acme metadata and local installs.","license":"MIT","maintainers":["Acme"],
        "engines":{"shield":env!("CARGO_PKG_VERSION")},
        "capabilities":["argument-rules-v1","location-v1","requirements-v1","structured-rules-v1","settings-v1","preconditions-v1","templates-v1"],
        "settings":{"manager":{"type":"choice","description":"Select the Acme manager.","group":"Tooling","values":["acme","other"]}},
        "preconditions":[{"id":"selected-manager","when":[{"setting":"manager","equals":"acme"}],
            "conditions":{"domain":"argv","executable":{"one_of":["acme","other"]}},
            "requires_any":[{"executable":"acme"}],"on_unmet":{"decision":"deny","message":"Use {{manager}}."}}],
        "rules":rules}).to_string();
    crate::policy::Pack::from_yaml(&pack).unwrap();
    std::fs::write(directory.join("runtime.json"), &pack).unwrap();
    std::fs::write(directory.join("catalog.json"), json!({"schema_version":1,"packs":[{
        "id":"acme/runtime","version":"1.0.0","path":"runtime.json","sha256":crate::policy::fingerprint(pack.as_bytes())
    }]}).to_string()).unwrap();
    Store::open(root.path())
        .unwrap()
        .update(context, &|| Ok(()), |state| {
            state.operator["sources"]["tools"] =
                json!(canonic_registry_kit::source::Source::local(&directory).unwrap());
            Ok(json!({}))
        })
        .unwrap();
    source
}

#[test]
fn pack_info_summarizes_outcomes_and_groups_without_returning_full_rules() {
    let (root, context, connection) = fixture();
    let _source = available(&context, &root);
    let result = invoke(
        &context,
        &connection,
        "pack_info",
        json!({"reference":"tools/acme/runtime"}),
    );
    assert_eq!(result["error"], Value::Null, "{result}");
    let data = &result["data"];
    assert_eq!(data["rule_count"], 121);
    assert_eq!(data["permission_group_count"], 2);
    assert!(data.get("profiles").is_none(), "{data}");
    let outcomes = &data["outcomes"];
    assert_eq!(
        outcomes["rule_outcomes"],
        json!({"allow":1,"ask":120,"deny":0})
    );
    assert_eq!(
        outcomes["unmet_requirement_outcomes"],
        json!({"allow":0,"ask":0,"deny":1})
    );
    assert!(data.get("rules").is_none());
    assert_eq!(data["truncated"], false);
    assert!(result.to_string().len() < 8 * 1024);
    assert_eq!(data["selected_release"]["id"], "acme/runtime");
    let examples = &outcomes["examples"];
    assert_eq!(examples["allow"][0]["rule_id"], "install");
    assert_eq!(examples["allow"][0]["conditional"], true);
    assert_eq!(examples["allow"][0]["on_unmet_decision"], "deny");
    assert_eq!(examples["ask"].as_array().unwrap().len(), 1);
    assert_eq!(examples["ask"][0]["description"], "Inspect Acme metadata.");
    assert_eq!(examples["deny"], json!([]));
    // Permission groups carry the pack's single declared outcome.
    let groups = data["permission_groups"].as_array().unwrap();
    let install = groups
        .iter()
        .find(|group| group["example_rule_ids"][0] == "install")
        .unwrap();
    assert_eq!(install["decision"], "allow");
    assert_eq!(install["on_unmet_decision"], "deny");
    assert!(
        groups
            .iter()
            .any(|group| group["decision"] == "ask" && group["rule_count"] == 120)
    );
    let manager = &data["settings"]["manager"];
    assert_eq!(manager["values"], json!(["acme", "other"]));
    assert_eq!(manager["group"], "Tooling");
    assert_eq!(data["precondition_count"], 1);
    assert_eq!(data["preconditions"][0]["on_unmet_decision"], "deny");
    assert_eq!(data["setup"]["settings_available"], true);
    assert_eq!(
        data["setup"]["settings_arguments_template"],
        json!({"reference":"tools/acme/runtime","settings":["<declared-setting-name>"]})
    );
    let state = Store::open(root.path()).unwrap().read().unwrap();
    assert!(state.proposals.is_empty());
    assert_eq!(state.operator["installed"], json!([]));
}

#[test]
fn pack_info_setup_template_does_not_select_required_optional_or_list_settings() {
    let (root, context, connection) = fixture();
    let source = available(&context, &root);
    let path = source.path().join("runtime.json");
    let mut pack: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    pack["settings"]["required_flag"] =
        json!({"type":"boolean","description":"Required flag","required":true});
    pack["settings"]["labels"] =
        json!({"type":"list","description":"Optional labels","items":{"type":"string"}});
    let bytes = pack.to_string();
    std::fs::write(&path, &bytes).unwrap();
    let catalog_path = source.path().join("catalog.json");
    let mut catalog: Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    catalog["packs"][0]["sha256"] = json!(crate::policy::fingerprint(bytes.as_bytes()));
    std::fs::write(catalog_path, catalog.to_string()).unwrap();
    for view in ["summary", "settings"] {
        let result = invoke(
            &context,
            &connection,
            "pack_info",
            json!({"reference":"tools/acme/runtime","view":view}),
        );
        assert!(result["error"].is_null(), "{result}");
        let setup = &result["data"]["setup"];
        assert!(setup.get("settings_arguments").is_none());
        assert_eq!(
            setup["settings_arguments_template"],
            json!({"reference":"tools/acme/runtime","settings":["<declared-setting-name>"]})
        );
        let message = setup["message"].as_str().unwrap();
        assert!(message.contains("not ready-to-call"), "{message}");
        assert!(
            message.contains("required missing values are collected automatically"),
            "{message}"
        );
        assert!(message.contains("Unsupported form types"), "{message}");
        assert_eq!(result["data"]["settings"]["labels"]["type"], "list");
    }
}

#[test]
fn pack_info_without_settings_explains_that_installation_cannot_add_scope() {
    let (root, context, connection) = fixture();
    let source = available(&context, &root);
    let path = source.path().join("runtime.json");
    let mut pack: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    pack.as_object_mut().unwrap().remove("settings");
    pack.as_object_mut().unwrap().remove("preconditions");
    pack["capabilities"].as_array_mut().unwrap().retain(|cap| {
        !["settings-v1", "preconditions-v1", "templates-v1"]
            .iter()
            .any(|removed| cap == removed)
    });
    let bytes = pack.to_string();
    std::fs::write(&path, &bytes).unwrap();
    let catalog_path = source.path().join("catalog.json");
    let mut catalog: Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    catalog["packs"][0]["sha256"] = json!(crate::policy::fingerprint(bytes.as_bytes()));
    std::fs::write(catalog_path, catalog.to_string()).unwrap();
    for view in ["summary", "settings"] {
        let result = invoke(
            &context,
            &connection,
            "pack_info",
            json!({"reference":"tools/acme/runtime","view":view}),
        );
        assert!(result["error"].is_null(), "{result}");
        assert_eq!(result["data"]["setup"]["settings_available"], false);
        assert!(
            result["data"]["setup"]
                .get("settings_arguments_template")
                .is_none()
        );
        assert!(
            result["data"]["setup"]["message"]
                .as_str()
                .unwrap()
                .contains("cannot add a requested target restriction")
        );
    }
}

#[test]
fn pack_info_exact_rule_with_rules_view_passes_the_published_transport_schema() {
    let (root, context, _connection) = fixture();
    let _source = available(&context, &root);
    let transport =
        crate::mcp::tests::Transport::start(crate::mcp::Server::for_review(context).unwrap());
    for message in crate::mcp::tests::initialize(&json!({}), "acme") {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    let result = transport.call(
        json!(10),
        "pack_info",
        &json!({"reference":"tools/acme/runtime","rule_id":"install","view":"rules"}),
    );
    assert!(
        result["result"]["structuredContent"]["error"].is_null(),
        "{result}"
    );
    assert_eq!(
        result["result"]["structuredContent"]["data"]["rule"]["id"],
        "install"
    );
    let invalid = transport.call(
        json!(11),
        "pack_info",
        &json!({"reference":"tools/acme/runtime","rule_id":"install","view":"summary"}),
    );
    assert_eq!(invalid["result"]["isError"], true, "{invalid}");
    assert!(transport.close().1.is_ok());
}

#[test]
fn pack_info_filters_pages_reacquires_evidence_and_selects_exact_rules() {
    let (root, context, connection) = fixture();
    let source = available(&context, &root);
    let args =
        json!({"reference":"tools/acme/runtime","view":"rules","query":"inspect","limit":10});
    let first = invoke(&context, &connection, "pack_info", args.clone());
    assert_eq!(first["error"], Value::Null, "{first}");
    assert_eq!(first["data"]["rules"].as_array().unwrap().len(), 10);
    let exact = invoke(
        &context,
        &connection,
        "pack_info",
        json!({"reference":"tools/acme/runtime","rule_id":"install","view":"rules"}),
    );
    assert_eq!(
        exact["data"]["rule"]["conditions"]["arguments"]["values"],
        json!(["install"])
    );
    assert_eq!(
        exact["data"]["rule"]["on_unmet"]["decision"], "deny",
        "{exact}"
    );
    let guard = invoke(
        &context,
        &connection,
        "pack_info",
        json!({"reference":"tools/acme/runtime","rule_id":"selected-manager"}),
    );
    assert_eq!(
        guard["data"]["rule"]["requires_any"],
        json!([{"executable":"acme"}])
    );
    let settings = invoke(
        &context,
        &connection,
        "pack_info",
        json!({"reference":"tools/acme/runtime","view":"settings"}),
    );
    assert_eq!(
        settings["data"]["preconditions"][0]["requires_any"],
        json!([{"executable":"acme"}])
    );
    assert_eq!(settings["data"]["settings"]["manager"]["type"], "choice");
    assert_eq!(
        settings["data"]["setup"]["settings_arguments_template"],
        json!({"reference":"tools/acme/runtime","settings":["<declared-setting-name>"]})
    );
    let missing = invoke(
        &context,
        &connection,
        "pack_info",
        json!({"reference":"tools/acme/runtime","rule_id":"absent"}),
    );
    assert_eq!(missing["error"]["code"], "not_found");
    // A continuation has no retained artifact. An unavailable source refuses;
    // restoring it makes the same stateless continuation usable again.
    let path = source.path().join("runtime.json");
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let mut continuation = args;
    continuation["cursor"] = first["data"]["next_cursor"].clone();
    assert_eq!(
        invoke(&context, &connection, "pack_info", continuation.clone())["error"]["code"],
        "io_failure"
    );
    std::fs::write(path, bytes).unwrap();
    let next = invoke(&context, &connection, "pack_info", continuation.clone());
    assert_eq!(next["error"], Value::Null, "{next}");
    assert_eq!(next["data"]["rules"][0]["id"], "inspect-010");
    continuation["query"] = json!("install");
    assert_eq!(
        invoke(&context, &connection, "pack_info", continuation)["error"]["code"],
        "invalid_cursor"
    );
}

#[test]
fn large_pack_info_marks_omissions_and_preserves_complete_outcome_counts() {
    let (root, context, connection) = fixture();
    let source = available(&context, &root);
    let path = source.path().join("runtime.json");
    let mut document: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for index in 0..60 {
        let mut row = rule(&format!("category-{index}"), "ask");
        row["reason"] = json!(format!(
            "Acme permission class {index}: {}",
            "x".repeat(300)
        ));
        document["rules"].as_array_mut().unwrap().push(row);
    }
    let bytes = document.to_string();
    std::fs::write(&path, &bytes).unwrap();
    let catalog_path = source.path().join("catalog.json");
    let mut catalog: Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    catalog["packs"][0]["sha256"] = json!(crate::policy::fingerprint(bytes.as_bytes()));
    std::fs::write(catalog_path, catalog.to_string()).unwrap();
    let result = invoke(
        &context,
        &connection,
        "pack_info",
        json!({"reference":"tools/acme/runtime"}),
    );
    assert_eq!(result["error"], Value::Null, "{result}");
    assert!(result["data"].to_string().len() <= 16 * 1024);
    assert_eq!(result["truncated"], true);
    assert!(
        result["missing"]
            .as_array()
            .unwrap()
            .contains(&json!("permission_groups"))
    );
    assert_eq!(result["data"]["rule_count"], 181);
    assert_eq!(result["data"]["permission_group_count"], 62);
    assert_eq!(result["data"]["outcomes"]["rule_outcomes"]["ask"], 180);
}

#[test]
fn pack_info_rejects_mixed_summary_and_rule_arguments() {
    let (_root, context, connection) = fixture();
    for fields in [
        json!({"view":"raw"}),
        json!({"limit":2}),
        json!({"query":"install"}),
        json!({"rule_id":"install","view":"settings"}),
        json!({"rule_id":"install","view":"summary"}),
        json!({"rule_id":"install","query":"install"}),
    ] {
        let mut args = fields;
        args["reference"] = json!("tools/acme/runtime");
        assert_eq!(
            invoke(&context, &connection, "pack_info", args)["error"]["code"],
            "invalid_input"
        );
    }
}
