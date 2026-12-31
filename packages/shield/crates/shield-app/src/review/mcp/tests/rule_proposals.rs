//! Bounded command rules and command/URL proposals preserve activation boundaries.
use super::*;

#[test]
fn local_rule_inspection_and_wrong_layer_removal_are_actionable() {
    use assert_fs::prelude::*;
    let (root, context, connection) = fixture();
    root.child(".shield/config.local.yml")
        .write_str("schema_version: 1\nrules: rules.local.yml\n")
        .unwrap();
    let rule = json!({"id":"acme-personal","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["personal"]}}});
    root.child(".shield/rules.local.yml")
        .write_str(
            &crate::policy::rules::document(std::slice::from_ref(&rule))
                .unwrap()
                .to_string(),
        )
        .unwrap();
    let listed = invoke(
        &context,
        &connection,
        "rule_list",
        json!({"rule_ref":{"scope":"custom","rule_id":"acme-personal"}}),
    );
    assert_eq!(listed["error"], Value::Null, "{listed}");
    assert_eq!(listed["data"]["layer"], "local", "{listed}");
    for change in [
        json!({"kind":"rule_remove","layer":"project","rule_id":"acme-personal"}),
        json!({"kind":"rule_edit","layer":"project","rule_id":"acme-personal","rule":rule}),
    ] {
        let mut arguments =
            serde_json::to_value(crate::review::tests::input("wrong-layer")).unwrap();
        arguments
            .as_object_mut()
            .unwrap()
            .retain(|_, value| !value.is_null());
        arguments["change"] = change;
        let result = invoke(&context, &connection, "policy_propose", arguments);
        assert_eq!(result["error"]["code"], "invalid_input", "{result}");
        for text in ["acme-personal", "project", "local"] {
            assert!(
                result["error"]["message"].as_str().unwrap().contains(text),
                "{result}"
            );
        }
    }
}

#[test]
fn policy_propose_checks_command_environment_in_both_shell_forms() {
    let (root, context, connection) = fixture();
    std::fs::create_dir(root.path().join("fixtures")).unwrap();
    let checkpoint = || Store::open(root.path()).unwrap().read_checkpoint().unwrap();
    let before = checkpoint().policy_revision;
    let rule = json!({
        "id":"checked-fixture-command","decision":"allow",
        "conditions":{"domain":"argv","executable":"acme",
            "arguments":{"kind":"sequence","prefix":[{"one_of":["test","verify"]}],"rest":{"kind":"none"}}},
        "requirements":{"command_environment":{
            "ACME_MODE":{"exact":"fixture"},
            "ACME_REGISTRY":{"within":{"root":"read"}}
        }},
        "on_unmet":{"decision":"ask"}
    });
    let mut checks = Vec::new();
    for launcher in ["", "env "] {
        for (command, expected) in [
            (
                "ACME_MODE=fixture ACME_REGISTRY=fixtures acme test",
                "allow",
            ),
            (
                "ACME_MODE=fixture ACME_REGISTRY=fixtures acme verify",
                "allow",
            ),
            ("ACME_MODE=fixture ACME_REGISTRY=../ acme test", "ask"),
            ("ACME_MODE=other acme test", "ask"),
            ("ACME_MODE=fixture OTHER=1 acme test", "ask"),
            ("ACME_TOKEN=private-marker acme test", "ask"),
        ] {
            let source = format!("{launcher}{command}");
            checks.push(json!({"input":{"kind":"shell","source":source,"dialect":"bash",
                "original_input":{"command":source}},"context":{"cwd":root.path()},"expected":expected}));
        }
    }
    let input = json!({"change":{"kind":"rule_add","rule":rule},"command_checks":checks});
    let schemas = tools();
    let schema = &schemas["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "policy_propose")
        .unwrap()["inputSchema"];
    canonic_mcp_kit::schema::validate(schema, &input).unwrap();
    let mut invalid = input.clone();
    invalid["change"]["rule"]["requirements"]["command_environment"]["ACME_REGISTRY"]["within"]["root"] =
        json!("write");
    assert!(canonic_mcp_kit::schema::validate(schema, &invalid).is_err());
    let mut invalid = input.clone();
    invalid["change"]["rule"]["conditions"] =
        json!({"domain":"file","action":"read","sources":{"all":{"within":{"root":"project"}}}});
    assert!(canonic_mcp_kit::schema::validate(schema, &invalid).is_err());

    let mut mismatch = input.clone();
    mismatch["command_checks"][0]["expected"] = json!("deny");
    let refused = invoke(&context, &connection, "policy_propose", mismatch);
    assert!(refused["error"].is_object(), "{refused}");
    let mut duplicate = input.clone();
    duplicate["command_checks"]
        .as_array_mut()
        .unwrap()
        .retain(|check| {
            !check["input"]["source"]
                .as_str()
                .unwrap()
                .ends_with("acme verify")
        });
    let refused = invoke(&context, &connection, "policy_propose", duplicate);
    assert!(refused["error"].is_object(), "{refused}");
    // Argv samples through env count the command they launch, too.
    let launched = |assignment: &str, expected: &str| {
        json!({"input":{"kind":"argv","executable":"env","arguments":[assignment,"acme","test"],
            "original_input":{}},"context":{"cwd":root.path()},"expected":expected})
    };
    let mut same_command = input.clone();
    same_command["command_checks"] = json!([
        launched("ACME_MODE=fixture", "allow"),
        launched("ACME_REGISTRY=fixtures", "allow"),
        launched("ACME_MODE=other", "ask"),
    ]);
    let refused = invoke(&context, &connection, "policy_propose", same_command);
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("two different allowed argument vectors"),
        "{refused}"
    );

    let proposed = invoke(&context, &connection, "policy_propose", input);
    assert_eq!(proposed["data"]["status"], "pending", "{proposed}");
    let reviewed = proposed["data"]["comparison"]["command_checks"]
        .as_array()
        .unwrap();
    assert_eq!(reviewed.len(), 12);
    assert_eq!(
        reviewed[0]["source"],
        "ACME_MODE=fixture ACME_REGISTRY=fixtures acme test"
    );
    assert_eq!(
        reviewed[6]["source"],
        "env ACME_MODE=fixture ACME_REGISTRY=fixtures acme test"
    );
    assert!(!proposed.to_string().contains("private-marker"));
    assert_eq!(checkpoint().policy_revision, before);
}

#[test]
fn policy_propose_counts_shell_fetches_a_web_rule_allows() {
    let (root, context, connection) = fixture();
    let rule = json!({"id":"allow-registry","decision":"allow","conditions":{"domain":"web",
        "action":"fetch","method":{"one_of":["GET","HEAD"]},
        "url":{"schemes":["https"],"hosts":["registry.example.com"]},
        "request_fields":{"/client":{"exact":"shell"},"/redirects":{"exact":"none"}}}});
    let check = |input: Value, expected: &str| json!({"input":input,"context":{"cwd":root.path()},"expected":expected});
    let shell = |source: &str, expected: &str| {
        check(
            json!({"kind":"shell","source":source,"dialect":"bash","original_input":{}}),
            expected,
        )
    };
    let propose = |checks: Value| {
        invoke(
            &context,
            &connection,
            "policy_propose",
            json!({"change":{"kind":"rule_add","rule":rule},"command_checks":checks}),
        )
    };
    let boundary = shell("curl -s https://other.example.com/", "ask");
    let proposed = propose(json!([
        shell("curl -s https://registry.example.com/one", "allow"),
        shell("curl -I https://registry.example.com/two", "allow"),
        boundary,
    ]));
    assert_eq!(proposed["data"]["status"], "pending", "{proposed}");

    // Two spellings of one command are still one vector.
    let repeated = propose(json!([
        shell("curl -s https://registry.example.com/one", "allow"),
        shell("curl -s 'https://registry.example.com/one'", "allow"),
        boundary,
    ]));
    assert!(
        repeated["error"]["message"]
            .as_str()
            .is_some_and(|text| text.contains("two different allowed argument vectors")),
        "{repeated}"
    );

    let argv = |path: &str| {
        check(
            json!({"kind":"argv","executable":"curl","original_input":{},
                "arguments":["-s", format!("https://registry.example.com/{path}")]}),
            "allow",
        )
    };
    let refused = propose(json!([argv("one"), argv("two"), boundary]));
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|text| text.contains("Use a Bash or POSIX shell sample")),
        "{refused}"
    );
}

#[cfg(unix)]
#[test]
fn policy_propose_checks_absolute_executables_and_explicit_environment() {
    let (root, mut context, connection) = fixture();
    let executable = format!("{}/tools/target/debug/acme-check", context.project_root);
    std::fs::create_dir_all(Path::new(&executable).parent().unwrap()).unwrap();
    std::fs::write(&executable, "fixture only").unwrap();
    std::fs::create_dir(root.path().join("fixtures")).unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let outside_fixture = outside
        .path()
        .canonicalize()
        .unwrap()
        .join("private-fixture-marker");
    std::fs::create_dir(&outside_fixture).unwrap();
    let inherited = |argument, expected| {
        json!({
            "input":{"kind":"argv","executable":executable,"arguments":[argument],"original_input":{}},
            "context":{"cwd":root.path(),"environment":{"ACME_FIXTURES":outside_fixture}},"expected":expected
        })
    };
    let assigned = |launch, directory: &Path, argument, expected| {
        let source = format!(
            "{launch}ACME_FIXTURES='{}' '{executable}' {argument}",
            directory.display()
        );
        json!({"input":{"kind":"shell","source":source,"dialect":"bash","original_input":{"command":source}},
            "context":{"cwd":root.path()},"expected":expected})
    };
    let input = |selector, outside: &Path, outside_expected| {
        json!({
            "change":{"kind":"rule_add","rule":{
                "id":"acme-fixture-check","decision":"allow",
                "conditions":{"domain":"argv","executable":selector,
                    "arguments":{"kind":"sequence","prefix":[{"one_of":["test","verify"]}],"rest":{"kind":"none"}}},
                "requirements":{"command_environment":{"ACME_FIXTURES":{"within":{"root":"read"}}}},
                "on_unmet":{"decision":"deny","message":"private-authored-guidance"}}},
            "command_checks":[
                inherited("test", "allow"),
                inherited("other", "ask"),
                assigned("", Path::new("fixtures"), "test", "allow"),
                assigned("env ", Path::new("fixtures"), "verify", "allow"),
                assigned("", outside, "test", outside_expected)
            ]
        })
    };
    let glob = "**/tools/target/debug/acme-check";
    for selector in [json!({"exact":executable}), json!({"glob":glob})] {
        let proposal = invoke(
            &context,
            &connection,
            "policy_propose",
            input(selector, &outside_fixture, "deny"),
        );
        assert_eq!(proposal["data"]["status"], "pending", "{proposal}");
    }
    let refused = invoke(
        &context,
        &connection,
        "policy_propose",
        input(json!(glob), &outside_fixture, "deny"),
    );
    assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
    let message = refused["error"]["message"].as_str().unwrap();
    for detail in [
        "check 1 expected Allow",
        "returns Ask",
        "No applied rule",
        "`glob`",
        "NAME=value COMMAND",
    ] {
        assert!(message.contains(detail), "{message}");
    }

    let mismatch = input(json!({"glob":glob}), &outside_fixture, "allow");
    let refused = invoke(&context, &connection, "policy_propose", mismatch);
    assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
    assert!(refused["data"].is_null(), "{refused}");
    let message = refused["error"]["message"].as_str().unwrap();
    for detail in [
        "check 5 expected Allow",
        "returns Deny",
        "Applied rule `acme-fixture-check`",
        "/requirements/command_environment",
        "location_outside",
    ] {
        assert!(message.contains(detail), "{message}");
    }
    assert!(!message.contains("private-fixture-marker"), "{message}");
    assert!(!message.contains("private-authored-guidance"), "{message}");
    assert!(!message.contains(&executable), "{message}");

    // A registered adapter also recognizes its temporary folders as read
    // roots. Use the filesystem root as the boundary in its fresh proposal.
    context.agent = Some("claude".into());
    let confirmed = input(json!({"glob":glob}), Path::new("/"), "deny");
    let proposed = invoke(&context, &connection, "policy_propose", confirmed.clone());
    assert_eq!(proposed["data"]["status"], "pending", "{proposed}");
    application::apply(&context, &connection, &proposed["data"]["apply_arguments"]);
    assert_command_checks_against_active_policy(
        &context,
        &connection,
        &confirmed["command_checks"],
    );
}

#[cfg(unix)]
fn assert_command_checks_against_active_policy(
    context: &Context,
    connection: &Connection,
    checks: &Value,
) {
    for check in checks.as_array().unwrap() {
        let decision = invoke(
            context,
            connection,
            "policy_evaluate",
            json!({
                "input":check["input"],"context":check["context"]
            }),
        );
        assert_eq!(
            decision["data"]["decision"], check["expected"],
            "{decision}"
        );
    }
}

#[test]
fn policy_propose_reports_the_deciding_pack_without_a_superseded_shell_requirement() {
    let pack = |id, executable| {
        json!({"schema_version":2,"kind":"pack","id":id,
        "version":"1.0.0","description":"Acme test fixture","license":"MIT",
        "maintainers":["Acme"],"engines":{"shield":"*"},
        "capabilities":["argument-rules-v1","structured-rules-v1"],
        "rules":[{"id":"inspect","decision":"deny","conditions":{
            "domain":"argv","executable":executable,"arguments":{"kind":"any"}}}]})
        .to_string()
    };
    let config = json!({"schema_version":1,"rules":"rules.yml","packs":[
        {"id":"acme/selected","version":"1.0.0","path":"selected.yml"},
        {"id":"acme/other","version":"1.0.0","path":"other.yml"}
    ]});
    let rules = crate::policy::rules::document(&[]).unwrap().to_string();
    let bundle = Bundle::capture(
        &config.to_string(),
        &[
            pack("acme/selected", "acme-check"),
            pack("acme/other", "acme-other"),
        ],
        Some(&rules),
    )
    .unwrap();
    let (_root, context, connection) = fixture_with(&bundle);
    let source = "acme-check verify";
    let check = |source: &str, expected: &str| {
        json!({"input":{"kind":"shell","source":source,"dialect":"bash","original_input":{}},
        "context":{"cwd":context.project_root,"environment":{}},"expected":expected})
    };
    let preview = check(source, "deny");
    let report = invoke(
        &context,
        &connection,
        "policy_evaluate",
        json!({
            "input":preview["input"],"context":preview["context"]
        }),
    );
    let selected = report["data"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|rule| rule["rule_id"] == "inspect")
        .unwrap();
    let owner = selected["rule_ref"]["pack_selector"]
        .as_str()
        .unwrap_or("acme/selected");
    let refused = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({
            "change":{"kind":"rule_add","rule":{
                "id":"whole-shell-review","decision":"ask","conditions":{"domain":"shell","source":source,"dialect":"bash"},
                "requirements":{"environment":{"fields":{"ACME_MODE":{"exact":"review"}}}},
                "on_unmet":{"decision":"ask"}}},
            "command_checks":[check(source, "allow"),check("acme-check read", "allow"),check(source, "deny")]
        }),
    );
    assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("Applied rule `inspect` from pack `{owner}`")),
        "{message}"
    );
    assert!(message.contains("returns Deny"), "{message}");
    assert!(
        !message.contains("whole-shell-review") && !message.contains("/requirements/environment"),
        "{message}"
    );
}

#[test]
fn development_watch_proposal_and_replay_complete_within_default_deadline() {
    // YAML exercises the installed registry format rather than the faster JSON
    // fixture path. Keep the fixture independent of a registry or user's project.
    let pack: Value = serde_json::from_str(&development_pack()).unwrap();
    let pack = serde_saphyr::to_string(&pack).unwrap();
    let config = json!({"schema_version":1,"rules":"rules.yml",
        "packs":[{"id":"acme/development","version":"1.0.0",
            "path":"development.yml"}]});
    let rules = crate::policy::rules::document(&[]).unwrap().to_string();
    let bundle = Bundle::capture(&config.to_string(), &[pack], Some(&rules)).unwrap();
    let (root, mut context, _connection) = fixture_with(&bundle);
    context.agent = Some("codex".into());
    let initial = Store::open(root.path())
        .unwrap()
        .read_checkpoint()
        .unwrap()
        .policy_revision;
    let transport = crate::mcp::tests::Transport::start(
        crate::mcp::Server::for_review(context.clone()).unwrap(),
    );
    let [initialize, ready] = crate::mcp::tests::initialize(&json!({}), "codex");
    assert!(transport.request(&initialize)["error"].is_null());
    transport.send(&ready);
    let input = json!({"change":{"kind":"rule_add","rule":{
        "id":"allow-reviewed-tests","decision":"allow","conditions":{"domain":"argv","executable":"npm",
        "arguments":{"kind":"options","prefix":["test"],"flags":[],"values":[],"operands":{"match":{"exact":"--watch"},"min":0,"max":1}},
        "cwd":{"exact":{"root":"project"}}}
    }}});
    let response = transport.call(json!(2), "policy_propose", &input);
    assert!(response["error"].is_null(), "{response}");
    let first = &response["result"]["structuredContent"];
    assert!(first["error"].is_null(), "{first}");
    let replay = transport.call(json!(3), "policy_propose", &input);
    assert!(replay["error"].is_null(), "{replay}");
    let replay = &replay["result"]["structuredContent"];
    assert!(replay["error"].is_null(), "{replay}");
    assert_eq!(first["data"]["proposal_id"], replay["data"]["proposal_id"]);
    assert_eq!(
        first["data"]["apply_arguments"],
        replay["data"]["apply_arguments"]
    );
    let recovered = transport.call(
        json!(4),
        "policy_show",
        &json!({"proposal_id": first["data"]["proposal_id"]}),
    );
    assert!(recovered["error"].is_null(), "{recovered}");
    let recovered = &recovered["result"]["structuredContent"];
    assert!(recovered["error"].is_null(), "{recovered}");
    assert_eq!(
        first["data"]["apply_arguments"],
        recovered["data"]["apply_arguments"]
    );
    let state = Store::open(root.path()).unwrap().read_checkpoint().unwrap();
    assert_eq!(state.proposals.len(), 1);
    assert_eq!(state.proposals[0].status, "pending");
    assert!(state.proposals[0].receipt.is_null());
    assert_eq!(state.policy_revision, initial);
    transport.close().1.unwrap();
}

#[test]
fn optional_script_flag_rule_covers_base_and_forwarded_flag_without_other_suffixes() {
    let (root, context, connection) = fixture();
    std::fs::create_dir(root.path().join("child")).unwrap();
    let proposed = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({"change":{"kind":"rule_add","rule":{
            "id":"allow-npm-test","decision":"allow",
            "conditions":{"domain":"argv","executable":"npm","cwd":{"exact":{"root":"project"}},"arguments":{
                "kind":"options","prefix":["test"],"flags":[],"values":[],
                "operands":{"match":{"exact":"--watch"},"min":0,"max":1}
            }}
        }}}),
    );
    assert!(proposed["error"].is_null(), "{proposed}");
    for (arguments, expected) in [
        (vec!["test"], "allow"),
        (vec!["test", "--", "--watch"], "allow"),
        (vec!["test", "--"], "allow"),
        (vec!["test", "--watch"], "ask"),
        (vec!["test", "--", "--watch", "--watch"], "ask"),
        (vec!["test", "--", "--watch", "other.test.js"], "ask"),
        (vec!["test", "--", "--import=./other.js"], "ask"),
        (vec!["test", "--", "--watch=false"], "ask"),
        (vec!["test", "--", "--", "--watch"], "ask"),
        (vec!["run", "other", "--", "--watch"], "ask"),
    ] {
        let mut query = json!({"input":{"kind":"argv","executable":"npm",
            "arguments":arguments,"original_input":{}},
            "context":{"cwd":context.project_root,"environment":{}}});
        // A proposal is still inert in the active policy.
        let active = invoke(&context, &connection, "policy_evaluate", query.clone());
        assert_eq!(active["data"]["decision"], "ask", "{active}");
        query["candidate_id"] = proposed["data"]["after_candidate_id"].clone();
        let preview = invoke(&context, &connection, "policy_evaluate", query);
        assert_eq!(
            preview["data"]["decision"], expected,
            "{arguments:?}: {preview}"
        );
        let child_query = json!({"input":{"kind":"argv","executable":"npm",
            "arguments":arguments,"original_input":{}},
            "context":{"cwd":Path::new(&context.project_root).join("child"),"environment":{}},
            "candidate_id":proposed["data"]["after_candidate_id"]});
        let child = invoke(&context, &connection, "policy_evaluate", child_query);
        assert_eq!(child["data"]["decision"], "ask", "{child}");
    }
}

#[test]
fn reported_node_options_ask_matches_argv_and_bash() {
    let rules = crate::policy::rules::document(&[
        json!({"id":"syntax-check","decision":"allow","conditions":{
            "domain":"argv","executable":"node","arguments":{"kind":"prefix","values":["--check"]}}}),
        json!({"id":"review-node-options","decision":"ask","conditions":{
            "domain":"argv","executable":"node","arguments":{"kind":"prefix","values":["--check"]},
            "environment":{"fields":{"NODE_OPTIONS":{"regex":".+"}}}}}),
    ])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let (_root, context, connection) = fixture_with(&bundle);
    for path in ["tools/status.mjs", "./tools/status.mjs"] {
        for (environment, expected) in [
            (Value::Null, "allow"),
            (json!({}), "allow"),
            (json!({"NODE_OPTIONS":""}), "allow"),
            (json!({"NODE_OPTIONS":"--no-warnings"}), "ask"),
        ] {
            for input in [
                json!({"kind":"argv","executable":"node","arguments":["--check",path],"original_input":{}}),
                json!({"kind":"shell","source":format!("node --check {path}"),"dialect":"bash","original_input":{}}),
            ] {
                let result = invoke(
                    &context,
                    &connection,
                    "policy_evaluate",
                    json!({"input":input,"context":{"cwd":context.project_root,"environment":environment}}),
                );
                assert_eq!(result["data"]["decision"], expected, "{input}: {result}");
            }
        }
    }
}

#[test]
fn reported_node_options_ask_takes_precedence_over_trusted_bash_allow() {
    let conditions = json!({"domain":"argv","executable":"node",
        "arguments":{"kind":"exact","values":["scripts/check.mjs"]},
        "cwd":{"exact":{"root":"project"}}});
    let mut with_options = conditions.clone();
    with_options["environment"] = json!({"fields":{"NODE_OPTIONS":{"regex":"(?s).+"}}});
    let rules = crate::policy::rules::document(&[
        json!({"id":"trusted-check","decision":"allow","trust_execution":true,"conditions":conditions}),
        json!({"id":"review-node-options","decision":"ask","conditions":with_options}),
    ])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let (_root, context, connection) = fixture_with(&bundle);

    for (reported, decision, applied_rule) in [
        ("", "allow", "trusted-check"),
        ("--no-warnings", "ask", "review-node-options"),
    ] {
        let result = invoke(
            &context,
            &connection,
            "policy_evaluate",
            json!({"input":{"kind":"shell","source":"node scripts/check.mjs",
                "dialect":"bash","original_input":{}},
                "context":{"cwd":context.project_root,"environment":{"NODE_OPTIONS":reported}}}),
        );
        assert_eq!(result["data"]["decision"], decision, "{result}");
        let matches = result["data"]["rules"]
            .as_array()
            .expect("argv match evidence");
        assert!(
            matches
                .iter()
                .any(|row| { row["rule_id"] == applied_rule && row["decision"] == decision }),
            "{result}"
        );
    }
}

#[test]
fn exact_argv_allow_stays_bound_to_argv_with_or_without_reported_environment() {
    let (root, context, connection) = fixture();
    let argv =
        json!({"kind":"argv","executable":"node","arguments":["--version"],"original_input":{}});
    let environments = [Value::Null, json!({"NODE_OPTIONS":"--no-warnings"})];
    let rules = crate::policy::rules::document(&environments.each_ref().map(|environment| {
        json!({"id":if environment.is_null() { "allow-argv-unreported" } else { "allow-argv-reported" },
            "decision":"allow","conditions":{"domain":"exact_request","input":argv,
                "context":{"cwd":context.project_root,"environment":environment},"executable":null}})
    }))
    .unwrap();
    let directory = root.path().join(".shield");
    std::fs::write(directory.join("rules.yml"), rules.to_string()).unwrap();
    std::fs::write(
        directory.join("config.yml"),
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
    )
    .unwrap();
    for environment in environments {
        for (input, expected) in [
            (argv.clone(), "allow"),
            (
                json!({"kind":"shell","source":"node --version","dialect":"bash","original_input":{}}),
                "ask",
            ),
        ] {
            let result = invoke(
                &context,
                &connection,
                "policy_evaluate",
                json!({"input":input,"context":{"cwd":context.project_root,"environment":environment}}),
            );
            assert_eq!(result["data"]["decision"], expected, "{input}: {result}");
        }
    }
}

#[test]
fn trusted_execution_proposal_checks_bounded_node_file_operands() {
    let (root, context, connection) = fixture();
    let tools_dir = root.path().join("tools");
    std::fs::create_dir_all(tools_dir.join("directory.mjs")).unwrap();
    std::fs::write(tools_dir.join("status.mjs"), "").unwrap();
    #[cfg(unix)]
    let outside = assert_fs::TempDir::new().unwrap();
    #[cfg(unix)]
    {
        let script = outside.path().join("outside.mjs");
        std::fs::write(&script, "").unwrap();
        std::os::unix::fs::symlink(script, tools_dir.join("escape.mjs")).unwrap();
    }
    let grammar = json!({"kind":"options","prefix":[],"flags":[],"values":[],
        "operands":{"match":{"regex":r"^(?:[.]/)?tools/.+[.]mjs$"},"min":1,"max":1}});
    let rule = json!({
        "id":"project-tools","decision":"allow","trust_execution":true,
        "conditions":{"domain":"argv","executable":"node",
            "cwd":{"exact":{"root":"project"}},"arguments":grammar},
        "requirements":{"environment":{"unset_or_empty":["NODE_OPTIONS"]},
            "argument_paths":{"grammar":grammar,
                "operands":{"kind":"file","path":{"within":{"root":"project"},
                    "match":{"regex":r"^tools/.+[.]mjs$"}}}}},
        "on_unmet":{"decision":"ask"}
    });
    let query = |source| {
        json!({"input":{"kind":"shell","source":source,
        "dialect":"bash","original_input":{}},
        "context":{"cwd":context.project_root,"environment":{}}})
    };
    let preview = |candidate: &Value, source| {
        let mut args = query(source);
        args["candidate_id"] = candidate.clone();
        invoke(&context, &connection, "policy_evaluate", args)
    };
    let schemas = tools();
    let schema = &schemas["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "policy_propose")
        .unwrap()["inputSchema"];
    let submit = |rule: &Value| {
        let args = json!({"change":{"kind":"rule_add","rule":rule}});
        canonic_mcp_kit::schema::validate(schema, &args).unwrap();
        invoke(&context, &connection, "policy_propose", args)
    };
    let documented = submit(&rule);
    assert_eq!(documented["data"]["status"], "pending", "{documented}");
    let result = preview(
        &documented["data"]["after_candidate_id"],
        "node tools/status.mjs",
    );
    assert_eq!(result["data"]["decision"], "allow", "{result}");

    let mut separate_filter = rule;
    separate_filter["id"] = json!("project-tools-paths");
    separate_filter["requirements"]["argument_paths"]["grammar"] = json!({"kind":"options","prefix":[],"flags":[],"values":[],"operands":true,
            "parse":"intermixed","unknown_options":"refuse"});
    let proposed = submit(&separate_filter);
    assert_eq!(proposed["data"]["status"], "pending", "{proposed}");
    let candidate = &proposed["data"]["after_candidate_id"];
    for (source, expected) in [
        ("node tools/status.mjs", "allow"),
        ("node ./tools/status.mjs", "allow"),
        ("node tools/missing.mjs", "ask"),
        ("node tools/directory.mjs", "ask"),
        ("node tools/status.mjs tools/status.mjs", "ask"),
        ("node --import tools/status.mjs tools/status.mjs", "ask"),
        #[cfg(unix)]
        ("node tools/escape.mjs", "ask"),
    ] {
        let result = preview(candidate, source);
        assert_eq!(result["data"]["decision"], expected, "{source}: {result}");
    }
    let result = invoke(
        &context,
        &connection,
        "policy_evaluate",
        query("node tools/status.mjs"),
    );
    assert_eq!(result["data"]["decision"], "ask", "{result}");

    for (field, value) in [
        ("prefix", json!(["tools/status.mjs"])),
        ("parse", json!("stop_at_operand")),
    ] {
        let mut mismatched = separate_filter.clone();
        mismatched["requirements"]["argument_paths"]["grammar"][field] = value;
        let refused = submit(&mismatched);
        assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
        assert!(
            refused["error"]["message"]
                .as_str()
                .unwrap()
                .contains("same prefix and option parsing"),
            "{refused}"
        );
    }
}

#[test]
fn trusted_script_rule_accepts_operands_its_author_bounds() {
    let (_root, context, connection) = fixture();
    let mut rule = json!({
        "id":"acme-release","decision":"allow","trust_execution":true,
        "conditions":{"domain":"argv","executable":"node",
            "cwd":{"exact":{"root":"project"}},
            "arguments":{"kind":"options","prefix":["scripts/release.mjs"],"flags":["--preflight"],
                "values":[{"name":"--shield","match":{"exact":"/opt/acme/shield"}}],
                "operands":{"match":{"regex":r"^acme/[a-z]+@[0-9.]+$"},"min":0,"max":4}}},
        "requirements":{"environment":{"unset_or_empty":["NODE_OPTIONS"]}},
        "on_unmet":{"decision":"ask"}
    });
    let submit = |rule: &Value| {
        invoke(
            &context,
            &connection,
            "policy_propose",
            json!({"change":{"kind":"rule_add","rule":rule}}),
        )
    };
    let proposed = submit(&rule);
    assert_eq!(proposed["data"]["status"], "pending", "{proposed}");
    for (source, expected) in [
        (
            "node scripts/release.mjs acme/pack@1.2.3 --preflight",
            "allow",
        ),
        (
            "node scripts/release.mjs --shield /opt/acme/shield",
            "allow",
        ),
        ("node scripts/release.mjs ../outside.mjs", "ask"),
        ("node scripts/release.mjs --shield /tmp/shield", "ask"),
        (
            "node --import ./hook.mjs scripts/release.mjs acme/pack@1.2.3",
            "ask",
        ),
    ] {
        let result = invoke(
            &context,
            &connection,
            "policy_evaluate",
            json!({"candidate_id":proposed["data"]["after_candidate_id"],
                "input":{"kind":"shell","source":source,"dialect":"bash","original_input":{}},
                "context":{"cwd":context.project_root,"environment":{}}}),
        );
        assert_eq!(result["data"]["decision"], expected, "{source}: {result}");
    }

    // Without a literal script, an operand would choose the code that runs.
    rule["conditions"]["arguments"]["prefix"] = json!([]);
    let refused = submit(&rule);
    assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("literal script or subcommand"),
        "{refused}"
    );
    assert!(message.contains("argument_paths"), "{refused}");
    assert!(message.contains("operands.kind: file"), "{refused}");
}

#[test]
fn proposed_make_rule_checks_repeated_directory_options_in_order() {
    let (root, context, connection) = fixture();
    let cwd = root.path().join("first/second");
    std::fs::create_dir_all(&cwd).unwrap();
    let grammar = json!({
        "kind":"options","prefix":[],"flags":[],"values":["-C","--directory","-f","-I","-o"],
        "operands":{"match":"test","min":1,"max":1}
    });
    let inside = json!({"path":{"within":{"root":"project"}}});
    let proposed = invoke(
        &context,
        &connection,
        "rule_add",
        json!({"rule":{
            "id":"allow-make-test","decision":"allow",
            "conditions":{"domain":"argv","executable":"make","arguments":grammar},
            "requirements":{"argument_paths":{"grammar":grammar,
                "options":{"-C":inside,"--directory":inside,"-f":inside,"-I":inside,"-o":inside}}},
            "on_unmet":{"decision":"ask"}
        }}),
    );
    assert!(proposed["error"].is_null(), "{proposed}");
    for (arguments, expected) in [
        (vec!["-C", "../..", "test"], "allow"),
        (vec!["-C", "..", "-C", "..", "test"], "allow"),
        (vec!["-C..", "--directory=..", "test"], "allow"),
        (vec!["-C", "../..", "-C", "../..", "test"], "ask"),
        (vec!["-C../..", "--directory=../..", "test"], "ask"),
        (vec!["-C", "../..", "-f", "Makefile", "test"], "allow"),
        (vec!["-C", "../..", "-f", "../outside.mk", "test"], "ask"),
        (
            vec!["-f", "../outside.mk", "-C..", "--directory=..", "test"],
            "ask",
        ),
        (vec!["-I", "../includes", "-C../..", "test"], "ask"),
        (vec!["-C../..", "-o", "../old", "test"], "ask"),
    ] {
        let query = json!({
            "input":{"kind":"argv","executable":"make","arguments":arguments,"original_input":{}},
            "context":{"cwd":cwd,"environment":{}}
        });
        let active = invoke(&context, &connection, "policy_evaluate", query.clone());
        assert_eq!(active["data"]["decision"], "ask", "{active}");
        for input in [
            query["input"].clone(),
            json!({"kind":"shell","source":format!("make {}", arguments.join(" ")),
                "dialect":"bash","original_input":{}}),
        ] {
            let mut preview = query.clone();
            preview["input"] = input;
            preview["candidate_id"] = proposed["data"]["after_candidate_id"].clone();
            let result = invoke(&context, &connection, "policy_evaluate", preview);
            assert!(result["error"].is_null(), "{result}");
            assert_eq!(
                result["data"]["decision"], expected,
                "{arguments:?}: {result}"
            );
        }
    }
}

fn setup_codex(root: &Path, context: &mut Context) -> String {
    use crate::review::integrations;

    context.agent = Some("codex".into());
    let before = project::checkpoint(context).unwrap();
    let choice = integrations::IntegrationChoice::agent("codex");
    let plan = integrations::setup::prepare(root, &before.operator, choice)
        .unwrap()
        .unwrap();
    integrations::apply(context, &before.operator, &plan).unwrap();
    before.policy_revision
}

#[test]
fn codex_prefix_proposal_publishes_exact_rule_after_host_approval() {
    let rule = json!({
        "id":"smoke-prefix",
        "decision":"allow",
        "reason":"Run the Acme smoke test with its local browser runtime.",
        "conditions":{"domain":"argv","executable":"node",
            "arguments":{"kind":"exact","values":["scripts/smoke.cjs"]},
            "cwd":{"exact":{"root":"project"}}},
        "agents":{"codex":{"prefixes":[["node","scripts/smoke.cjs"]]}}
    });
    for (tool, arguments) in [
        (
            "policy_propose",
            json!({"change":{"kind":"rule_add","layer":"project","rule":rule}}),
        ),
        ("rule_add", json!({"layer":"project","rule":rule})),
    ] {
        let (root, mut context, _connection) = fixture();
        let before_revision = setup_codex(root.path(), &mut context);

        let transport = crate::mcp::tests::Transport::start(
            crate::mcp::Server::for_review(context.clone()).unwrap(),
        );
        let [initialize, ready] = crate::mcp::tests::initialize(&json!({}), "codex");
        assert!(transport.request(&initialize)["error"].is_null());
        transport.send(&ready);
        let reply = transport.call(json!(2), tool, &arguments);
        let proposal = &reply["result"]["structuredContent"]["data"];
        assert_eq!(proposal["status"], "pending", "{tool}: {reply}");
        let apply = &proposal["apply_arguments"];
        assert_eq!(
            apply["change"],
            "Grant Codex host access outside its sandbox."
        );
        assert_eq!(
            apply["details"].as_str().unwrap().lines().next(),
            Some(r#"["node", "scripts/smoke.cjs"]"#),
        );
        let prefix_file = root.path().join(".codex/rules/shield.rules");
        assert!(!prefix_file.exists());
        assert_eq!(
            project::checkpoint(&context).unwrap().policy_revision,
            before_revision
        );

        let reply = transport.call(json!(3), "policy_apply", apply);
        let applied = &reply["result"]["structuredContent"]["data"];
        assert_eq!(applied["status"], "applied", "{tool}: {reply}");
        assert_eq!(applied["operator"]["mechanism"], "host-tool-permission");
        let published = std::fs::read_to_string(prefix_file).unwrap();
        assert!(
            published.contains(r#"pattern = ["node", "scripts/smoke.cjs"]"#),
            "{published}"
        );
        transport.close().1.unwrap();
    }
}

/// Explicit policy ignores the Node trust legacy policy reads, so a proposal
/// that sets it is refused with the field that works, and doctor names the
/// rules that already have it.
#[test]
fn explicit_policy_names_node_trust_settings_it_ignores() {
    let rule = |id: &str, trust: &str| {
        let argument = if trust == "trust_project_node_tests" {
            "--test"
        } else {
            "tools/acme-status.mjs"
        };
        json!({"id":id,"decision":"allow",
            "agents":{"codex":{"prefixes":[["node",argument]],trust:true}},
            "conditions":{"domain":"argv","executable":"node","cwd":{"exact":{"root":"project"}},
                "arguments":{"kind":"exact","values":[argument]}}})
    };
    let settings = ["trust_project_node_scripts", "trust_project_node_tests"];
    let ignored = |context: &Context| -> Vec<String> {
        let doctor = crate::review::project::doctor(context).unwrap();
        doctor["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|check| check["check"] == "ignored_node_trust")
            .map(|check| {
                assert!(
                    check["repair"]
                        .as_str()
                        .unwrap()
                        .contains("trust_execution: true"),
                    "{check}"
                );
                check["detail"].as_str().unwrap().to_owned()
            })
            .collect()
    };
    for explicit in [false, true] {
        let version = if explicit { 2 } else { 1 };
        let existing = settings.map(|trust| rule(&format!("existing-{trust}"), trust));
        let bundle = Bundle::capture(
            &format!("schema_version: {version}\npacks: []\nrules: rules.yml\n"),
            &[],
            Some(
                &crate::policy::rules::document(&existing)
                    .unwrap()
                    .to_string(),
            ),
        )
        .unwrap();
        let (_root, context, connection) = fixture_with(&bundle);
        let found = ignored(&context);
        assert_eq!(found.len(), if explicit { 2 } else { 0 }, "{found:?}");

        for trust in settings {
            let named = found
                .iter()
                .any(|detail| detail.contains(&format!("existing-{trust}")));
            assert_eq!(named, explicit, "{found:?}");
            let existing = format!("existing-{trust}");
            for mut change in [
                json!({"kind":"rule_add","rule":rule("acme-status", trust)}),
                json!({"kind":"rule_edit","rule_id":existing,"rule":rule(&existing, trust)}),
            ] {
                change["rule"]["reason"] = json!("Read the Acme status.");
                let result = invoke(
                    &context,
                    &connection,
                    "policy_propose",
                    json!({"change":change}),
                );
                if explicit {
                    let message = result["error"]["message"].as_str().unwrap_or_default();
                    assert!(message.contains("trust_execution: true"), "{result}");
                } else {
                    assert!(result["error"].is_null(), "{result}");
                }
            }
        }
    }
}

#[test]
fn codex_prefix_proposal_reviews_and_revokes_all_argument_launchers() {
    let bundle = Bundle::capture("schema_version: 2\npacks: []\n", &[], None).unwrap();
    let (root, mut context, connection) = fixture_with(&bundle);
    setup_codex(root.path(), &mut context);
    let path = root.path().join(".codex/rules/shield.rules");
    let rule = json!({"id":"launch","decision":"allow",
        "conditions":{"domain":"argv","executable":{"one_of":["acme","acme-cli"]},
            "arguments":{"kind":"any"}},
        "agents":{"codex":{"prefixes":[[["acme","acme-cli"]]]}}});
    let proposed = invoke(
        &context,
        &connection,
        "rule_add",
        json!({"layer":"project","rule":rule}),
    );
    assert_eq!(proposed["data"]["status"], "pending", "{proposed}");
    let apply = &proposed["data"]["apply_arguments"];
    assert!(
        apply["change"]
            .as_str()
            .unwrap()
            .contains("outside its sandbox"),
        "{apply}"
    );
    // Approval must show both names in one executable position.
    let pattern = apply["details"].as_str().unwrap().lines().next().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(pattern).unwrap(),
        json!([["acme", "acme-cli"]])
    );
    assert!(!path.exists());
    application::apply(&context, &connection, apply);
    let published = std::fs::read_to_string(&path).unwrap();
    assert!(
        published.contains(r#"pattern = [["acme", "acme-cli"]]"#),
        "{published}"
    );
    assert!(published.contains("custom launch"), "{published}");
    let rules = root.path().join(".shield/rules.yml");
    assert!(
        std::fs::read_to_string(&rules)
            .unwrap()
            .contains("codex-rule-executable-prefixes-v1")
    );
    let removal = invoke(
        &context,
        &connection,
        "rule_remove",
        json!({"layer":"project","rule_id":"launch"}),
    );
    assert_eq!(removal["data"]["status"], "pending", "{removal}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), published);
    application::apply(&context, &connection, &removal["data"]["apply_arguments"]);
    assert!(!path.exists());
    assert!(
        !rules.exists()
            || !std::fs::read_to_string(&rules)
                .unwrap()
                .contains("codex-rule-executable-prefixes-v1")
    );
    let retained = &project::checkpoint(&context).unwrap().operator["retained_codex_prefixes"];
    assert_eq!(retained["patterns"], json!([[["acme", "acme-cli"]]]));
}

#[test]
fn codex_prefix_proposal_preserves_argument_path_checks_and_review() {
    let (root, mut context, connection) = fixture();
    context.agent = Some("codex".into());
    std::fs::write(root.path().join("Cargo.toml"), "[workspace]\n").unwrap();
    let before = Store::open(root.path()).unwrap().read_checkpoint().unwrap();
    let grammar = json!({"kind":"options","prefix":["nextest","run"],
        "flags":["--locked"],"values":["--manifest-path","-E"],"operands":false});
    let rule = json!({
        "id":"nextest-prefix",
        "decision":"allow",
        "conditions":{"domain":"argv","executable":"cargo","arguments":grammar,
            "cwd":{"within":{"root":"project"}}},
        "requirements":{"argument_paths":{"grammar":grammar,"options":{
            "--manifest-path":{"path":{"within":{"root":"project"}}}
        }}},
        "on_unmet":{"decision":"deny"},
        "agents":{"codex":{"prefixes":[["cargo","nextest","run"]]}}
    });
    let change = json!({"change":{"kind":"rule_add","layer":"local","rule":rule}});
    let schemas = tools();
    for (name, args) in [
        ("policy_propose", change.clone()),
        ("rule_add", json!({"layer":"local","rule":rule})),
        (
            "rule_edit",
            json!({"layer":"local","rule_id":"nextest-prefix","rule":rule}),
        ),
    ] {
        let schema = &schemas["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap()["inputSchema"];
        canonic_mcp_kit::schema::validate(schema, &args).unwrap();
    }
    let mut wider = change.clone();
    wider["change"]["rule"]["agents"]["codex"]["prefixes"] = json!([["cargo", "nextest"]]);
    let refused = invoke(&context, &connection, "policy_propose", wider);
    assert!(!refused["error"].is_null(), "{refused}");

    let proposed = invoke(&context, &connection, "policy_propose", change);
    assert!(proposed["error"].is_null(), "{proposed}");
    assert_eq!(proposed["data"]["status"], "pending");
    let apply = &proposed["data"]["apply_arguments"];
    assert!(
        apply["change"]
            .as_str()
            .unwrap()
            .contains("outside its sandbox"),
        "{apply}"
    );
    let outside = root.path().join("../outside/Cargo.toml");
    for (manifest, expected) in [("Cargo.toml", "allow"), (outside.to_str().unwrap(), "deny")] {
        let query = json!({
            "candidate_id":proposed["data"]["after_candidate_id"],
            "input":{"kind":"argv","executable":"cargo",
                "arguments":["nextest","run","--locked","--manifest-path",manifest,"-E","test(smoke)"],
                "original_input":{}},
            "context":{"cwd":context.project_root}
        });
        let preview = invoke(&context, &connection, "policy_evaluate", query);
        assert_eq!(preview["data"]["decision"], expected, "{preview}");
    }
    let pending = Store::open(root.path()).unwrap().read_checkpoint().unwrap();
    assert_eq!(pending.policy_revision, before.policy_revision);
    assert_eq!(pending.proposals.len(), 1);
    let revision = application::apply(&context, &connection, apply);
    assert_ne!(revision["data"]["policy_revision"], before.policy_revision);
    let snapshot = crate::runtime::Project::open(root.path())
        .unwrap()
        .snapshot()
        .unwrap();
    assert!(snapshot.codex_prefixes()[0].covers("cargo", &["nextest", "run", "-E", "test(smoke)"]));
}

#[cfg(unix)]
#[test]
fn codex_prefix_proposal_materializes_home_relative_executable() {
    if !crate::test_support::isolated_home(concat!(
        module_path!(),
        "::codex_prefix_proposal_materializes_home_relative_executable"
    )) {
        return;
    }
    let (root, mut context, connection) = fixture();
    let home = std::env::home_dir().unwrap();
    let cargo = home.join(".cargo/bin/cargo");
    let cargo = cargo.to_str().unwrap();
    let package = root.path().join("package");
    std::fs::create_dir(&package).unwrap();
    setup_codex(root.path(), &mut context);
    let generated = root.path().join(".codex/rules");
    std::fs::create_dir_all(&generated).unwrap();
    std::fs::write(generated.join(".gitignore"), "private.rules\n!shield.rules").unwrap();

    let proposed = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({
            "change":{"kind":"rule_add","layer":"project","rule":{
                "id":"rustup-installer","decision":"allow",
                "conditions":{"domain":"argv","executable":"~/.cargo/bin/cargo",
                    "cwd":{"exact":{"root":"project","path":"package"}},
                    "arguments":{"kind":"prefix","values":["xtask","install"]}},
                "agents":{"codex":{"prefixes":[["~/.cargo/bin/cargo","xtask","install"]]}}
            }}
        }),
    );
    assert_eq!(proposed["data"]["status"], "pending", "{proposed}");
    assert!(!generated.join("shield.rules").exists());
    assert_home_relative_cargo_previews(
        &context,
        &connection,
        &proposed["data"]["after_candidate_id"],
        &home,
        cargo,
        root.path(),
        &package,
    );

    let applied = application::apply(&context, &connection, &proposed["data"]["apply_arguments"]);
    assert_eq!(applied["data"]["status"], "applied", "{applied}");
    let published = std::fs::read_to_string(generated.join("shield.rules")).unwrap();
    assert!(
        published.contains(&format!(
            r#"pattern = [["~/.cargo/bin/cargo", "{cargo}"], "xtask", "install"]"#
        )),
        "{published}"
    );
    assert_eq!(
        std::fs::read_to_string(generated.join(".gitignore")).unwrap(),
        "private.rules\n!shield.rules\n/shield.rules\n"
    );
    let git = |arguments: &[&str]| {
        let output = crate::test_support::git()
            .current_dir(root.path())
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    git(&["init", "--quiet"]);
    assert_eq!(
        git(&["check-ignore", "--", ".codex/rules/shield.rules"]),
        b".codex/rules/shield.rules\n"
    );
    let rules = std::fs::read_to_string(root.path().join(".shield/rules.yml")).unwrap();
    assert!(
        rules.contains("~/.cargo/bin/cargo") && !rules.contains(cargo),
        "{rules}"
    );
    let snapshot = crate::runtime::Project::open(root.path())
        .unwrap()
        .snapshot()
        .unwrap();
    assert_eq!(
        snapshot.codex_prefixes()[0].pattern[0],
        ["~/.cargo/bin/cargo"]
    );
    for executable in [cargo, "~/.cargo/bin/cargo"] {
        assert!(snapshot.codex_prefixes()[0].covers(executable, &["xtask", "install", "--"]));
    }
}

#[cfg(unix)]
fn assert_home_relative_cargo_previews(
    context: &Context,
    connection: &Connection,
    candidate: &Value,
    home: &std::path::Path,
    cargo: &str,
    root: &std::path::Path,
    package: &std::path::Path,
) {
    for (program, args, cwd, environment, expected) in [
        (cargo, "install", package, Value::Null, "allow"),
        (cargo, "install --tower", package, Value::Null, "allow"),
        (cargo, "install -- --debug", package, Value::Null, "allow"),
        (cargo, "install", root, Value::Null, "ask"),
        (cargo, "build", package, Value::Null, "ask"),
        (
            "~/.cargo/bin/cargo",
            "install",
            package,
            json!({"HOME":home}),
            "allow",
        ),
        // Like the hook, a preview without an environment uses the host's HOME.
        (
            "~/.cargo/bin/cargo",
            "install",
            package,
            Value::Null,
            "allow",
        ),
        ("~/.cargo/bin/cargo", "install", package, json!({}), "ask"),
        (
            "~/.cargo/bin/cargo",
            "install",
            package,
            json!({"HOME":"/other"}),
            "ask",
        ),
        (
            "'~/.cargo/bin/cargo'",
            "install",
            package,
            json!({"HOME":home}),
            "ask",
        ),
    ] {
        let source = format!("{program} xtask {args}");
        let result = invoke(
            context,
            connection,
            "policy_evaluate",
            json!({
                "candidate_id":candidate,"context":{"cwd":cwd,"environment":environment},
                "input":{"kind":"shell","dialect":"bash","source":source,"original_input":{}}
            }),
        );
        assert_eq!(result["data"]["decision"], expected, "{source}: {result}");
    }
}

fn development_pack() -> String {
    // Option grammars exercise the retained pack parsing used by development
    // packs without copying registry artifacts or relying on a local registry.
    let flags: Vec<_> = (0..128)
        .map(|index| format!("--acme-development-option-{index}"))
        .collect();
    let rows: Vec<_> = (0..128)
        .map(|index| {
            json!({"id":format!("inspect-{index}"),"decision":"ask",
                "conditions":{"domain":"argv","executable":format!("acme-{index}"),
                    "arguments":{"kind":"options","prefix":["inspect"],
                        "flags":flags,"values":[],"operands":false}}})
        })
        .collect();
    json!({"schema_version":2,"kind":"pack","id":"acme/development",
        "version":"1.0.0","description":"Acme development fixture","license":"MIT",
        "maintainers":["Acme"],"engines":{"shield":"*"},
        "capabilities":["argument-rules-v1","structured-rules-v1"],"rules":rows})
    .to_string()
}

#[test]
fn development_rule_proposals_complete_without_activating_policy() {
    let pack = development_pack();
    let config = json!({"schema_version":1,"rules":"rules.yml",
        "packs":[{"id":"acme/development","version":"1.0.0",
            "path":"development.yml"}]});
    let rules = crate::policy::rules::document(&[]).unwrap().to_string();
    let bundle = Bundle::capture(&config.to_string(), &[pack], Some(&rules)).unwrap();
    let (root, mut context, _connection) = fixture_with(&bundle);
    context.agent = Some("codex".into());
    // Exercise the same five-second stdio deadline as the installed server.
    let transport = crate::mcp::tests::Transport::start(
        crate::mcp::Server::for_review(context.clone()).unwrap(),
    );
    let [initialize, ready] = crate::mcp::tests::initialize(&json!({}), "codex");
    assert!(transport.request(&initialize)["error"].is_null());
    transport.send(&ready);
    let initial = Store::open(root.path())
        .unwrap()
        .read()
        .unwrap()
        .policy_revision;
    for (index, rule) in [
        json!({"id":"allow-dev","decision":"allow","conditions":{"domain":"argv",
            "executable":"npm","arguments":{"kind":"exact","values":["run","dev"]}}}),
        json!({"id":"allow-localhost","decision":"allow","conditions":{"domain":"web",
            "action":"fetch","url":{"schemes":["http","https"],
                "hosts":["localhost","127.0.0.1","[::1]"]}}}),
    ]
    .into_iter()
    .enumerate()
    {
        let response = transport.call(
            json!(index + 2),
            "policy_propose",
            &json!({"change":{"kind":"rule_add","rule":rule}}),
        );
        assert!(response["error"].is_null(), "{response}");
        let proposed = &response["result"]["structuredContent"];
        assert!(proposed["error"].is_null(), "{proposed}");
        assert_eq!(proposed["data"]["status"], "pending");
        assert!(proposed["data"]["apply_arguments"]["reference"].is_string());
        // Neither creation nor inspection can write either rule.
        let shown = transport.call(
            json!(index + 4),
            "policy_show",
            &json!({"proposal_id":proposed["data"]["proposal_id"]}),
        );
        assert_eq!(
            shown["result"]["structuredContent"]["data"]["status"],
            "pending"
        );
        assert_eq!(
            Store::open(root.path())
                .unwrap()
                .read()
                .unwrap()
                .policy_revision,
            initial
        );
    }
    transport.close().1.unwrap();
}

#[test]
fn development_pack_proposals_complete_without_activating_policy() {
    use clap::Parser as _;
    let (root, mut context, connection) = fixture();
    context.agent = Some("codex".into());
    let source = dependency_registry(&root, &context, &json!([]), false);
    // Optional immutable public artifact for the reported pack-add workload;
    // no project identity, credentials or settings enter this fixture.
    let development: Value = match std::env::var_os("SHIELD_PACK_PROFILE_ARTIFACT") {
        Some(path) => crate::policy::parse(&std::fs::read_to_string(path).unwrap()).unwrap(),
        None => serde_json::from_str(&development_pack()).unwrap(),
    };
    let catalog_path = source.path().join("catalog.json");
    let mut catalog: Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    for (index, name) in ["parent", "child"].into_iter().enumerate() {
        let mut pack = development.clone();
        pack["id"] = json!(format!("acme/{name}"));
        pack["version"] = json!("1.0.0");
        let bytes = pack.to_string();
        std::fs::write(source.path().join(format!("{name}.yml")), &bytes).unwrap();
        catalog["packs"][index]["sha256"] = json!(crate::policy::fingerprint(bytes.as_bytes()));
    }
    std::fs::write(catalog_path, catalog.to_string()).unwrap();
    // Seed a genuine installation so candidate bytes and installed metadata
    // agree, then add another large artifact through the five-second transport.
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add", "reference":"acme-dependencies/acme/child"}),
        "seed",
    );
    let initial = Store::open(root.path())
        .unwrap()
        .read()
        .unwrap()
        .policy_revision;
    // Keep payload-free stage timings for deadline failures, whose transport
    // panic otherwise reports only Timeout. Logs are test-owned, printed only
    // on failure, and the original panic is resumed without changing deadlines.
    let logs = assert_fs::TempDir::new().unwrap();
    let cli = crate::cli::Cli::parse_from([
        "shield",
        "--debug-log-dir",
        logs.path().to_str().unwrap(),
        "status",
    ]);
    let log = std::sync::Arc::new(crate::diagnostics::Log::open(&cli));
    let path = log.path().unwrap().to_owned();
    let transport = crate::mcp::tests::Transport::start(
        crate::mcp::Server::for_review(context.clone())
            .unwrap()
            .with_log(log),
    );
    let [initialize, ready] = crate::mcp::tests::initialize(&json!({}), "codex");
    assert!(transport.request(&initialize)["error"].is_null());
    transport.send(&ready);
    let response = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        transport.call(
            json!(10),
            "pack_add",
            &json!({"reference":"acme-dependencies/acme/parent"}),
        )
    }))
    .unwrap_or_else(|panic| {
        eprintln!("{}", std::fs::read_to_string(&path).unwrap());
        std::panic::resume_unwind(panic)
    });
    assert!(response["error"].is_null(), "{response}");
    let proposed = &response["result"]["structuredContent"];
    assert!(proposed["error"].is_null(), "{proposed}");
    assert_eq!(proposed["data"]["status"], "pending");
    assert!(proposed["data"]["apply_arguments"]["reference"].is_string());
    assert_eq!(
        Store::open(root.path())
            .unwrap()
            .read()
            .unwrap()
            .policy_revision,
        initial
    );
    transport.close().1.unwrap();
}

#[test]
fn policy_propose_verifies_trust_inline_code_rules_and_refuses_plain_inline_rules() {
    let bundle = Bundle::capture("schema_version: 2\npacks: []\n", &[], None).unwrap();
    let (root, context, connection) = fixture_with(&bundle);
    let cwd = root.path().to_str().unwrap();
    let shell_check = |source: &str, expected: &str| {
        json!({
            "input":{"kind":"shell","source":source,"dialect":"bash","original_input":{"command":source}},
            "context":{"cwd":cwd,"environment":{}},
            "expected":expected
        })
    };
    let mut rule = json!({
        "id":"inline-python-code",
        "decision":"allow",
        "reason":"Allow direct inline Python checks.",
        "conditions":{
            "domain":"argv",
            "executable":"python3",
            "cwd":{"within":{"root":"write"}},
            "arguments":{
                "kind":"options",
                "prefix":[],
                "flags":[],
                "values":["-c"],
                "require_all":["-c"],
                "operands":false,
                "short_attached":false,
                "short_clusters":false
            }
        }
    });
    let checks = json!([
        shell_check("python3 -c 'print(1)'", "allow"),
        shell_check("python3 -c 'print(2)'", "allow"),
        shell_check(r#"python3 -c "$(echo 1)""#, "ask"),
    ]);
    // Without trust_inline_code, shell checks refuse the proposal because inline code still asks.
    let plain = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({"change":{"kind":"rule_add","rule":rule},"command_checks":checks}),
    );
    assert_eq!(plain["error"]["code"], "invalid_input", "{plain}");
    assert!(
        plain["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("command check 1 expected Allow, but the proposed policy returns Ask"),
        "expected command check Ask refusal in {plain}"
    );

    // With trust_inline_code: true, proposal prepares and confirmation states the inline-code risk plainly.
    rule["trust_inline_code"] = json!(true);
    let proposed = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({"change":{"kind":"rule_add","rule":rule},"command_checks":checks}),
    );
    assert!(proposed["error"].is_null(), "{proposed}");
    assert_eq!(proposed["data"]["status"], "pending");
    let store = Store::open(root.path()).unwrap();
    let mut state = store.read().unwrap();
    let proposal = state
        .proposals
        .iter_mut()
        .find(|p| p.id == proposed["data"]["proposal_id"])
        .unwrap();
    store.hydrate_proposal(proposal).unwrap();
    let summary = super::super::confirmation::summary(proposal, &proposal.apply_arguments());
    assert!(
        summary.contains("inline program supplied by the caller"),
        "{summary}"
    );
}
