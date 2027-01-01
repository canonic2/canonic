//! Behavioral checks for the canonical project tool surface and authority separation.
mod application;
mod apply_cost;
mod cross_source;
mod documentation;
mod file_editing;
mod graphql;
mod guided;
mod historical_annotations;
mod integration_recovery;
mod pack_acquisition;
mod pack_identity;
mod pack_info;
mod pack_verbs;
mod parity;
mod prefix_reviews;
mod reclamation;
mod registry_enrollment;
mod rule_proposals;
mod storage_growth;
mod suggestion_workflow;
mod sweep_cost;
use super::*;

#[test]
fn executable_discovery_review_keeps_approval_arguments_below_host_output_limits() {
    let arguments = json!({"reference":"acme-review","change":"Configure Rust executables"});
    let mut data = json!({"apply_arguments":arguments,"proposal_id":"acme-proposal",
        "comparison":{"feedback_changes":"x".repeat(80 * 1024)},
        "rules":{"rules":"y".repeat(20 * 1024)},
        "report_resources":[{"uri":"shield-review://acme/comparison"}]});
    bound_policy_result(&mut data).unwrap();
    assert!(crate::json::fits(&data, 16 * 1024));
    assert_eq!(data["apply_arguments"], arguments);
    assert_eq!(
        data["report_resources"][0]["uri"],
        "shield-review://acme/comparison"
    );
    assert_eq!(data["missing"], json!(["rules", "comparison"]));
}

#[test]
fn proposal_inspection_counts_report_links_in_its_inline_budget() {
    let (_root, context, _connection) = fixture();
    let action = json!({"tool":"policy_review","arguments":{"proposal_id":"proposal-acme"}});
    let mut data = json!({"proposal_id":"proposal-acme","candidate_digest":"acme-digest",
        "operation":"pack_update","review_action":action,"comparison":""});
    let remaining = INLINE_POLICY_BYTES - crate::json::encoded_len(&data).unwrap();
    data["comparison"] = json!("x".repeat(remaining));
    assert!(crate::json::fits(&data, INLINE_POLICY_BYTES));
    let result = result_envelope(&context, "policy_show", Ok(data));
    assert!(result["error"].is_null(), "{result}");
    let data = &result["data"];
    assert!(crate::json::fits(data, INLINE_POLICY_BYTES));
    assert_eq!(data["review_action"], action);
    assert_eq!(data["report_resources"].as_array().unwrap().len(), 3);
    assert_eq!(data["missing"], json!(["comparison"]));
}

#[test]
fn an_oversized_policy_batch_leaves_the_existing_review_pending() {
    let (root, context, connection) = fixture();
    let existing = proposal(&context, &connection, "existing-review");
    let id = existing["data"]["proposal_id"].as_str().unwrap();
    let changes: Vec<_> = (0..12)
        .map(|index| {
            let mut rule = rule(&format!("acme-rule-{index}"), "allow");
            rule["reason"] = json!("Allow this Acme read for the reviewed operation. ".repeat(48));
            json!({"kind":"rule_add","rule":rule})
        })
        .collect();
    let oversized = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({"changes":changes,"idempotency_key":"oversized-review"}),
    );
    assert_eq!(
        oversized["error"]["code"], "proposal_review_too_large",
        "{oversized}"
    );
    assert!(
        oversized["error"]["message"]
            .as_str()
            .unwrap()
            .contains("smaller proposals")
    );
    let state = Store::open(root.path()).unwrap().read_checkpoint().unwrap();
    assert_eq!(state.proposals.len(), 1);
    assert_eq!(state.proposals[0].id, id);
    assert_eq!(state.proposals[0].status, "pending");
    let shown = invoke(
        &context,
        &connection,
        "policy_show",
        json!({"proposal_id":id}),
    );
    assert_eq!(
        shown["data"]["apply_arguments"],
        existing["data"]["apply_arguments"]
    );
}
use crate::{
    configuration::Bundle,
    review::{self, storage::Store},
};
use std::{collections::BTreeMap, path::Path};

#[test]
fn policy_show_retains_authorization_event_pages_over_the_inline_approval_limit() {
    let (root, context, connection) = fixture();
    let result = proposal(&context, &connection, "acme-paged-review");
    let id = result["data"]["proposal_id"].as_str().unwrap();
    let expected = Store::open(root.path())
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            let source = state
                .authorization_events
                .iter()
                .find(|event| event["links"]["proposal_id"] == id)
                .unwrap()
                .clone();
            for _ in 0..8 {
                let mut event = source.clone();
                event["event_id"] = json!(state.id("event"));
                event["details"]["fixture"] = json!("Acme review evidence. ".repeat(200));
                state.authorization_events.push(event);
            }
            Ok(json!(
                state
                    .authorization_events
                    .iter()
                    .filter(|event| event["links"]["proposal_id"] == id)
                    .map(|event| event["event_id"].as_str().unwrap())
                    .collect::<std::collections::BTreeSet<_>>()
            ))
        })
        .unwrap();
    let mut args = json!({"proposal_id":id,"section":"authorization_events","limit":6});
    let mut seen = Vec::new();
    for page in 0..2 {
        let shown = invoke(&context, &connection, "policy_show", args.clone());
        assert!(shown["error"].is_null(), "{shown}");
        let data = &shown["data"];
        let events = data["authorization_events"].as_array().unwrap();
        if page == 0 {
            assert!(!crate::json::fits(data, 16 * 1024));
            assert_eq!(events.len(), 6);
            assert!(data["next_cursor"].is_string());
            args["cursor"] = data["next_cursor"].clone();
        } else {
            assert!(data["next_cursor"].is_null());
        }
        seen.extend(
            events
                .iter()
                .map(|event| event["event_id"].as_str().unwrap().to_owned()),
        );
    }
    seen.sort();
    assert_eq!(json!(seen), expected);
}

#[test]
fn terminal_history_handoff_omits_null_options_and_parses_with_clap() {
    use clap::Parser;
    let (_root, context, _) = fixture();
    let action = operator_action(
        &context,
        "history_configure",
        &json!({"enabled":false,"limit":null}),
    )
    .unwrap();
    let argv = action["argv"].as_array().unwrap();
    assert!(!argv.contains(&json!("--limit")));
    let invocation = std::iter::once("shield").chain(argv.iter().map(|arg| arg.as_str().unwrap()));
    crate::cli::Cli::try_parse_from(invocation).unwrap();
}

fn fixture() -> (assert_fs::TempDir, Context, Connection) {
    fixture_with(&Bundle::capture(r#"{"schema_version":1,"packs":[]}"#, &[], None).unwrap())
}

#[test]
fn explicit_history_project_is_read_only_and_does_not_rebind_the_connection() {
    let (_source, source, connection) = fixture();
    let target_root = Path::new(&source.project_root).join("worktree");
    std::fs::create_dir(&target_root).unwrap();
    let mut target = initialize_fixture(
        &target_root,
        &Bundle::capture(r#"{"schema_version":1,"packs":[]}"#, &[], None).unwrap(),
    );
    target.agent = Some("codex".into());
    Store::open(&target_root).unwrap().update(&target, &||Ok(()), |state| {
        for id in ["target-one", "target-two"] {
            for _ in 0..20 {
                let event=state.event("decision",&target,json!({"request_id":id}),json!({}),json!({"operation":{"kind":"argv","executable":"acme","arguments":[]},"evaluation":{"decision":"deny"}}));
                state.record(event);
            }
        }
        Ok(Value::Null)
    }).unwrap();
    let args = json!({"project":target.project_root,"denied":true,"agent":"codex","limit":1});
    let result = invoke(&source, &connection, "history_list", args.clone());
    assert!(result["error"].is_null(), "{result}");
    assert_eq!(result["project_id"], target.project_id);
    assert_eq!(result["data"]["entries"].as_array().unwrap().len(), 1);
    let route = &result["data"]["entries"][0]["details"];
    assert_eq!(route["project"], target.project_root);
    let mut show = route.clone();
    show.as_object_mut().unwrap().remove("tool");
    let shown = invoke(&source, &connection, "history_show", show);
    assert!(shown["error"].is_null(), "{shown}");
    assert_eq!(shown["project_id"], target.project_id);
    let mut wrong_cursor = args.clone();
    wrong_cursor["cursor"] = result["data"]["next_cursor"].clone();
    wrong_cursor["project"] = json!(source.project_root);
    assert_eq!(
        invoke(&source, &connection, "history_list", wrong_cursor)["error"]["code"],
        "invalid_cursor"
    );
    let normal = invoke(&source, &connection, "history_list", json!({}));
    assert_eq!(normal["project_id"], source.project_id);
    assert_eq!(
        normal["data"]["entries"].as_array().unwrap().as_slice(),
        [] as [serde_json::Value; 0]
    );
    let unauthorized = invoke(
        &source,
        &connection,
        "disable",
        json!({"project":target.project_root}),
    );
    assert!(unauthorized["error"].is_object());
    let nested = target_root.join("nested");
    std::fs::create_dir(&nested).unwrap();
    assert!(
        invoke(
            &source,
            &connection,
            "history_list",
            json!({"project":nested})
        )["error"]
            .is_object()
    );
    let absent = assert_fs::TempDir::new().unwrap();
    assert!(
        invoke(
            &source,
            &connection,
            "history_list",
            json!({"project":absent.path()})
        )["error"]
            .is_object()
    );
    assert!(!absent.path().join(".shield").exists());
    let (_outside, outside, _) = fixture();
    assert!(
        invoke(
            &source,
            &connection,
            "history_list",
            json!({"project":outside.project_root})
        )["error"]
            .is_object()
    );
    assert!(
        invoke(
            &source,
            &connection,
            "history_list",
            json!({"project":"relative"})
        )["error"]
            .is_object()
    );
}

#[test]
fn history_of_a_folder_without_records_says_what_to_correct() {
    let (_root, context, connection) = fixture();
    let refused = |tool: &str, mut args: Value, project: &Path| {
        args["project"] = json!(project);
        let error = invoke(&context, &connection, tool, args)["error"].clone();
        let message = error["message"].as_str().unwrap().to_owned();
        (error, message)
    };
    // A removed worktree names the selector to correct, not a project to repair.
    let gone = Path::new(&context.project_root).join("worktrees/gone");
    for (tool, args) in [
        ("history_list", json!({})),
        ("history_show", json!({"entry_id":"target-one"})),
    ] {
        let (error, message) = refused(tool, args, &gone);
        assert_eq!(error["code"], "project_not_found", "{error}");
        assert!(error["operator_route"].is_null(), "{error}");
        assert!(message.contains(gone.to_str().unwrap()), "{message}");
        assert!(message.contains("worktree's location"), "{message}");
    }
    // An existing folder without Shield is an enrollment question.
    let plain = Path::new(&context.project_root).join("plain");
    std::fs::create_dir(&plain).unwrap();
    let (error, message) = refused("history_list", json!({}), &plain);
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert!(message.contains("enrollment"), "{message}");
    // A new worktree has the committed policy before Shield has run there.
    std::fs::create_dir(plain.join(".shield")).unwrap();
    std::fs::write(
        plain.join(".shield/config.yml"),
        "schema_version: 1\npacks: []\n",
    )
    .unwrap();
    let (_, message) = refused("history_list", json!({}), &plain);
    assert!(message.contains("no recorded history yet"), "{message}");
}

/// Records one decision per row: its entry ID, session and policy decision.
fn record_decisions(context: &Context, rows: &[(&str, &str, &str)]) {
    let store = Store::open(Path::new(&context.project_root)).unwrap();
    for (id, session, decision) in rows {
        let mut agent = context.clone();
        agent.session_id = Some((*session).into());
        store
            .update(&agent, &|| Ok(()), |state| {
                let event = state.event(
                    "decision",
                    &agent,
                    json!({"request_id":id}),
                    json!({}),
                    json!({"operation":{"kind":"argv","executable":"acme","arguments":[]},
                        "evaluation":{"decision":decision}}),
                );
                state.record(event);
                Ok(Value::Null)
            })
            .unwrap();
    }
}

#[test]
fn history_list_pages_one_decision_within_a_session() {
    let (_root, context, connection) = fixture();
    record_decisions(
        &context,
        &[
            ("ask-one", "acme-one", "ask"),
            ("allow-one", "acme-one", "allow"),
            ("ask-other", "acme-two", "ask"),
            ("deny-one", "acme-one", "deny"),
            ("ask-two", "acme-one", "ask"),
        ],
    );
    let mut args = json!({"decision":"ask","session_id":"acme-one","limit":1});
    let first = invoke(&context, &connection, "history_list", args.clone());
    assert_eq!(first["data"]["entries"].as_array().unwrap().len(), 1);
    args["cursor"] = first["data"]["next_cursor"].clone();
    let last = invoke(&context, &connection, "history_list", args.clone());
    assert!(last["data"]["next_cursor"].is_null(), "{last}");
    let mut seen = [&first, &last].map(|page| {
        let row = &page["data"]["entries"][0];
        assert_eq!(row["decision"], "ask");
        row["entry_id"].as_str().unwrap()
    });
    seen.sort_unstable();
    assert_eq!(seen, ["ask-one", "ask-two"]);
    // A cursor belongs to the decision it was listed with.
    args["decision"] = json!("deny");
    assert_eq!(
        invoke(&context, &connection, "history_list", args)["error"]["code"],
        "invalid_cursor"
    );
}

#[test]
fn a_history_batch_reads_every_entry_through_one_reader_slot() {
    let (root, context, connection) = fixture();
    let ids: Vec<String> = (0..24).map(|i| format!("entry-{i:02}")).collect();
    let rows: Vec<_> = ids
        .iter()
        .map(|id| (id.as_str(), "acme-one", "ask"))
        .collect();
    record_decisions(&context, &rows);
    let store = Store::open(root.path()).unwrap();
    let held = review::storage::history::hold_readers(&store, 1);
    let mut asked = ids.clone();
    asked.push("entry-missing".into());
    let batch = invoke(
        &context,
        &connection,
        "history_show",
        json!({"entry_ids":asked}),
    );
    assert_eq!(batch["data"]["succeeded"], ids.len(), "{batch}");
    let results = batch["data"]["results"].as_array().unwrap();
    for (result, id) in results.iter().zip(&ids) {
        assert_eq!(result["data"]["entry_id"], json!(id));
    }
    assert_eq!(results[ids.len()]["error"]["code"], "not-found");
    drop(held);
    // With no slot free the call is refused as retryable, never as not found.
    let _held = review::storage::history::hold_readers(&store, 0);
    for (tool, args) in [
        ("history_show", json!({"entry_ids":ids})),
        ("suggestion_list", json!({})),
    ] {
        let busy = invoke(&context, &connection, tool, args);
        assert_eq!(busy["error"]["code"], "overloaded", "{busy}");
    }
}

#[test]
fn an_entry_in_unreadable_history_is_not_reported_as_missing() {
    let (root, context, connection) = fixture();
    record_decisions(&context, &[("ask-one", "acme-one", "ask")]);
    let segment = std::fs::read_dir(crate::layout::state(root.path()))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .unwrap();
    let saved = std::fs::read_to_string(&segment).unwrap();
    std::fs::write(&segment, saved.replacen("acme-one", "acme-two", 1)).unwrap();
    let shown = invoke(
        &context,
        &connection,
        "history_show",
        json!({"entry_id":"ask-one"}),
    );
    assert_eq!(shown["error"]["code"], "io_failure", "{shown}");
}

#[test]
fn history_list_filters_one_session_and_returns_compact_rows() {
    let (root, context, connection) = fixture();
    let store = Store::open(root.path()).unwrap();
    for (session, id) in [
        ("acme-one", "first"),
        ("acme-two", "second"),
        ("acme-one", "third"),
    ] {
        let mut agent = context.clone();
        agent.session_id = Some(session.into());
        store
            .update(&agent, &|| Ok(()), |state| {
                let event = state.event(
                    "decision",
                    &agent,
                    json!({"request_id":id}),
                    json!({}),
                    json!({"operation":{"kind":"shell","source":"acme ".repeat(800)},
                        "evaluation":{"decision":"deny","explanation":{"decision":"deny",
                            "reason":"r".repeat(1024),
                            "matches":[{"applied":true,"decision":"deny","rule_id":"acme-deny",
                                "rule_ref":{"scope":"custom","rule_id":"acme-deny"}}]}}}),
                );
                state.record(event);
                Ok(Value::Null)
            })
            .unwrap();
    }
    let mut args = json!({"session_id":"acme-one","denied":true,"limit":1});
    let mut seen = Vec::new();
    loop {
        let page = invoke(&context, &connection, "history_list", args.clone());
        assert!(page["error"].is_null(), "{page}");
        let [row] = page["data"]["entries"].as_array().unwrap().as_slice() else {
            panic!("one row per page: {page}");
        };
        assert_eq!(row["session_id"], "acme-one");
        assert_eq!(row["decision"], "deny");
        assert_eq!(row["rule"]["rule_id"], "acme-deny");
        assert_eq!(row["command_truncated"], true);
        assert_eq!(row["details"]["tool"], "history_show");
        assert!(row.get("evaluation").is_none() && row.get("observations").is_none());
        assert!(row.to_string().len() < 2048, "{row}");
        seen.push(row["entry_id"].as_str().unwrap().to_owned());
        if page["data"]["next_cursor"].is_null() {
            break;
        }
        args["cursor"] = page["data"]["next_cursor"].clone();
    }
    seen.sort();
    assert_eq!(seen, ["first", "third"]);
    let shown = invoke(
        &context,
        &connection,
        "history_show",
        json!({"entry_id":"third"}),
    );
    assert_eq!(
        shown["data"]["evaluation"]["explanation"]["matches"][0]["rule_id"],
        "acme-deny"
    );
}

#[test]
fn history_previews_name_a_complete_stateless_observation_route() {
    let (root, context, connection) = fixture();
    Store::open(root.path()).unwrap().update(&context, &||Ok(()), |state| {
        for _ in 0..20 {
            let event=state.event("decision",&context,json!({"request_id":"acme-history"}),json!({}),json!({"operation":{"kind":"argv","executable":"acme","arguments":[]},"evaluation":{"decision":"ask"}}));
            state.record(event);
        }
        Ok(Value::Null)
    }).unwrap();
    let shown = invoke(
        &context,
        &connection,
        "history_show",
        json!({"entry_id":"acme-history"}),
    );
    assert!(shown["error"].is_null(), "{shown}");
    let entry = &shown["data"];
    assert_eq!(entry["observations_total"], 20);
    assert!(entry["observations"].as_array().unwrap().len() <= 16);
    assert_eq!(entry["observations_list"]["section"], "observations");
    let connection = Connection::new("reconnected-history".into());
    let mut args = json!({"entry_id":"acme-history","section":"observations","limit":3});
    let mut seen = std::collections::BTreeSet::new();
    loop {
        let page = invoke(&context, &connection, "history_show", args.clone());
        assert!(page["error"].is_null(), "{page}");
        for event in page["data"]["observations"].as_array().unwrap() {
            assert!(seen.insert(event["event_id"].as_str().unwrap().to_owned()));
        }
        if page["data"]["next_cursor"].is_null() {
            break;
        }
        args["cursor"] = page["data"]["next_cursor"].clone();
    }
    assert_eq!(seen.len(), 20);
    args["cursor"] = json!("malformed");
    assert_eq!(
        invoke(&context, &connection, "history_show", args)["error"]["code"],
        "invalid_cursor"
    );
}

#[test]
fn first_runtime_use_keeps_diagnostic_handles() {
    let (_root, context, connection) = fixture();
    let status = call(&context, &connection, "status", &json!({}), &|| Ok(()));
    let brief = call(
        &context,
        &connection,
        "status",
        &json!({"readiness_agent":"claude"}),
        &|| Ok(()),
    );
    assert_eq!(
        brief["data"]["live_host_verification"], "unchecked",
        "{brief}"
    );
    assert!(brief["data"].get("coverage").is_none());
    let handle = status["data"]["policy_candidate_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let proposed = call(
        &context,
        &connection,
        "policy_propose",
        &json!({"change":{"kind":"rule_add","rule":rule("after-diagnostics","allow")}}),
        &|| Ok(()),
    );
    assert!(proposed["error"].is_null(), "{proposed}");
    assert!(connection.views.lock().unwrap().get(&handle).is_ok());
}

#[test]
fn contextual_resolution_refusals_preserve_safe_mcp_invalid_input_messages() {
    let names = std::collections::BTreeSet::from(["region".into()]);
    let error = crate::policy::Error::Contract("template names an undeclared setting")
        .in_resolution("inspect", "guidance.message", &names)
        .in_selection("pack:acme-selection");
    let (code, message) = error_fields(&error.into());
    assert_eq!(code, "invalid_input");
    for identifier in [
        "pack:acme-selection",
        "inspect",
        "guidance.message",
        "region",
    ] {
        assert!(message.contains(identifier), "{message}");
    }
    assert!(!message.contains("retained state is invalid"));
}

#[test]
fn shield_mode_mcp_requires_the_exact_human_confirmation_even_while_disabled() {
    for agent in ["claude", "codex"] {
        let (root, mut context, connection) = fixture();
        context.agent = Some(agent.into());
        for (name, enabled) in [("disable", false), ("enable", true)] {
            let before = crate::review::mode::current(root.path()).unwrap();
            let unconfirmed = call(&context, &connection, name, &json!({}), &|| Ok(()));
            assert!(unconfirmed["error"].is_object(), "{unconfirmed}");
            let fabricated =
                call_with_confirmation(&context, &connection, name, &json!({}), &|| Ok(()), true);
            assert!(fabricated["error"].is_object(), "{fabricated}");
            assert!(
                admin_confirmation(
                    &context,
                    &connection,
                    name,
                    &json!({"confirmed":true}),
                    &|| Ok(())
                )
                .is_err()
            );
            assert_eq!(crate::review::mode::current(root.path()).unwrap(), before);
            let (_, declined) =
                admin_confirmation(&context, &connection, name, &json!({}), &|| Ok(()))
                    .unwrap()
                    .unwrap();
            discard_admin(&connection, declined);
            let (_, binding) =
                admin_confirmation(&context, &connection, name, &json!({}), &|| Ok(()))
                    .unwrap()
                    .unwrap();
            let foreign = Connection::new("acme-foreign".into());
            let rejected = call_with_bound_confirmation(
                &context,
                &foreign,
                name,
                &json!({}),
                &|| Ok(()),
                true,
                Some(binding),
            );
            assert!(rejected["error"].is_object());
            assert_eq!(crate::review::mode::current(root.path()).unwrap(), before);
            let result = call_with_bound_confirmation(
                &context,
                &connection,
                name,
                &json!({}),
                &|| Ok(()),
                true,
                Some(binding),
            );
            assert!(result["error"].is_null(), "{agent}: {result}");
            assert_eq!(
                result["data"]["enforcement"],
                if enabled { "enabled" } else { "disabled" }
            );
            assert_eq!(crate::review::mode::current(root.path()).unwrap(), enabled);
            let replay = call_with_bound_confirmation(
                &context,
                &connection,
                name,
                &json!({}),
                &|| Ok(()),
                true,
                Some(binding),
            );
            assert!(replay["error"].is_object());
        }
    }
}

#[test]
fn candidate_artifact_failure_does_not_blame_tool_arguments() {
    let (_root, context, _connection) = fixture();
    let response = failure(&context, &crate::policy::Error::ArtifactMismatch.into());
    assert_eq!(response["error"]["code"], "candidate_error");
    let message = response["error"]["message"].as_str().unwrap();
    assert!(message.contains("The policy files were not changed"));
    assert!(!message.contains("Invalid input"));
    assert!(response["error"]["operator_route"].is_null());
}

/// An enrolled project whose active policy is `candidate`.
fn fixture_with(candidate: &Bundle) -> (assert_fs::TempDir, Context, Connection) {
    let root = assert_fs::TempDir::new().unwrap();
    let candidates = BTreeMap::from([("project".into(), json!(candidate))]);
    let revision = crate::configuration::Evaluator::new(review::snapshots(&candidates).unwrap())
        .unwrap()
        .revision()
        .to_owned();
    Store::initialize_active(
        root.path(),
        candidates,
        &revision,
        json!({"sources":{},"default":null,"installed":[],"projection":null}),
    )
    .unwrap();
    let mut context = review::open(root.path()).unwrap();
    context.surface = "mcp".into();
    context.agent = Some("acme".into());
    context.connection_id = Some("one".into());
    (root, context, Connection::new("one".into()))
}
fn invoke(context: &Context, connection: &Connection, name: &str, args: Value) -> Value {
    let result = call(context, connection, name, &args, &|| Ok(()));
    drop(args);
    result
}

#[test]
fn opencode_mcp_setup_preview_accepts_a_matching_external_entry_without_writes() {
    let (root, mut context, connection) = fixture();
    context.agent = Some("opencode".into());
    let binary = std::env::current_exe().unwrap().canonicalize().unwrap();
    let source = json!({"mcp":{"shield":{"type":"local","command":[binary,"mcp","serve","--project",".","--agent","opencode"],"enabled":true},"acme":{"type":"remote","url":"https://example.com/mcp"}}}).to_string();
    std::fs::write(root.path().join("opencode.json"), &source).unwrap();
    // The MCP preview alias maps to this canonical read-only administrative call.
    let result = invoke(
        &context,
        &connection,
        "mcp_setup",
        json!({"agents":["opencode"],"dry_run":true}),
    );
    assert!(result["error"].is_null(), "{result}");
    assert!(
        result["data"].to_string().contains("mcp_ownership"),
        "{result}"
    );
    assert!(result["data"].to_string().contains("external"), "{result}");
    assert_eq!(
        std::fs::read_to_string(root.path().join("opencode.json")).unwrap(),
        source
    );
    assert!(!root.path().join(".opencode/plugins/shield.js").exists());
}
fn rule(id: &str, decision: &str) -> Value {
    json!({"id":id,"decision":decision,"conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["read"]}},"reason":"Acme review"})
}
fn request(context: &Context) -> Value {
    json!({"input":{"kind":"argv","executable":"acme","arguments":["read"],"original_input":{"command":"acme read"}},"context":{"cwd":context.project_root,"environment":{}}})
}
fn proposal(context: &Context, connection: &Connection, id: &str) -> Value {
    invoke(
        context,
        connection,
        "policy_propose",
        json!({"change":{"kind":"rule_add","rule":rule(id,"allow")},"idempotency_key":id}),
    )
}

#[test]
fn record_only_proposal_inspection_exposes_lazy_handles_with_exact_arguments() {
    use clap::Parser as _;
    let (root, context, connection) = fixture();
    let proposed = proposal(&context, &connection, "lazy-inspection");
    assert!(proposed["error"].is_null(), "{proposed}");
    *connection.views.lock().unwrap() = views::Views::new("acme-fresh-inspection".into());
    let checkpoint = root.path().join(".shield/state/state.json");
    let before = std::fs::read(&checkpoint).unwrap();
    let logs = assert_fs::TempDir::new().unwrap();
    let cli = crate::cli::Cli::parse_from([
        "shield",
        "--debug-log-dir",
        logs.path().to_str().unwrap(),
        "status",
    ]);
    let log = std::sync::Arc::new(crate::diagnostics::Log::open(&cli));
    let trace = log.request("command", "policy_show", None, None).unwrap();
    let inspected;
    {
        let _scope = trace.enter();
        inspected = invoke(
            &context,
            &connection,
            "policy_show",
            json!({"proposal_id":proposed["data"]["proposal_id"]}),
        );
        assert!(inspected["error"].is_null(), "{inspected}");
        assert_eq!(trace.recorded_count("policy.preparations"), 0);
        assert_eq!(trace.recorded_count("history.captures"), 0);
    }
    trace.finish("success");
    assert_eq!(
        inspected["data"]["apply_arguments"],
        proposed["data"]["apply_arguments"]
    );
    assert_eq!(std::fs::read(&checkpoint).unwrap(), before);
    let mut input = request(&context);
    input["candidate_id"] = inspected["data"]["after_candidate_id"].clone();
    let evaluated = invoke(&context, &connection, "policy_evaluate", input);
    assert_eq!(evaluated["data"]["decision"], "allow", "{evaluated}");
}

fn dependency_registry(
    root: &assert_fs::TempDir,
    context: &Context,
    dependencies: &Value,
    corrupt: bool,
) -> assert_fs::TempDir {
    let source = assert_fs::TempDir::new().unwrap();
    let directory = source.path().canonicalize().unwrap();
    let parent = json!({"schema_version":2,"id":"acme/parent","version":"1.0.0","description":"Acme dependency fixture","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["dependencies-v1","structured-rules-v1"],"dependencies":dependencies,"rules":[],"kind":"pack"}).to_string();
    let child = json!({"schema_version":2,"id":"acme/child","version":"1.0.0","description":"Acme child","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"read","reason":"Acme dependency fixture","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["read"]}},"decision":"ask"}],"kind":"pack"}).to_string();
    std::fs::write(directory.join("parent.yml"), &parent).unwrap();
    std::fs::write(directory.join("child.yml"), &child).unwrap();
    let catalog = json!({"schema_version":1,"packs":[{"id":"acme/parent","version":"1.0.0","path":"parent.yml","sha256":crate::policy::fingerprint(parent.as_bytes())},{"id":"acme/child","version":"1.0.0","path":"child.yml","sha256":if corrupt { "0".repeat(64) } else { crate::policy::fingerprint(child.as_bytes()) }}]});
    std::fs::write(directory.join("catalog.json"), catalog.to_string()).unwrap();
    Store::open(root.path()).unwrap().update(context, &|| Ok(()), |state| {
        state.operator["sources"]["acme-dependencies"] = json!({"identity":crate::policy::fingerprint(directory.to_str().unwrap().as_bytes()),"location":directory,"key":null});
        Ok(json!({}))
    }).unwrap();
    source
}

fn dependency_proposal(context: &Context, connection: &Connection, key: &str) -> Value {
    invoke(
        context,
        connection,
        "policy_propose",
        json!({"change":{"kind":"pack_add","reference":"acme-dependencies/acme/parent"},"idempotency_key":key}),
    )
}

fn registry_release(
    source: &assert_fs::TempDir,
    id: &str,
    version: &str,
    requirement: Option<&str>,
) {
    let template = if requirement.is_some() {
        "parent.yml"
    } else {
        "child.yml"
    };
    let mut pack: Value =
        serde_json::from_slice(&std::fs::read(source.path().join(template)).unwrap()).unwrap();
    pack["id"] = json!(id);
    pack["version"] = json!(version);
    if let Some(requirement) = requirement {
        pack["dependencies"][0]["requirement"] = json!(requirement);
    }
    let path = format!("{}-{version}.yml", id.replace('/', "-"));
    let bytes = pack.to_string();
    std::fs::write(source.path().join(&path), &bytes).unwrap();
    let catalog_path = source.path().join("catalog.json");
    let mut catalog: Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    catalog["packs"].as_array_mut().unwrap().push(json!({"id":id,"version":version,"path":path,"sha256":crate::policy::fingerprint(bytes.as_bytes())}));
    std::fs::write(catalog_path, catalog.to_string()).unwrap();
}

fn pack_change(context: &Context, connection: &Connection, change: Value, key: &str) -> Value {
    let result = invoke(
        context,
        connection,
        "policy_propose",
        json!({"change":change,"idempotency_key":key}),
    );
    drop(change);
    result
}

fn commit_pack_change(context: &Context, connection: &Connection, change: Value, key: &str) {
    let proposed = pack_change(context, connection, change, key);
    assert_eq!(proposed["error"], Value::Null, "{proposed}");
    if proposed["data"]["unchanged"] == true {
        assert_eq!(proposed["data"]["committed"], false, "{proposed}");
        assert!(proposed["data"].get("proposal_id").is_none(), "{proposed}");
        return;
    }
    review::operator::commit_proposal_fixture(
        context,
        proposed["data"]["proposal_id"].as_str().unwrap(),
    )
    .unwrap();
}

#[test]
fn a_pack_proposal_applies_from_the_per_user_store_after_the_folder_cache_is_gone() {
    let (root, context, connection) = fixture();
    let _source = dependency_registry(&root, &context, &json!([]), false);
    let proposed = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/child"}),
        "install-from-store",
    );
    assert_eq!(proposed["error"], Value::Null, "{proposed}");
    // The proposal holds file texts; its pack artifact lives in the per-user
    // store, so a folder without its ignored cache still applies it.
    let _ = std::fs::remove_dir_all(root.path().join(".shield/cache"));
    review::operator::commit_proposal_fixture(
        &context,
        proposed["data"]["proposal_id"].as_str().unwrap(),
    )
    .unwrap();
    let state = review::storage::Store::open(root.path())
        .unwrap()
        .read_checkpoint()
        .unwrap();
    assert_eq!(state.operator["installed"][0]["id"], "acme/child");
    assert!(crate::review::files::load(root.path()).is_ok());
}

#[test]
fn pack_restore_recovers_locked_artifacts_after_readonly_diagnostics() {
    let (root, context, connection) = fixture();
    let _source = dependency_registry(&root, &context, &json!([]), false);
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/child"}),
        "install",
    );
    // A fresh worktree has the files but not the ignored artifact cache, and
    // this machine has never stored the release.
    let cache = root.path().join(".shield/cache");
    let artifacts: Vec<_> = std::fs::read_dir(&cache)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    std::fs::remove_dir_all(&cache).unwrap();
    let store = super::super::files::artifact_store().unwrap();
    for name in &artifacts {
        let _ = std::fs::remove_file(store.join(name));
    }
    for name in ["status", "doctor"] {
        let report = invoke(&context, &connection, name, json!({}));
        let data = &report["data"];
        assert_eq!(data["policy_files"]["code"], "missing_pack", "{report}");
        assert_eq!(data["next"]["tool"], "pack_restore");
        assert_eq!(data["next"]["arguments"], json!({}));
        assert_eq!(data["next"]["project"], json!(context.project_root));
        assert!(artifacts.iter().all(|name| !store.join(name).exists()));
    }
    let restored = invoke(&context, &connection, "pack_restore", json!({}));
    assert_eq!(
        restored["data"]["fetched"],
        json!(["acme/child@1.0.0"]),
        "{restored}"
    );
    assert!(
        restored["data"]["policy_files"]["digest"].is_string(),
        "{restored}"
    );
    for name in &artifacts {
        assert!(store.join(name).exists(), "{name:?}");
    }
}

/// A project with `acme/child` installed whose artifact this machine has lost.
fn lost_child(
    root: &assert_fs::TempDir,
    context: &Context,
    connection: &Connection,
) -> std::path::PathBuf {
    commit_pack_change(
        context,
        connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/child"}),
        "install",
    );
    let cache = root.path().join(".shield/cache");
    let store = super::super::files::artifact_store().unwrap();
    for entry in std::fs::read_dir(&cache).unwrap() {
        let _ = std::fs::remove_file(store.join(entry.unwrap().file_name()));
    }
    std::fs::remove_dir_all(&cache).unwrap();
    store
}

/// A locked pack that is missing stays the reported problem, with its restore
/// route, even when a custom rule is also invalid: naming the rule would send
/// the user to repair it while the load still fails on the pack.
#[test]
fn a_missing_pack_is_not_reported_as_an_invalid_rule() {
    let (root, context, connection) = fixture();
    let _source = dependency_registry(&root, &context, &json!([]), false);
    lost_child(&root, &context, &connection);
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","location-v1","regex-v1","structured-rules-v1"],
        "rules":[{"id":"acme-scripts","decision":"allow","reason":"Acme scripts","trust_execution":true,
            "conditions":{"domain":"argv","executable":"node",
                "arguments":{"kind":"options","prefix":["--test"],"flags":[],"values":[],
                    "operands":{"match":{"regex":"^.+$"},"min":1,"max":1}},
                "cwd":{"within":{"root":"project"}}}}]});
    std::fs::write(root.path().join(".shield/custom.json"), rules.to_string()).unwrap();
    let config = root.path().join(".shield/config.yml");
    let mut selected: Value =
        crate::policy::parse(&std::fs::read_to_string(&config).unwrap()).unwrap();
    selected["rules"] = json!("custom.json");
    std::fs::write(&config, selected.to_string()).unwrap();
    for name in ["status", "doctor"] {
        let report = invoke(&context, &connection, name, json!({}));
        let data = &report["data"];
        assert_eq!(data["policy_files"]["code"], "missing_pack", "{report}");
        assert!(data["policy_files"]["rule"].is_null(), "{report}");
        assert_eq!(data["next"]["tool"], "pack_restore", "{report}");
    }
}

#[test]
fn pack_restore_keeps_going_after_one_unfetchable_release() {
    let (root, context, connection) = fixture();
    let _source = dependency_registry(&root, &context, &json!([]), false);
    lost_child(&root, &context, &connection);
    let lock = root.path().join(".shield/shield.lock");
    let mut locked: Value = serde_json::from_str(&std::fs::read_to_string(&lock).unwrap()).unwrap();
    let rows = locked["packs"].as_array_mut().unwrap();
    let unavailable = json!({"id":"acme/ghost","version":"1.0.0","digest":"a".repeat(64),"source_identity":"acme-unconfigured"});
    rows.insert(0, unavailable.clone());
    rows.push(unavailable);
    std::fs::write(&lock, locked.to_string()).unwrap();
    let result = invoke(&context, &connection, "pack_restore", json!({}));
    let status = &result["data"];
    assert_eq!(status["fetched"], json!(["acme/child@1.0.0"]), "{status}");
    let failures = &status["fetch_failures"];
    assert_eq!(failures.as_array().unwrap().len(), 1, "{status}");
    assert_eq!(failures[0]["release"], "acme/ghost@1.0.0", "{status}");
    assert!(
        failures[0]["error"]
            .as_str()
            .unwrap()
            .contains("not configured"),
        "{status}"
    );
}

#[test]
fn pack_restore_retries_the_same_digest_from_another_locked_registry() {
    let (root, context, connection) = fixture();
    let _source = dependency_registry(&root, &context, &json!([]), false);
    let empty = assert_fs::TempDir::new().unwrap();
    let unavailable =
        canonic_registry_kit::source::Source::local(&empty.path().canonicalize().unwrap()).unwrap();
    let identity = unavailable.identity().to_owned();
    review::settings::registries_fixture(&context, |registries| {
        registries.sources.insert("empty".into(), unavailable);
    });
    let store = lost_child(&root, &context, &connection);
    let lock = root.path().join(".shield/shield.lock");
    let mut locked: Value = serde_json::from_slice(&std::fs::read(&lock).unwrap()).unwrap();
    let rows = locked["packs"].as_array_mut().unwrap();
    let mut first = rows[0].clone();
    let digest = first["digest"].as_str().unwrap().to_owned();
    first["source_identity"] = json!(identity);
    rows.insert(0, first);
    std::fs::write(&lock, locked.to_string()).unwrap();

    let restored = invoke(&context, &connection, "pack_restore", json!({}));
    assert_eq!(
        restored["data"]["fetched"],
        json!(["acme/child@1.0.0"]),
        "{restored}"
    );
    assert_eq!(restored["data"]["fetch_failures"], json!([]), "{restored}");
    let bytes = std::fs::read(store.join(format!("{digest}.yml"))).unwrap();
    assert_eq!(crate::policy::fingerprint(&bytes), digest);
}

#[test]
fn pack_restore_refuses_a_release_whose_bytes_differ_from_the_lock() {
    let (root, context, connection) = fixture();
    let source = dependency_registry(&root, &context, &json!([]), false);
    let store = lost_child(&root, &context, &connection);
    // The registry now serves other bytes for the same release.
    let path = source.path().join("child.yml");
    let mut child: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    child["description"] = json!("Acme substituted");
    let bytes = child.to_string();
    std::fs::write(&path, &bytes).unwrap();
    let catalog_path = source.path().join("catalog.json");
    let mut catalog: Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    catalog["packs"][1]["sha256"] = json!(crate::policy::fingerprint(bytes.as_bytes()));
    std::fs::write(&catalog_path, catalog.to_string()).unwrap();
    let result = invoke(&context, &connection, "pack_restore", json!({}));
    let status = &result["data"];
    let failures = &status["fetch_failures"];
    assert_eq!(failures[0]["release"], "acme/child@1.0.0", "{status}");
    assert!(
        failures[0]["error"]
            .as_str()
            .unwrap()
            .contains("differ from the lock"),
        "{status}"
    );
    assert!(
        !store
            .join(format!(
                "{}.yml",
                crate::policy::fingerprint(bytes.as_bytes())
            ))
            .exists()
    );
}

#[test]
fn cli_and_mcp_follow_files_whose_packs_come_from_the_store() {
    let (root, context, connection) = fixture();
    let _source = dependency_registry(&root, &context, &json!([]), false);
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/child"}),
        "install",
    );
    // A fresh worktree after a pull: the ignored artifact cache is absent and
    // the per-user store has the release. CLI and MCP follow the files hooks
    // enforce instead of keeping an older copy.
    std::fs::remove_dir_all(root.path().join(".shield/cache")).unwrap();
    let state = review::project::load(&context).unwrap();
    assert_eq!(
        state.followed_files.as_deref(),
        Some(super::super::files::digest(root.path()).unwrap().as_str())
    );
}

#[test]
fn dependency_removal_prunes_transitive_orphans_but_retains_explicit_selections() {
    let (root, context, connection) = fixture();
    let source = dependency_registry(
        &root,
        &context,
        &json!([{"pack":"acme/child","requirement":"^1"}]),
        false,
    );
    registry_release(&source, "acme/bridge", "1.0.0", Some("^1"));
    let parent_path = source.path().join("parent.yml");
    let mut parent: Value = serde_json::from_slice(&std::fs::read(&parent_path).unwrap()).unwrap();
    parent["dependencies"][0]["pack"] = json!("acme/bridge");
    let bytes = parent.to_string();
    std::fs::write(parent_path, &bytes).unwrap();
    let catalog_path = source.path().join("catalog.json");
    let mut catalog: Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    catalog["packs"][0]["sha256"] = json!(crate::policy::fingerprint(bytes.as_bytes()));
    std::fs::write(catalog_path, catalog.to_string()).unwrap();
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/parent"}),
        "install",
    );
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/child"}),
        "direct-child",
    );
    drop(source);
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_remove","reference":"acme/parent"}),
        "prune",
    );
    let active = Store::open(root.path()).unwrap().read().unwrap();
    let rows = active.operator["installed"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "acme/child");
    assert_eq!(rows[0]["direct"], true);
    assert_eq!(rows[0]["incoming"], json!([]));
}

#[test]
fn dependency_updates_capture_atomic_closures_preserve_rules_and_reject_stale_review() {
    let (root, context, connection) = fixture();
    let source = dependency_registry(
        &root,
        &context,
        &json!([{"pack":"acme/child","requirement":"^1"}]),
        false,
    );
    let rules = proposal(&context, &connection, "custom");
    review::operator::commit_proposal_fixture(
        &context,
        rules["data"]["proposal_id"].as_str().unwrap(),
    )
    .unwrap();
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/parent"}),
        "install",
    );
    review::settings::registries_fixture(&context, |registries| {
        let source = registries.sources.remove("acme-dependencies").unwrap();
        registries.sources.insert("renamed".into(), source);
    });
    let before = Store::open(root.path()).unwrap().read().unwrap();
    registry_release(&source, "acme/parent", "2.0.0", Some("^2"));
    registry_release(&source, "acme/child", "2.0.0", None);
    let proposed = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_update"}),
        "update",
    );
    assert_eq!(proposed["error"], Value::Null, "{proposed}");
    let store = Store::open(root.path()).unwrap();
    let mut pending = store.read().unwrap();
    assert_eq!(pending.policy_revision, before.policy_revision);
    let index = pending
        .proposals
        .iter()
        .position(|p| p.id == proposed["data"]["proposal_id"])
        .unwrap();
    store
        .hydrate_proposal(&mut pending.proposals[index])
        .unwrap();
    let updated = &pending.proposals[index];
    assert_eq!(
        updated.candidate["rules"],
        before.candidates["project"]["rules"]
    );
    for row in updated.candidate_metadata["installed"].as_array().unwrap() {
        assert_eq!(row["version"], "2.0.0");
        let old = before.operator["installed"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == row["id"])
            .unwrap();
        assert_eq!(row["selector"], old["selector"]);
        assert!(row.get("profile").is_none());
    }
    // A second proposal is stale once the complete update is committed.
    let mut independent = context.clone();
    independent.connection_id = Some("independent-review".into());
    let independent_connection = Connection::new("independent-review".into());
    let stale = pack_change(
        &independent,
        &independent_connection,
        json!({"kind":"pack_remove","reference":"acme/parent"}),
        "stale-remove",
    );
    assert_eq!(stale["error"], Value::Null);
    drop(source);
    review::operator::commit_proposal_fixture(&context, &updated.id).unwrap();
    assert!(
        review::operator::commit_proposal_fixture(
            &context,
            stale["data"]["proposal_id"].as_str().unwrap()
        )
        .is_err()
    );
    let active = Store::open(root.path()).unwrap().read().unwrap();
    assert!(
        active.operator["installed"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["version"] == "2.0.0")
    );
    assert_eq!(
        active.candidates["project"]["rules"],
        before.candidates["project"]["rules"]
    );
}

#[test]
fn dependency_updates_prune_dependencies_no_longer_declared_by_selected_releases() {
    let (root, context, connection) = fixture();
    let source = dependency_registry(
        &root,
        &context,
        &json!([{"pack":"acme/child","requirement":"^1"}]),
        false,
    );
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/parent"}),
        "install",
    );
    registry_release(&source, "acme/parent", "2.0.0", None);
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_update"}),
        "prune-on-update",
    );
    let active = Store::open(root.path()).unwrap().read().unwrap();
    let rows = active.operator["installed"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "acme/parent");
    assert_eq!(rows[0]["version"], "2.0.0");
    assert_eq!(rows[0]["direct"], true);
}

#[test]
fn unqualified_pack_update_keeps_its_nondefault_registry() {
    let (root, context, connection) = fixture();
    let source = dependency_registry(&root, &context, &json!([]), false);
    assert_ne!(
        review::registries::effective(Some(&context))
            .unwrap()
            .default_alias(),
        "acme-dependencies"
    );
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/child"}),
        "add-nondefault-child",
    );
    let store = Store::open(root.path()).unwrap();
    let before = store.read().unwrap().operator["installed"][0].clone();
    registry_release(&source, "acme/child", "1.1.0", None);
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_update","reference":"child"}),
        "update-unique-child",
    );
    let after = store.read().unwrap().operator["installed"][0].clone();
    assert_eq!(after["version"], "1.1.0");
    assert_eq!(after["selector"], before["selector"]);
    assert_eq!(after["source_identity"], before["source_identity"]);
}

#[test]
fn dependency_updates_honor_pinned_parents_shared_constraints_and_explicit_dependency_updates() {
    let (root, context, connection) = fixture();
    let source = dependency_registry(
        &root,
        &context,
        &json!([{"pack":"acme/child","requirement":"^1"}]),
        false,
    );
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/parent@1.0.0"}),
        "pinned",
    );
    registry_release(&source, "acme/child", "1.1.0", None);
    registry_release(&source, "acme/child", "2.0.0", None);
    let before = Store::open(root.path()).unwrap().read().unwrap();
    for target in [None, Some("acme/parent")] {
        let result = crate::review::packs::prepare_change(
            &context,
            &before,
            &review::changes::Change::PackUpdate {
                reference: target.map(str::to_owned),
            },
        )
        .unwrap();
        assert_ne!(result.0, before.candidates["project"]);
        let rows = result.1["installed"].as_array().unwrap();
        assert_eq!(
            rows.iter().find(|r| r["id"] == "acme/parent").unwrap()["pinned"],
            true
        );
        assert_eq!(
            rows.iter().find(|r| r["id"] == "acme/child").unwrap()["version"],
            "1.1.0"
        );
    }
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_update","reference":"acme/child"}),
        "child-update",
    );
    let active = Store::open(root.path()).unwrap().read().unwrap();
    assert_eq!(active.operator["installed"][0]["version"], "1.1.0");
    assert_eq!(active.operator["installed"][1]["version"], "1.0.0");
    assert_eq!(active.operator["installed"][1]["pinned"], true);
    registry_release(&source, "acme/tracking", "1.0.0", Some(">=1, <3"));
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/tracking"}),
        "tracking",
    );
    registry_release(&source, "acme/child", "1.2.0", None);
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_update"}),
        "shared-update",
    );
    let active = Store::open(root.path()).unwrap().read().unwrap();
    let child = active.operator["installed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "acme/child")
        .unwrap();
    assert_eq!(
        child["version"], "1.2.0",
        "pinned parent's ^1 excludes 2.0.0"
    );
    assert_eq!(child["incoming"].as_array().unwrap().len(), 2);
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/child@1.2.0"}),
        "pin-child",
    );
    registry_release(&source, "acme/child", "1.3.0", None);
    let before = Store::open(root.path()).unwrap().read().unwrap();
    let result = crate::review::packs::prepare_change(
        &context,
        &before,
        &review::changes::Change::PackUpdate { reference: None },
    )
    .unwrap();
    assert_ne!(result.0, before.candidates["project"]);
    let child = result.1["installed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "acme/child")
        .unwrap();
    assert_eq!(child["version"], "1.3.0");
    assert_eq!(child["pinned"], true);
}

#[test]
fn dependency_removal_preserves_shared_and_direct_packs_and_reports_required_identities_offline() {
    let (root, context, connection) = fixture();
    let source = dependency_registry(
        &root,
        &context,
        &json!([{"pack":"acme/child","requirement":"^1"}]),
        false,
    );
    registry_release(&source, "acme/other", "1.0.0", Some("^1"));
    for (reference, key) in [("parent", "parent"), ("other", "other")] {
        commit_pack_change(
            &context,
            &connection,
            json!({"kind":"pack_add","reference":format!("acme-dependencies/acme/{reference}")}),
            key,
        );
    }
    drop(source);
    let before = Store::open(root.path()).unwrap().read().unwrap();
    let blocked = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_remove","reference":"acme/child"}),
        "required",
    );
    assert_eq!(blocked["error"]["code"], "dependency_required");
    let message = blocked["error"]["message"].as_str().unwrap();
    assert!(message.contains("acme/parent") && message.contains("acme/other"));
    let after = Store::open(root.path()).unwrap().read().unwrap();
    assert_eq!(after.operator, before.operator);
    assert_eq!(after.policy_revision, before.policy_revision);
    assert_eq!(after.proposals.len(), before.proposals.len());
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_remove","reference":"acme/parent"}),
        "remove-parent",
    );
    let remaining = Store::open(root.path()).unwrap().read().unwrap();
    assert_eq!(remaining.operator["installed"].as_array().unwrap().len(), 2);
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_remove","reference":"acme/other"}),
        "remove-other",
    );
    assert_eq!(
        Store::open(root.path()).unwrap().read().unwrap().operator["installed"],
        json!([])
    );
}

#[test]
fn dependency_update_verification_failures_leave_active_policy_and_proposals_unchanged() {
    let (root, context, connection) = fixture();
    let source = dependency_registry(
        &root,
        &context,
        &json!([{"pack":"acme/child","requirement":"^1"}]),
        false,
    );
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-dependencies/acme/parent"}),
        "install",
    );
    registry_release(&source, "acme/child", "1.1.0", None);
    std::fs::write(source.path().join("acme-child-1.1.0.yml"), "corrupt").unwrap();
    let before = Store::open(root.path()).unwrap().read().unwrap();
    let result = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_update"}),
        "bad-update",
    );
    assert_ne!(result["error"], Value::Null);
    let after = Store::open(root.path()).unwrap().read().unwrap();
    assert_eq!(after.policy_revision, before.policy_revision);
    assert_eq!(after.operator, before.operator);
    assert_eq!(after.proposals.len(), before.proposals.len());
}

#[test]
fn dependency_proposals_capture_complete_verified_closures_and_activate_once() {
    let (root, context, connection) = fixture();
    let source = dependency_registry(
        &root,
        &context,
        &json!([{"pack":"acme/child","requirement":"^1"}]),
        false,
    );
    let before = Store::open(root.path()).unwrap().read().unwrap();
    let proposed = dependency_proposal(&context, &connection, "closure");
    assert_eq!(proposed["error"], Value::Null, "{proposed}");
    let store = Store::open(root.path()).unwrap();
    let mut pending = store.read().unwrap();
    assert_eq!(pending.policy_revision, before.policy_revision);
    store.hydrate_proposal(&mut pending.proposals[0]).unwrap();
    let row = &pending.proposals[0];
    let installed = row.candidate_metadata["installed"].as_array().unwrap();
    assert_eq!(installed.len(), 2);
    let child = installed.iter().find(|p| p["id"] == "acme/child").unwrap();
    assert!(child.get("profile").is_none());
    assert_eq!(child["direct"], false);
    assert_eq!(child["incoming"][0]["requirement"], "^1");
    assert_eq!(row.candidate["packs"].as_array().unwrap().len(), 2);
    assert_eq!(
        dependency_proposal(&context, &connection, "closure")["data"]["proposal_id"],
        proposed["data"]["proposal_id"]
    );
    // Confirmation uses captured exact bytes even when the source is unavailable.
    drop(source);
    review::operator::commit_proposal_fixture(&context, row.id.as_str()).unwrap();
    assert!(review::operator::commit_proposal_fixture(&context, row.id.as_str()).is_err());
    let result = invoke(&context, &connection, "policy_evaluate", request(&context));
    assert_eq!(result["data"]["decision"], "ask", "{result}");
    assert!(
        result["data"]["rules"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["rule_id"] == "read")),
        "{result}"
    );
    let locked: Value =
        serde_json::from_slice(&std::fs::read(root.path().join(".shield/shield.lock")).unwrap())
            .unwrap();
    // The lock records each installed row without a local source location.
    let portable: Vec<_> = installed
        .iter()
        .map(review::publication::projections::portable)
        .collect();
    assert_eq!(locked["packs"], json!(portable));
    assert!(!locked.to_string().contains(&*root.path().to_string_lossy()));
}

#[test]
fn invalid_dependency_acquisition_and_cycles_preserve_active_policy_without_proposals() {
    for (dependencies, corrupt) in [
        (json!([{"pack":"acme/child","requirement":"^1"}]), true),
        (json!([{"pack":"acme/parent","requirement":"^1"}]), false),
        (json!([{"pack":"acme/missing","requirement":"^1"}]), false),
        (json!([{"pack":"acme/child","requirement":"^2"}]), false),
        (
            json!([{"pack":"acme/child","requirement":"^1","registry":"foreign"}]),
            false,
        ),
    ] {
        let (root, context, connection) = fixture();
        let _source = dependency_registry(&root, &context, &dependencies, corrupt);
        let before = Store::open(root.path()).unwrap().read().unwrap();
        let result = dependency_proposal(&context, &connection, "invalid");
        assert_ne!(result["error"], Value::Null, "{result}");
        let after = Store::open(root.path()).unwrap().read().unwrap();
        assert_eq!(after.policy_revision, before.policy_revision);
        assert_eq!(after.operator, before.operator);
        assert!(after.proposals.is_empty());
    }
}

#[test]
fn stale_dependency_proposals_cannot_publish_after_another_policy_change() {
    let (root, context, connection) = fixture();
    let _source = dependency_registry(
        &root,
        &context,
        &json!([{"pack":"acme/child","requirement":"^1"}]),
        false,
    );
    let first = dependency_proposal(&context, &connection, "closure");
    let other = proposal(&context, &connection, "other");
    review::operator::commit_proposal_fixture(
        &context,
        other["data"]["proposal_id"].as_str().unwrap(),
    )
    .unwrap();
    let before = Store::open(root.path()).unwrap().read().unwrap();
    assert!(
        review::operator::commit_proposal_fixture(
            &context,
            first["data"]["proposal_id"].as_str().unwrap()
        )
        .is_err()
    );
    assert_eq!(
        Store::open(root.path())
            .unwrap()
            .read()
            .unwrap()
            .policy_revision,
        before.policy_revision
    );
}

#[test]
fn sample_comparison_reports_only_a_witness_and_never_a_whole_policy_proof() {
    let (_root, context, connection) = fixture();
    let proposal = proposal(&context, &connection, "sample");
    let data = &proposal["data"];
    let mut args = request(&context);
    args["domain"] = json!("sample");
    args["before_candidate_id"] = data["before_candidate_id"].clone();
    args["after_candidate_id"] = data["after_candidate_id"].clone();
    let result = invoke(&context, &connection, "policy_compare", args.clone());
    assert_eq!(result["error"], Value::Null, "{result}");
    assert_eq!(result["data"]["relation"], "unknown");
    assert_eq!(result["data"]["complete"], false);
    let witness = &result["data"]["witnesses"][0];
    assert_eq!(witness["relation"], "expansive");
    assert_eq!(witness["before"]["decision"], "ask");
    assert_eq!(witness["after"]["decision"], "allow");
    // The default result names the deciding rule without the full evaluation.
    assert_eq!(
        witness["after"]["rules"][0]["rule_id"], "sample",
        "{witness}"
    );
    assert_eq!(witness["after"]["rules_total"], 1);
    assert_eq!(witness["after"]["unmet_requirements"], json!([]));
    assert!(witness["after"].get("explanation").is_none(), "{witness}");
    assert_eq!(result["data"]["details_available"], true);

    args["details"] = json!(true);
    let full = invoke(&context, &connection, "policy_compare", args);
    let witness = &full["data"]["witnesses"][0];
    assert_eq!(witness["after"]["decision"], "allow");
    assert!(
        witness["after"]["explanation"]["packs"].is_array(),
        "{full}"
    );
    assert!(full["data"].get("details_available").is_none());
    assert!(result.to_string().len() < full.to_string().len());
}

#[test]
fn compact_shell_comparison_lists_each_command_decision() {
    let (_root, context, connection) = fixture();
    let proposal = proposal(&context, &connection, "sample");
    let data = &proposal["data"];
    let mut args = json!({"domain":"sample",
        "before_candidate_id":data["before_candidate_id"],"after_candidate_id":data["after_candidate_id"],
        "input":{"kind":"shell","dialect":"bash","dialect_version":null,"source":"acme read && acme other","original_input":{}},
        "context":{"cwd":context.project_root,"environment":{}}});
    let result = invoke(&context, &connection, "policy_compare", args.clone());
    assert_eq!(result["error"], Value::Null, "{result}");
    let after = &result["data"]["witnesses"][0]["after"];
    assert_eq!(after["commands_total"], 2, "{result}");
    assert_eq!(
        after["commands"][0]["request"]["executable"], "acme",
        "{result}"
    );
    assert_eq!(after["commands"][0]["decision"], "allow", "{result}");
    assert_eq!(
        after["commands"][0]["rules"][0]["rule_id"], "sample",
        "{result}"
    );
    assert!(after.get("analysis_coverage").is_none(), "{result}");
    args["details"] = json!(true);
    let full = invoke(&context, &connection, "policy_compare", args);
    assert!(
        full["data"]["witnesses"][0]["after"]["analysis_coverage"]["operations"].is_array(),
        "{full}"
    );
}

#[test]
fn evaluation_is_compact_until_details_are_requested() {
    let rules = crate::policy::rules::document(&[
        rule("read", "allow"),
        json!({"id":"other","decision":"ask","reason":"Review other forms.",
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}}),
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
    let mut args = json!({"context":{"cwd":context.project_root,"environment":{}},
        "input":{"kind":"shell","dialect":"bash","source":"acme read && acme other","original_input":{}}});
    let compact = invoke(&context, &connection, "policy_evaluate", args.clone());
    let data = &compact["data"];
    assert_eq!(data["decision"], "ask", "{compact}");
    assert_eq!(data["rules"][0]["rule_id"], "other", "{compact}");
    assert!(data["guidance"][0]["message"].is_string(), "{compact}");
    assert_eq!(data["commands"][0]["decision"], "allow", "{compact}");
    assert_eq!(
        data["commands"][0]["competing_rules"][0]["rule_id"], "other",
        "{compact}"
    );
    for key in ["candidate_id", "policy_revision", "summary"] {
        assert!(data[key].is_string(), "{key}: {compact}");
    }
    for key in ["explanation", "analysis_coverage", "normalized_request"] {
        assert!(data.get(key).is_none(), "{key}: {compact}");
    }

    args["details"] = json!(true);
    let full = invoke(&context, &connection, "policy_evaluate", args);
    let data = &full["data"];
    assert_eq!(data["decision"], "ask", "{full}");
    assert!(data["explanation"]["packs"].is_array(), "{full}");
    // The selected policy is stated once, not again for each command.
    assert_eq!(data["effective"]["kind"], "effective-candidate", "{full}");
    for operation in data["analysis_coverage"]["operations"].as_array().unwrap() {
        let evaluation = &operation["evaluation"];
        assert!(evaluation["decision"].is_string(), "{full}");
        assert!(evaluation.get("effective").is_none(), "{full}");
        assert!(evaluation["evaluation"].get("packs").is_none(), "{full}");
    }
}

#[test]
fn evaluation_reports_the_protection_that_overrides_an_allow() {
    let rules = crate::policy::rules::document(&[
        json!({"id":"edit","decision":"allow","conditions":{"domain":"file","action":"write"},
            "requirements":{"destination":{"within":{"root":"write"}}},"on_unmet":{"decision":"deny"}}),
        json!({"id":"print","decision":"allow",
            "conditions":{"domain":"argv","executable":"printf","arguments":{"kind":"any"}}}),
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
    let evaluate = |input: Value| {
        let args = json!({"input":input,"context":{"cwd":context.project_root,"environment":{}}});
        invoke(&context, &connection, "policy_evaluate", args)["data"].clone()
    };
    let shell = |source: &str| {
        evaluate(json!({"kind":"shell","dialect":"bash","source":source,"original_input":{}}))
    };
    let write = |path: &str| {
        evaluate(
            json!({"kind":"file","action":"write","sources":[],"recursive":false,
            "destination":path,"original_input":{}}),
        )
    };
    for data in [
        shell("printf acme > .shield/config.yml"),
        write(".shield/config.yml"),
    ] {
        assert_eq!(data["decision"], "deny", "{data}");
        assert_eq!(data["protection"]["code"], "protected-access", "{data}");
        assert_eq!(data["protection"]["group"], "policy", "{data}");
        let next = data["next_action"].as_str().unwrap();
        assert!(next.contains("`protected-access`"), "{data}");
        assert!(!next.contains("already allows"), "{data}");
    }
    for data in [shell("printf acme"), write("notes.txt")] {
        assert!(data.get("protection").is_none(), "{data}");
    }
    assert_eq!(shell("printf acme")["decision"], "allow");
}

#[test]
fn compact_shell_rows_keep_the_deciding_command_and_count_each_check_once() {
    let rules = crate::policy::rules::document(&[
        rule("read", "allow"),
        json!({"id":"inside","decision":"allow","requirements":{"cwd":{"exact":{"root":"project","path":"missing"}}},
            "on_unmet":{"decision":"deny"},
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["build"]}}}),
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
    let source = format!("{}acme build", "acme read; ".repeat(8));
    let result = invoke(
        &context,
        &connection,
        "policy_evaluate",
        json!({"context":{"cwd":context.project_root,"environment":{}},
            "input":{"kind":"shell","dialect":"bash","source":source,"original_input":{}}}),
    );
    let data = &result["data"];
    assert_eq!(data["decision"], "deny", "{result}");
    assert_eq!(data["commands_total"], 9, "{result}");
    let first = &data["commands"][0];
    assert_eq!(first["request"]["arguments"], json!(["build"]), "{result}");
    assert_eq!(first["unmet_requirements_total"], 1, "{result}");
}

#[test]
fn a_recursive_preview_checks_what_each_folder_holds() {
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\naccess_paths:\n  deny_read: [private/report.txt]\n",
        &[],
        None,
    )
    .unwrap();
    let (root, context, connection) = fixture_with(&bundle);
    std::fs::create_dir(root.path().join("private")).unwrap();
    std::fs::write(root.path().join("private/report.txt"), "acme").unwrap();
    let protection = |recursive: bool| {
        let args = json!({"input":{"kind":"file","action":"remove","sources":["notes.txt","private"],
                "recursive":recursive,"destination":null,"original_input":{}},
            "context":{"cwd":context.project_root,"environment":{}}});
        invoke(&context, &connection, "policy_evaluate", args)["data"]["protection"]["code"].clone()
    };
    assert_eq!(protection(true), "project-read-denied");
    assert_eq!(protection(false), Value::Null);
}

#[test]
fn effect_predicates_report_incomplete_coverage_and_cannot_establish_an_allowance() {
    let root = assert_fs::TempDir::new().unwrap();
    let mut effect_rule = rule("network", "allow");
    effect_rule["conditions"]["executable"] = json!("git");
    effect_rule["conditions"]["arguments"] = json!({"kind":"any"});
    effect_rule["conditions"]["possible_effects"] = json!(["network"]);
    let source = crate::policy::rules::document(&[effect_rule])
        .unwrap()
        .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&source),
    )
    .unwrap();
    let context = initialize_fixture(root.path(), &bundle);
    let connection = Connection::new("effects".into());
    let mut args = request(&context);
    args["input"]["executable"] = json!("git");
    args["input"]["arguments"] = json!(["push"]);
    args["details"] = json!(true);
    let result = invoke(&context, &connection, "policy_evaluate", args);
    assert_eq!(result["error"], Value::Null, "{result}");
    assert_eq!(result["data"]["decision"], "ask");
    assert_eq!(result["data"]["analysis_coverage"]["complete"], false);
}

#[test]
fn diagnostics_decide_commands_in_an_approved_write_root_like_project_commands() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let project = parent.join("project");
    let write = parent.join("acme-registry");
    let read = parent.join("reference");
    let other = parent.join("other");
    for folder in [&project, &write, &read, &other] {
        std::fs::create_dir(folder).unwrap();
    }
    let mut status = rule("status", "allow");
    status["conditions"]["executable"] = json!("git");
    status["conditions"]["arguments"] = json!({"kind":"exact","values":["status"]});
    status["conditions"]["cwd"] = json!({"within":{"root":"project"}});
    let source = crate::policy::rules::document(&[status])
        .unwrap()
        .to_string();
    let config = json!({"schema_version":1,"packs":[],"rules":"rules.yml",
        "access_paths":{"read":[read],"write":[write]}})
    .to_string();
    let bundle = Bundle::capture(&config, &[], Some(&source)).unwrap();
    let context = initialize_fixture(&project, &bundle);
    let connection = Connection::new("write-root".into());
    let evaluate = |cwd: &Path| {
        let mut args = request(&context);
        args["input"]["executable"] = json!("git");
        args["input"]["arguments"] = json!(["status"]);
        args["context"]["cwd"] = json!(cwd);
        invoke(&context, &connection, "policy_evaluate", args)
    };
    for cwd in [project.clone(), write.clone()] {
        let result = evaluate(&cwd);
        assert_eq!(result["error"], Value::Null, "{cwd:?}: {result}");
        assert_eq!(result["data"]["decision"], "allow", "{cwd:?}: {result}");
    }
    // A write root is a command location only; file requests keep the project.
    let mut file = request(&context);
    file["input"] = json!({"kind":"file","action":"read","sources":["note.txt"],
        "recursive":false,"destination":null,"original_input":{}});
    file["context"]["cwd"] = json!(write);
    let refused = invoke(&context, &connection, "policy_evaluate", file);
    assert!(
        refused["error"].to_string().contains("for a command"),
        "{refused}"
    );
    // Read roots and unapproved folders grant no command location.
    for cwd in [read, other] {
        let result = evaluate(&cwd);
        assert!(
            result["error"]
                .to_string()
                .contains("approved write access path"),
            "{cwd:?}: {result}"
        );
    }
}

#[cfg(unix)]
#[test]
fn diagnostics_decide_commands_in_a_verified_hub_worktree_like_project_commands() {
    use shield_policy::hub_workspace::fixtures;
    if !crate::test_support::isolated_home(concat!(
        module_path!(),
        "::diagnostics_decide_commands_in_a_verified_hub_worktree_like_project_commands"
    )) {
        return;
    }
    let home = std::env::home_dir().unwrap().canonicalize().unwrap();
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let project = parent.join("acme");
    let (checkout, sibling) = (parent.join("acme-feature"), parent.join("acme-other"));
    std::fs::create_dir_all(project.join(".git")).unwrap();
    let mut status = rule("status", "allow");
    status["conditions"]["executable"] = json!("git");
    status["conditions"]["arguments"] = json!({"kind":"exact","values":["status"]});
    status["conditions"]["cwd"] = json!({"within":{"root":"project"}});
    let source = crate::policy::rules::document(&[status])
        .unwrap()
        .to_string();
    // No write access paths: only Hub's record can make the checkout a location.
    let config = json!({"schema_version":1,"packs":[],"rules":"rules.yml"}).to_string();
    let bundle = Bundle::capture(&config, &[], Some(&source)).unwrap();
    let context = initialize_fixture(&project, &bundle);
    let connection = Connection::new("hub-worktree".into());
    let entry = fixtures::checkout(&project, &checkout);
    let _unlisted = fixtures::checkout(&project, &sibling);
    let evaluate = |cwd: &Path| {
        let mut args = request(&context);
        args["input"]["executable"] = json!("git");
        args["input"]["arguments"] = json!(["status"]);
        args["context"]["cwd"] = json!(cwd);
        invoke(&context, &connection, "policy_evaluate", args)
    };
    let refused = |cwd: &Path| {
        let result = evaluate(cwd);
        assert!(
            result["error"].to_string().contains("Hub worktree"),
            "{cwd:?}: {result}"
        );
    };
    // Without Hub's record the checkout is outside the project.
    refused(&checkout);
    fixtures::register(&home, &project, &[&entry]);
    let result = evaluate(&checkout);
    assert_eq!(result["error"], Value::Null, "{result}");
    assert_eq!(result["data"]["decision"], "allow", "{result}");
    // A sibling Hub does not list stays outside, link file or not.
    refused(&sibling);
}

#[test]
fn diagnostics_decide_commands_in_the_agents_temporary_folder_like_the_cd_form() {
    let (_root, mut context, connection) = fixture();
    let scratch = assert_fs::TempDir::new().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let argv = |context: &Context| {
        let mut args = request(context);
        args["context"]["cwd"] = json!(scratch);
        invoke(context, &connection, "policy_evaluate", args)
    };
    // Without an agent there are no temporary folders to work in.
    assert!(
        argv(&context)["error"]
            .to_string()
            .contains("temporary folder"),
        "{}",
        argv(&context)
    );
    context.agent = Some("claude".into());
    let direct = argv(&context);
    assert_eq!(direct["error"], Value::Null, "{direct}");
    let mut shell = request(&context);
    shell["input"] = json!({"kind":"shell","dialect":"bash","original_input":{},
        "source":format!("cd {} && acme read", scratch.display())});
    let changed = invoke(&context, &connection, "policy_evaluate", shell);
    assert_eq!(
        direct["data"]["decision"], changed["data"]["decision"],
        "{changed}"
    );
    // File requests keep the project.
    let mut file = request(&context);
    file["input"] = json!({"kind":"file","action":"read","sources":["note.txt"],
        "recursive":false,"destination":null,"original_input":{}});
    file["context"]["cwd"] = json!(scratch);
    let refused = invoke(&context, &connection, "policy_evaluate", file);
    assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
}

#[test]
fn diagnostics_name_an_omitted_environment_the_decision_depends_on() {
    let mut guarded = rule("guarded", "allow");
    guarded["requirements"] = json!({"environment":{"unset_or_empty":["NODE_OPTIONS"]}});
    guarded["on_unmet"] =
        json!({"decision":"ask","message":"Unset NODE_OPTIONS to run acme without review."});
    let source = crate::policy::rules::document(&[guarded])
        .unwrap()
        .to_string();
    let bundle = Bundle::capture(
        r#"{"schema_version":1,"packs":[],"rules":"rules.yml"}"#,
        &[],
        Some(&source),
    )
    .unwrap();
    let (_root, context, connection) = fixture_with(&bundle);
    let evaluate = |environment: Value| {
        let mut args = request(&context);
        args["context"]["environment"] = environment;
        invoke(&context, &connection, "policy_evaluate", args)["data"].clone()
    };
    let omitted = evaluate(Value::Null);
    assert_eq!(omitted["decision"], "ask", "{omitted}");
    assert!(
        omitted["next_action"]
            .as_str()
            .is_some_and(|action| action.contains("context.environment")),
        "{omitted}"
    );
    let reported = evaluate(json!({"PATH":"/usr/bin:/bin"}));
    assert_eq!(reported["decision"], "allow", "{reported}");
    assert!(
        !reported["next_action"]
            .as_str()
            .is_some_and(|action| action.contains("context.environment")),
        "{reported}"
    );
}

#[test]
fn diagnostics_name_another_project_whose_policy_applies_to_agents_started_there() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let (project, feature) = (parent.join("acme"), parent.join("acme-feature"));
    for folder in [&project, &feature] {
        std::fs::create_dir(folder).unwrap();
    }
    let mut status = rule("status", "allow");
    status["conditions"]["cwd"] = json!({"within":{"root":"project"}});
    let source = crate::policy::rules::document(&[status])
        .unwrap()
        .to_string();
    let config = json!({"schema_version":1,"packs":[],"rules":"rules.yml",
        "access_paths":{"write":[feature]}})
    .to_string();
    let context = initialize_fixture(
        &project,
        &Bundle::capture(&config, &[], Some(&source)).unwrap(),
    );
    let connection = Connection::new("other-project".into());
    let evaluate = |cwd: &Path| {
        let mut args = request(&context);
        args["context"]["cwd"] = json!(cwd);
        invoke(&context, &connection, "policy_evaluate", args)["data"].clone()
    };
    let unenrolled = evaluate(&feature);
    assert_eq!(unenrolled["decision"], "allow", "{unenrolled}");
    assert!(
        !unenrolled["next_action"]
            .to_string()
            .contains("another Shield project"),
        "{unenrolled}"
    );
    let _other = initialize_fixture(
        &feature,
        &Bundle::capture(r#"{"schema_version":1,"packs":[]}"#, &[], None).unwrap(),
    );
    let enrolled = evaluate(&feature);
    let action = enrolled["next_action"].as_str().unwrap_or_default();
    assert!(
        action.contains("another Shield project") && action.contains(&*feature.to_string_lossy()),
        "{enrolled}"
    );
    assert!(
        !action.contains("policy change is unnecessary"),
        "{enrolled}"
    );
}

/// Hooks refuse a command from a nested project for every agent but Claude
/// Code, whatever the rules say. A preview must not report a plain Allow.
#[test]
fn diagnostics_report_a_nested_project_the_hook_refuses() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let project = fixture.path().canonicalize().unwrap();
    let nested = project.join("worktrees/acme");
    std::fs::create_dir_all(&nested).unwrap();
    let source = crate::policy::rules::document(&[rule("status", "allow")])
        .unwrap()
        .to_string();
    let config = |write: &[&Path]| {
        json!({"schema_version":1,"packs":[],"rules":"rules.yml",
            "access_paths":{"write":write}})
        .to_string()
    };
    let mut context = initialize_fixture(
        &project,
        &Bundle::capture(&config(&[]), &[], Some(&source)).unwrap(),
    );
    let _nested = initialize_fixture(
        &nested,
        &Bundle::capture(r#"{"schema_version":1,"packs":[]}"#, &[], None).unwrap(),
    );
    let connection = Connection::new("nested-project".into());
    let evaluate = |context: &Context| {
        let mut args = request(context);
        args["context"]["cwd"] = json!(nested);
        invoke(context, &connection, "policy_evaluate", args)["data"].clone()
    };
    for (agent, decision) in [
        (Some("codex"), "deny"),
        (Some("claude"), "allow"),
        (None, "allow"),
    ] {
        context.agent = agent.map(str::to_owned);
        let data = evaluate(&context);
        assert_eq!(data["decision"], decision, "{agent:?}: {data}");
        let refused = &data["working_directory"];
        if decision == "deny" {
            assert_eq!(
                *refused,
                json!({"code":"invalid-context","policy_decision":"allow"}),
                "{data}"
            );
        } else {
            assert!(refused.is_null(), "{agent:?}: {data}");
        }
        let action = data["next_action"].as_str().unwrap();
        assert_eq!(
            action.contains("invalid-context"),
            agent != Some("claude"),
            "{agent:?}: {action}"
        );
    }
    // Claude Code's exception doesn't cover PowerShell.
    context.agent = Some("claude".into());
    let mut args = request(&context);
    args["context"]["cwd"] = json!(nested);
    args["input"] = json!({"kind":"shell","source":"acme read","dialect":"powershell",
        "dialect_version":null,"original_input":{}});
    let shell = invoke(&context, &connection, "policy_evaluate", args);
    assert_eq!(
        shell["data"]["working_directory"]["code"], "invalid-context",
        "{shell}"
    );
    // The hook leaves a server that no policy covers to the host.
    context.agent = Some("codex".into());
    let mut args = request(&context);
    args["context"]["cwd"] = json!(nested);
    args["input"] = json!({"kind":"mcp","server":"acme-unmatched","tool":"inspect",
        "arguments":{},"original_input":{}});
    let call = invoke(&context, &connection, "policy_evaluate", args);
    assert_eq!(call["error"], Value::Null, "{call}");
    assert!(call["data"]["working_directory"].is_null(), "{call}");
    // A write access path admits the folder for every agent.
    std::fs::write(project.join(".shield/config.yml"), config(&[&nested])).unwrap();
    context.agent = Some("codex".into());
    let data = evaluate(&context);
    assert_eq!(data["decision"], "allow", "{data}");
    assert!(data["working_directory"].is_null(), "{data}");
}

#[test]
fn a_cached_diagnostic_cannot_hide_changed_policy_files() {
    let (root, context, connection) = fixture();
    let evaluated = invoke(&context, &connection, "policy_evaluate", request(&context));
    let id = evaluated["data"]["candidate_id"].clone();
    std::fs::write(
        root.path().join(".shield/config.yml"),
        "schema_version: 1\npacks: []\nrules: missing.yml\n",
    )
    .unwrap();
    let current = invoke(&context, &connection, "policy_evaluate", request(&context));
    assert!(!current["error"].is_null(), "{current}");
    let mut retained = request(&context);
    retained["candidate_id"] = id;
    assert_eq!(
        invoke(&context, &connection, "policy_evaluate", retained)["error"],
        Value::Null
    );
}

#[test]
fn unsupported_shell_dialects_are_valid_incomplete_diagnostics() {
    let (_root, context, connection) = fixture();
    for dialect in ["powershell", "cmd"] {
        let mut args = request(&context);
        args["details"] = json!(true);
        args["input"] = json!({"kind":"shell","source":"acme read","dialect":dialect,"dialect_version":null,"original_input":{"command":"acme read"}});
        let result = invoke(&context, &connection, "policy_evaluate", args);
        assert_eq!(result["error"], Value::Null, "{result}");
        // A hook refuses what it cannot analyze, whatever the rules allow.
        assert_eq!(result["data"]["decision"], "deny");
        assert_eq!(result["data"]["protection"]["code"], "unsupported-shell");
        assert_eq!(result["data"]["analysis_coverage"]["complete"], false);
        assert_eq!(
            result["data"]["analysis_coverage"]["unknown"],
            "shell dialect analysis is unsupported"
        );
    }
}

#[test]
fn oversized_policy_evidence_keeps_identity_and_marks_missing_details() {
    let mut data = json!({"proposal_id":"acme-proposal","status":"pending","before_candidate_id":"before","after_candidate_id":"after","rules":{"original_input":"x".repeat(1024*1024)},"comparison":{"complete":false,"relation":"unknown"}});
    bound_policy_result(&mut data).unwrap();
    assert!(data.to_string().len() <= 1024 * 1024);
    assert_eq!(data["proposal_id"], "acme-proposal");
    assert_eq!(data["after_candidate_id"], "after");
    assert_eq!(data["comparison"]["relation"], "unknown");
    assert_eq!(data["missing"], json!(["rules"]));
    assert_eq!(data["truncated"], true);
}

#[test]
fn admin_reviews_use_tool_routes_and_prepare_outside_the_connection_lock() {
    let (_root, mut context, connection) = fixture();
    context.agent = Some("claude".into());
    let checkpoint = || {
        assert!(
            connection.admin.try_lock().is_ok(),
            "preparation held the connection lock"
        );
        Ok(())
    };
    let (_, binding) = admin_confirmation(
        &context,
        &connection,
        "history_configure",
        &json!({"enabled":false}),
        &checkpoint,
    )
    .unwrap()
    .unwrap();
    discard_admin(&connection, binding);
    assert!(
        admin_confirmation(
            &context,
            &connection,
            "history_configure",
            &json!({"enabled":false}),
            &|| Err(crate::policy::Error::Interrupted)
        )
        .is_err()
    );
    for tool in ["registry_add", "mcp_setup", "history_configure"] {
        let required = admin_error(&context, tool, &Error::ApprovalRequired);
        assert!(required["error"]["operator_route"].is_null());
        assert!(
            !required["error"]["message"]
                .as_str()
                .unwrap()
                .contains("policy review")
        );
        let stale = admin_error(&context, tool, &Error::StaleSnapshot);
        assert_eq!(stale["error"]["operator_route"], tool);
        assert!(
            stale["error"]["message"]
                .as_str()
                .unwrap()
                .contains(&format!("Call {tool} again"))
        );
    }
    for location in ["https://127.0.0.1:1/registry", "/nonexistent/acme-registry"] {
        let args = json!({"name":"acme","location":location});
        // A bare tool call or fabricated approval cannot perform discovery or
        // enrollment without a retained human-review binding.
        let result = call(&context, &connection, "registry_add", &args, &checkpoint);
        assert!(result["error"]["operator_route"].is_null());
        assert_eq!(result["error"]["code"], "operator_review_required");
    }
}

#[test]
fn registration_recovery_uses_only_one_local_target() {
    let (_root, mut context, _) = fixture();
    context.agent = Some("claude".into());
    let conflict = Error::HookOwnership("conflicting native hook");
    let retry = |args| {
        registration_error(&context, "setup", &args, &conflict)["error"]["retry_arguments"].clone()
    };
    assert_eq!(retry(json!({})), json!({"agents":["claude"],"repair":true}));
    assert_eq!(
        retry(json!({"agents":["codex"]})),
        json!({"agents":["codex"],"repair":true})
    );
    assert!(retry(json!({"agents":["codex"],"project":"/other"})).is_null());
    assert!(retry(json!({"agents":["claude","codex"]})).is_null());
}

#[test]
fn inventory_has_only_canonical_tools_and_no_operator_or_completion_authority() {
    let (_root, context, connection) = fixture();
    let names: Vec<_> = tools()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        vec![
            "setup",
            "enable",
            "disable",
            "registry_add",
            "registry_trust",
            "registry_remove",
            "registry_default",
            "history_configure",
            "policy_reject",
            "mcp_setup",
            "status",
            "doctor",
            "pack_list",
            "pack_show",
            "pack_restore",
            "registry_list",
            "pack_search",
            "pack_info",
            "pack_add",
            "pack_configure",
            "pack_update",
            "pack_remove",
            "policy_show",
            "rule_list",
            "policy_propose",
            "policy_defer",
            "policy_draft_list",
            "policy_draft_remove",
            "suggestion_list",
            "review_defer",
            "policy_withdraw",
            "policy_review",
            "policy_apply",
            "request_list",
            "request_approve",
            "request_show",
            "request_deny",
            "history_show",
            "session_grant_list",
            "session_grant_show",
            "session_grant_propose",
            "session_grant_reconsider",
            "session_grant_approve",
            "session_mode_show",
            "session_mode_set",
            "rule_add",
            "rule_edit",
            "rule_remove",
            "session_grant_revoke",
            "history_list",
            "policy_evaluate",
            "policy_compare",
            "mcp_setup_preview",
            #[cfg(unix)]
            "patch_prepare",
            "docs_list",
            "docs_search",
            "docs_read"
        ]
    );
    for name in [
        "shield_propose_rule",
        "shield_review_argv",
        "shield_apply_proposal",
        "shield_record_completion",
        "shield_approve",
        "shield_runtime_activate",
    ] {
        assert_eq!(
            invoke(&context, &connection, name, json!({}))["error"]["code"],
            "invalid_input"
        );
    }
}

#[test]
fn inventory_annotations_and_pack_selection_schema_are_canonical() {
    for tool in tools()["tools"].as_array().unwrap() {
        assert!(tool["outputSchema"].is_object());
        assert_eq!(
            tool["annotations"]["destructiveHint"],
            [
                "disable",
                "policy_withdraw",
                "policy_apply",
                "registry_remove",
                "history_configure",
                "policy_reject",
                "mcp_setup"
            ]
            .iter()
            .any(|name| tool["name"] == *name)
        );
    }
    let listing = tools();
    let pack_list = listing["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "pack_list")
        .unwrap();
    assert_eq!(
        pack_list["inputSchema"]["properties"]["reference"]["type"],
        "string"
    );
}
#[test]
fn diagnostics_create_no_action_or_history_and_handles_remain_frozen_after_commit() {
    let (root, mut context, connection) = fixture();
    let initial =
        invoke(&context, &connection, "status", json!({}))["data"]["policy_candidate_id"].clone();
    assert!(initial.is_string());
    let before = Store::open(root.path()).unwrap().read().unwrap().sequence;
    assert_eq!(
        invoke(&context, &connection, "policy_evaluate", request(&context))["data"]["decision"],
        "ask"
    );
    let state = Store::open(root.path()).unwrap().read().unwrap();
    assert_eq!(state.sequence, before);
    assert!(state.read_requests.is_empty());
    assert!(state.run_requests.is_empty());
    assert_eq!(state.events.as_slice(), &[] as &[Value]);
    let proposed = proposal(&context, &connection, "allow-read");
    assert!(proposed["error"].is_null(), "{proposed}");
    let id = proposed["data"]["proposal_id"].as_str().unwrap();
    let mut preview = request(&context);
    preview["candidate_id"] = proposed["data"]["after_candidate_id"].clone();
    assert_eq!(
        invoke(&context, &connection, "policy_evaluate", preview)["data"]["decision"],
        "allow"
    );
    assert_eq!(
        review::proposal_outcome(root.path(), id)["status"],
        "pending"
    );
    context.surface = "cli".into();
    review::operator::commit_proposal_fixture(&context, id).unwrap();
    context.surface = "mcp".into();
    let active = invoke(&context, &connection, "policy_evaluate", request(&context));
    assert_eq!(active["data"]["decision"], "allow");
    assert!(
        active["data"]["next_action"]
            .as_str()
            .unwrap()
            .contains("check shell analysis")
    );
    let mut old = request(&context);
    old["candidate_id"] = initial;
    assert_eq!(
        invoke(&context, &connection, "policy_evaluate", old)["data"]["decision"],
        "ask"
    );
    let retry = proposal(&context, &connection, "allow-read");
    assert_eq!(
        retry["data"]["proposal_id"],
        proposed["data"]["proposal_id"]
    );
    assert_eq!(
        retry["data"]["after_candidate_id"],
        proposed["data"]["after_candidate_id"]
    );
    let receipt = review::proposal_outcome(root.path(), id);
    assert!(
        receipt["receipt"]["policy_revision"].is_string(),
        "{receipt}"
    );
    // Reading the outcome again changes nothing.
    let sequence = Store::open(root.path()).unwrap().read().unwrap().sequence;
    assert_eq!(review::proposal_outcome(root.path(), id), receipt);
    assert_eq!(
        Store::open(root.path()).unwrap().read().unwrap().sequence,
        sequence
    );
}

#[test]
fn rule_lookup_uses_retained_snapshots_for_exact_and_paged_inspection() {
    let (_root, context, connection) = fixture();
    let proposed = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({
            "changes":[
                {"kind":"rule_add","rule":rule("a", "allow")},
                {"kind":"rule_add","rule":rule("b", "allow")}
            ],
            "idempotency_key":"captured-rules"
        }),
    );
    assert!(proposed["error"].is_null(), "{proposed}");
    let candidate = proposed["data"]["after_candidate_id"].clone();
    let reference = json!({"scope":"custom","rule_id":"a"});
    let missing = invoke(
        &context,
        &connection,
        "rule_list",
        json!({
            "candidate_id":proposed["data"]["before_candidate_id"],"rule_ref":reference
        }),
    );
    assert_eq!(missing["error"]["code"], "not_found");
    let first = invoke(
        &context,
        &connection,
        "rule_list",
        json!({"candidate_id":candidate,"limit":1}),
    );
    assert!(first["error"].is_null(), "{first}");
    assert_eq!(first["data"]["rules"][0]["id"], "a");
    let cursor = first["data"]["next_cursor"].clone();
    assert!(cursor.is_string());
    let reconnected = Connection::new("different-capture-owner".into());
    let stale = invoke(
        &context,
        &reconnected,
        "rule_list",
        json!({"candidate_id":candidate,"cursor":cursor,"limit":1}),
    );
    assert_eq!(stale["error"]["code"], "invalid_cursor", "{stale}");
    review::operator::commit_proposal_fixture(
        &context,
        proposed["data"]["proposal_id"].as_str().unwrap(),
    )
    .unwrap();
    commit_pack_change(
        &context,
        &connection,
        json!({
            "kind":"rule_edit","rule_id":"a","rule":rule("a", "deny")
        }),
        "changed-rule",
    );
    let captured = invoke(
        &context,
        &connection,
        "rule_list",
        json!({
            "candidate_id":candidate,"rule_ref":reference
        }),
    );
    assert!(captured["error"].is_null(), "{captured}");
    assert_eq!(captured["data"]["candidate_id"], candidate);
    assert_eq!(captured["data"]["decision"], "allow");
    assert_eq!(
        invoke(
            &context,
            &connection,
            "rule_list",
            json!({"rule_ref":reference})
        )["data"]["decision"],
        "deny"
    );
    let next = invoke(
        &context,
        &connection,
        "rule_list",
        json!({
            "candidate_id":candidate,"limit":1,"cursor":cursor
        }),
    );
    assert!(next["error"].is_null(), "{next}");
    assert_eq!(next["data"]["rules"][0]["id"], "b");
    assert_eq!(next["data"]["candidate_id"], candidate);
    assert!(next["data"]["next_cursor"].is_null());
    let mut foreign_context = context.clone();
    foreign_context.connection_id = Some("foreign".into());
    let foreign = invoke(
        &foreign_context,
        &Connection::new("foreign".into()),
        "rule_list",
        json!({
            "candidate_id":candidate,"rule_ref":reference
        }),
    );
    assert_eq!(foreign["error"]["code"], "candidate_unavailable");
}

#[test]
fn a_withdrawn_proposal_is_terminal_without_an_approval_route() {
    let (_root, context, connection) = fixture();
    let proposed = proposal(&context, &connection, "withdrawn-receipt");
    let id = proposed["data"]["proposal_id"].clone();
    let withdrawn = invoke(
        &context,
        &connection,
        "policy_withdraw",
        json!({"proposal_id":id}),
    );
    assert!(withdrawn["error"].is_null(), "{withdrawn}");
    let shown = invoke(
        &context,
        &connection,
        "policy_show",
        json!({"proposal_id":id}),
    );
    assert!(shown["error"].is_null(), "{shown}");
    assert_eq!(shown["data"]["status"], "withdrawn");
    assert!(shown["data"].get("apply_arguments").is_none());
}

#[test]
fn approval_required_messages_follow_the_enrolled_adapter() {
    let (_root, mut context, _connection) = fixture();
    for (agent, route, expected) in [
        (
            Some("codex"),
            Some("policy_apply"),
            "Closed attempts require fresh preparation",
        ),
        (
            Some("claude"),
            Some("policy_apply"),
            "policy_apply requires apply_arguments unchanged",
        ),
        (None, None, "In-session approval is unavailable"),
        (
            Some("acme-agent"),
            None,
            "In-session approval is unavailable",
        ),
    ] {
        context.agent = agent.map(str::to_owned);
        let error = &failure(&context, &Error::ApprovalRequired)["error"];
        assert_eq!(error["code"], "operator_review_required");
        assert_eq!(error["operator_route"].as_str(), route);
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(expected), "{message}");
    }
}

#[test]
fn structured_error_messages_name_their_recovery() {
    let (_root, context, _connection) = fixture();
    for (error, code, recovery) in [
        (
            Error::CandidateUnavailable,
            "candidate_unavailable",
            "status",
        ),
        (
            Error::InvalidCursor,
            "invalid_cursor",
            "Restart the list without a cursor",
        ),
        (Error::Missing, "not_found", "List current records"),
        (
            Error::ProjectMissing {
                path: "/acme/worktrees/gone".into(),
            },
            "project_not_found",
            "omit project",
        ),
        (
            Error::Overloaded,
            "overloaded",
            "Wait for the current operation",
        ),
        (
            Error::StaleSnapshot,
            "stale_revision",
            "with a new idempotency_key if the original call set one",
        ),
        (Error::Cancelled, "cancelled", "Inspect current state"),
        (
            crate::policy::Error::Limit.into(),
            "budget_exceeded",
            "Narrow the query",
        ),
        (
            Error::Io(std::io::Error::other("acme")),
            "io_failure",
            "doctor",
        ),
        (
            Error::RequiredPack {
                pack: "acme-registry/acme/git".into(),
                dependents: vec!["acme-registry/acme/workflow".into()],
            },
            "dependency_required",
            "first remove the packs that depend on it",
        ),
    ] {
        let value = failure(&context, &error);
        assert_eq!(value["error"]["code"], code);
        let message = value["error"]["message"].as_str().unwrap();
        assert!(message.contains(recovery), "{code}: {message}");
    }
    let required = failure(
        &context,
        &Error::RequiredPack {
            pack: "acme-registry/acme/git".into(),
            dependents: vec!["acme-registry/acme/workflow".into()],
        },
    );
    let error = &required["error"];
    assert_eq!(error["pack"], "acme-registry/acme/git");
    assert_eq!(error["dependents"], json!(["acme-registry/acme/workflow"]));
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("required by acme-registry/acme/workflow")
    );
}

#[test]
fn many_dependents_are_bounded_in_the_message_and_data() {
    let (_root, context, _connection) = fixture();
    let dependents: Vec<String> = (0..2000)
        .map(|index| format!("acme-registry/acme/workflow-{index}"))
        .collect();
    let value = failure(
        &context,
        &Error::RequiredPack {
            pack: "acme-registry/acme/git".into(),
            dependents,
        },
    );
    let error = &value["error"];
    assert_eq!(error["code"], "dependency_required");
    assert_eq!(
        error["dependents"].as_array().unwrap().len(),
        crate::review::MAX_ALTERNATIVES
    );
    assert_eq!(error["dependents_total"], 2000);
    let message = error["message"].as_str().unwrap();
    assert!(message.len() <= 4096, "{message}");
    assert!(
        message.contains("acme-registry/acme/workflow-0"),
        "{message}"
    );
    assert!(
        !message.contains("acme-registry/acme/workflow-8,"),
        "{message}"
    );
    assert!(message.contains("and 1992 more"), "{message}");
}

#[test]
fn release_and_registry_refusals_name_the_user_step() {
    let (_root, context, _connection) = fixture();
    let unsupported = failure(
        &context,
        &Error::UnsupportedReleases("acme-registry/acme/git".into()),
    );
    let error = &unsupported["error"];
    assert_eq!(error["code"], "unsupported_version", "{unsupported}");
    assert!(error["operator_route"].is_null());
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("acme-registry/acme/git") && message.contains("updates Shield"),
        "{message}"
    );
    let unenrolled = failure(
        &context,
        &Error::Dependency(canonic_registry_kit::resolution::Error::Unenrolled(
            "acme-foreign".into(),
        )),
    );
    let error = &unenrolled["error"];
    assert_eq!(error["operator_route"], "registry_add", "{unenrolled}");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("acme-foreign") && message.contains("registry_add"),
        "{message}"
    );
}

#[test]
fn shown_live_proposals_carry_apply_arguments_and_closed_failures_do_not() {
    let (root, mut context, connection) = fixture();
    context.agent = Some("claude".into());
    let proposed = proposal(&context, &connection, "failed-receipt");
    let id = proposed["data"]["proposal_id"].as_str().unwrap().to_owned();
    let receipt = || {
        invoke(
            &context,
            &connection,
            "policy_show",
            json!({"proposal_id":id}),
        )
    };
    let pending = receipt();
    assert!(pending["error"].is_null(), "{pending}");
    assert_eq!(pending["data"]["status"], "pending");
    assert!(pending["data"]["apply_arguments"].is_object(), "{pending}");
    Store::open(root.path())
        .unwrap()
        .update(&context, &|| Ok(()), |state| {
            let row = state.proposals.iter_mut().find(|p| p.id == id).unwrap();
            row.status = "failed".into();
            Ok(json!({}))
        })
        .unwrap();
    let failed = receipt();
    assert!(failed["error"].is_null(), "{failed}");
    assert_eq!(failed["data"]["status"], "failed");
    assert!(failed["data"].get("apply_arguments").is_none());
}

#[test]
fn normalized_diagnostics_reject_files_as_working_directories() {
    let (root, context, connection) = fixture();
    let path = root.path().join("acme.txt");
    std::fs::write(&path, "Acme fixture").unwrap();
    let before = std::fs::read(root.path().join(".shield/state/state.json")).unwrap();
    let mut input = request(&context);
    input["context"]["cwd"] = json!(path);
    let result = invoke(&context, &connection, "policy_evaluate", input);
    assert_eq!(result["error"]["code"], "invalid_input", "{result}");
    assert_eq!(
        std::fs::read(root.path().join(".shield/state/state.json")).unwrap(),
        before
    );
}

#[test]
fn policy_preview_models_loopback_fetches_without_native_home_observation() {
    let (_root, mut context, connection) = fixture();
    context.agent = Some("claude".into());
    let mut fetch = rule("loopback-fetch", "allow");
    fetch["conditions"] = json!({
        "domain":"web", "action":"fetch", "method":{"one_of":["GET","HEAD"]},
        "url":{"schemes":["http"],"hosts":["127.0.0.1","[::1]"]},
        "request_fields":{"/client":{"exact":"shell"},"/redirects":{"exact":"none"}}
    });
    let proposed = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({"change":{"kind":"rule_add","rule":fetch},"idempotency_key":"loopback"}),
    );
    assert!(proposed["error"].is_null(), "{proposed}");
    for (source, environment, expected) in [
        (
            "curl -s http://127.0.0.1:3579/assets/preview.js",
            json!(null),
            "allow",
        ),
        ("curl -I 'http://[::1]:3579/health'", json!(null), "allow"),
        ("curl -sL http://127.0.0.1:3579/health", json!(null), "ask"),
        (
            "curl -s http://127.0.0.1:3579/health",
            json!({"http_proxy":"http://proxy.example.com"}),
            "ask",
        ),
    ] {
        let preview = invoke(
            &context,
            &connection,
            "policy_evaluate",
            json!({
                "candidate_id": proposed["data"]["after_candidate_id"],
                "input":{"kind":"shell","source":source,"dialect":"bash","original_input":{}},
                "details":true,
                "context":{"cwd":context.project_root,"environment":environment},
            }),
        );
        assert_eq!(preview["data"]["decision"], expected, "{source}: {preview}");
        if expected == "allow" {
            assert_eq!(
                preview["data"]["analysis_coverage"]["operations"][0]["policy_request"]["action"],
                "fetch",
                "{preview}"
            );
        }
    }
}

#[test]
fn inspection_reclamation_keeps_live_review_handles_and_allows_more_proposals() {
    let (root, context, connection) = fixture();
    let proposed = proposal(&context, &connection, "retained-review");
    assert!(proposed["error"].is_null(), "{proposed}");
    let pinned = proposed["data"]["after_candidate_id"].as_str().unwrap();
    let state = Store::open(root.path()).unwrap().read().unwrap();
    let mut cache = connection.views.lock().unwrap();
    let mut first = None;
    for index in 1..600 {
        let mut metadata = state.operator.clone();
        metadata["test_identity"] = json!(index);
        let id = cache
            .retain(&context, &state.candidates["project"], &metadata)
            .unwrap();
        first.get_or_insert(id);
    }
    assert!(cache.get(pinned).is_ok());
    assert!(matches!(
        cache.get(first.as_deref().unwrap()),
        Err(Error::CandidateUnavailable)
    ));
    drop(cache);
    let replay = proposal(&context, &connection, "retained-review");
    assert_eq!(replay["data"]["after_candidate_id"], pinned);
    assert_eq!(
        replay["data"]["apply_arguments"],
        proposed["data"]["apply_arguments"]
    );
    let mut preview = request(&context);
    preview["candidate_id"] = json!(pinned);
    assert_eq!(
        invoke(&context, &connection, "policy_evaluate", preview)["data"]["decision"],
        "allow"
    );
    let next = proposal(&context, &connection, "after-reclamation");
    assert!(next["error"].is_null(), "{next}");
    assert!(invoke(&context, &connection, "status", json!({}))["error"].is_null());
}

#[test]
fn full_pending_proposals_refuse_with_counts_and_a_review_route() {
    let (root, context, connection) = fixture();
    assert!(proposal(&context, &connection, "seed")["error"].is_null());
    Store::open(root.path())
        .unwrap()
        .update(&context, &|| Ok(()), |state| {
            let seed = serde_json::to_value(&state.proposals[0]).unwrap();
            for index in 1..128 {
                let mut copy = seed.clone();
                copy["proposal_id"] = json!(format!("acme-pending-{index}"));
                copy["retry_key"] = json!(format!("acme-{index}"));
                copy["retry_owner"] = json!("another-live-owner");
                state.proposals.push(serde_json::from_value(copy).unwrap());
            }
            state.proposals[0].retry_owner = "another-live-owner".into();
            Ok(json!({}))
        })
        .unwrap();
    let refused = proposal(&context, &connection, "overflow");
    let error = &refused["error"];
    assert_eq!(error["code"], "capacity_reached", "{refused}");
    assert!(error["operator_route"].is_null(), "{refused}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("128 pending"), "{message}");
    assert!(message.contains("limit 128"), "{message}");
    assert_eq!(
        Store::open(root.path())
            .unwrap()
            .read()
            .unwrap()
            .proposals
            .len(),
        128
    );
}

#[test]
fn full_retained_proposals_refuse_without_a_review_and_retry_route() {
    let (root, context, connection) = fixture();
    assert!(proposal(&context, &connection, "seed")["error"].is_null());
    Store::open(root.path())
        .unwrap()
        .update(&context, &|| Ok(()), |state| {
            let seed = serde_json::to_value(&state.proposals[0]).unwrap();
            for index in 1..1024 {
                let mut copy = seed.clone();
                copy["proposal_id"] = json!(format!("acme-withdrawn-{index}"));
                copy["retry_key"] = json!(format!("acme-{index}"));
                copy["status"] = json!("withdrawn");
                state.proposals.push(serde_json::from_value(copy).unwrap());
            }
            Ok(json!({}))
        })
        .unwrap();
    let refused = proposal(&context, &connection, "overflow");
    let error = &refused["error"];
    assert_eq!(error["code"], "capacity_reached", "{refused}");
    assert!(error["operator_route"].is_null(), "{refused}");
    let message = error["message"].as_str().unwrap();
    // The seed changes another rule, so it stays pending.
    for expected in [
        "1 pending",
        "1024 retained",
        "limit 1024",
        "24-hour recovery window",
    ] {
        assert!(message.contains(expected), "{message}");
    }
    assert!(!message.contains("shield policy review"), "{message}");
    assert_eq!(
        Store::open(root.path())
            .unwrap()
            .read()
            .unwrap()
            .proposals
            .len(),
        1024
    );
}

#[test]
fn invalid_change_keys_and_mismatched_edits_do_not_mutate_or_rebase() {
    let (root, context, connection) = fixture();
    for args in [
        json!({"change":{"kind":"rule_remove","rule_id":"missing"},"idempotency_key":"λ"}),
        json!({"change":{"kind":"rule_add","rule":rule("one","allow")},"idempotency_key":"one","source_entry_id":"x".repeat(129)}),
        json!({"change":{"kind":"rule_edit","rule_id":"one","rule":rule("two","allow")},"idempotency_key":"edit"}),
        json!({"change":{"kind":"rule_add","rule":rule("one","allow"),"registry":"injected"},"idempotency_key":"one"}),
        json!({"change":{"kind":"pack_add","reference":"acme/test","profile":null},"idempotency_key":"pack"}),
        json!({"change":{"kind":"rule_add","rule":rule("one","allow")},"idempotency_key":"one","agent_reason":null}),
    ] {
        assert!(invoke(&context, &connection, "policy_propose", args)["error"].is_object());
    }
    assert!(
        Store::open(root.path())
            .unwrap()
            .read()
            .unwrap()
            .proposals
            .is_empty()
    );
    let original = proposal(&context, &connection, "one");
    let different = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({"change":{"kind":"rule_add","rule":rule("one","deny")},"idempotency_key":"one"}),
    );
    assert_eq!(different["error"]["code"], "invalid_input");
    assert_eq!(
        proposal(&context, &connection, "one")["data"],
        original["data"]
    );
}
#[test]
fn withdrawal_checks_registered_origin_and_reconnect_requires_new_handles() {
    let (_root, context, connection) = fixture();
    let proposed = proposal(&context, &connection, "withdraw");
    let id = proposed["data"]["proposal_id"].clone();
    let mut other = context.clone();
    other.connection_id = Some("two".into());
    let second = Connection::new("two".into());
    for agent in ["acme", "claude", "codex"] {
        other.agent = Some(agent.into());
        let refused = invoke(
            &other,
            &second,
            "policy_withdraw",
            json!({"proposal_id":id}),
        );
        let error = &refused["error"];
        assert_eq!(error["code"], "operator_review_required", "{refused}");
        // A foreign withdrawal is never routed to apply.
        assert_eq!(error["operator_route"], "policy_show", "{refused}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("interaction"), "{message}");
        assert!(!message.contains("policy_apply"), "{message}");
    }
    other.agent = context.agent.clone();
    let mut foreign = request(&other);
    foreign["candidate_id"] = proposed["data"]["after_candidate_id"].clone();
    assert_eq!(
        invoke(&other, &second, "policy_evaluate", foreign)["error"]["code"],
        "candidate_unavailable"
    );
    let inspected = invoke(&other, &second, "policy_show", json!({"proposal_id":id}));
    assert!(inspected["data"]["after_candidate_id"].is_string());
    assert_ne!(
        inspected["data"]["after_candidate_id"],
        proposed["data"]["after_candidate_id"]
    );
    for _ in 0..2 {
        assert_eq!(
            invoke(
                &context,
                &connection,
                "policy_withdraw",
                json!({"proposal_id":id})
            )["data"]["status"],
            "withdrawn"
        );
    }
}
#[test]
fn cursors_keep_a_consistent_query_and_refuse_changed_filters_or_selectors() {
    let (_root, context, connection) = fixture();
    let mut owners = Vec::new();
    for id in ["a", "b", "c"] {
        let mut owner = context.clone();
        owner.connection_id = Some(format!("page-{id}"));
        let owner_connection = Connection::new(format!("page-{id}"));
        let proposed = proposal(&owner, &owner_connection, id);
        assert!(proposed["error"].is_null(), "{proposed}");
        owners.push((
            proposed["data"]["proposal_id"].clone(),
            owner,
            owner_connection,
        ));
    }
    let first = invoke(&context, &connection, "policy_show", json!({"limit":1}));
    let cursor = first["data"]["next_cursor"].clone();
    assert!(cursor.is_string());
    let id = first["data"]["proposals"][0]["proposal_id"].clone();
    let (_, owner, owner_connection) = owners
        .iter()
        .find(|(proposal, _, _)| proposal == &id)
        .unwrap();
    let withdrawn = invoke(
        owner,
        owner_connection,
        "policy_withdraw",
        json!({"proposal_id":id}),
    );
    assert!(withdrawn["error"].is_null(), "{withdrawn}");
    let next = invoke(
        &context,
        &connection,
        "policy_show",
        json!({"cursor":cursor,"limit":1}),
    );
    assert!(next["error"].is_null(), "{next}");
    assert_eq!(next["data"]["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(
        invoke(
            &context,
            &connection,
            "policy_show",
            json!({"cursor":cursor,"limit":1,"status":"withdrawn"})
        )["error"]["code"],
        "invalid_cursor"
    );
    assert_eq!(
        invoke(
            &context,
            &connection,
            "rule_list",
            json!({"rule_ref":{"scope":"custom","rule_id":"a"},"limit":1})
        )["error"]["code"],
        "invalid_input"
    );
}
#[test]
fn exact_conditions_match_vendor_fields_environment_and_observed_executable() {
    let (_root, context, connection) = fixture();
    let executable = std::env::current_exe()
        .unwrap()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let input = json!({"kind":"argv","executable":executable,"arguments":["hello"],"original_input":{"command":"echo hello","vendor_flag":false}});
    let ctx = json!({"cwd":context.project_root,"environment":{"PATH":"/bin"}});
    let mut exact = rule("exact", "allow");
    exact["conditions"] =
        json!({"domain":"exact_request","input":input,"context":ctx,"executable":executable});
    let proposed = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({"change":{"kind":"rule_add","rule":exact},"idempotency_key":"exact"}),
    );
    assert!(proposed["error"].is_null(), "{proposed}");
    let mut args =
        json!({"input":input,"context":ctx,"candidate_id":proposed["data"]["after_candidate_id"]});
    assert_eq!(
        invoke(&context, &connection, "policy_evaluate", args.clone())["data"]["decision"],
        "allow"
    );
    args["input"]["original_input"]["vendor_flag"] = json!(true);
    assert_eq!(
        invoke(&context, &connection, "policy_evaluate", args.clone())["data"]["decision"],
        "ask"
    );
    args["input"]["original_input"]["vendor_flag"] = json!(false);
    args["context"]["environment"] = Value::Null;
    assert_eq!(
        invoke(&context, &connection, "policy_evaluate", args)["data"]["decision"],
        "ask"
    );
}

#[test]
fn proposals_without_a_key_dedupe_identical_retries_and_keep_changes_apart() {
    let (_root, context, connection) = fixture();
    let submit = |id: &str| {
        invoke(
            &context,
            &connection,
            "policy_propose",
            json!({"change":{"kind":"rule_add","rule":rule(id,"allow")},"source_entry_id":"request-acme"}),
        )["data"]["proposal_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let first = submit("acme-read");
    assert_eq!(submit("acme-read"), first);
    assert_ne!(submit("acme-read-narrow"), first);
}

fn tools_release(source: &Path, version: &str, rules: &Value) {
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/tools","version":version,"description":"Acme tools","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["argument-rules-v1","structured-rules-v1","settings-v1"],
        "settings":{"tool":{"type":"choice","description":"Build tool agents use","values":["make","just"]}},"rules":rules}).to_string();
    let path = format!("tools-{version}.yml");
    std::fs::write(source.join(&path), &pack).unwrap();
    let catalog_path = source.join("catalog.json");
    let mut catalog: Value = std::fs::read(&catalog_path).map_or_else(
        |_| json!({"schema_version":1,"packs":[]}),
        |bytes| serde_json::from_slice(&bytes).unwrap(),
    );
    catalog["packs"].as_array_mut().unwrap().push(json!({"id":"acme/tools","version":version,"path":path,"sha256":crate::policy::fingerprint(pack.as_bytes())}));
    std::fs::write(catalog_path, catalog.to_string()).unwrap();
}

/// Enroll a tools registry holding release 1.0.0 with `rules`, then install it.
fn install_tools(
    root: &assert_fs::TempDir,
    context: &Context,
    connection: &Connection,
    rules: &Value,
) -> assert_fs::TempDir {
    let source = assert_fs::TempDir::new().unwrap();
    let directory = source.path().canonicalize().unwrap();
    tools_release(&directory, "1.0.0", rules);
    Store::open(root.path()).unwrap().update(context, &|| Ok(()), |state| {
        state.operator["sources"]["acme-tools"] = json!({"identity":crate::policy::fingerprint(directory.to_str().unwrap().as_bytes()),"location":directory,"key":null});
        Ok(json!({}))
    }).unwrap();
    commit_pack_change(
        context,
        connection,
        json!({"kind":"pack_add","reference":"acme-tools/acme/tools"}),
        "install",
    );
    source
}

fn decide(root: &Path, executable: &str) -> crate::policy::Decision {
    let active = Store::open(root).unwrap().read().unwrap();
    crate::configuration::Evaluator::new(review::snapshots(&active.candidates).unwrap())
        .unwrap()
        .evaluate(&crate::policy::Request {
            executable: executable.into(),
            arguments: vec![],
            cwd: root.to_str().unwrap().into(),
            project: root.to_str().unwrap().into(),
        })
        .unwrap()
        .decision
}

#[test]
fn explicit_session_policy_resolves_pack_selection_settings_and_overrides_without_publication() {
    let (root, context, _) = crate::review::session_grants::native_fixture();
    let root = root.path();
    let config = crate::layout::config_file(root);
    let original = "schema_version: 2\npacks: []\n";
    std::fs::write(&config, original).unwrap();
    let source = assert_fs::TempDir::new().unwrap();
    let directory = source.path().canonicalize().unwrap();
    let build = json!({"id":"build","decision":"allow","conditions":{"domain":"argv","executable":{"setting":"tool"},"arguments":{"kind":"any"}}});
    let lint = json!({"id":"lint","decision":"deny","conditions":{"domain":"argv","executable":"lint","arguments":{"kind":"any"}}});
    tools_release(&directory, "1.0.0", &json!([build, lint]));
    let store = Store::open(root).unwrap();
    store.update_checkpoint(&context, &|| Ok(()), |state| {
        state.operator["sources"]["acme-tools"] = json!({"identity":crate::policy::fingerprint(directory.to_str().unwrap().as_bytes()),"location":directory,"key":null});
        Ok(json!({}))
    }).unwrap();
    let proposal = crate::review::session_grants::propose(&context, &json!({"changes":[
        {"kind":"pack_add","reference":"acme-tools/acme/tools"},
        {"kind":"pack_configure","reference":"acme/tools","set":{"tool":"make"},"override":{"lint":"ask"}}
    ]})).unwrap();
    let transport = crate::mcp::tests::Transport::start(
        crate::mcp::Server::for_review(context.clone()).unwrap(),
    );
    for message in crate::mcp::tests::initialize(&json!({"elicitation":{"form":{}}}), "codex") {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    let form = transport.call(
        json!(2),
        "session_grant_approve",
        &proposal["apply_arguments"],
    );
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let entries: Vec<Value> = form["params"]["message"]
        .as_str()
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<String>(line).ok())
        .filter_map(|entry| serde_json::from_str(&entry).ok())
        .collect();
    assert!(
        entries.iter().any(|entry| {
            entry["kind"] == "setting" && entry["name"] == "tool" && entry["after"] == "make"
        }),
        "{entries:?}"
    );
    assert!(
        entries.iter().any(|entry| {
            entry["kind"] == "override"
                && entry["name"] == "lint"
                && entry["pack_default"]["decision"] == "deny"
                && entry["after"] == "ask"
                && entry["widens"] == true
        }),
        "{entries:?}"
    );
    let result = transport.request(
        &json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{}}}),
    );
    let issued = &result["result"]["structuredContent"]["data"];
    assert_eq!(issued["grant_status"], "active");
    let state = store.read_checkpoint().unwrap();
    let base = crate::review::files::plan_key(root).unwrap();
    let evaluator = crate::review::session_grants::NativeSession::from_host(
        &state,
        "codex",
        "acme-session",
        &base,
    )
    .unwrap()
    .overlay
    .unwrap()
    .evaluator;
    let decide = |tool: &str| {
        evaluator
            .evaluate(&crate::policy::Request {
                executable: tool.into(),
                arguments: vec![],
                cwd: context.project_root.clone(),
                project: context.project_root.clone(),
            })
            .unwrap()
            .decision
    };
    assert_eq!(decide("make"), crate::policy::Decision::Allow);
    assert_eq!(decide("lint"), crate::policy::Decision::Ask);
    assert!(
        state.operator["installed"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    assert_eq!(std::fs::read_to_string(config).unwrap(), original);
}

#[test]
fn pack_configure_binds_values_and_overrides_that_survive_updates_until_stale() {
    let (root, context, connection) = fixture();
    let source = assert_fs::TempDir::new().unwrap();
    let directory = source.path().canonicalize().unwrap();
    let build = json!({"id":"build","decision":"allow","conditions":{"domain":"argv","executable":{"setting":"tool"},"arguments":{"kind":"any"}}});
    let lint = json!({"id":"lint","decision":"deny","conditions":{"domain":"argv","executable":"lint","arguments":{"kind":"any"}}});
    tools_release(&directory, "1.0.0", &json!([build, lint]));
    Store::open(root.path()).unwrap().update(&context, &|| Ok(()), |state| {
        state.operator["sources"]["acme-tools"] = json!({"identity":crate::policy::fingerprint(directory.to_str().unwrap().as_bytes()),"location":directory,"key":null});
        Ok(json!({}))
    }).unwrap();
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"acme-tools/acme/tools"}),
        "install",
    );
    assert_eq!(decide(root.path(), "make"), crate::policy::Decision::Ask);
    assert_eq!(decide(root.path(), "lint"), crate::policy::Decision::Deny);
    for (change, key) in [
        (
            json!({"kind":"pack_configure","reference":"acme/tools"}),
            "empty",
        ),
        (
            json!({"kind":"pack_configure","reference":"acme/tools","set":{"tool":"cargo"}}),
            "invalid",
        ),
        (
            json!({"kind":"pack_configure","reference":"acme/tools","set":{"other":"make"}}),
            "unknown",
        ),
        (
            json!({"kind":"pack_configure","reference":"acme/tools","override":{"missing":"off"}}),
            "stale",
        ),
    ] {
        assert_ne!(
            pack_change(&context, &connection, change, key)["error"],
            Value::Null,
            "{key}"
        );
    }
    let proposed = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_configure","reference":"acme/tools","set":{"tool":"make"},"override":{"lint":"ask"}}),
        "configure",
    );
    assert_eq!(proposed["data"]["comparison"]["relation"], "expansive");
    let summary = &proposed["data"]["comparison"]["override_permission_review"];
    assert_override_expansion(summary);
    let retained = Store::open(root.path()).unwrap().read_checkpoint().unwrap();
    let proposal = retained
        .proposals
        .iter()
        .find(|row| Some(row.id.as_str()) == proposed["data"]["proposal_id"].as_str())
        .unwrap();
    assert_eq!(&proposal.comparison["override_permission_review"], summary);
    review::operator::commit_proposal_fixture(
        &context,
        proposed["data"]["proposal_id"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(decide(root.path(), "make"), crate::policy::Decision::Allow);
    assert_eq!(decide(root.path(), "just"), crate::policy::Decision::Ask);
    assert_eq!(decide(root.path(), "lint"), crate::policy::Decision::Ask);
    let rules = invoke(&context, &connection, "rule_list", json!({}));
    let build_row = rules["data"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "build")
        .unwrap()
        .clone();
    assert_eq!(
        build_row["resolution"]["settings"]["tool"], "make",
        "{build_row}"
    );
    assert_eq!(
        build_row["resolution"]["resolved"]["conditions"]["executable"],
        "make"
    );
    tools_release(&directory, "1.1.0", &json!([build]));
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_update","reference":"acme/tools"}),
        "update",
    );
    let active = Store::open(root.path()).unwrap().read().unwrap();
    let config: Value =
        serde_saphyr::from_str(active.candidates["project"]["config"].as_str().unwrap()).unwrap();
    assert_eq!(config["packs"][0]["version"], "1.1.0");
    assert_eq!(config["packs"][0]["settings"], json!({"tool":"make"}));
    assert!(config["packs"][0].get("overrides").is_none(), "{config}");
    assert!(active.operator["installed"][0].get("settings").is_none());
    assert_eq!(decide(root.path(), "make"), crate::policy::Decision::Allow);
}

fn assert_override_expansion(summary: &Value) {
    assert_eq!(summary["scope"], "proposal");
    assert_eq!(summary["complete"], true);
    assert_eq!(summary["relation"], "expansive");
    assert_eq!(summary["widens"], true);
    assert_eq!(summary["expansion_witness"], "/comparison/expansion");
}

#[test]
fn pack_configure_refusal_names_the_setting_without_its_value() {
    let (root, context, connection) = fixture();
    let build = json!({"id":"build","decision":"allow","conditions":{"domain":"argv","executable":{"setting":"tool"},"arguments":{"kind":"any"}}});
    let _source = install_tools(&root, &context, &connection, &json!([build]));
    let refused = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_configure","reference":"acme/tools","set":{"tool":"acme-secret-tool"}}),
        "invalid",
    );
    assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains("setting tool"), "{message}");
    assert!(!message.contains("acme-secret-tool"), "{message}");
}

#[test]
fn local_layer_changes_bind_personal_values_rules_roots_and_packs() {
    let (root, context, connection) = fixture();
    let build = json!({"id":"build","decision":"allow","conditions":{"domain":"argv","executable":{"setting":"tool"},"arguments":{"kind":"any"}}});
    let _source = install_tools(&root, &context, &connection, &json!([build]));
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_configure","reference":"acme/tools","set":{"tool":"make"}}),
        "shared",
    );
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_configure","reference":"acme/tools","set":{"tool":"just"},"layer":"local"}),
        "personal",
    );
    assert_eq!(decide(root.path(), "just"), crate::policy::Decision::Allow);
    assert_eq!(decide(root.path(), "make"), crate::policy::Decision::Ask);
    let active = Store::open(root.path()).unwrap().read().unwrap();
    let merged = crate::configuration::layers::merged(&active.candidates["project"]).unwrap();
    assert_eq!(merged["packs"][0]["settings"], json!({"tool":"make"}));
    assert_eq!(
        merged["packs"][0]["local"]["settings"],
        json!({"tool":"just"})
    );
    let rules = invoke(&context, &connection, "rule_list", json!({}));
    let row = rules["data"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "build")
        .unwrap()
        .clone();
    assert_eq!(row["resolution"]["layers"]["tool"], "local", "{row}");
    let mut local_rule = rule("personal", "deny");
    local_rule["conditions"]["executable"] = json!("rm");
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"rule_add","rule":local_rule,"layer":"local"}),
        "local-rule",
    );
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"access_path_add","access":"read","path":crate::test_support::absolute("/srv/acme"),"layer":"local"}),
        "local-root",
    );
    let active = Store::open(root.path()).unwrap().read().unwrap();
    let candidate = &active.candidates["project"];
    assert!(candidate["rules"].is_null());
    assert!(
        candidate["local_rules"]
            .as_str()
            .unwrap()
            .contains("personal")
    );
    let inspected = invoke(
        &context,
        &connection,
        "rule_list",
        json!({
            "rule_ref":{"scope":"custom","rule_id":"personal"}
        }),
    );
    assert!(inspected["error"].is_null(), "{inspected}");
    assert_eq!(inspected["data"]["decision"], "deny");
    let merged = crate::configuration::layers::merged(candidate).unwrap();
    assert_eq!(
        merged["local_access_paths"]["read"],
        json!([crate::test_support::absolute("/srv/acme")])
    );
    assert!(
        merged
            .get("access_paths")
            .is_none_or(|p| p["read"].as_array().is_none_or(Vec::is_empty))
    );
    // Each layer retains its own file's source.
    let shared = candidate["config"].as_str().unwrap();
    assert!(
        !shared.contains("just") && !shared.contains("/srv/acme"),
        "{shared}"
    );
    let local = candidate["local_config"].as_str().unwrap();
    assert!(
        local.contains("just") && local.contains("rules.local.yml"),
        "{local}"
    );
    // Unchanged personal settings survive an unrelated shared change.
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_configure","reference":"acme/tools","override":{"build":"ask"}}),
        "shared-override",
    );
    let active = Store::open(root.path()).unwrap().read().unwrap();
    let merged = crate::configuration::layers::merged(&active.candidates["project"]).unwrap();
    assert_eq!(
        merged["packs"][0]["local"]["settings"],
        json!({"tool":"just"})
    );
    assert_eq!(decide(root.path(), "just"), crate::policy::Decision::Ask);
}

#[test]
fn suggestions_list_a_sessions_asked_commands_for_one_batch_proposal() {
    let (_root, context, connection) = fixture();
    let mut hook = context.clone();
    hook.surface = "hook".into();
    hook.source = "host".into();
    hook.session_id = Some("acme-session".into());
    hook.host_event_name = Some("PreToolUse".into());
    let asked = |context: &Context, arguments: &[&str], invited: bool| {
        let scope = if invited { "pack" } else { "custom" };
        let guidance = json!([
            {"source":"decisive","message":"Acme asks.","request":{"executable":"acme","arguments":arguments}},
            {"rule_ref":{"scope":scope,"pack_selector":"acme/tools","rule_id":"scripts"},
                "alternatives":["Propose a narrow project rule with policy_propose."]}
        ]);
        review::observations::decision(
            context,
            json!({"decision":"ask","operation":{"kind":"argv","executable":"acme","arguments":arguments},
                "evaluation":{"explanation":{"guidance":guidance}}}),
        )
        .unwrap();
    };
    asked(&hook, &["run", "dev"], true);
    asked(&hook, &["run", "dev"], true);
    asked(&hook, &["build"], false);
    let mut other = hook.clone();
    other.session_id = Some("acme-other".into());
    asked(&other, &["run", "lint"], true);
    let result = invoke(
        &context,
        &connection,
        "suggestion_list",
        json!({"session_id":"acme-session"}),
    );
    assert!(result["error"].is_null(), "{result}");
    // Every distinct asked command remains available in stable review-ID order.
    let requests = result["data"]["requests"].as_array().unwrap();
    let mut commands: Vec<_> = requests
        .iter()
        .map(|s| s["command"].as_str().unwrap())
        .collect();
    commands.sort_unstable();
    assert_eq!(commands, ["acme build", "acme run dev"]);
    let run = requests
        .iter()
        .find(|row| row["command"] == "acme run dev")
        .unwrap();
    let build = requests
        .iter()
        .find(|row| row["command"] == "acme build")
        .unwrap();
    assert_eq!(run["times_asked"], 2);
    assert_eq!(run["pack_requests_rule"], true);
    assert_eq!(build["pack_requests_rule"], false);
    assert_eq!(build["decided_as"], "command");
    for row in requests {
        assert!(row.get("exact_change").is_none(), "{row}");
        assert!(row.get("suggested_change").is_none(), "{row}");
        assert_eq!(row["request"]["executable"], "acme");
    }
    // The agent authors rules from the evidence instead of receiving policy
    // drafts for each observed argv. Batches still use the ordinary workflow.
    let changes = vec![
        json!({"kind":"rule_add","rule":{"id":"acme-build","decision":"allow",
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"options","prefix":["build"],"flags":["--watch"],"values":[],"operands":false}}}}),
        json!({"kind":"rule_add","rule":{"id":"acme-dev","decision":"allow",
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"options","prefix":["run","dev"],"flags":["--watch"],"values":[],"operands":false}}}}),
    ];
    let both = json!({"change":changes[0],"changes":changes});
    assert_eq!(
        invoke(&context, &connection, "policy_propose", both)["error"]["code"],
        "invalid_input"
    );
    let proposal = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({"changes":changes}),
    );
    assert!(proposal["error"].is_null(), "{proposal}");
    let data = &proposal["data"];
    assert_eq!(
        data["apply_arguments"]["changes"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        data["change_summary"],
        "2 changes: allow limited `acme` forms; allow limited `acme` forms."
    );
}

#[test]
fn confirmation_npm_proposal_summary_preserves_closed_project_scope() {
    let (_root, context, connection) = fixture();
    let result = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({"changes":[{"kind":"rule_add","rule":{
            "id":"project-scripts","decision":"allow","conditions":{
                "domain":"argv","executable":"npm","cwd":{"exact":{"root":"project"}},
                "arguments":{"kind":"options","prefix":["run",{"one_of":["dev","start","test","lint","format"]}],
                    "flags":[],"values":[],"operands":false}
            }
        }},{"kind":"rule_add","rule":{
            "id":"project-test","decision":"allow","conditions":{
                "domain":"argv","executable":"npm","cwd":{"exact":{"root":"project"}},
                "arguments":{"kind":"options","prefix":["test"],"flags":[],"values":[],"operands":false}
            }
        }}]}),
    );
    assert!(result["error"].is_null(), "{result}");
    let summary = result["data"]["change_summary"].as_str().unwrap();
    for expected in [
        "`npm run (dev|start|test|lint|format)`",
        "`npm test`",
        "no extra arguments",
        "working directory: exactly project directory",
        "future script edits and lifecycle hooks inherit this permission",
    ] {
        assert!(summary.contains(expected), "{summary}");
    }
    assert_eq!(result["data"]["status"], "pending");
}

#[test]
fn suggestions_group_web_rules_across_download_variants() {
    let (_root, context, connection) = fixture();
    let mut fetches = context.clone();
    fetches.surface = "hook".into();
    fetches.source = "host".into();
    fetches.host_event_name = Some("PreToolUse".into());
    fetches.session_id = Some("acme-fetches".into());
    // Read-only downloads share one web fetch rule across flags and ports.
    let output_path = std::env::temp_dir().join("acme-catalog.json");
    let output = output_path.to_str().unwrap();
    for arguments in [
        vec!["-fsS", "http://localhost:3000/health"],
        vec!["--silent", "--include", "http://127.0.0.1:8080/status"],
        vec![
            "--fail",
            "--silent",
            "--show-error",
            "--output",
            output,
            "http://localhost:3000/catalog.json",
        ],
    ] {
        let guidance = json!([{"source":"decisive","message":"curl asks.","request":{"executable":"curl","arguments":arguments}}]);
        review::observations::decision(
            &fetches,
            json!({"decision":"ask","operation":{"kind":"argv","executable":"curl","arguments":arguments},
                "evaluation":{"explanation":{"guidance":guidance}}}),
        )
        .unwrap();
    }
    let result = invoke(
        &context,
        &connection,
        "suggestion_list",
        json!({"session_id":"acme-fetches"}),
    );
    let downloads = result["data"]["requests"].as_array().unwrap();
    assert_eq!(downloads.len(), 1, "{result}");
    assert_eq!(downloads[0]["decided_as"], "web_fetch");
    assert_eq!(downloads[0]["times_asked"], 3);
    // The newest request creates the row before older downloads merge into it.
    assert_eq!(downloads[0]["request"]["arguments"][4], output);
    assert_eq!(
        downloads[0]["suggested_change"]["rule"]["id"],
        "allow-fetch-localhost"
    );
}

#[test]
fn suggestions_scope_pack_invitations_to_each_command_in_a_chain() {
    let (_root, context, connection) = fixture();
    let mut hook = context.clone();
    hook.surface = "hook".into();
    hook.source = "host".into();
    hook.session_id = Some("acme-chain".into());
    hook.host_event_name = Some("PreToolUse".into());
    let invitation = json!({"operation_ref":"shell:0:0-8",
        "rule_ref":{"scope":"pack","pack_selector":"acme/scripts","rule_id":"scripts"},
        "alternatives":["Propose a project rule with policy_propose."]});
    let mut unscoped = invitation.clone();
    unscoped.as_object_mut().unwrap().remove("operation_ref");
    review::observations::decision(
        &hook,
        json!({"decision":"ask",
            "operation":{"kind":"shell","source":"npm test && acme-lint"},
            "evaluation":{"explanation":{"guidance":[
                {"source":"decisive","operation_ref":"shell:0:0-8","message":"Review project scripts.",
                    "request":{"executable":"npm","arguments":["test"]}},
                {"source":"decisive","operation_ref":"shell:0:12-21","message":"Acme lint asks.",
                    "request":{"executable":"acme-lint","arguments":[]}},
                invitation,unscoped]}}}),
    )
    .unwrap();
    let result = invoke(
        &context,
        &connection,
        "suggestion_list",
        json!({"session_id":"acme-chain"}),
    );
    let rows = result["data"]["requests"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{result}");
    assert_eq!(
        rows.iter()
            .find(|row| row["command"] == "npm test")
            .unwrap()["pack_requests_rule"],
        true
    );
    assert_eq!(
        rows.iter()
            .find(|row| row["command"] == "acme-lint")
            .unwrap()["pack_requests_rule"],
        false
    );
}

#[test]
fn suggestions_count_each_change_once_per_request() {
    let (_root, context, connection) = fixture();
    let mut hook = context.clone();
    hook.surface = "hook".into();
    hook.source = "host".into();
    hook.host_event_name = Some("PreToolUse".into());
    for (session, executable, first, second) in [
        ("acme-format", "acme-format", vec![], vec![]),
        (
            "acme-fetch",
            "curl",
            vec!["-fsS", "http://localhost:3000/health"],
            vec!["--silent", "http://127.0.0.1:8080/status"],
        ),
    ] {
        hook.session_id = Some(session.into());
        let guidance = |executable: &str, arguments: &[&str]| {
            json!({"source":"decisive","message":"Acme asks.",
                "request":{"executable":executable,"arguments":arguments}})
        };
        let source = format!(
            "{executable} {} && acme-lint && {executable} {}",
            first.join(" "),
            second.join(" "),
        );
        let chain = json!({"decision":"ask","operation":{"kind":"shell","source":source},
            "evaluation":{"explanation":{"guidance":[
                guidance(executable,&first),guidance("acme-lint",&[]),guidance(executable,&second)]}}});
        for count in 1..=2 {
            review::observations::decision(&hook, chain.clone()).unwrap();
            let result = invoke(
                &context,
                &connection,
                "suggestion_list",
                json!({"session_id":session}),
            );
            let rows = result["data"]["requests"].as_array().unwrap();
            assert_eq!(rows.len(), 2, "{result}");
            assert_eq!(rows[0]["times_asked"], count, "{result}");
            assert!(rows.iter().any(|row| row["command"] == "acme-lint"));
            assert_eq!(rows[1]["times_asked"], count, "{result}");
        }
        // A separate operation proposing the same change contributes once more.
        review::observations::decision(
            &hook,
            json!({"decision":"ask",
                "operation":{"kind":"argv","executable":executable,"arguments":first},
                "evaluation":{"explanation":{"guidance":[guidance(executable,&first)]}}}),
        )
        .unwrap();
        let result = invoke(
            &context,
            &connection,
            "suggestion_list",
            json!({"session_id":session}),
        );
        let rows = result["data"]["requests"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "{result}");
        assert_eq!(
            rows.iter()
                .find(|row| row["command"] != "acme-lint")
                .unwrap()["times_asked"],
            3,
            "{result}"
        );
        assert_eq!(
            rows.iter()
                .find(|row| row["command"] == "acme-lint")
                .unwrap()["times_asked"],
            2,
            "{result}"
        );
    }
}

#[test]
fn suggestions_page_a_chain_without_losing_later_matches() {
    let (_root, context, connection) = fixture();
    let mut hook = context.clone();
    hook.surface = "hook".into();
    hook.source = "host".into();
    hook.session_id = Some("acme-chain-limit".into());
    hook.host_event_name = Some("PreToolUse".into());
    let guidance = |argument: &str| {
        json!({"source":"decisive","message":"Acme asks.",
            "request":{"executable":"acme","arguments":[argument]}})
    };
    let arguments = ["older-one", "task-0", "older-two", "task-1"];
    let source = arguments
        .map(|argument| format!("acme {argument}"))
        .join(" && ");
    let chain = review::observations::decision(
        &hook,
        json!({"decision":"ask","operation":{"kind":"shell","source":source},
            "evaluation":{"explanation":{"guidance":arguments.map(guidance)}}}),
    )
    .unwrap();
    // Fifteen newer requests leave room for only the chain's first new rule.
    for index in 0..15 {
        let argument = format!("task-{index}");
        review::observations::decision(
            &hook,
            json!({"decision":"ask",
                "operation":{"kind":"argv","executable":"acme","arguments":[argument]},
                "evaluation":{"explanation":{"guidance":[guidance(&argument)]}}}),
        )
        .unwrap();
    }
    let result = invoke(
        &context,
        &connection,
        "suggestion_list",
        json!({"session_id":"acme-chain-limit"}),
    );
    let rows = result["data"]["requests"].as_array().unwrap();
    assert_eq!(rows.len(), 16, "{result}");
    let mut all = rows.clone();
    let mut cursor = result["data"]["next_cursor"].clone();
    while cursor.is_string() {
        let page = invoke(
            &context,
            &connection,
            "suggestion_list",
            json!({"session_id":"acme-chain-limit","cursor":cursor}),
        );
        assert!(page["error"].is_null(), "{page}");
        all.extend(page["data"]["requests"].as_array().unwrap().iter().cloned());
        cursor = page["data"]["next_cursor"].clone();
    }
    assert_eq!(all.len(), 17);
    let ids: std::collections::BTreeSet<_> = all
        .iter()
        .map(|row| row["review_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 17);
    for index in 0..15 {
        let row = all
            .iter()
            .find(|row| row["command"] == format!("acme task-{index}"))
            .unwrap();
        assert_eq!(row["times_asked"], if index <= 1 { 2 } else { 1 });
    }
    for command in ["older-one", "older-two"] {
        let row = all
            .iter()
            .find(|row| row["command"] == format!("acme {command}"))
            .unwrap();
        assert_eq!(row["times_asked"], 1);
        assert_eq!(row["source_entry_id"], chain["request_id"]);
        assert_eq!(row["request"]["arguments"], json!([command]));
    }
}

#[test]
fn suggestions_default_to_sixteen_and_page_every_stable_group() {
    let (_root, context, connection) = fixture();
    let mut hook = context.clone();
    hook.surface = "hook".into();
    hook.source = "host".into();
    hook.session_id = Some("acme-session".into());
    hook.host_event_name = Some("PreToolUse".into());
    let asked = |executable: &str, arguments: &[&str]| {
        let guidance = json!([{"source":"decisive","message":"Acme asks.","request":{"executable":executable,"arguments":arguments}}]);
        review::observations::decision(
            &hook,
            json!({"decision":"ask","operation":{"kind":"argv","executable":executable,"arguments":arguments},
                "evaluation":{"explanation":{"guidance":guidance}}}),
        )
        .unwrap();
    };
    // The oldest is a download; then twenty distinct commands; the newest
    // downloads from the same site again.
    asked("curl", &["-fsS", "http://localhost:3000/health"]);
    for index in 0..20 {
        asked("acme", &["task", &index.to_string()]);
    }
    asked("curl", &["--silent", "http://localhost:8080/status"]);
    let result = invoke(
        &context,
        &connection,
        "suggestion_list",
        json!({"session_id":"acme-session"}),
    );
    let requests = result["data"]["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 16, "{result}");
    assert!(result["data"]["next_cursor"].is_string());
    let mut all = requests.clone();
    let mut cursor = result["data"]["next_cursor"].clone();
    while cursor.is_string() {
        let page = invoke(
            &context,
            &connection,
            "suggestion_list",
            json!({"session_id":"acme-session","cursor":cursor}),
        );
        assert!(page["error"].is_null(), "{page}");
        all.extend(page["data"]["requests"].as_array().unwrap().iter().cloned());
        cursor = page["data"]["next_cursor"].clone();
    }
    assert_eq!(all.len(), 21);
    let ids: std::collections::BTreeSet<_> = all
        .iter()
        .map(|row| row["review_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 21);
    for index in 0..20 {
        assert!(
            all.iter()
                .any(|row| row["command"] == format!("acme task {index}"))
        );
    }
    assert_eq!(
        all.iter()
            .find(|row| row["decided_as"] == "web_fetch")
            .unwrap()["times_asked"],
        2
    );
}

#[test]
fn absolute_node_arguments_stay_eligible_in_suggestions() {
    let (root, context, connection) = fixture();
    let mut hook = context.clone();
    hook.surface = "hook".into();
    hook.source = "host".into();
    hook.session_id = Some("acme-session".into());
    hook.host_event_name = Some("PreToolUse".into());
    let arguments = json!([root
        .path()
        .canonicalize()
        .unwrap()
        .join("scripts/start.mjs")]);
    for invocation in ["first", "second"] {
        hook.tool_use_id = Some(invocation.into());
        let guidance = json!([{"source":"decisive","message":"Node asks.","request":{"executable":"node","arguments":arguments}}]);
        review::observations::decision(
            &hook,
            json!({"decision":"ask","operation":{"kind":"argv","executable":"node","arguments":arguments},
                "evaluation":{"explanation":{"guidance":guidance}}}),
        )
        .unwrap();
    }
    let result = invoke(
        &context,
        &connection,
        "suggestion_list",
        json!({"session_id":"acme-session"}),
    );
    let suggestion = &result["data"]["requests"][0];
    assert_eq!(suggestion["request"]["arguments"], arguments, "{result}");
    assert_eq!(suggestion["intentional_invocations"], 2, "{result}");
    assert_eq!(suggestion["eligible_for_offer"], true, "{result}");
}

#[test]
fn rule_proposals_accept_absolute_node_arguments_in_both_layers() {
    for layer in ["project", "local"] {
        let (root, context, connection) = fixture();
        let checkout = root.path().canonicalize().unwrap();
        let mut rule = rule("acme-script", "allow");
        for (kind, script) in [
            ("rule_add", checkout.join("scripts/start.mjs")),
            (
                "rule_edit",
                checkout
                    .with_file_name("acme-registry")
                    .join("scripts/release.mjs"),
            ),
        ] {
            rule["conditions"] = json!({"domain":"argv","executable":"node",
                "cwd":{"exact":{"root":"project"}},
                "arguments":{"kind":"options","prefix":[{"one_of":[script]}],
                    "flags":[],"values":[],"operands":false}});
            let mut change = json!({"kind":kind,"layer":layer,"rule":rule});
            if kind == "rule_edit" {
                change["rule_id"] = json!("acme-script");
            }
            assert!(crate::review::preparation_tasks::eligible(&json!({"change":change})).unwrap());
            commit_pack_change(&context, &connection, change, kind);
        }
        let file = if layer == "local" {
            "rules.local.yml"
        } else {
            "rules.yml"
        };
        let source = std::fs::read_to_string(root.path().join(".shield").join(file)).unwrap();
        let rules: Value = serde_saphyr::from_str(&source).unwrap();
        assert_eq!(
            rules["rules"][0]["conditions"]["arguments"]["prefix"],
            rule["conditions"]["arguments"]["prefix"]
        );
    }
}
