//! Policy application through host confirmation, end to end over stdio: no
//! answer other than the host's acceptance activates a proposal.
use super::*;

const FORM: &str = r#"{"elicitation":{"form":{}}}"#;

fn peer_transport(project: &Project) -> Transport {
    let transport = Transport::start(Server::for_review((*project.review).clone()).unwrap());
    for message in initialize(&capabilities(FORM), "claude-code") {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    transport
}

#[test]
fn google_confirmation_forms_require_acceptance_and_refuse_missing_capability() {
    for agent in ["gemini", "agy"] {
        for action in ["accept", "decline", "cancel"] {
            let (transport, project, args) = prepared(Some(agent), &capabilities(FORM));
            let before = project.revision();
            let form = transport.call(json!(3), "policy_apply", &args);
            assert_eq!(form["method"], "elicitation/create", "{agent}: {form}");
            assert_eq!(project.revision(), before);
            let result = transport.request(&answer(&form, &json!({"action":action,"content":{}})));
            assert_eq!(
                project.revision() != before,
                action == "accept",
                "{agent}: {result}"
            );
            if action != "accept" {
                assert_eq!(
                    error_code(&result),
                    if action == "cancel" {
                        "approval_cancelled"
                    } else {
                        "approval_declined"
                    }
                );
            }
            let (transport, project, args) = prepared(Some(agent), &capabilities(FORM));
            let before = project.revision();
            let interim = transport.request(&modern_apply(10, &args, None, None, true));
            assert_eq!(interim["result"]["resultType"], "input_required");
            assert_eq!(project.revision(), before);
            let request = modern_apply(
                11,
                &args,
                Some(&interim["result"]["requestState"]),
                Some(action),
                true,
            );
            let result = transport.request(&request);
            assert_eq!(
                project.revision() != before,
                action == "accept",
                "{agent}: {result}"
            );
        }
        let (transport, project, args) = prepared(Some(agent), &json!({}));
        let before = project.revision();
        let result = transport.call(json!(3), "policy_apply", &args);
        assert_eq!(
            error_code(&result),
            "approval_unavailable",
            "{agent}: {result}"
        );
        assert_eq!(project.revision(), before);
    }
}

fn capabilities(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

pub(super) fn rule(id: &str, executable: &str) -> Value {
    json!({"change":{"kind":"rule_add","rule":{"id":id,"decision":"allow","conditions":{"domain":"argv","executable":executable,"arguments":{"kind":"any"}}}}})
}

/// A live connection with one pending proposal. For unsupported hosts, seed a
/// proposal as an older version would have retained it to test apply refusal.
fn prepared(agent: Option<&str>, capabilities: &Value) -> (Transport, Project, Value) {
    let (server, project) = fixture(agent);
    let arguments = rule("acme-read", "acme");
    let retained = (crate::agents::review::resolve(agent).confirmation()
        == crate::agents::review::Confirmation::Terminal)
        .then(|| {
            let proposal = crate::review::mcp::call(
                &project.review,
                &server.connection,
                "policy_propose",
                &arguments,
                &|| Ok(()),
            );
            let args = &proposal["data"]["apply_arguments"];
            assert!(args.is_object(), "{proposal}");
            args.clone()
        });
    let transport = Transport::start(server);
    for message in initialize(capabilities, "claude-code") {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    let args = retained.unwrap_or_else(|| propose(&transport, json!(2), &arguments));
    (transport, project, args)
}

fn propose(transport: &Transport, id: Value, arguments: &Value) -> Value {
    let proposal = transport.call(id, "policy_propose", arguments);
    assert_eq!(proposal["result"]["isError"], false, "{proposal}");
    proposal["result"]["structuredContent"]["data"]["apply_arguments"].clone()
}

/// Commits `args` as a confirmed apply outside the connection.
pub(super) fn commit_elsewhere(project: &Project, args: &Value) -> Value {
    let adapter = crate::agents::review::resolve(project.review.agent.as_deref());
    let rows = crate::review::proposals(&project.review, None).unwrap();
    let id = rows["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["proposal_id"].as_str())
        .find(|id| adapter.identifies(args, id))
        .unwrap();
    let mut operator = (*project.review).clone();
    operator.surface = "cli".into();
    let applied = crate::review::operator::commit_proposal_fixture(&operator, id).unwrap();
    json!({"data":{"status":"applied","receipt":applied}})
}

fn answer(form: &Value, result: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":form["id"],"result":result})
}

fn error_code(response: &Value) -> &Value {
    &response["result"]["structuredContent"]["error"]["code"]
}

fn modern_apply(
    id: i64,
    args: &Value,
    state: Option<&Value>,
    action: Option<&str>,
    form: bool,
) -> Value {
    let mut params = json!({"name":"policy_apply","arguments":args});
    if let Some(state) = state {
        params["requestState"] = state.clone();
    }
    if let Some(action) = action {
        params["inputResponses"] = json!({"confirmation":{"action":action}});
    }
    super::skills::modern(
        id,
        "tools/call",
        params,
        if form {
            json!({"elicitation":{"form":{}}})
        } else {
            json!({})
        },
    )
}

#[test]
fn modern_confirmation_trace_links_only_a_valid_retry() {
    let directory = assert_fs::TempDir::new().unwrap();
    let log = Arc::new(crate::diagnostics::Log::create(directory.path()).unwrap());
    let (server, project) = fixture(Some("claude"));
    let transport = Transport::start(server.with_log(log.clone()));
    for message in initialize(&capabilities(FORM), "claude-code") {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    let args = propose(&transport, json!(2), &rule("test-retry", "acme"));
    let revision = project.revision();
    let interim = transport.request(&modern_apply(10, &args, None, None, true));
    let state = &interim["result"]["requestState"];
    assert_eq!(interim["result"]["resultType"], "input_required");
    let forged = modern_apply(
        11,
        &args,
        Some(&json!("invalid-test-state")),
        Some("accept"),
        true,
    );
    assert_eq!(
        transport.request(&forged)["error"]["code"],
        canonic_mcp_kit::rpc::INVALID_PARAMS
    );
    let valid = modern_apply(12, &args, Some(state), Some("decline"), true);
    assert_eq!(error_code(&transport.request(&valid)), "approval_declined");
    assert_eq!(project.revision(), revision);

    let records = log.records();
    let trace = |id| {
        &records
            .iter()
            .find(|row| row["event"] == "request_start" && row["fields"]["request_id"] == id)
            .unwrap()["fields"]["trace_id"]
    };
    let links: Vec<_> = records
        .iter()
        .filter(|row| row["event"] == "request_related" && row["fields"]["relationship"] == "retry")
        .collect();
    assert_eq!(links.len(), 1);
    assert_eq!(&links[0]["fields"]["origin_trace_id"], trace(10));
    assert_eq!(&links[0]["fields"]["trace_id"], trace(12));
}

#[test]
fn modern_confirmation_accept_decline_cancel_and_receipt_replay() {
    for action in ["accept", "decline", "cancel"] {
        let (transport, project, args) = prepared(Some("claude"), &capabilities(FORM));
        let before = project.revision();
        let interim = transport.request(&modern_apply(10, &args, None, None, true));
        assert_eq!(
            interim["result"]["resultType"], "input_required",
            "{interim}"
        );
        assert!(interim["result"].get("ttlMs").is_none());
        assert_eq!(project.revision(), before);
        // Cancelling a completed interim RPC ID cannot revoke a separate retry.
        transport.send(
            &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":10}}),
        );
        let state = &interim["result"]["requestState"];
        let result = transport.request(&modern_apply(11, &args, Some(state), Some(action), true));
        assert_eq!(result["result"]["resultType"], "complete", "{result}");
        assert_eq!(project.revision() != before, action == "accept");
        if action == "accept" {
            assert_eq!(result["result"]["isError"], false, "{result}");
            let receipt = transport.request(&modern_apply(12, &args, None, None, true));
            assert_eq!(receipt["result"]["isError"], false, "{receipt}");
            // The retained receipt is compact; commit also returns change detail.
            for field in [
                "activation_id",
                "candidate_digest",
                "policy_revision",
                "previous_activation_id",
                "committed",
            ] {
                assert_eq!(
                    receipt["result"]["structuredContent"]["data"]["receipt"][field],
                    result["result"]["structuredContent"]["data"]["receipt"][field]
                );
            }
        } else {
            assert_eq!(
                error_code(&result),
                if action == "cancel" {
                    "approval_cancelled"
                } else {
                    "approval_declined"
                }
            );
            let outcomes = crate::review::proposals(&project.review, None).unwrap();
            assert_eq!(
                outcomes["proposals"][0]["status"],
                if action == "cancel" {
                    "withdrawn"
                } else {
                    "rejected"
                },
                "{outcomes}"
            );
            assert_eq!(
                outcomes["proposals"][0]["closed_reason"],
                if action == "cancel" {
                    "approval_cancelled"
                } else {
                    "approval_declined"
                },
                "{outcomes}"
            );
        }
        let replay = transport.request(&modern_apply(13, &args, Some(state), Some("accept"), true));
        assert_eq!(replay["error"]["code"], rpc::INVALID_PARAMS, "{replay}");
    }
}

#[test]
fn superseded_questions_free_slots_and_duplicates_keep_the_original_confirmation() {
    let (transport, project, mut args) = prepared(Some("claude"), &capabilities(FORM));
    let before = project.revision();
    let mut latest = Value::Null;
    // Each new proposal changes the same rule, so it supersedes the last; the
    // host drops the old forms.
    for round in 0..10 {
        if round > 0 {
            args = propose(
                &transport,
                json!(100 + round),
                &rule("acme-read", &format!("acme-{round}")),
            );
        }
        latest = transport.request(&modern_apply(200 + round, &args, None, None, true));
        assert_eq!(latest["result"]["resultType"], "input_required", "{latest}");
    }
    for id in 300..310 {
        let refused = transport.request(&modern_apply(id, &args, None, None, true));
        assert_eq!(
            refused["error"]["data"]["code"], "human_input_busy",
            "{refused}"
        );
        assert_eq!(refused["error"]["data"]["requestId"], 209, "{refused}");
    }
    let legacy = transport.call(json!(310), "policy_apply", &args);
    assert_eq!(
        legacy["error"]["data"]["code"], "human_input_busy",
        "{legacy}"
    );
    assert_eq!(project.revision(), before);
    let result = transport.request(&modern_apply(
        311,
        &args,
        Some(&latest["result"]["requestState"]),
        Some("accept"),
        true,
    ));
    assert_eq!(
        result["result"]["structuredContent"]["data"]["status"], "applied",
        "{result}"
    );
    assert_ne!(project.revision(), before);
}

#[test]
fn linked_web_save_duplicates_report_the_original_pending_form() {
    for modern in [false, true] {
        let (server, project) = fixture(Some("claude"));
        let change = crate::proposal_draft::web_fetch("https://example.com/docs").unwrap();
        let crate::review::web_reviews::Offer::Pending { id, .. } =
            crate::review::web_reviews::offer(
                project.root.path(),
                "claude",
                "acme-session",
                &change,
            )
            .unwrap()
        else {
            panic!("the site should have a pending save offer");
        };
        let transport = Transport::start(server);
        for message in initialize(&capabilities(FORM), "claude-code") {
            transport.send(&message);
        }
        assert!(transport.receive()["result"].is_object());
        let args = propose(
            &transport,
            json!(2),
            &json!({"change":change,"review_ids":[id]}),
        );
        let form = if modern {
            transport.request(&modern_apply(3, &args, None, None, true))
        } else {
            transport.call(json!(3), "policy_apply", &args)
        };
        if modern {
            assert_eq!(form["result"]["resultType"], "input_required", "{form}");
        } else {
            assert_eq!(form["method"], "elicitation/create", "{form}");
        }
        let mut changed = args.clone();
        changed["changes"] = json!([]);
        let invalid = transport.request(&modern_apply(4, &changed, None, None, true));
        assert_eq!(error_code(&invalid), "invalid_input", "{invalid}");
        let duplicate = transport.request(&modern_apply(5, &args, None, None, true));
        let data = &duplicate["error"]["data"];
        assert_eq!(data["code"], "human_input_busy", "{duplicate}");
        assert_eq!(data["requestId"], 3, "{duplicate}");
        let declined = if modern {
            transport.request(&modern_apply(
                6,
                &args,
                Some(&form["result"]["requestState"]),
                Some("decline"),
                true,
            ))
        } else {
            transport.request(&answer(&form, &json!({"action":"decline"})))
        };
        assert_eq!(error_code(&declined), "approval_declined", "{declined}");
    }
}

#[test]
fn accepted_confirmation_with_a_locked_store_preserves_a_retryable_proposal() {
    for modern in [false, true] {
        let (transport, project, args) = prepared(Some("claude"), &capabilities(FORM));
        let before = project.revision();
        let form = if modern {
            transport.request(&modern_apply(10, &args, None, None, true))
        } else {
            transport.call(json!(10), "policy_apply", &args)
        };
        assert_eq!(
            if modern {
                &form["result"]["resultType"]
            } else {
                &form["method"]
            },
            if modern {
                "input_required"
            } else {
                "elicitation/create"
            },
            "{form}"
        );
        // Store writers own this create-new token until publication completes.
        // Hold it only after the human form exists, across actual acceptance.
        let lock_path = project.root.path().join(".shield/state/state.lock");
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .unwrap();
        let result = if modern {
            transport.request(&modern_apply(
                11,
                &args,
                Some(&form["result"]["requestState"]),
                Some("accept"),
                true,
            ))
        } else {
            transport.request(&answer(&form, &json!({"action":"accept","content":{}})))
        };
        drop(lock);
        std::fs::remove_file(lock_path).unwrap();
        assert_eq!(error_code(&result), "overloaded", "{result}");
        assert_eq!(project.revision(), before);
        let outcomes = crate::review::proposals(&project.review, None).unwrap();
        assert_eq!(outcomes["proposals"][0]["status"], "pending", "{outcomes}");
        // Releasing the writer does not grant anything; retry asks again.
        let retry = if modern {
            transport.request(&modern_apply(12, &args, None, None, true))
        } else {
            transport.call(json!(12), "policy_apply", &args)
        };
        assert_eq!(project.revision(), before);
        let result = if modern {
            assert_eq!(retry["result"]["resultType"], "input_required", "{retry}");
            transport.request(&modern_apply(
                13,
                &args,
                Some(&retry["result"]["requestState"]),
                Some("accept"),
                true,
            ))
        } else {
            assert_eq!(retry["method"], "elicitation/create", "{retry}");
            transport.request(&answer(&retry, &json!({"action":"accept","content":{}})))
        };
        assert_eq!(result["result"]["isError"], false, "{result}");
        assert_ne!(project.revision(), before);
    }
}

#[test]
fn cancelled_confirmation_persists_withdrawal_and_cannot_be_applied_later() {
    let (transport, project, args) = prepared(Some("claude"), &capabilities(FORM));
    let before = project.revision();
    let form = transport.call(json!(3), "policy_apply", &args);
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let result = transport.request(&answer(&form, &json!({"action":"cancel"})));
    assert_eq!(error_code(&result), "approval_cancelled", "{result}");
    // The host may not have shown the form, so this is not the user's decline.
    let message = result["result"]["structuredContent"]["error"]["message"]
        .as_str()
        .unwrap();
    assert!(!message.contains("declined"), "{message}");
    assert!(message.contains("propose it again"), "{message}");
    let outcomes = crate::review::proposals(&project.review, None).unwrap();
    assert_eq!(
        outcomes["proposals"][0]["status"], "withdrawn",
        "{outcomes}"
    );
    assert_eq!(
        outcomes["proposals"][0]["closed_reason"], "approval_cancelled",
        "{outcomes}"
    );
    let retry = transport.call(json!(5), "policy_apply", &args);
    assert_eq!(
        retry["id"], 5,
        "a closed attempt must not open another form: {retry}"
    );
    assert_eq!(retry["result"]["isError"], true, "{retry}");
    assert_eq!(project.revision(), before);
}

#[test]
fn modern_confirmation_rejects_forgery_changed_arguments_and_lost_capability() {
    for variant in ["forged", "arguments", "capability", "missing-response"] {
        let (transport, project, args) = prepared(Some("claude"), &capabilities(FORM));
        let before = project.revision();
        let interim = transport.request(&modern_apply(10, &args, None, None, true));
        let mut state = interim["result"]["requestState"].clone();
        let mut retry_args = args.clone();
        if variant == "forged" {
            state = json!("forged");
        }
        if variant == "arguments" {
            retry_args["candidate_digest"] = json!("different");
        }
        let response = transport.request(&modern_apply(
            11,
            &retry_args,
            Some(&state),
            (variant != "missing-response").then_some("accept"),
            variant != "capability",
        ));
        assert!(response["error"].is_object(), "{variant}: {response}");
        assert_eq!(project.revision(), before);
        if variant != "forged" {
            let outcome = crate::review::proposal_outcome(
                project.root.path(),
                args["proposal_id"].as_str().unwrap(),
            );
            assert_eq!(outcome["status"], "withdrawn", "{outcome}");
        }
    }
}

#[test]
fn modern_confirmation_rechecks_policy_and_connection_ownership() {
    let (transport, project, args) = prepared(Some("claude"), &capabilities(FORM));
    let interim = transport.request(&modern_apply(10, &args, None, None, true));
    let state = &interim["result"]["requestState"];
    let (other_server, other_project) = fixture(Some("claude"));
    let other = Transport::start(other_server);
    let before_other = other_project.revision();
    let foreign = other.request(&modern_apply(11, &args, Some(state), Some("accept"), true));
    assert_eq!(foreign["error"]["code"], rpc::INVALID_PARAMS);
    assert_eq!(other_project.revision(), before_other);
    let peer = peer_transport(&project);
    let other_args = propose(&peer, json!(12), &rule("acme-other", "other"));
    commit_elsewhere(&project, &other_args);
    let current = project.revision();
    let expired_response =
        transport.request(&modern_apply(13, &args, Some(state), Some("accept"), true));
    assert_eq!(
        error_code(&expired_response),
        "stale_revision",
        "{expired_response}"
    );
    assert_eq!(project.revision(), current);
}

#[test]
fn modern_requests_preserve_registered_adapter_and_per_request_capabilities() {
    for agent in [Some("claude"), Some("codex"), None] {
        // Legacy form support must not bleed into the following modern request.
        let (transport, project, args) = prepared(agent, &capabilities(FORM));
        let before = project.revision();
        let mut request = modern_apply(10, &args, None, None, false);
        request["params"]["_meta"]["io.modelcontextprotocol/clientInfo"] =
            json!({"name":"codex","version":"1"});
        let result = transport.request(&request);
        assert_eq!(result["result"]["resultType"], "complete", "{result}");
        match agent {
            Some("codex") => assert_eq!(result["result"]["isError"], false, "{result}"),
            Some("claude") => assert_eq!(error_code(&result), "approval_unavailable"),
            _ => assert_eq!(error_code(&result), "operator_review_required"),
        }
        assert_eq!(project.revision() != before, agent == Some("codex"));
    }
}

#[test]
fn host_answers_close_the_proposal_with_their_disposition() {
    for result in [
        json!({"action":"accept","content":{}}),
        json!({"action":"accept"}),
        json!({"action":"decline"}),
        json!({"action":"cancel"}),
        json!({"content":{}}),
        json!({"action":true}),
    ] {
        let (transport, project, args) = prepared(Some("claude"), &capabilities(FORM));
        let before = project.revision();
        let form = transport.call(json!(3), "policy_apply", &args);
        assert_eq!(form["method"], "elicitation/create");
        assert_eq!(form["params"]["requestedSchema"]["properties"], json!({}));
        let message = form["params"]["message"].as_str().unwrap();
        assert!(message.contains("Rule ID: acme-read"), "{message}");
        assert!(message.contains("allow for acme"), "{message}");
        assert!(!message.contains(args["candidate_digest"].as_str().unwrap()));
        assert_eq!(project.revision(), before);
        // An unrelated response cannot answer the outstanding confirmation.
        transport.send(&json!({"jsonrpc":"2.0","id":"unrelated","result":{"action":"accept"}}));
        let response = transport.request(&answer(&form, &result));
        assert_eq!(response["id"], 3, "{response}");
        let accepted = result["action"] == "accept";
        assert_eq!(response["result"]["isError"], !accepted, "{response}");
        assert_eq!(project.revision() != before, accepted);
        if accepted {
            assert_eq!(
                response["result"]["structuredContent"]["data"]["operator"]["mechanism"],
                "host-elicitation"
            );
            // A retry reads its receipt without another form or commit.
            let retry = transport.call(json!(4), "policy_apply", &args);
            assert_eq!(retry["id"], 4, "{retry}");
            assert_eq!(retry["result"]["isError"], false);
        } else if result["action"] == "decline" {
            assert_eq!(error_code(&response), "approval_declined");
            let error = &response["result"]["structuredContent"]["error"];
            assert!(
                error["message"]
                    .as_str()
                    .unwrap()
                    .contains("unless the user requests it"),
                "{response}"
            );
        }
        let outcome = crate::review::proposal_outcome(
            project.root.path(),
            args["proposal_id"].as_str().unwrap(),
        );
        assert_eq!(
            outcome["status"],
            if accepted {
                "applied"
            } else if result["action"] == "decline" {
                "rejected"
            } else {
                "withdrawn"
            }
        );
        drop(transport);
    }
}

#[test]
fn hosts_without_form_confirmation_cannot_activate_a_proposal() {
    for capabilities in [json!({}), json!({"elicitation":{"url":{}}})] {
        let (transport, project, args) = prepared(Some("claude"), &capabilities);
        let before = project.revision();
        let response = transport.call(json!(3), "policy_apply", &args);
        assert_eq!(response["id"], 3, "{response}");
        assert_eq!(error_code(&response), "approval_unavailable");
        assert!(
            response["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Host settings control confirmation prompts in this session")
        );
        assert_eq!(project.revision(), before);
    }
}

#[test]
fn unsupported_agents_report_the_missing_in_session_capability() {
    let (transport, project, args) = prepared(Some("acme-agent"), &capabilities(FORM));
    let before = project.revision();
    let response = transport.call(json!(3), "policy_apply", &args);
    let error = &response["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "operator_review_required");
    assert!(error["operator_route"].is_null());
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("In-session approval is unavailable"));
    assert!(!message.contains("policy_apply"));
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("In-session approval is unavailable")
    );
    assert_eq!(project.revision(), before);
}

#[test]
fn generic_adapter_refuses_new_proposals_even_with_form_support() {
    // A client's self-reported name never selects a review adapter.
    for (agent, client) in [
        (None, "acme-client"),
        (None, "codex"),
        (None, "claude-code"),
        (Some("acme-agent"), "acme-client"),
        (Some("Codex"), "codex"),
        (Some("claude-desktop"), "claude-code"),
    ] {
        let (server, project) = fixture(agent);
        let transport = Transport::start(server);
        for message in initialize(&capabilities(FORM), client) {
            transport.send(&message);
        }
        let initialized = transport.receive();
        assert!(
            initialized["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("no supported in-session approval adapter")
        );
        let before = project.revision();
        for (id, name, args) in [
            (2, "policy_propose", rule("acme-generic", "acme")),
            (
                3,
                "rule_add",
                json!({"rule":rule("acme-direct", "acme")["change"]["rule"]}),
            ),
            (4, "pack_update", json!({})),
        ] {
            let response = transport.call(json!(id), name, &args);
            let envelope = &response["result"]["structuredContent"];
            assert_eq!(response["id"], id, "{response}");
            assert_eq!(
                error_code(&response),
                "operator_review_required",
                "{response}"
            );
            assert!(envelope["data"].is_null(), "{response}");
            assert!(envelope["error"]["operator_route"].is_null(), "{response}");
        }
        assert_eq!(
            crate::review::proposals(&project.review, None).unwrap()["proposals"],
            json!([])
        );
        assert_eq!(project.revision(), before);
    }
}

#[test]
fn only_active_policy_allow_continues_without_a_proposal() {
    let (server, project) = fixture(Some("codex"));
    let transport = Transport::start(server);
    for message in initialize(&json!({}), "codex") {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    let input = json!({"context":{"cwd":project.review.project_root},
        "input":{"kind":"argv","executable":"acme","arguments":[],"original_input":{}}});
    let ask = transport.call(json!(2), "policy_evaluate", &input);
    assert_eq!(
        ask["result"]["structuredContent"]["data"]["decision"], "ask",
        "{ask}"
    );
    let proposal = transport.call(json!(3), "policy_propose", &rule("acme-read", "acme"));
    let proposal = &proposal["result"]["structuredContent"]["data"];
    assert!(proposal["after_candidate_id"].is_string(), "{proposal}");
    let mut selected = input.clone();
    selected["candidate_id"] = proposal["after_candidate_id"].clone();
    let candidate = transport.call(json!(4), "policy_evaluate", &selected);
    let candidate_data = &candidate["result"]["structuredContent"]["data"];
    assert_eq!(candidate_data["decision"], "allow", "{candidate}");
    assert!(candidate_data.get("next_action").is_none(), "{candidate}");
    assert!(
        candidate["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("does not authorize execution")
    );

    let applied = transport.call(json!(5), "policy_apply", &proposal["apply_arguments"]);
    assert_eq!(applied["result"]["isError"], false, "{applied}");
    let active = transport.call(json!(6), "policy_evaluate", &input);
    let action = active["result"]["structuredContent"]["data"]["next_action"]
        .as_str()
        .unwrap();
    assert!(
        action.contains("Active policy allows this argv")
            && action.contains("check shell analysis"),
        "{active}"
    );
    assert!(
        active["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(action)
    );
}

#[test]
fn codex_applies_after_its_own_tool_permission_without_a_form() {
    let (transport, project, args) = prepared(Some("codex"), &capabilities(FORM));
    let before = project.revision();
    assert!(args["change"].as_str().unwrap().contains("allow for acme"));
    assert!(args.get("confirmation").is_none());
    let response = transport.call(json!(3), "policy_apply", &args);
    assert_eq!(response["id"], 3, "{response}");
    assert_eq!(response["result"]["isError"], false, "{response}");
    assert_eq!(
        response["result"]["structuredContent"]["data"]["operator"]["mechanism"],
        "host-tool-permission"
    );
    assert_ne!(project.revision(), before);
}

fn pending_hook_requests(project: &Project, action: String, count: usize) -> Vec<String> {
    use crate::review::hook_approval::{Identity, Key, Outcome, Summary, refused};
    let root = std::path::Path::new(&project.review.project_root);
    let active = crate::review::runtime::current_identity(&project.review);
    let identity = Identity {
        activation_id: active["activation_id"].as_str().unwrap(),
        policy_revision: active["policy_revision"].as_str().unwrap(),
        candidate_digest: active["candidate_digest"].as_str().unwrap(),
    };
    let summary = Summary {
        action,
        reason: "the active policy denies it".into(),
        overrides_deny: true,
        deny_rules: vec!["acme-branch-delete".into()],
        settings_change: false,
        policy_change: false,
    };
    (0..count)
        .map(|n| {
            let key = Key {
                agent: "codex",
                session: "acme-session",
                cwd: "/workspace/acme",
                tool: "Bash",
                input_digest: crate::policy::fingerprint(
                    format!("{}-{n}", summary.action).as_bytes(),
                ),
            };
            match refused(root, &key, &identity, &summary).unwrap() {
                Outcome::Pending(id, _) => id,
                Outcome::Allowed => panic!("expected a pending request"),
            }
        })
        .collect()
}

#[test]
fn request_approve_requires_exactly_one_id_form_and_asks_once_for_a_group() {
    let (server, project) = fixture(Some("codex"));
    let ids = pending_hook_requests(
        &project,
        "Run this command:\ngit branch -D acme/task".into(),
        2,
    );
    let transport = Transport::start(server);
    for message in initialize(&capabilities(FORM), "codex") {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());

    let catalog =
        transport.request(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}));
    let tool = catalog["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "request_approve")
        .unwrap();
    assert!(
        tool["description"]
            .as_str()
            .unwrap()
            .contains("Supply exactly one")
    );
    assert_eq!(
        tool["inputSchema"]["if"],
        json!({"required":["request_id"]})
    );
    assert_eq!(
        tool["inputSchema"]["then"],
        json!({"not":{"required":["request_ids"]}})
    );
    assert_eq!(
        tool["inputSchema"]["else"],
        json!({"required":["request_ids"]})
    );

    for (id, args) in [
        (3, json!({})),
        (4, json!({"request_id":ids[0],"request_ids":ids})),
    ] {
        let refused = transport.call(json!(id), "request_approve", &args);
        assert_eq!(error_code(&refused), "invalid_input", "{refused}");
        let text = refused["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.starts_with("Tool arguments do not match the input schema: ")
                && text.contains("Supply exactly one of request_id (one request) or request_ids"),
            "{text}"
        );
    }

    let form = transport.call(json!(5), "request_approve", &json!({"request_ids":ids}));
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let message = form["params"]["message"].as_str().unwrap();
    assert!(
        message.contains("Accepting creates 2 separate one-time permissions. 2 of them override rules that deny them."),
        "{message}"
    );
    let response = transport.request(&answer(&form, &json!({"action":"accept"})));
    assert_eq!(response["id"], 5, "{response}");
    assert_eq!(response["result"]["isError"], false, "{response}");
    let grants = &response["result"]["structuredContent"]["data"]["grants"];
    assert_eq!(grants.as_array().map(Vec::len), Some(2), "{response}");
    let summary = response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        summary.starts_with("The user approved these 2 requests once each."),
        "{summary}"
    );
}

#[test]
fn request_approve_examples_and_size_recovery_require_confirmation() {
    let (server, project) = fixture(Some("codex"));
    let ids = pending_hook_requests(
        &project,
        format!("Run this command:\necho {}", "é".repeat(3_500)),
        8,
    );
    let transport = Transport::start(server);
    for message in initialize(&capabilities(FORM), "codex") {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    let catalog =
        transport.request(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}));
    let tool = catalog["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "request_approve")
        .unwrap();
    let examples = &tool["inputSchema"]["examples"];
    let mut group = examples[1].clone();
    group["request_ids"] = json!(ids);
    // Eight is schema-valid, but the complete form must also fit. A refusal
    // returns usable arguments through the real transport without opening a form.
    let oversized = transport.call(json!(3), "request_approve", &group);
    assert_eq!(error_code(&oversized), "invalid_input", "{oversized}");
    let error = &oversized["result"]["structuredContent"]["error"];
    assert_eq!(error["retry_arguments"], json!({"request_ids":[ids[0]]}));
    assert_eq!(error["remaining_request_ids"], json!(ids[1..]));
    let text = oversized["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains(&ids[0]), "{text}");
    assert!(text.contains("Nothing was approved"), "{text}");
    let retry = transport.call(json!(4), "request_approve", &error["retry_arguments"]);
    assert_eq!(retry["method"], "elicitation/create", "{retry}");
    assert!(retry["params"]["message"].as_str().unwrap().len() <= 12_000);
    let declined = transport.request(&answer(&retry, &json!({"action":"decline"})));
    assert_eq!(error_code(&declined), "approval_declined", "{declined}");
    // The advertised single-request example uses the same confirmation boundary.
    let mut single = examples[0].clone();
    single["request_id"] = json!(ids[1]);
    let form = transport.call(json!(5), "request_approve", &single);
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let declined = transport.request(&answer(&form, &json!({"action":"decline"})));
    assert_eq!(error_code(&declined), "approval_declined", "{declined}");
}

#[test]
fn inspection_runs_while_a_form_is_open_and_a_second_form_is_unavailable() {
    let (transport, project, args) = prepared(Some("claude"), &capabilities(FORM));
    let before = project.revision();
    let form = transport.call(json!(3), "policy_apply", &args);
    assert_eq!(form["method"], "elicitation/create");
    for (id, name) in [(4, "status"), (5, "history_list"), (6, "rule_list")] {
        let response = transport.call(json!(id), name, &json!({}));
        assert_eq!(response["id"], id, "{response}");
        assert_eq!(response["result"]["isError"], false, "{response}");
    }
    let second = transport.call(json!(7), "policy_apply", &args);
    assert_eq!(second["id"], 7, "{second}");
    assert_eq!(
        second["error"]["data"]["code"], "human_input_busy",
        "{second}"
    );
    assert_eq!(second["error"]["data"]["requestId"], 3);
    assert_eq!(project.revision(), before);
    let applied = transport.request(&answer(&form, &json!({"action":"accept"})));
    assert_eq!(applied["id"], 3, "{applied}");
    assert_eq!(applied["result"]["isError"], false, "{applied}");
    let outcome =
        crate::review::proposal_outcome(project.root.path(), args["proposal_id"].as_str().unwrap());
    assert_eq!(outcome["status"], "applied", "{outcome}");
    assert_ne!(project.revision(), before);
}

#[test]
fn a_declined_form_reports_a_receipt_committed_meanwhile() {
    let (transport, project, args) = prepared(Some("claude"), &capabilities(FORM));
    let form = transport.call(json!(3), "policy_apply", &args);
    assert_eq!(form["method"], "elicitation/create");
    let applied = commit_elsewhere(&project, &args);
    let response = transport.request(&answer(&form, &json!({"action":"decline"})));
    assert_eq!(response["result"]["isError"], false, "{response}");
    let data = &response["result"]["structuredContent"]["data"];
    assert_eq!(data["status"], "applied");
    for field in [
        "activation_id",
        "candidate_digest",
        "policy_revision",
        "committed",
    ] {
        assert_eq!(data["receipt"][field], applied["data"]["receipt"][field]);
    }
    let mut changed = args;
    changed["candidate_digest"] = json!("acme-invalid-digest");
    let invalid = transport.call(json!(4), "policy_apply", &changed);
    assert_eq!(error_code(&invalid), "invalid_input");
}

#[test]
fn a_policy_change_while_the_form_is_open_makes_acceptance_stale() {
    let (transport, project, args) = prepared(Some("claude"), &capabilities(FORM));
    let form = transport.call(json!(3), "policy_apply", &args);
    assert_eq!(form["method"], "elicitation/create");
    // No writer or connection lock is held while the user decides.
    let peer = peer_transport(&project);
    let other = propose(&peer, json!(4), &rule("acme-other", "other"));
    commit_elsewhere(&project, &other);
    let current = project.revision();
    let response = transport.request(&answer(&form, &json!({"action":"accept"})));
    assert_eq!(error_code(&response), "stale_revision", "{response}");
    assert_eq!(project.revision(), current);
    let error = &response["result"]["structuredContent"]["error"];
    assert_eq!(error["operator_route"], "policy_propose");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("with a new idempotency_key"),
        "{error}"
    );

    // The same call prepares the change again on the current files, and
    // repeating it recovers that pending proposal instead of the closed one.
    let retry = rule("acme-read", "acme");
    let fresh = propose(&transport, json!(5), &retry);
    assert!(fresh.is_object(), "{fresh}");
    assert_ne!(fresh["proposal_id"], args["proposal_id"]);
    let repeated = propose(&transport, json!(6), &retry);
    assert_eq!(repeated["proposal_id"], fresh["proposal_id"]);
    let form = transport.call(json!(7), "policy_apply", &fresh);
    assert_eq!(form["method"], "elicitation/create", "{form}");
    assert_eq!(project.revision(), current);
    let response = transport.request(&answer(&form, &json!({"action":"accept"})));
    assert_eq!(response["result"]["isError"], false, "{response}");
    assert_ne!(project.revision(), current);
    let rules = std::fs::read_to_string(project.root.path().join(".shield/rules.yml")).unwrap();
    assert!(
        rules.contains("acme-read") && rules.contains("acme-other"),
        "{rules}"
    );
}

#[test]
fn an_explicit_key_keeps_its_stale_proposal_and_a_declined_change_is_not_prepared_again() {
    let (transport, project, declined) = prepared(Some("claude"), &capabilities(FORM));
    let form = transport.call(json!(3), "policy_apply", &declined);
    let response = transport.request(&answer(&form, &json!({"action":"decline"})));
    assert_eq!(error_code(&response), "approval_declined", "{response}");
    let mut keyed = rule("acme-keyed", "keyed");
    keyed["idempotency_key"] = json!("acme-keyed");
    let stale = propose(&transport, json!(4), &keyed);
    let other = propose(&transport, json!(5), &rule("acme-other", "other"));
    commit_elsewhere(&project, &other);
    for (id, arguments, original, status) in [
        (6, rule("acme-read", "acme"), &declined, "rejected"),
        (7, keyed, &stale, "stale"),
    ] {
        let replay = transport.call(json!(id), "policy_propose", &arguments);
        let replay = &replay["result"]["structuredContent"]["data"];
        assert_eq!(replay["proposal_id"], original["proposal_id"], "{replay}");
        assert_eq!(replay["status"], status, "{replay}");
        assert!(replay["apply_arguments"].is_null(), "{replay}");
    }
}

#[test]
fn cancellation_or_disconnection_withdraws_the_form_without_committing() {
    for disconnect in [false, true] {
        let (transport, project, args) = prepared(Some("claude"), &capabilities(FORM));
        let before = project.revision();
        let form = transport.call(json!(3), "policy_apply", &args);
        assert_eq!(form["method"], "elicitation/create");
        let outputs = if disconnect {
            let (outputs, result) = transport.close();
            assert!(result.is_ok());
            outputs
        } else {
            transport.send(&json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3}}));
            let withdrawn = transport.receive();
            // A late acceptance of the withdrawn form is ignored.
            transport.send(&answer(&form, &json!({"action":"accept"})));
            let status = transport.call(json!(4), "status", &json!({}));
            assert_eq!(status["id"], 4, "{status}");
            vec![withdrawn]
        };
        assert_eq!(outputs[0]["method"], "notifications/cancelled");
        assert_eq!(outputs[0]["params"]["requestId"], form["id"]);
        if disconnect {
            assert_eq!(reply(&outputs, &json!(3))["error"]["code"], -32800);
        }
        assert_eq!(project.revision(), before);
        let outcomes = crate::review::proposals(&project.review, None).unwrap();
        assert_eq!(
            outcomes["proposals"][0]["status"], "withdrawn",
            "{outcomes}"
        );
    }
}

#[test]
fn confirmation_describes_retained_web_scope_and_removed_requirements() {
    let (transport, project, _) = prepared(Some("claude"), &capabilities(FORM));
    let connection = crate::review::mcp::Connection::new("acme-review".into());
    let message = |args: &Value| {
        let route = crate::review::mcp::ReviewRoute::Arguments;
        crate::review::mcp::prepare_policy_confirmation(&project.review, &connection, args, route)
            .unwrap()
            .unwrap()
            .message
    };
    let narrow = json!({"id":"fetch", "decision":"allow", "conditions":{"domain":"web", "action":"fetch",
        "url":{"schemes":["https"],"hosts":["docs.example.com","api.example.com"]}},
        "requirements":{"url":{"schemes":["https"],"hosts":["docs.example.com"],"path":{"prefix":"/guide"}}},
        "on_unmet":{"decision":"deny"}});
    let mut broad = narrow.clone();
    broad.as_object_mut().unwrap().remove("requirements");
    broad.as_object_mut().unwrap().remove("on_unmet");
    let narrow_args = propose(
        &transport,
        json!(20),
        &json!({"change":{"kind":"rule_add","rule":narrow}}),
    );
    let narrow_message = message(&narrow_args);
    commit_elsewhere(&project, &narrow_args);
    let broad_args = propose(
        &transport,
        json!(21),
        &json!({"change":{"kind":"rule_edit","rule_id":"fetch","rule":broad}}),
    );
    let broad_review = message(&broad_args);
    let broad_message = broad_review.split_once("After: ").unwrap().1.to_owned();
    assert_ne!(narrow_message, broad_message);
    assert!(narrow_message.contains("URL schemes: https; hosts: docs.example.com"));
    assert!(narrow_message.contains("URL path: prefix: /guide"));
    assert!(narrow_message.contains("If requirements fail or cannot be verified: deny"));
    assert!(
        broad_message
            .contains("hosts: docs.example.com, api.example.com; ports: any; URL path: any")
    );
    assert!(broad_message.contains("Requirements: none beyond the scope above"));
    assert!(!broad_message.contains("URL path: prefix: /guide"));
    let edited = message(&propose(
        &transport,
        json!(22),
        &json!({"change":{"kind":"rule_edit","rule_id":"fetch","rule":broad}}),
    ));
    let (before, after) = edited.split_once("After: ").unwrap();
    assert!(before.contains("Before: allow for web fetch requests"));
    assert!(before.contains("hosts: docs.example.com"));
    assert!(after.contains("hosts: docs.example.com, api.example.com; ports: any; URL path: any"));
    assert!(after.contains("Requirements: none beyond the scope above"));
    assert!(!after.contains("URL path: prefix: /guide"));
    for message in [&narrow_message, &broad_message, &edited] {
        assert!(!message.contains("candidate_digest"));
        assert!(!message.contains("Requirements also apply"));
        assert!(!message.contains('{'));
    }
}
