use super::*;
use crate::{
    configuration::{Candidate, Evaluator},
    policy::{
        Scope,
        resolution::normalized::{Context, Input},
    },
};
use serde_json::json;

#[test]
fn windows_mcp_environment_refuses_case_collisions_before_launch_review() {
    let mut transport = Transport::Stdio {
        command: "acme-connector".into(),
        args: vec![],
        env: BTreeMap::from([("ACME_PROFILE".into(), "first".into())]),
    };
    assert!(transport.validate().is_ok());
    let Transport::Stdio { env, .. } = &mut transport else {
        unreachable!()
    };
    env.insert("acme_profile".into(), "second".into());
    assert_eq!(transport.validate().is_err(), cfg!(windows));
}

fn pack() -> String {
    json!({"schema_version":2,"kind":"pack","id":"acme/cloud","version":"1.0.0","description":"Acme cloud permissions","license":"MIT","maintainers":["Acme"],"engines":{"shield":"*"},
        "capabilities":["structured-rules-v1","argument-rules-v1","mcp-integrations-v1"],
        "mcp_integrations":{"cloud":{"transport":"http","fields":{"/url":{"exact":"https://cloud.example.com/mcp"}}}},
        "rules":[{"id":"cli","decision":"allow","conditions":{"domain":"argv","executable":"acme-cloud","arguments":{"kind":"any"}}},
            {"id":"read","decision":"allow","conditions":{"domain":"mcp","server":"cloud","tool":"inspect"}},
            {"id":"destroy","decision":"deny","conditions":{"domain":"mcp","server":"cloud","tool":"delete"}}]}).to_string()
}
fn connection() -> Value {
    json!({"transport":{"type":"http","url":"https://cloud.example.com/mcp"},"agents":{"claude":"my_cloud","codex":"another_cloud"},"packs":{"acme/cloud":"cloud"}})
}

fn pack_with_permissions(permissions: &Value) -> Value {
    let mut source: Value = policy::parse(&pack()).unwrap();
    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("mcp-tool-permissions-v1"));
    source["mcp_integrations"]["cloud"]["permissions"] = permissions.clone();
    source
}

/// The Claude-only form published packs use.
fn pack_with_claude_permissions(permissions: &Value) -> Value {
    let mut source: Value = policy::parse(&pack()).unwrap();
    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("claude-mcp-permissions-v1"));
    source["mcp_integrations"]["cloud"]["agents"] = json!({"claude":{"permissions":permissions}});
    source
}

#[test]
fn mcp_tool_permissions_require_capability_and_exact_unqualified_tools() {
    for (build, capability) in [
        (
            pack_with_permissions as fn(&Value) -> Value,
            "mcp-tool-permissions-v1",
        ),
        (pack_with_claude_permissions, "claude-mcp-permissions-v1"),
    ] {
        for permissions in [
            json!({}),
            json!({"*":"allow"}),
            json!({"image*":"ask"}),
            json!({"mcp__cloud__inspect":"deny"}),
            json!({"inspect(*)":"allow"}),
            json!({"inspect":["allow"]}),
            json!({"inspect":"prompt"}),
            json!({"inspect":{"loose":"deny","recommended":"ask","strict":"deny"}}),
        ] {
            let source = build(&permissions);
            assert!(
                policy::Pack::from_yaml(&source.to_string()).is_err(),
                "{permissions}"
            );
        }
        let mut source = build(&json!({"inspect":"allow"}));
        assert!(policy::Pack::from_yaml(&source.to_string()).is_ok());
        source["capabilities"]
            .as_array_mut()
            .unwrap()
            .retain(|cap| cap != capability);
        assert!(policy::Pack::from_yaml(&source.to_string()).is_err());
    }
    let limit = policy::rules::agent_outputs::MAX_TOOL_PERMISSIONS;
    for (count, admitted) in [(limit, true), (limit + 1, false)] {
        let tools: serde_json::Map<String, Value> = (0..count)
            .map(|index| (format!("tool_{index}"), json!("allow")))
            .collect();
        let source = pack_with_permissions(&Value::Object(tools));
        assert_eq!(
            policy::Pack::from_yaml(&source.to_string()).is_ok(),
            admitted,
            "{count} tools"
        );
    }
    let mut both = pack_with_permissions(&json!({"inspect":"allow"}));
    both["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("claude-mcp-permissions-v1"));
    both["mcp_integrations"]["cloud"]["agents"] =
        json!({"claude":{"permissions":{"delete":"deny"}}});
    assert!(policy::Pack::from_yaml(&both.to_string()).is_err());
}

#[test]
fn mcp_tool_permissions_reach_every_agent_and_claude_only_declarations_stay_claude_only() {
    let image = |source: Value| {
        Evaluator::new(vec![(
            Scope::Project,
            Candidate::from_yaml(&config(json!({"project-cloud":connection()})).to_string())
                .unwrap()
                .capture(&[source.to_string()], None)
                .unwrap(),
        )])
        .unwrap()
    };
    let expected = BTreeMap::from([("inspect".into(), policy::Decision::Allow)]);
    let neutral = image(pack_with_permissions(&json!({"inspect":"allow"})));
    let legacy = image(pack_with_claude_permissions(&json!({"inspect":"allow"})));
    for (image, codex) in [(&neutral, expected.clone()), (&legacy, BTreeMap::new())] {
        assert!(image.has_mcp_tool_permissions());
        let bound = &image.effective().mcp_connections()["project-cloud"];
        assert_eq!(
            image.mcp_tool_permissions(bound, "claude").unwrap(),
            expected
        );
        assert_eq!(image.mcp_tool_permissions(bound, "codex").unwrap(), codex);
        // The connection has no Gemini alias, so nothing is selected for it.
        assert!(
            image
                .mcp_tool_permissions(bound, "gemini")
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn mcp_tool_permissions_compile_decisions_and_conflicts_without_changing_call_rules() {
    let first = pack_with_permissions(&json!({"inspect":"deny","delete":"allow",
        "asked":"ask","both":"ask","overlap":"allow"}));
    let mut second = pack_with_claude_permissions(&json!({"both":"allow","overlap":"deny"}));
    second["id"] = json!("acme/other");
    let mut document = config(json!({"project-cloud":connection()}));
    document["packs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"acme/other","version":"1.0.0","path":"other.yml"}));
    let image = Evaluator::new(vec![(
        Scope::Project,
        Candidate::from_yaml(&document.to_string())
            .unwrap()
            .capture(&[first.to_string(), second.to_string()], None)
            .unwrap(),
    )])
    .unwrap();
    let restored = Evaluator::from_authenticated_compiled(image.compiled_bytes().to_vec()).unwrap();
    for image in [&image, &restored] {
        use policy::Decision::{Allow, Ask, Deny};
        let bound = &image.effective().mcp_connections()["project-cloud"];
        let expected = BTreeMap::from([
            ("inspect".into(), Deny),
            ("delete".into(), Allow),
            ("asked".into(), Ask),
            ("both".into(), Ask),
            ("overlap".into(), Deny),
        ]);
        assert_eq!(
            image.mcp_tool_permissions(bound, "claude").unwrap(),
            expected
        );
        let auto = Connection::observed("claude", "renamed", bound.transport.clone());
        assert_eq!(
            image.mcp_tool_permissions(&auto, "claude").unwrap(),
            expected
        );
        let mismatch = Connection::observed(
            "claude",
            "my_cloud",
            Transport::Http {
                url: "https://other.example.com/mcp".into(),
            },
        );
        assert!(
            image
                .mcp_tool_permissions(&mismatch, "claude")
                .unwrap()
                .is_empty()
        );
        assert_eq!(decide(image, "project-cloud", "inspect"), "allow");
        assert_eq!(decide(image, "project-cloud", "delete"), "deny");
    }
}
fn config(mcp: Value) -> Value {
    let mut document = json!({"schema_version":1,"packs":[{"id":"acme/cloud","version":"1.0.0","path":"pack.yml"}]});
    document["mcp"] = mcp;
    document
}
fn evaluator(document: &Value) -> Result<Evaluator, Error> {
    Evaluator::new(vec![(
        Scope::Project,
        Candidate::from_yaml(&document.to_string())?.capture(&[pack()], None)?,
    )])
}
fn decide(evaluator: &Evaluator, server: &str, tool: &str) -> Value {
    evaluator
        .evaluate_normalized(
            &Input::Mcp {
                server: server.into(),
                tool: tool.into(),
                arguments: json!({}),
                connection: None,
                original_input: json!({}),
            },
            &Context {
                cwd: crate::test_support::absolute("/acme").into_owned(),
                environment: None,
                working_files: None,
            },
            &crate::test_support::absolute("/acme"),
            None,
            "2026-01-01T00:00:00Z",
            &|| Ok(()),
        )
        .unwrap()["decision"]
        .clone()
}

#[test]
fn associated_mcp_rules_bind_to_project_identity_in_source_and_restored_plans() {
    let evaluator = evaluator(&config(json!({"project-cloud":connection()}))).unwrap();
    let restored =
        Evaluator::from_authenticated_compiled(evaluator.compiled_bytes().to_vec()).unwrap();
    for image in [&evaluator, &restored] {
        assert_eq!(decide(image, "project-cloud", "inspect"), "allow");
        assert_eq!(decide(image, "project-cloud", "delete"), "deny");
        assert_eq!(decide(image, "cloud", "inspect"), "ask");
        assert_eq!(decide(image, "my_cloud", "inspect"), "ask");
    }
}

#[test]
fn mcp_connections_packs_cannot_bypass_associations_with_exact_requests() {
    let mut source: Value = policy::parse(&pack()).unwrap();
    source["rules"].as_array_mut().unwrap().push(json!({"id":"unbound-exact","decision":"allow","conditions":{"domain":"exact_request",
        "input":{"kind":"mcp","server":"project-cloud","tool":"inspect","arguments":{},"original_input":{}},
        "context":{"cwd":crate::test_support::absolute("/acme"),"environment":null},"executable":null}}));
    assert!(matches!(
        policy::Pack::from_yaml(&source.to_string()),
        Err(Error::Contract(
            "pack MCP rules require integration-scoped mcp conditions"
        ))
    ));
}

#[test]
fn absent_and_disabled_mcp_leave_commands_working_without_mcp_allowances() {
    let mut disabled = connection();
    disabled["enabled"] = json!(false);
    for mcp in [json!({}), json!({"project-cloud":disabled})] {
        let image = evaluator(&config(mcp)).unwrap();
        assert_eq!(decide(&image, "project-cloud", "inspect"), "ask");
        let request = policy::Request {
            executable: "acme-cloud".into(),
            arguments: vec!["inspect".into()],
            cwd: crate::test_support::absolute("/acme").into_owned(),
            project: crate::test_support::absolute("/acme").into_owned(),
        };
        assert_eq!(
            image.evaluate(&request).unwrap().decision,
            policy::Decision::Allow
        );
    }
}

#[test]
fn mcp_connections_unassociated_matching_servers_use_active_pack_rules() {
    let mut unassociated = connection();
    unassociated["packs"] = json!({});
    let image = evaluator(&config(json!({"project-cloud":unassociated}))).unwrap();
    let restored = Evaluator::from_authenticated_compiled(image.compiled_bytes().to_vec()).unwrap();
    for image in [&image, &restored] {
        assert_eq!(decide(image, "project-cloud", "inspect"), "allow");
        assert_eq!(decide(image, "project-cloud", "delete"), "deny");
        assert_eq!(decide(image, "cloud", "inspect"), "ask");
    }
}

#[test]
fn automatic_mcp_matching_observations_cannot_cross_policy_revisions() {
    let mut config = config(json!({"project-cloud":connection()}));
    let first = evaluator(&config).unwrap();
    let observed = first
        .resolve_mcp(
            "project-cloud",
            first.effective().mcp_connections(),
            "project",
        )
        .unwrap();
    config["access_paths"] = json!({"deny_read":[".env"]});
    let second = evaluator(&config).unwrap();
    let root = crate::test_support::absolute("/acme");
    let request = policy::Request {
        executable: "shield:mcp".into(),
        arguments: vec![],
        cwd: root.to_string(),
        project: root.to_string(),
    };
    let input = Input::Mcp {
        server: "project-cloud".into(),
        tool: "inspect".into(),
        arguments: json!({}),
        connection: None,
        original_input: json!({}),
    };
    let context = Context {
        cwd: root.into_owned(),
        environment: None,
        working_files: None,
    };
    assert!(matches!(
        second.evaluate_resource_mcp(&request, &input, &context, Some(&observed), &|| Ok(())),
        Err(Error::Contract(
            "MCP observation belongs to another connection or policy revision"
        ))
    ));
}

#[test]
fn automatic_mcp_matching_composes_all_installed_packs_and_conflicting_mappings_refuse() {
    let mut first: Value = policy::parse(&pack()).unwrap();
    let mut second = first.clone();
    second["id"] = json!("acme/restrictions");
    second["rules"][1]["decision"] = json!("deny");
    let mut connection = connection();
    connection["packs"] = json!({});
    let config = json!({"schema_version":1,"packs":[
        {"id":"acme/cloud","version":"1.0.0","path":"first.yml"},
        {"id":"acme/restrictions","version":"1.0.0","path":"second.yml"}
    ],"mcp":{"my-project-server":connection}});
    let build = |first: &Value, second: &Value| {
        Evaluator::new(vec![(
            Scope::Project,
            Candidate::from_yaml(&config.to_string())
                .unwrap()
                .capture(&[first.to_string(), second.to_string()], None)
                .unwrap(),
        )])
        .unwrap()
    };
    let image = build(&first, &second);
    let restored = Evaluator::from_authenticated_compiled(image.compiled_bytes().to_vec()).unwrap();
    for image in [&image, &restored] {
        assert_eq!(decide(image, "my-project-server", "inspect"), "deny");
    }
    for (source, pointer) in [(&mut first, "/command"), (&mut second, "/different")] {
        source["capabilities"]
            .as_array_mut()
            .unwrap()
            .push(json!("mcp-command-fields-v1"));
        source["mcp_integrations"]["cloud"]["command_fields"] =
            json!({"inspect":{"executable":"acme-cloud","pointer":pointer,"encoding":"argv-v1"}});
    }
    let image = build(&first, &second);
    assert!(
        image
            .resolve_mcp(
                "my-project-server",
                image.effective().mcp_connections(),
                "project"
            )
            .is_err()
    );
}

#[test]
fn mcp_precondition_binding_drops_only_unavailable_server_alternatives() {
    let source = multi_integration_gate(&json!([
        {"server":"cloud","fields":{"/mode":{"text":"read"}}},
        {"server":"spare","fields":{"/mode":{"text":"backup"}}},
        {"fields":{"/mode":{"text":"universal"}}}
    ]));
    let mut spare = connection();
    spare["packs"] = json!({"acme/cloud":"spare"});
    spare["agents"] = json!({"claude":"my_spare","codex":"another_spare"});
    let mut disabled = spare.clone();
    disabled["enabled"] = json!(false);
    let mut unbound = spare.clone();
    unbound["agents"] = json!({});
    for inactive in [None, Some(disabled), Some(unbound)] {
        // The active project's ID intentionally equals the unavailable pack
        // integration name: leaving the original selector could grant access.
        let mut mcp = json!({"spare":connection()});
        if let Some(connection) = inactive {
            mcp["project-spare"] = connection;
        }
        let image = gate_image(&source, mcp);
        let restored =
            Evaluator::from_authenticated_compiled(image.compiled_bytes().to_vec()).unwrap();
        for image in [&image, &restored] {
            assert_eq!(gate_decision(image, "spare", "read"), "allow");
            assert_eq!(gate_decision(image, "spare", "universal"), "allow");
            assert_eq!(gate_decision(image, "spare", "backup"), "deny");
            assert_eq!(gate_decision(image, "project-spare", "backup"), "ask");
            assert_cli_still_allowed(image);
        }
    }
    let image = gate_image(&source, json!({"spare":connection(),"project-spare":spare}));
    assert_eq!(gate_decision(&image, "project-spare", "backup"), "allow");
    assert_eq!(gate_decision(&image, "spare", "backup"), "deny");
}

#[test]
fn mcp_precondition_binding_keeps_empty_active_gate_unmet_in_compiled_plans() {
    let mut source = multi_integration_gate(&json!([{"server":"spare"}]));
    let image = gate_image(&source, json!({"spare":connection()}));
    let restored = Evaluator::from_authenticated_compiled(image.compiled_bytes().to_vec()).unwrap();
    for image in [&image, &restored] {
        assert_eq!(gate_decision(image, "spare", "read"), "deny");
        assert_cli_still_allowed(image);
    }
    // An absent gate scope contributes nothing, even if no alternative binds.
    let image = gate_image(&source, json!({}));
    assert_eq!(gate_decision(&image, "spare", "read"), "ask");
    assert_cli_still_allowed(&image);
    // Only binding may produce this empty normalized form; source still requires
    // at least one alternative and cannot opt into an internal representation.
    source["preconditions"][0]["requires_any"] = json!([]);
    assert!(policy::Pack::from_yaml(&source.to_string()).is_err());
}

fn multi_integration_gate(alternatives: &Value) -> Value {
    let mut source: Value = policy::parse(&pack()).unwrap();
    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("preconditions-v1"));
    source["mcp_integrations"]["spare"] = source["mcp_integrations"]["cloud"].clone();
    source["rules"].as_array_mut().unwrap().push(json!({"id":"spare-read","decision":"allow","conditions":{"domain":"mcp","server":"spare","tool":"inspect"}}));
    source["preconditions"] = json!([{"id":"connector-gate","conditions":{"domain":"mcp","server":{"one_of":["cloud","spare"]},"tool":"inspect"},
        "requires_any":alternatives,"on_unmet":{"decision":"deny"}}]);
    source
}

fn gate_image(source: &Value, connections: Value) -> Evaluator {
    let snapshot = Candidate::from_yaml(&config(connections).to_string())
        .unwrap()
        .capture(&[source.to_string()], None)
        .unwrap();
    Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap()
}

fn gate_decision(image: &Evaluator, server: &str, mode: &str) -> Value {
    image
        .evaluate_normalized(
            &Input::Mcp {
                server: server.into(),
                tool: "inspect".into(),
                arguments: json!({"mode":mode}),
                connection: None,
                original_input: json!({}),
            },
            &Context {
                cwd: crate::test_support::absolute("/acme").into_owned(),
                environment: None,
                working_files: None,
            },
            &crate::test_support::absolute("/acme"),
            None,
            "2026-01-01T00:00:00Z",
            &|| Ok(()),
        )
        .unwrap()["decision"]
        .clone()
}

fn assert_cli_still_allowed(image: &Evaluator) {
    let request = policy::Request {
        executable: "acme-cloud".into(),
        arguments: vec!["inspect".into()],
        cwd: crate::test_support::absolute("/acme").into_owned(),
        project: crate::test_support::absolute("/acme").into_owned(),
    };
    assert_eq!(
        image.evaluate(&request).unwrap().decision,
        policy::Decision::Allow
    );
}

#[test]
fn local_connection_replacements_round_trip_and_refuse_wrong_associations() {
    let shared = config(json!({"project-cloud":connection()})).to_string();
    let mut local_connection = connection();
    local_connection["enabled"] = json!(false);
    let local = json!({"schema_version":1,"mcp":{"project-cloud":local_connection}}).to_string();
    let merged = crate::configuration::layers::merge(&shared, Some(&local)).unwrap();
    let candidate = Candidate::from_yaml(&merged).unwrap();
    let snapshot = candidate.capture(&[pack()], None).unwrap();
    let image = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
    assert_eq!(decide(&image, "project-cloud", "inspect"), "ask");
    let (shared_again, local_again) =
        crate::configuration::layers::split(&merged, (Some(&shared), Some(&local))).unwrap();
    let restored =
        crate::configuration::layers::merge(&shared_again, local_again.as_deref()).unwrap();
    assert_eq!(
        policy::parse::<Value>(&merged).unwrap(),
        policy::parse::<Value>(&restored).unwrap()
    );
    let mut wrong = connection();
    wrong["transport"]["url"] = json!("https://other.example.com/mcp");
    assert!(evaluator(&config(json!({"project-cloud":wrong}))).is_err());
    let mut missing = connection();
    missing["packs"] = json!({"acme/absent":"cloud"});
    assert!(evaluator(&config(json!({"project-cloud":missing}))).is_err());
}

#[test]
fn project_only_mcp_rules_need_no_pack_and_alias_collisions_refuse() {
    let rules=json!({"schema_version":1,"kind":"custom","capabilities":["structured-rules-v1"],"rules":[{"id":"inspect","decision":"allow","conditions":{"domain":"mcp","server":"project-cloud","tool":"inspect"}}]}).to_string();
    let candidate=Candidate::from_yaml(&json!({"schema_version":1,"packs":[],"rules":"rules.yml","mcp":{"project-cloud":{"transport":{"type":"http","url":"https://cloud.example.com/mcp"},"agents":{"codex":"cloud"}}}}).to_string()).unwrap();
    let image = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&rules)).unwrap(),
    )])
    .unwrap();
    assert_eq!(decide(&image, "project-cloud", "inspect"), "allow");
    assert!(
        Candidate::from_yaml(
            &config(json!({"first":connection(),"second":connection()})).to_string()
        )
        .is_err()
    );
    for alias in ["acme_", "acme__shadow", "Acme", "acme--cloud", "shield"] {
        let mut ambiguous = connection();
        ambiguous["agents"] = json!({"codex":alias});
        assert!(Candidate::from_yaml(&config(json!({"cloud":ambiguous})).to_string()).is_err());
    }
    let mut hyphenated = connection();
    hyphenated["agents"] = json!({"codex":"acme-cloud", "claude":"acme-cloud"});
    assert!(Candidate::from_yaml(&config(json!({"cloud":hyphenated.clone()})).to_string()).is_ok());
    let mut collision = connection();
    collision["agents"] = json!({"codex":"acme_cloud"});
    assert!(
        Candidate::from_yaml(&config(json!({"first":hyphenated,"second":collision})).to_string())
            .is_err()
    );
    let mut spoofed = connection();
    spoofed["local"] = json!(true);
    let image = evaluator(&config(json!({"cloud":spoofed}))).unwrap();
    assert!(!image.effective().mcp_connections()["cloud"].local);
}

#[test]
fn mcp_defaults_validation_rejects_bad_shapes_before_any_project_binding() {
    for (kind, invalid) in [
        ("string", json!(42)),
        ("string", json!(["acme-private-value"])),
        ("list", json!({"setting":"setting"})),
        ("boolean", json!({"setting":"setting"})),
    ] {
        let mut source: Value = policy::parse(&pack()).unwrap();
        source["capabilities"]
            .as_array_mut()
            .unwrap()
            .push(json!("settings-v1"));
        let mut declaration = json!({"type":kind,"description":"Connector setting"});
        if kind == "list" {
            declaration["items"] = json!({"type":"string"});
        }
        source["settings"] = json!({"setting":declaration});
        source["mcp_integrations"]["cloud"] = json!({"transport":"stdio","fields":{"/command":{"exact":"acme-connector"}},
            "defaults":{"type":"stdio","command":"acme-connector","env":{"OPTIONAL":{"setting":"setting"},"X":invalid}}});
        // OPTIONAL is unset: ordinary resolution would discard these defaults.
        let error = policy::Pack::from_yaml(&source.to_string())
            .err()
            .expect("invalid defaults must fail pack admission");
        assert!(
            matches!(&error, Error::McpDefaults { integration, settings, .. }
            if integration == "cloud" && settings == &["setting"]),
            "{error}"
        );
        assert!(!error.to_string().contains("acme-private-value"));
    }
    // Static defaults use the same named diagnostic, without inventing a setting.
    let mut source: Value = policy::parse(&pack()).unwrap();
    source["mcp_integrations"]["cloud"] = json!({"transport":"stdio","fields":{"/command":{"exact":"acme-connector"}},
        "defaults":{"type":"stdio","command":"acme-connector","env":{"X":42}}});
    let error = policy::Pack::from_yaml(&source.to_string()).err().unwrap();
    assert!(
        matches!(&error, Error::McpDefaults { integration, settings, .. }
        if integration == "cloud" && settings.is_empty()),
        "{error}"
    );
}

#[test]
fn mcp_defaults_validation_accepts_typed_lists_and_unbound_endpoint_strings() {
    let mut source: Value = policy::parse(&pack()).unwrap();
    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("settings-v1"));
    source["settings"] = json!({"args":{"type":"list","description":"Connector arguments","items":{"type":"string"}}});
    source["mcp_integrations"]["cloud"] = json!({"transport":"stdio","fields":{"/command":{"exact":"acme-connector"}},
        "defaults":{"type":"stdio","command":"acme-connector","args":{"setting":"args"}}});
    assert!(policy::Pack::from_yaml(&source.to_string()).is_ok());
    let binding = policy::Binding {
        settings: std::collections::BTreeMap::from([(
            "args".into(),
            json!(["--profile", "acme-ro"]),
        )]),
        ..Default::default()
    };
    let bound = policy::Pack::from_yaml_bound(&source.to_string(), &binding, false).unwrap();
    assert_eq!(
        bound.mcp_default("cloud").unwrap(),
        Transport::Stdio {
            command: "acme-connector".into(),
            args: vec!["--profile".into(), "acme-ro".into()],
            env: BTreeMap::new()
        }
    );
    source["settings"] = json!({"endpoint":{"type":"string","description":"Cloud endpoint"}});
    source["mcp_integrations"]["cloud"] = json!({"transport":"http","fields":{"/url":{"exact":"https://cloud.example.com/mcp"}},
        "defaults":{"type":"http","url":{"setting":"endpoint"}}});
    assert!(policy::Pack::from_yaml(&source.to_string()).is_ok());
    let binding = policy::Binding {
        settings: std::collections::BTreeMap::from([(
            "endpoint".into(),
            json!("https://cloud.example.com/mcp"),
        )]),
        ..Default::default()
    };
    assert!(policy::Pack::from_yaml_bound(&source.to_string(), &binding, false).is_ok());
}

#[test]
fn defaults_use_typed_pack_values_and_local_sources_remain_local() {
    let mut source: Value = policy::parse(&pack()).unwrap();
    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("settings-v1"));
    source["settings"] = json!({"endpoint":{"type":"string","description":"Cloud endpoint","default":"https://cloud.example.com/mcp"}});
    source["mcp_integrations"]["cloud"]["defaults"] =
        json!({"type":"http","url":{"setting":"endpoint"}});
    let mut document = config(json!({"project-cloud":connection()}));
    document["mcp"]["project-cloud"]["transport"] =
        json!({"type":"defaults","pack":"acme/cloud","integration":"cloud"});
    let build = |doc: &Value| {
        Evaluator::new(vec![(
            Scope::Project,
            Candidate::from_yaml(&doc.to_string())
                .unwrap()
                .capture(&[source.to_string()], None)
                .unwrap(),
        )])
        .unwrap()
    };
    let image = build(&document);
    assert_eq!(
        image.effective().mcp_connections()["project-cloud"].transport,
        Transport::Http {
            url: "https://cloud.example.com/mcp".into()
        }
    );
    assert!(!image.effective().mcp_connections()["project-cloud"].local);
    document["packs"][0]["local"] =
        json!({"settings":{"endpoint":"https://cloud.example.com/mcp"}});
    assert!(build(&document).effective().mcp_connections()["project-cloud"].local);
    source["settings"]["endpoint"]
        .as_object_mut()
        .unwrap()
        .remove("default");
    // Unset optional defaults cannot prevent command-only use of a pack.
    assert!(
        Candidate::from_yaml(&config(json!({})).to_string())
            .unwrap()
            .capture(&[source.to_string()], None)
            .is_ok()
    );
    assert!(Candidate::from_yaml(&config(json!({"project-cloud":{"transport":{"type":"defaults","pack":"acme/cloud","integration":"cloud"},"packs":{"acme/cloud":"cloud"}}})).to_string()).unwrap().capture(&[source.to_string()],None).is_err());
}

fn custom_image(connection: Value, rules: Value, capabilities: Value) -> Evaluator {
    let mut source = json!({"schema_version":1,"kind":"custom"});
    source["capabilities"] = capabilities;
    source["rules"] = rules;
    let source = source.to_string();
    let mut config = json!({"schema_version":1,"packs":[],"rules":"rules.yml","mcp":{}});
    config["mcp"]["cloud"] = connection;
    let config = config.to_string();
    Evaluator::new(vec![(
        Scope::Project,
        Candidate::from_yaml(&config)
            .unwrap()
            .capture(&[], Some(&source))
            .unwrap(),
    )])
    .unwrap()
}

#[test]
fn command_mapping_keeps_outer_and_inner_restrictions_and_unknown_remote_paths() {
    let image = custom_image(
        json!({"transport":{"type":"http","url":"https://cloud.example.com/mcp"},"agents":{"codex":"acme"},
        "command_fields":{"call":{"executable":"acme","pointer":"/command","encoding":"posix-literal-v1"}}}),
        json!([
            {"id":"outer","decision":"allow","conditions":{"domain":"mcp","server":"cloud","tool":"call"}},
            {"id":"region","decision":"deny","conditions":{"domain":"mcp","server":"cloud","tool":"call","fields":{"/region":{"exact":"blocked"}}}},
            {"id":"read","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["inspect","a b"]}}},
            {"id":"delete","decision":"deny","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["delete"]}}},
            {"id":"exact-local","decision":"allow","conditions":{"domain":"exact_request","input":{"kind":"argv","executable":"acme","arguments":["exact"],"original_input":{}},"context":{"cwd":crate::test_support::absolute("/acme"),"environment":null},"executable":null}},
            {"id":"folder","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["local"]},"cwd":{"exact":{"root":"project"}}}}
        ]),
        json!(["structured-rules-v1", "argument-rules-v1", "location-v1"]),
    );
    for (command, region, expected) in [
        ("acme inspect 'a b'", "allowed", "allow"),
        ("acme inspect 'a b'", "blocked", "deny"),
        ("acme delete all", "allowed", "deny"),
        ("other inspect 'a b'", "allowed", "ask"),
        ("acme inspect $(whoami)", "allowed", "ask"),
        ("acme inspect a; acme delete all", "allowed", "ask"),
        ("acme local report", "allowed", "ask"),
        ("acme exact", "allowed", "ask"),
    ] {
        let result = image
            .evaluate_normalized(
                &Input::Mcp {
                    server: "cloud".into(),
                    tool: "call".into(),
                    arguments: json!({"command":command,"region":region}),
                    connection: None,
                    original_input: json!({}),
                },
                &Context {
                    cwd: crate::test_support::absolute("/acme").into_owned(),
                    environment: None,
                    working_files: None,
                },
                &crate::test_support::absolute("/acme"),
                None,
                "2026-01-01T00:00:00Z",
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(result["decision"], expected, "{command}: {result}");
    }
    let mapping = CommandField {
        executable: "acme".into(),
        pointer: "/command".into(),
        encoding: "argv-v1".into(),
    };
    assert_eq!(
        mapping
            .arguments(&json!({"command":["acme","inspect","a b"]}))
            .unwrap(),
        ["inspect", "a b"]
    );
    assert!(
        mapping
            .arguments(&json!({"command":["acme",null]}))
            .is_err()
    );
}

#[test]
fn command_mapping_decides_the_command_a_wrapper_launches() {
    let image = custom_image(
        json!({"transport":{"type":"http","url":"https://cloud.example.com/mcp"},"agents":{"codex":"acme"},
        "command_fields":{"call":{"executable":"env","pointer":"/command","encoding":"posix-literal-v1"}}}),
        json!([
            {"id":"outer","decision":"allow","conditions":{"domain":"mcp","server":"cloud","tool":"call"}},
            {"id":"env","decision":"allow","conditions":{"domain":"argv","executable":"env","arguments":{"kind":"any"}}},
            {"id":"read","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["inspect"]}}},
            {"id":"delete","decision":"deny","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["delete"]}}}
        ]),
        json!(["structured-rules-v1", "argument-rules-v1"]),
    );
    let cwd = crate::test_support::absolute("/acme");
    for (command, expected) in [
        ("env A=1 acme delete all", "deny"),
        // The remote working folder is unknown, so the launch asks.
        ("env A=1 acme inspect", "ask"),
    ] {
        let result = image
            .evaluate_normalized(
                &Input::Mcp {
                    server: "cloud".into(),
                    tool: "call".into(),
                    arguments: json!({"command":command}),
                    connection: None,
                    original_input: json!({}),
                },
                &Context {
                    cwd: cwd.clone().into_owned(),
                    environment: None,
                    working_files: None,
                },
                &cwd,
                None,
                "2026-01-01T00:00:00Z",
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(result["decision"], expected, "{command}: {result}");
    }
}

#[test]
fn mandatory_fields_fail_closed_with_safe_field_evidence() {
    let mut source: Value = policy::parse(&pack()).unwrap();
    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("preconditions-v1"));
    source["preconditions"] = json!([{"id":"required-region","conditions":{"domain":"mcp","server":"cloud","tool":"inspect"},
        "requires_any":[{"fields":{"/region":{"text":"acme-region"}}}],"on_unmet":{"decision":"deny"}}]);
    let document = config(json!({"project-cloud":connection()}));
    let image = Evaluator::new(vec![(
        Scope::Project,
        Candidate::from_yaml(&document.to_string())
            .unwrap()
            .capture(&[source.to_string()], None)
            .unwrap(),
    )])
    .unwrap();
    for (arguments, expected) in [
        (json!({}), "deny"),
        (json!({"region":null}), "deny"),
        (json!({"region":"private-value"}), "deny"),
        (json!({"region":"acme-region"}), "allow"),
    ] {
        let result = image
            .evaluate_normalized(
                &Input::Mcp {
                    server: "project-cloud".into(),
                    tool: "inspect".into(),
                    arguments,
                    connection: None,
                    original_input: json!({}),
                },
                &Context {
                    cwd: crate::test_support::absolute("/acme").into_owned(),
                    environment: None,
                    working_files: None,
                },
                &crate::test_support::absolute("/acme"),
                None,
                "2026-01-01T00:00:00Z",
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(result["decision"], expected, "{result}");
        if expected == "deny" {
            let evidence = &result["explanation"]["requirement_checks"][0]["evidence"];
            assert_eq!(evidence["fields"][0]["pointer"], "/region", "{result}");
            assert_eq!(evidence["fields"][0]["source"], "request");
            assert!(!evidence.to_string().contains("private-value"));
        }
    }
}

#[test]
fn mcp_field_evidence_omits_expected_values_from_sensitive_effective_sources() {
    let expected = "tok-acme-sensitive-fixture";
    let image = custom_image(
        json!({"transport":{"type":"stdio","command":"acme-connector","env":{"ACME_PROFILE":"acme-ro"}},"agents":{"codex":"acme"},
            "effective_fields":{"profile":{"argument":"/credentials/token","default":"/env/ACME_PROFILE"}}}),
        json!([{"id":"field","decision":"allow","conditions":{"domain":"mcp","server":"cloud","tool":"inspect"},
            "requirements":{"connection":{"/effective/profile":{"text":expected}}},"on_unmet":{"decision":"deny"}}]),
        json!([
            "structured-rules-v1",
            "requirements-v1",
            "mcp-connection-facts-v1"
        ]),
    );
    for (arguments, sensitive) in [
        (json!({"credentials":{"token":"different"}}), true),
        (json!({}), false),
    ] {
        let result = image
            .evaluate_normalized(
                &Input::Mcp {
                    server: "cloud".into(),
                    tool: "inspect".into(),
                    arguments,
                    connection: None,
                    original_input: json!({}),
                },
                &Context {
                    cwd: crate::test_support::absolute("/acme").into_owned(),
                    environment: None,
                    working_files: None,
                },
                &crate::test_support::absolute("/acme"),
                None,
                "2026-01-01T00:00:00Z",
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(result["decision"], "deny");
        let field = &result["explanation"]["requirement_checks"][0]["evidence"]["fields"][0];
        assert_eq!(field["pointer"], "/effective/profile");
        assert_eq!(field.get("expected").is_none(), sensitive, "{result}");
        if sensitive {
            assert_eq!(field["evidence_pointer"], "/credentials/token");
            assert!(!result.to_string().contains(expected), "{result}");
            assert!(
                !crate::agent_message::detail(&result["explanation"])
                    .unwrap()
                    .contains(expected)
            );
        }
    }
}

#[test]
fn model_supplied_connection_facts_are_rejected() {
    assert!(serde_json::from_value::<Input>(json!({"kind":"mcp","server":"cloud","tool":"inspect","arguments":{},"connection":{"transport":{"env":{"AWS_PROFILE":"acme-ro"}}},"original_input":{}})).is_err());
}

#[test]
fn mcp_connections_exact_request_binds_submitted_input_without_internal_facts() {
    let image = custom_image(
        json!({"transport":{"type":"http","url":"https://cloud.example.com/mcp"},"agents":{"codex":"acme"}}),
        json!([{"id":"exact","decision":"allow","conditions":{"domain":"exact_request",
            "input":{"kind":"mcp","server":"cloud","tool":"inspect","arguments":{},"original_input":{}},
            "context":{"cwd":crate::test_support::absolute("/acme"),"environment":null},"executable":null}}]),
        json!(["structured-rules-v1"]),
    );
    assert_eq!(decide(&image, "cloud", "inspect"), "allow");
    assert_eq!(decide(&image, "cloud", "delete"), "ask");
}

#[test]
fn mcp_connections_effective_fields_distinguish_known_defaults_and_explicit_invalid_values() {
    let image = custom_image(
        json!({"transport":{"type":"stdio","command":"acme-connector","env":{"ACME_PROFILE":"acme-ro"}},"agents":{"codex":"acme"},
        "effective_fields":{"profile":{"argument":"/profile","default":"/env/ACME_PROFILE"}}}),
        json!([{ "id":"read","decision":"allow","conditions":{"domain":"mcp","server":"cloud","tool":"inspect"},
            "requirements":{"connection":{"/effective/profile":{"text":"acme-ro"}}},"on_unmet":{"decision":"deny"}}]),
        json!([
            "structured-rules-v1",
            "requirements-v1",
            "mcp-connection-facts-v1"
        ]),
    );
    for (arguments, expected, source) in [
        (json!({}), "allow", "reviewed-connection"),
        (json!({"profile":"acme-ro"}), "allow", "request"),
        (json!({"profile":"acme-admin"}), "deny", "request"),
        (json!({"profile":null}), "deny", "request"),
    ] {
        let result = image
            .evaluate_normalized(
                &Input::Mcp {
                    server: "cloud".into(),
                    tool: "inspect".into(),
                    arguments,
                    connection: None,
                    original_input: json!({}),
                },
                &Context {
                    cwd: crate::test_support::absolute("/acme").into_owned(),
                    environment: None,
                    working_files: None,
                },
                &crate::test_support::absolute("/acme"),
                None,
                "2026-01-01T00:00:00Z",
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(result["decision"], expected, "{result}");
        assert_eq!(
            result["normalized_request"]["connection"]["evidence_sources"]["profile"]["source"],
            source
        );
    }
}
