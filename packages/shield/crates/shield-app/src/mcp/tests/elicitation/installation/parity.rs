//! Pack maintenance keeps capture and final authorization separate.
use super::*;

mod replacement;

#[test]
fn pack_parity_bare_configure_rejects_invalid_metadata_before_asking() {
    let (transport, project) = prepared("claude", &json!({"elicitation":{"form":{}}}));
    let count = proposals(&project);
    for (index, metadata) in [
        json!({"idempotency_key":null}),
        json!({"idempotency_key":""}),
        json!({"idempotency_key":"x".repeat(129)}),
        json!({"idempotency_key":"clé"}),
        json!({"agent_reason":null}),
        json!({"agent_reason":"x".repeat(4097)}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut arguments = metadata;
        arguments["reference"] = json!("acme/settings");
        let response = transport.call(json!(10 + index), "pack_configure", &arguments);
        assert_eq!(
            data(&response)["error"]["code"],
            "invalid_input",
            "{response}"
        );
        assert_eq!(proposals(&project), count);
    }
}

#[test]
fn pack_parity_supplied_values_validate_before_retaining_a_proposal() {
    for arguments in [
        json!({"reference":"fixture/acme/settings","set":{"missing":true}}),
        json!({"reference":"fixture/acme/settings","set":{"manager":"unknown"}}),
        json!({"reference":"fixture/acme/settings","variables":["manager"],"set":{"manager":"just"}}),
        json!({"packs":[{"reference":"fixture/acme/settings","set":{"manager":"just"}},{"reference":"fixture/acme/settings","set":{"enabled":true}}]}),
    ] {
        let (transport, project, _source) =
            fresh(false, VERSION, &json!({"elicitation":{"form":{}}}));
        let before = project.revision();
        let response = transport.call(json!(10), "pack_add", &arguments);
        assert!(!data(&response)["error"].is_null(), "{response}");
        assert_eq!(proposals(&project), 0);
        assert_eq!(project.revision(), before);
    }
}

#[test]
fn pack_parity_supplied_batch_values_support_local_free_text_lists_without_forms() {
    let (transport, project, source) = fresh(false, VERSION, &json!({"elicitation":{"form":{}}}));
    let mut pack: Value =
        serde_json::from_str(&std::fs::read_to_string(source.join("pack.yml")).unwrap()).unwrap();
    pack["variables"]["paths"] =
        json!({"type":"list","items":{"type":"string"},"description":"Paths","required":true});
    let mut child = pack.clone();
    child["id"] = json!("acme/child");
    publish(
        &source,
        &[
            ("pack.yml", pack.to_string()),
            ("child.yml", child.to_string()),
        ],
    );
    let before = project.revision();
    let proposal = transport.call(
        json!(10),
        "pack_add",
        &json!({"layer":"local","packs":[
            {"reference":"fixture/acme/settings","set":{"paths":["src","tests"],"manager":"just"}},
            {"reference":"fixture/acme/child","set":{"paths":["docs"],"enabled":true}}
        ]}),
    );
    assert!(proposal["result"].is_object(), "{proposal}");
    assert!(data(&proposal)["error"].is_null(), "{proposal}");
    assert_eq!(project.revision(), before);
    assert_eq!(proposals(&project), 1);
    approve(&transport, 11, &proposal);
    let config: Value = crate::policy::parse(
        &std::fs::read_to_string(
            std::path::Path::new(&project.review.project_root).join(".shield/config.local.yml"),
        )
        .unwrap(),
    )
    .unwrap();
    let rows = config["packs"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .find(|row| row["id"] == "acme/settings")
            .unwrap()["variables"]["paths"],
        json!(["src", "tests"])
    );
    assert_eq!(
        rows.iter().find(|row| row["id"] == "acme/child").unwrap()["variables"]["paths"],
        json!(["docs"])
    );
}

#[test]
fn pack_parity_update_collects_new_required_settings_from_retained_release() {
    let (transport, project, source) = fresh(false, VERSION, &json!({"elicitation":{"form":{}}}));
    let proposal = transport.call(
        json!(10),
        "pack_add",
        &json!({"reference":"fixture/acme/settings"}),
    );
    approve(&transport, 11, &proposal);
    let mut pack: Value =
        serde_json::from_str(&std::fs::read_to_string(source.join("pack.yml")).unwrap()).unwrap();
    pack["version"] = json!("1.1.0");
    pack["variables"]["target"] =
        json!({"type":"string","description":"Required target","required":true});
    publish(&source, &[("new.yml", pack.to_string())]);
    let before = project.revision();
    let count = proposals(&project);
    let form = transport.call(json!(12), "pack_update", &json!({}));
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let declined = transport.request(&answer(&form, "decline", json!({})));
    assert_eq!(
        data(&declined)["error"]["code"],
        "input_declined",
        "{declined}"
    );
    assert_eq!(proposals(&project), count);
    assert_eq!(project.revision(), before);
    let form = transport.call(json!(13), "pack_update", &json!({}));
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let properties = form["params"]["requestedSchema"]["properties"]
        .as_object()
        .unwrap();
    assert_eq!(properties.len(), 1);
    let key = properties.keys().next().unwrap();
    let mut values = json!({});
    values[key] = json!("src");
    std::fs::remove_file(source.join("catalog.json")).unwrap();
    std::fs::remove_file(source.join("new.yml")).unwrap();
    let proposal = transport.request(&answer(&form, "accept", values));
    assert!(data(&proposal)["error"].is_null(), "{proposal}");
    assert_eq!(project.revision(), before);
    assert_eq!(proposals(&project), count + 1);
    approve(&transport, 14, &proposal);
    let shown = transport.call(
        json!(15),
        "pack_show",
        &json!({"reference":"acme/settings"}),
    );
    assert_eq!(data(&shown)["data"]["pack"]["version"], "1.1.0", "{shown}");
}

#[test]
fn pack_parity_current_update_does_not_create_an_approval() {
    let (transport, project, source) = fresh(false, VERSION, &json!({"elicitation":{"form":{}}}));
    let proposal = transport.call(
        json!(10),
        "pack_add",
        &json!({"reference":"fixture/acme/settings"}),
    );
    approve(&transport, 11, &proposal);
    let mut pack: Value =
        serde_json::from_str(&std::fs::read_to_string(source.join("pack.yml")).unwrap()).unwrap();
    pack["version"] = json!("1.1.0");
    publish(&source, &[("new.yml", pack.to_string())]);
    let proposal = transport.call(json!(12), "pack_update", &json!({}));
    assert!(data(&proposal)["error"].is_null(), "{proposal}");
    let retry = transport.call(json!(13), "pack_update", &json!({}));
    assert_eq!(
        data(&retry)["data"]["proposal_id"],
        data(&proposal)["data"]["proposal_id"],
        "{retry}"
    );
    approve(&transport, 14, &proposal);
    let before = project.revision();
    let count = proposals(&project);
    let result = transport.call(json!(15), "pack_update", &json!({}));
    assert!(data(&result)["error"].is_null(), "{result}");
    assert_eq!(data(&result)["data"]["unchanged"], true, "{result}");
    assert!(data(&result)["data"].get("apply_arguments").is_none());
    assert_eq!(proposals(&project), count);
    assert_eq!(project.revision(), before);
}

#[test]
fn oversized_pack_update_reviews_the_exact_retained_proposal() {
    for (guided, settings_required, grants) in
        [(false, false, 124), (true, false, 124), (true, true, 260)]
    {
        let (transport, project, source) = oversized_pack_update_fixture(settings_required, grants);
        let before = project.revision();
        let mut response = transport.call(
            json!(12),
            "pack_update",
            &json!({"reference":"acme/settings","review":guided}),
        );
        if settings_required {
            assert_eq!(response["method"], "elicitation/create", "{response}");
            let key = response["params"]["requestedSchema"]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .next()
                .unwrap();
            response = transport.request(&answer(&response, "accept", json!({key:"src"})));
        }
        let automatic = guided && !settings_required;
        if !automatic {
            assert!(data(&response)["error"].is_null(), "{response}");
        }
        let rows = crate::review::proposals(&project.review, None).unwrap();
        let pending = rows["proposals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["status"] == "pending")
            .unwrap();
        let id = pending["proposal_id"].as_str().unwrap();
        let retained = crate::review::proposals(&project.review, Some(id)).unwrap();
        let canonical = &retained["apply_arguments"];
        let changes = canonical["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|change| change["kind"] == "mcp_tool_permissions")
            .unwrap();
        assert_eq!(changes["entries"].as_array().unwrap().len(), grants);
        assert!(!crate::json::fits(&changes["entries"], 16 * 1024));
        assert_eq!(project.revision(), before);

        let shown = transport.call(json!(13), "policy_show", &json!({"proposal_id":id}));
        assert!(data(&shown)["error"].is_null(), "{shown}");
        let availability = if grants == 124 {
            "available"
        } else {
            "unavailable"
        };
        assert_eq!(
            data(&shown)["data"]["presentation_availability"],
            availability
        );
        let route = json!({"tool":"policy_review","arguments":{"proposal_id":id}});
        for result in std::iter::once(&shown).chain((!automatic).then_some(&response)) {
            let result = &data(result)["data"];
            assert_eq!(result["review_action"], route);
            assert!(result.get("apply_arguments").is_none());
            assert!(crate::json::fits(result, 16 * 1024));
            assert!(result["report_resources"].is_array());
        }

        std::fs::remove_file(source.join("catalog.json")).unwrap();
        std::fs::remove_file(source.join("new.yml")).unwrap();
        assert_retained_changes_report(
            &transport,
            &data(&shown)["data"]["report_resources"],
            automatic.then_some(&response),
            id,
            &canonical["changes"],
        );
        let form = if automatic {
            response
        } else {
            transport.call(json!(14), "policy_review", &route["arguments"])
        };
        assert_eq!(form["method"], "elicitation/create", "{form}");
        let message = form["params"]["message"].as_str().unwrap();
        assert!(
            message.contains(&format!("Change {grants} whole-tool MCP permissions")),
            "{message}"
        );
        assert_eq!(project.revision(), before);
        let applied = transport.request(&answer(&form, "accept", json!({})));
        assert_eq!(data(&applied)["data"]["status"], "applied", "{applied}");
        assert_eq!(data(&applied)["data"]["proposal_id"], id);
        let receipt = &data(&applied)["data"]["receipt"];
        assert!(
            receipt["changes"] == canonical["changes"],
            "applied changes differ from the retained review"
        );
        let revision = project.revision();
        assert_ne!(revision, before);
        let replay = transport.call(json!(15), "policy_review", &route["arguments"]);
        assert_eq!(data(&replay)["data"]["status"], "applied", "{replay}");
        for field in ["proposal_id", "policy_revision", "mechanism", "committed"] {
            assert_eq!(data(&replay)["data"]["receipt"][field], receipt[field]);
        }
        assert_eq!(project.revision(), revision);
    }
}

fn oversized_pack_update_fixture(
    settings_required: bool,
    grants: usize,
) -> (Transport, Project, std::path::PathBuf) {
    let (transport, project, source) = fresh(false, VERSION, &json!({"elicitation":{"form":{}}}));
    let installed = transport.call(
        json!(10),
        "pack_add",
        &json!({"reference":"fixture/acme/settings"}),
    );
    approve(&transport, 11, &installed);
    let mut pack: Value =
        serde_json::from_str(&std::fs::read_to_string(source.join("pack.yml")).unwrap()).unwrap();
    pack["version"] = json!("1.1.0");
    pack["capabilities"].as_array_mut().unwrap().extend([
        json!("mcp-integrations-v1"),
        json!("claude-mcp-permissions-v1"),
    ]);
    let permissions: serde_json::Map<_, _> = (0..grants)
        .map(|index| {
            (
                format!("read_acme_workspace_metadata_item_{index:03}"),
                json!("allow"),
            )
        })
        .collect();
    pack["mcp_integrations"] = json!({"workspace":{
        "transport":"stdio","fields":{"/command":{"exact":"acme-connector"}},
        "agents":{"claude":{"permissions":permissions}}
    }});
    if settings_required {
        pack["variables"]["target"] =
            json!({"type":"string","description":"Required target","required":true});
    }
    publish(&source, &[("new.yml", pack.to_string())]);
    (transport, project, source)
}

fn assert_retained_changes_report(
    transport: &Transport,
    reports: &Value,
    guided_form: Option<&Value>,
    id: &str,
    changes: &Value,
) {
    let changes_uri = reports
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|link| link["uri"].as_str())
        .find(|uri| uri.ends_with("/changes"))
        .expect("retained change report");
    let uri = if let Some(form) = guided_form {
        form["params"]["message"]
            .as_str()
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("Full pack update changes: "))
            .expect("guided form links the exact changes")
    } else {
        changes_uri
    };
    assert_eq!(uri, changes_uri);
    let report = transport.request(&json!({"jsonrpc":"2.0","id":16,
        "method":"resources/read","params":{"uri":uri}}));
    let evidence: Value = serde_json::from_str(
        report["result"]["contents"][0]["text"]
            .as_str()
            .expect("change report"),
    )
    .unwrap();
    assert_eq!(evidence["proposal_id"], id);
    assert!(
        &evidence["data"]["changes"] == changes,
        "report changes differ from the retained review"
    );
    assert!(evidence["data"].get("apply_arguments").is_none());
}

#[test]
fn pack_parity_explicit_update_retry_returns_applied_receipt_without_acquisition() {
    let (transport, project, source) = fresh(false, VERSION, &json!({"elicitation":{"form":{}}}));
    let proposal = transport.call(
        json!(10),
        "pack_add",
        &json!({"reference":"fixture/acme/settings"}),
    );
    approve(&transport, 11, &proposal);
    let mut pack: Value =
        serde_json::from_str(&std::fs::read_to_string(source.join("pack.yml")).unwrap()).unwrap();
    pack["version"] = json!("1.1.0");
    publish(&source, &[("new.yml", pack.to_string())]);
    let args = json!({"idempotency_key":"update-once"});
    let proposal = transport.call(json!(12), "pack_update", &args);
    approve(&transport, 13, &proposal);
    let revision = project.revision();
    let count = proposals(&project);
    std::fs::remove_file(source.join("catalog.json")).unwrap();
    std::fs::remove_file(source.join("new.yml")).unwrap();
    let retry = transport.call(json!(14), "pack_update", &args);
    assert!(data(&retry)["error"].is_null(), "{retry}");
    assert_eq!(
        data(&retry)["data"]["proposal_id"],
        data(&proposal)["data"]["proposal_id"],
        "{retry}"
    );
    assert_eq!(data(&retry)["data"]["status"], "applied", "{retry}");
    assert_eq!(project.revision(), revision);
    assert_eq!(proposals(&project), count);
}

#[test]
fn pack_parity_bare_configuration_includes_rule_overrides() {
    let (transport, project) = prepared("claude", &json!({"elicitation":{"form":{}}}));
    let before = project.revision();
    let form = transport.call(
        json!(10),
        "pack_configure",
        &json!({"reference":"acme/settings"}),
    );
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let mut values = values();
    let mut overridden = false;
    for (key, field) in form["params"]["requestedSchema"]["properties"]
        .as_object()
        .unwrap()
    {
        if field["title"]
            .as_str()
            .unwrap()
            .starts_with("Rule override:")
        {
            values[key] = json!(if overridden { "keep" } else { "off" });
            overridden = true;
        }
    }
    assert!(overridden);
    let proposal = transport.request(&answer(&form, "accept", values));
    assert!(data(&proposal)["error"].is_null(), "{proposal}");
    assert_eq!(project.revision(), before);
    approve(&transport, 11, &proposal);
    let config: Value = crate::policy::parse(
        &std::fs::read_to_string(
            std::path::Path::new(&project.review.project_root).join(".shield/config.yml"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        !config["packs"][0]["overrides"]
            .as_object()
            .unwrap()
            .is_empty()
    );
}
