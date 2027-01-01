//! Review completeness, recurrence, projection and non-authorizing suppression.
use super::*;

fn record(context: &Context, id: Option<&str>, escalated: bool, partial: bool) {
    let mut hook = context.clone();
    hook.surface = "hook".into();
    hook.host_event_name = Some("PreToolUse".into());
    hook.session_id = Some("acme-session".into());
    hook.tool_use_id = id.map(str::to_owned);
    let source = if partial {
        "node --test --watch"
    } else {
        "curl http://localhost:3000/health"
    };
    let guidance = if partial {
        json!([{"message":"Tests execute project code.","rule_ref":{"scope":"pack","rule_id":"node-test"}}])
    } else {
        json!([{"source":"decisive","message":"Local fetch asks.","request":{"executable":"curl","arguments":["http://localhost:3000/health"]}}])
    };
    review::observations::decision(&hook, json!({"decision":"ask",
        "operation":{"kind":"shell","source":source},
        "original_input":{"sandbox_permissions":if escalated {"require_escalated"}else{"use_default"}},
        "evaluation":{"coverage":if partial {"partial"}else{"single-literal-invocation"},"explanation":{"guidance":guidance}}})).unwrap();
}

/// Codex's escalation shape: hook input carries only the command, and the
/// escalated attempt is followed by a `PermissionRequest` without a tool ID.
fn record_codex(context: &Context, event: &str, id: Option<&str>) {
    let mut hook = context.clone();
    hook.surface = "hook".into();
    hook.agent = Some("codex".into());
    hook.host_event_name = Some(event.into());
    hook.session_id = Some("acme-session".into());
    hook.tool_use_id = id.map(str::to_owned);
    review::observations::decision(&hook, json!({"decision":"ask",
        "operation":{"kind":"shell","source":"curl http://localhost:3000/health"},
        "original_input":{"command":"curl http://localhost:3000/health"},
        "evaluation":{"coverage":"single-literal-invocation","explanation":{"guidance":[{"source":"decisive","message":"Local fetch asks.","request":{"executable":"curl","arguments":["http://localhost:3000/health"]}}]}}})).unwrap();
}

fn listed(context: &Context, connection: &Connection) -> Value {
    invoke(
        context,
        connection,
        "suggestion_list",
        json!({"session_id":"acme-session"}),
    )
}

fn nextest_review_fixture() -> (assert_fs::TempDir, Context, Connection, Value) {
    let rule = json!({"id":"nextest-run","decision":"ask","conditions":{"domain":"argv","executable":"cargo",
        "arguments":{"kind":"options","prefix":["nextest","run"],"flags":["--locked"],
            "values":["--stress-count","-E"],"operands":true},"cwd":{"within":{"root":"project"}}}});
    let rules = crate::policy::rules::document(std::slice::from_ref(&rule))
        .unwrap()
        .to_string();
    let config = r#"{"schema_version":1,"packs":[],"rules":"rules.yml"}"#;
    let bundle = Bundle::capture(config, &[], Some(&rules)).unwrap();
    let (fixture, mut context, connection) = fixture_with(&bundle);
    let root = Path::new(&context.project_root);
    crate::review::operator::integrations::configure_fixture(
        root,
        crate::cli::public::IntegrationChoice::agent("codex"),
        crate::review::integrations::DefaultMode::DenyAsks,
    );
    context.agent = Some("codex".into());
    (fixture, context, connection, rule)
}

fn record_nextest(root: &Path, cwd: &Path, id: &str, arguments: &[&str]) {
    let words = arguments
        .iter()
        .map(|word| format!("'{word}'"))
        .collect::<Vec<_>>()
        .join(" ");
    let envelope = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":id,
        "session_id":"acme-session","cwd":cwd,"tool_input":{"command":format!("cargo {words}")}});
    let reply = crate::agents::translate_event(
        root,
        crate::agents::find("codex").unwrap(),
        &serde_json::to_vec(&envelope).unwrap(),
        crate::agents::Event::Before,
        &crate::diagnostics::Log::disabled(),
    );
    assert!(reply.to_string().contains("approval required"), "{reply}");
}

#[test]
fn recurring_nextest_review_requires_coverage_of_observed_variants() {
    let (_fixture, context, connection, rule) = nextest_review_fixture();
    let root = Path::new(&context.project_root);
    let first = [
        "nextest",
        "run",
        "--locked",
        "--stress-count",
        "12",
        "first_test",
    ];
    let second = [
        "nextest",
        "run",
        "--stress-count=4",
        "--locked",
        "second_test",
        "-E",
        "test(runtime)",
    ];
    for (id, arguments) in [("first", first.as_slice()), ("second", second.as_slice())] {
        record_nextest(root, root, id, arguments);
    }
    let suggestions = listed(&context, &connection);
    let rows = suggestions["data"]["requests"]
        .as_array()
        .expect("suggestion results");
    assert_eq!(rows.len(), 1, "{suggestions}");
    let row = &rows[0];
    assert_eq!(row["operation"], json!(["nextest", "run"]));
    assert_eq!(row["related_rule"]["rule_id"], "nextest-run");
    assert_eq!(row["eligible_for_offer"], true);
    assert_eq!(row["intentional_invocations"], 2);
    assert_eq!(row["variants"].as_array().unwrap().len(), 2);

    let check = |arguments: &[&str], expected| {
        json!({"input":{"kind":"argv","executable":"cargo",
        "arguments":arguments,"original_input":{}},"context":{"cwd":root},"expected":expected})
    };
    let checks = json!([
        check(&first, "allow"),
        check(&second, "allow"),
        check(&["nextest", "run", "--debugger=other"], "ask")
    ]);
    let mut generic = rule.clone();
    generic["decision"] = json!("allow");
    let mut exact = generic.clone();
    exact["conditions"]["arguments"] = json!({"kind":"exact","values":first});
    let mut input = row["next_action"]["proposal_context"].clone();
    input["change"] = json!({"kind":"rule_edit","rule_id":"nextest-run","rule":exact});
    let unverified = invoke(&context, &connection, "policy_propose", input.clone());
    assert!(
        unverified["error"]["message"]
            .as_str()
            .unwrap()
            .contains("two observed variants"),
        "{unverified}"
    );
    input["command_checks"] = checks;
    let narrow = invoke(&context, &connection, "policy_propose", input.clone());
    assert!(
        narrow["error"]["message"]
            .as_str()
            .unwrap()
            .contains("command check 2"),
        "{narrow}"
    );
    assert!(narrow["data"]["apply_arguments"].is_null());
    input["change"]["rule"] = generic;
    let proposed = invoke(&context, &connection, "policy_propose", input);
    assert_eq!(proposed["data"]["status"], "pending", "{proposed}");
    let comparisons = &proposed["data"]["comparison"]["command_checks"];
    assert_eq!(comparisons[0]["before"], "ask", "{proposed}");
    assert_eq!(comparisons[0]["after"], "allow");
    assert_eq!(comparisons[1]["after"], "allow");
    assert_eq!(comparisons[2]["after"], "ask");
    let applied = application::apply(&context, &connection, &proposed["data"]["apply_arguments"]);
    assert_eq!(applied["data"]["status"], "applied", "{applied}");
    let preview = check(&second, "allow");
    let active = invoke(
        &context,
        &connection,
        "policy_evaluate",
        json!({"input":preview["input"],"context":preview["context"]}),
    );
    assert_eq!(active["data"]["decision"], "allow", "{active}");
    let history = listed(&context, &connection);
    let prior = &history["data"]["requests"][0];
    assert_eq!(prior["variants"].as_array().unwrap().len(), 2, "{history}");
    assert_eq!(prior["previous_policy"], true);
    assert_eq!(prior["eligible_for_offer"], false);
}

#[test]
fn a_grouped_proposal_checks_four_distinct_command_families() {
    let (_fixture, context, connection, mut rule) = nextest_review_fixture();
    let root = Path::new(&context.project_root);
    let mut checks = Vec::new();
    let check = |cwd: &Path, arguments: &[&str], expected| {
        json!({"input":{"kind":"argv","executable":"cargo",
            "arguments":arguments,"original_input":{}},"context":{"cwd":cwd},"expected":expected})
    };
    for family in 0..4 {
        let folder = root.join(format!("package-{family}"));
        std::fs::create_dir(&folder).unwrap();
        for variant in ["first_test", "second_test"] {
            let arguments = ["nextest", "run", "--locked", variant];
            record_nextest(root, &folder, &format!("{family}-{variant}"), &arguments);
            checks.push(check(&folder, &arguments, "allow"));
        }
    }
    let suggestions = listed(&context, &connection);
    let rows = suggestions["data"]["requests"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{suggestions}");
    assert!(rows.iter().all(|row| row["eligible_for_offer"] == true));
    let ids: Vec<_> = rows.iter().map(|row| &row["review_id"]).collect();
    let last_positive = checks.pop().unwrap();
    checks.push(check(root, &["nextest", "run", "--debugger=other"], "ask"));
    rule["decision"] = json!("allow");
    let mut input = json!({"change":{"kind":"rule_edit","rule_id":"nextest-run","rule":rule},
        "review_ids":ids,"command_checks":checks});
    let incomplete = invoke(&context, &connection, "policy_propose", input.clone());
    assert!(
        incomplete["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("two observed variants")),
        "{incomplete}"
    );
    input["command_checks"]
        .as_array_mut()
        .unwrap()
        .push(last_positive);
    let proposed = invoke(&context, &connection, "policy_propose", input);
    assert_eq!(proposed["data"]["status"], "pending", "{proposed}");
    assert_eq!(
        proposed["data"]["comparison"]["command_checks"]
            .as_array()
            .unwrap()
            .len(),
        9
    );
}

#[test]
fn suggestions_keep_identical_commands_in_distinct_working_directories() {
    let (_fixture, context, connection, _) = nextest_review_fixture();
    let root = Path::new(&context.project_root);
    let folders = [root.join("first"), root.join("second")];
    for (id, folder) in ["first", "second"].into_iter().zip(&folders) {
        std::fs::create_dir(folder).unwrap();
        record_nextest(root, folder, id, &["nextest", "run", "--locked"]);
    }
    let suggestions = listed(&context, &connection);
    let rows = suggestions["data"]["requests"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{suggestions}");
    for folder in &folders {
        let row = rows
            .iter()
            .find(|row| row["variants"][0]["cwd"] == json!(folder))
            .unwrap();
        assert_eq!(row["times_asked"], 1, "{row}");
        assert_eq!(row["intentional_invocations"], 1, "{row}");
        assert_eq!(row["eligible_for_offer"], false, "{row}");
    }
    assert_ne!(rows[0]["review_id"], rows[1]["review_id"]);
}

#[test]
fn linked_proposals_require_coverage_of_variants_omitted_from_display() {
    let (_fixture, context, connection, mut rule) = nextest_review_fixture();
    let root = Path::new(&context.project_root);
    let [first, second, third] = ["a".repeat(350), "b".repeat(350), "c".repeat(350)];
    record_nextest(
        root,
        root,
        "long",
        &["nextest", "run", "--locked", &first, &second, &third],
    );
    record_nextest(
        root,
        root,
        "short",
        &["nextest", "run", "--locked", "short_test"],
    );
    let suggestions = listed(&context, &connection);
    let rows = suggestions["data"]["requests"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{suggestions}");
    let row = &rows[0];
    assert_eq!(row["variants"].as_array().unwrap().len(), 1, "{row}");
    assert_eq!(row["variants_truncated"], true, "{row}");
    assert_eq!(row["eligible_for_offer"], true, "{row}");
    let mut input = row["next_action"]["proposal_context"].clone();
    rule["decision"] = json!("allow");
    input["change"] = json!({"kind":"rule_edit","rule_id":"nextest-run","rule":rule});
    let result = invoke(&context, &connection, "policy_propose", input);
    assert!(
        result["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("two observed variants")),
        "{result}"
    );
    assert!(result["data"]["apply_arguments"].is_null(), "{result}");
}

#[test]
fn suggestions_partial_watcher_is_visible_without_an_invented_rule() {
    let (_root, context, connection) = fixture();
    record(&context, Some("watch"), false, true);
    let result = listed(&context, &connection);
    assert!(result["error"].is_null(), "{result}");
    let row = &result["data"]["requests"][0];
    assert_eq!(row["command"], "node --test --watch");
    assert_eq!(row["review_status"], "unsupported");
    assert!(row.get("request").is_none());
    assert!(row.get("suggested_change").is_none());
    assert_eq!(row["next_action"]["tool"], "history_list");
    assert_eq!(row["eligible_for_offer"], false);
}

#[test]
fn suggestions_find_a_session_behind_other_sessions_newer_records() {
    let (_root, context, connection) = fixture();
    record(&context, Some("early"), false, false);
    let mut busy = context.clone();
    busy.surface = "hook".into();
    busy.host_event_name = Some("PreToolUse".into());
    busy.session_id = Some("acme-busy".into());
    let source = "acme ".repeat(1200);
    for n in 0..400 {
        busy.tool_use_id = Some(format!("busy-{n}"));
        review::observations::decision(
            &busy,
            json!({"decision":"allow","operation":{"kind":"shell","source":source}}),
        )
        .unwrap();
    }
    let root = Path::new(&context.project_root);
    // The hook reply's bounded tail no longer reaches the session's Ask.
    assert!(review::observations::asked_decision(root, "acme-session", "early").is_none());
    let result = listed(&context, &connection);
    assert!(result["error"].is_null(), "{result}");
    assert_eq!(
        result["data"]["requests"][0]["command"],
        "curl http://localhost:3000/health"
    );
    let coverage = &result["data"]["coverage"];
    assert_eq!(coverage["complete"], true, "{coverage}");
    assert!(coverage["oldest_scanned_at"].is_string());
    assert_eq!(coverage["skipped_previous_policy"], 0);
}

#[test]
fn suggestions_recurrence_excludes_duplicates_escalation_and_missing_identity() {
    let (_root, context, connection) = fixture();
    record(&context, Some("first"), false, false);
    record(&context, Some("first"), false, false);
    record(&context, Some("retry"), true, false);
    let first = listed(&context, &connection);
    assert_eq!(first["data"]["requests"][0]["intentional_invocations"], 1);
    assert_eq!(first["data"]["requests"][0]["eligible_for_offer"], false);
    record(&context, Some("second"), false, false);
    let second = listed(&context, &connection);
    assert_eq!(second["data"]["requests"][0]["intentional_invocations"], 2);
    assert_eq!(second["data"]["requests"][0]["eligible_for_offer"], true);
    record(&context, None, false, false);
    assert_eq!(
        listed(&context, &connection)["data"]["requests"][0]["eligible_for_offer"],
        false
    );
}

#[test]
fn suggestions_count_a_codex_escalation_retry_once_without_its_sandbox_field() {
    let (_root, context, connection) = fixture();
    record_codex(&context, "PreToolUse", Some("exec-sandboxed"));
    record_codex(&context, "PreToolUse", Some("exec-escalated"));
    record_codex(&context, "PermissionRequest", None);
    let retried = listed(&context, &connection);
    assert_eq!(retried["data"]["requests"][0]["intentional_invocations"], 1);
    assert_eq!(retried["data"]["requests"][0]["eligible_for_offer"], false);
    // A later, separate request is a second deliberate invocation.
    record_codex(&context, "PreToolUse", Some("exec-later"));
    let recurring = listed(&context, &connection);
    assert_eq!(
        recurring["data"]["requests"][0]["intentional_invocations"],
        2
    );
    assert_eq!(recurring["data"]["requests"][0]["eligible_for_offer"], true);
}

#[test]
fn suggestions_count_each_request_escalated_on_its_first_attempt() {
    let (_root, context, connection) = fixture();
    // Network access needs escalation, so every deliberate request is escalated.
    record_codex(&context, "PreToolUse", Some("exec-first"));
    record_codex(&context, "PermissionRequest", None);
    let first = listed(&context, &connection);
    assert_eq!(first["data"]["requests"][0]["intentional_invocations"], 1);
    assert_eq!(first["data"]["requests"][0]["eligible_for_offer"], false);
    record_codex(&context, "PreToolUse", Some("exec-second"));
    record_codex(&context, "PermissionRequest", None);
    let second = listed(&context, &connection);
    assert_eq!(second["data"]["requests"][0]["intentional_invocations"], 2);
    assert_eq!(second["data"]["requests"][0]["eligible_for_offer"], true);
}

#[test]
fn suggestions_deferral_survives_reconnect_and_cannot_change_policy() {
    let (root, context, connection) = fixture();
    record(&context, Some("first"), false, false);
    record(&context, Some("second"), false, false);
    let before = Store::open(root.path())
        .unwrap()
        .read_checkpoint()
        .unwrap()
        .policy_revision;
    let result = listed(&context, &connection);
    let id = result["data"]["requests"][0]["review_id"].clone();
    let deferred = invoke(
        &context,
        &connection,
        "review_defer",
        json!({"session_id":"acme-session","review_ids":[id]}),
    );
    assert!(deferred["error"].is_null(), "{deferred}");
    let reconnect = Connection::new("reconnected".into());
    let mut reconnected = context.clone();
    reconnected.connection_id = Some("reconnected".into());
    let result = listed(&reconnected, &reconnect);
    assert!(result["error"].is_null(), "{result}");
    assert_eq!(result["data"]["requests"][0]["review_status"], "deferred");
    assert_eq!(result["data"]["requests"][0]["eligible_for_offer"], false);
    assert_eq!(
        Store::open(root.path())
            .unwrap()
            .read_checkpoint()
            .unwrap()
            .policy_revision,
        before
    );
    let foreign = invoke(
        &context,
        &connection,
        "review_defer",
        json!({"session_id":"other","review_ids":[id]}),
    );
    assert_eq!(foreign["error"]["code"], "invalid_input");
}

#[test]
fn suggestions_structured_projection_contains_action_examples_and_pending_recovery() {
    let (_root, context, connection) = fixture();
    record(&context, Some("first"), false, false);
    record(&context, Some("second"), false, false);
    let result = listed(&context, &connection);
    let data = &result["data"];
    assert!(data["coverage"]["available"].as_bool().unwrap());
    assert!(data["authoring_examples"][0]["change"]["rule"].is_object());
    assert!(
        data["approval_guidance"]
            .as_str()
            .unwrap()
            .contains("In-session approval is unavailable")
    );
    let row = &data["requests"][0];
    let mut input = row["next_action"]["proposal_context"].clone();
    input["change"] = row["suggested_change"].clone();
    let proposed = invoke(&context, &connection, "policy_propose", input);
    assert!(proposed["error"].is_null(), "{proposed}");
    let next = listed(&context, &connection);
    assert_eq!(next["data"]["requests"][0]["review_status"], "proposed");
    assert_eq!(next["data"]["requests"][0]["eligible_for_offer"], false);
    assert_eq!(
        next["data"]["requests"][0]["next_action"]["arguments"]["proposal_id"],
        proposed["data"]["proposal_id"]
    );
}

#[test]
fn suggestions_disabled_history_reports_unavailable_evidence() {
    let (_root, context, connection) = fixture();
    review::settings::history_fixture(&context, false);
    let result = listed(&context, &connection);
    assert_eq!(result["data"]["coverage"]["available"], false);
    assert_eq!(result["data"]["coverage"]["complete"], false);
}

#[test]
fn incomplete_history_warns_everywhere_without_hiding_the_saved_records() {
    let (root, context, connection) = fixture();
    record(&context, Some("first"), false, false);
    for (tool, field) in [
        ("history_list", "/data/integrity_warning"),
        ("suggestion_list", "/data/coverage/integrity_warning"),
    ] {
        let healthy = invoke(&context, &connection, tool, json!({}));
        assert!(healthy.pointer(field).is_none(), "{healthy}");
    }
    let store = review::storage::Store::open(root.path()).unwrap();
    let digest = store
        .read_checkpoint()
        .unwrap()
        .history_generation
        .strip_prefix("journal-")
        .unwrap()
        .to_owned();
    let marker = crate::layout::state(Path::new(&context.project_root))
        .join(format!("history-{digest}.error"));
    std::fs::write(&marker, b"").unwrap();

    let suggestions = listed(&context, &connection);
    let coverage = &suggestions["data"]["coverage"];
    assert_eq!(coverage["complete"], true, "{suggestions}");
    assert_eq!(coverage["available"], true);
    assert_eq!(suggestions["data"]["requests"].as_array().unwrap().len(), 1);
    let warning = &coverage["integrity_warning"];
    assert_eq!(warning["reason"], "records_not_saved");
    assert!(warning["affected"]["from"].is_string());
    assert!(warning["affected"]["to"].is_null());
    assert_eq!(warning["affected"]["records"], "unknown");

    let history = invoke(&context, &connection, "history_list", json!({}));
    assert_eq!(history["data"]["entries"].as_array().unwrap().len(), 1);
    assert_eq!(history["data"]["available"], false);
    assert_eq!(&history["data"]["integrity_warning"], warning);
    for tool in ["status", "doctor"] {
        let inspected = invoke(&context, &connection, tool, json!({}));
        assert_eq!(
            &inspected["data"]["history"]["integrity_warning"], warning,
            "{tool}: {inspected}"
        );
    }
    // Inspection neither clears the record nor adds to it.
    assert_eq!(std::fs::read(&marker).unwrap(), b"");
}

#[test]
fn suggestions_wire_projection_keeps_examples_actions_and_read_only_listing() {
    for agent in ["codex", "claude"] {
        let (_root, mut context, _connection) = fixture();
        context.agent = Some(agent.into());
        record(&context, Some("first"), false, false);
        record(&context, Some("second"), false, false);
        let transport =
            crate::mcp::tests::Transport::start(crate::mcp::Server::for_review(context).unwrap());
        let [initialize, ready] = crate::mcp::tests::initialize(&json!({}), agent);
        assert!(transport.request(&initialize)["error"].is_null());
        transport.send(&ready);
        let catalog =
            transport.request(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}));
        let tools = catalog["result"]["tools"].as_array().unwrap();
        let suggestion = tools
            .iter()
            .find(|tool| tool["name"] == "suggestion_list")
            .unwrap();
        assert_eq!(suggestion["annotations"]["readOnlyHint"], true);
        let deferred = tools
            .iter()
            .find(|tool| tool["name"] == "review_defer")
            .unwrap();
        assert_eq!(deferred["annotations"]["readOnlyHint"], false);
        let response = transport.call(
            json!(3),
            "suggestion_list",
            &json!({"session_id":"acme-session"}),
        );
        assert!(response["error"].is_null(), "{response}");
        let structured = &response["result"]["structuredContent"]["data"];
        let text: Value =
            serde_json::from_str(response["result"]["content"][1]["text"].as_str().unwrap())
                .unwrap();
        for key in [
            "coverage",
            "requests",
            "authoring_examples",
            "approval_guidance",
        ] {
            assert_eq!(text["data"][key], structured[key], "{key}");
        }
        assert_eq!(structured["requests"][0]["eligible_for_offer"], true);
        assert!(
            structured["requests"][0]["next_action"]["proposal_context"]["review_ids"].is_array()
        );
        transport.close().1.unwrap();
    }
}

#[test]
fn a_full_deferral_store_refuses_with_capacity_guidance_instead_of_reconnecting() {
    let (root, context, connection) = fixture();
    record(&context, Some("first"), false, false);
    let id = listed(&context, &connection)["data"]["requests"][0]["review_id"].clone();
    Store::open(root.path())
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            state.dismissed_reviews = (0..1024).map(|index| format!("{index:064x}")).collect();
            Ok(json!({}))
        })
        .unwrap();
    let refused = invoke(
        &context,
        &connection,
        "review_defer",
        json!({"session_id":"acme-session","review_ids":[id]}),
    );
    let error = &refused["error"];
    assert_eq!(error["code"], "capacity_reached", "{refused}");
    assert!(error["operator_route"].is_null(), "{refused}");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("no additional deferrals can be stored"),
        "{message}"
    );
    assert!(!message.contains("reconnect"), "{message}");
}

#[test]
fn suggestions_history_clear_preserves_explicit_deferral() {
    let (root, context, connection) = fixture();
    record(&context, Some("first"), false, false);
    record(&context, Some("second"), false, false);
    let first = listed(&context, &connection);
    let id = first["data"]["requests"][0]["review_id"].clone();
    let deferred = invoke(
        &context,
        &connection,
        "review_defer",
        json!({"session_id":"acme-session","review_ids":[id]}),
    );
    assert!(deferred["error"].is_null());
    crate::review::history_settings(&context, None, None, true, &|| Ok(())).unwrap();
    record(&context, Some("third"), false, false);
    record(&context, Some("fourth"), false, false);
    let next = listed(&context, &connection);
    assert_eq!(next["data"]["requests"][0]["review_id"], id);
    assert_eq!(next["data"]["requests"][0]["review_status"], "deferred");
    assert_eq!(
        Store::open(root.path())
            .unwrap()
            .read_checkpoint()
            .unwrap()
            .dismissed_reviews
            .len(),
        1
    );
}
