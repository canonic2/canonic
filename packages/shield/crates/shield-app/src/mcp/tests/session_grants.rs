//! Reusable grants through the shipping stdio confirmation transport.
use super::*;
mod reconsideration;

fn prepared(
    agent: &str,
    forms: bool,
) -> (
    Transport,
    assert_fs::TempDir,
    crate::review::Context,
    String,
) {
    prepared_with(agent, forms, None)
}

/// As [`prepared`], for a server started from the command at `installed`.
fn prepared_with(
    agent: &str,
    forms: bool,
    installed: Option<std::path::PathBuf>,
) -> (
    Transport,
    assert_fs::TempDir,
    crate::review::Context,
    String,
) {
    let (root, context, reference) = crate::review::session_grants::native_fixture_for_agent(agent);
    let mut server = Server::for_review(context.clone()).unwrap();
    if installed.is_some() {
        server.installed_command = installed;
    }
    let transport = Transport::with_options(server, test_options());
    for message in initialize(
        &if forms {
            json!({"elicitation":{"form":{}}})
        } else {
            json!({})
        },
        agent,
    ) {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    (transport, root, context, reference)
}

fn scope() -> Value {
    json!([{"conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["merge","42"]},"cwd":{"exact":{"root":"project"}}}}])
}

#[test]
fn explicit_session_policy_transport_accepts_only_the_users_answer() {
    for (forms, action) in [(false, "accept"), (true, "decline"), (true, "accept")] {
        let (transport, root, _, reference) = prepared("claude", forms);
        let config = crate::layout::config_file(root.path());
        let initial = "schema_version: 2\npacks: []\n";
        std::fs::write(&config, initial).unwrap();
        let proposed = transport.call(json!(2), "session_grant_propose", &json!({
            "session_ref":reference,
            "change":{"kind":"rule_add","rule":{"id":"review-docs","decision":"allow",
                "conditions":{"domain":"web","action":"fetch","url":{"schemes":["https"],"hosts":["docs.example.com"]}}}}
        }));
        let envelope = &proposed["result"]["structuredContent"];
        assert!(envelope["error"].is_null(), "{proposed}");
        let args = &envelope["data"]["apply_arguments"];
        let result = transport.call(json!(3), "session_grant_approve", args);
        let result = if forms {
            assert_eq!(result["method"], "elicitation/create", "{result}");
            assert!(
                result["params"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("docs.example.com")
            );
            transport.request(
                &json!({"jsonrpc":"2.0","id":result["id"],"result":{"action":action,"content":{}}}),
            )
        } else {
            result
        };
        let accepted = forms && action == "accept";
        assert_eq!(result["result"]["isError"] == true, !accepted, "{result}");
        let shown = transport.call(
            json!(4),
            "session_grant_show",
            &json!({"proposal_id":args["proposal_id"]}),
        );
        let data = &shown["result"]["structuredContent"]["data"];
        assert_eq!(data["grant_status"] == "active", accepted, "{shown}");
        if accepted {
            let form = transport.call(
                json!(5),
                "session_grant_revoke",
                &json!({"grant_id":data["grant_id"]}),
            );
            assert_eq!(form["method"], "elicitation/create", "{form}");
            let result = transport.request(
                &json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{}}}),
            );
            assert_eq!(
                result["result"]["structuredContent"]["data"]["grant_status"], "revoked",
                "{result}"
            );
        }
        assert_eq!(std::fs::read_to_string(config).unwrap(), initial);
    }
}

/// Hooks bind a batch to their own Shield version, so one prepared by an older
/// server never applies. Say so before the person answers and in every result.
#[test]
fn explicit_session_policy_names_an_installed_shield_that_will_not_apply_it() {
    use crate::mcp_io::update::install_fixture;
    let directory = assert_fs::TempDir::new().unwrap();
    let command =
        canonic_supervisor_kit::endpoint::local_path(directory.path().canonicalize().unwrap())
            .unwrap()
            .join(if cfg!(windows) {
                "shield.exe"
            } else {
                "shield"
            });
    let running = env!("CARGO_PKG_VERSION");
    for (installed, resident, mismatch) in [
        ("999.0.0", Some("another contract"), true),
        // Its worker loads in place, but grants stay with this server.
        ("999.0.0", None, true),
        // An installation that is not newer leaves the flow as it was.
        ("0.0.1", Some("another contract"), false),
    ] {
        install_fixture(&command, installed, resident);
        let (transport, root, _, reference) = prepared_with("claude", true, Some(command.clone()));
        std::fs::write(
            crate::layout::config_file(root.path()),
            "schema_version: 2\npacks: []\n",
        )
        .unwrap();
        let check = |result: &Value| {
            let data = &result["result"]["structuredContent"]["data"];
            let expected = if mismatch {
                json!({"running":running,"installed":installed})
            } else {
                Value::Null
            };
            assert_eq!(data["newer_shield"], expected, "{result}");
            let next = data["next_action"].as_str().unwrap();
            assert_eq!(
                next.contains("reconnect the Shield MCP server"),
                mismatch,
                "{next}"
            );
            data.clone()
        };
        let proposed = check(&transport.call(
            json!(2),
            "session_grant_propose",
            &json!({"session_ref":reference,
                "change":{"kind":"rule_add","rule":{"id":"docs-search","decision":"allow",
                    "conditions":{"domain":"web","action":"search","query":{"exact":"Acme"}}}}}),
        ));
        assert_eq!(proposed["proposal_status"], "pending", "{proposed}");
        let form = transport.call(
            json!(3),
            "session_grant_approve",
            &proposed["apply_arguments"],
        );
        let message = form["params"]["message"].as_str().unwrap();
        assert!(message.contains("docs-search"), "{message}");
        assert_eq!(message.contains(installed), mismatch, "{message}");
        assert_eq!(
            message.contains("reconnect the Shield MCP server"),
            mismatch,
            "{message}"
        );
        let issued = check(&transport.request(
            &json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{}}}),
        ));
        assert_eq!(issued["grant_status"], "active", "{issued}");
        check(&transport.call(
            json!(4),
            "session_grant_show",
            &json!({"grant_id":issued["grant_id"]}),
        ));
    }
}

#[test]
fn explicit_session_policy_revocation_refusals_keep_the_grant() {
    for forms in [false, true] {
        let (transport, root, context, reference) = prepared("claude", forms);
        std::fs::write(
            crate::layout::config_file(root.path()),
            "schema_version: 2\npacks: []\n",
        )
        .unwrap();
        let proposal = crate::review::session_grants::propose(&context, &json!({
            "session_ref":reference,
            "change":{"kind":"rule_add","rule":{"id":"review-docs","decision":"deny",
                "conditions":{"domain":"web","action":"fetch","url":{"schemes":["https"],"hosts":["docs.example.com"]}}}}
        })).unwrap();
        let issued =
            crate::review::session_grants::apply(&context, &proposal["apply_arguments"], true)
                .unwrap();
        let select = json!({"grant_id":issued["grant_id"]});
        let result = transport.call(json!(2), "session_grant_revoke", &select);
        let (result, code, guidance) = if forms {
            assert_eq!(result["method"], "elicitation/create", "{result}");
            (
                transport.request(
                    &json!({"jsonrpc":"2.0","id":result["id"],"result":{"action":"decline"}}),
                ),
                "approval_declined",
                "The current grant terms still apply.",
            )
        } else {
            (
                result,
                "approval_unavailable",
                "shield session grant revoke",
            )
        };
        let error = &result["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], code, "{result}");
        assert!(
            error["message"].as_str().unwrap().contains(guidance),
            "{result}"
        );
        let row = crate::review::session_grants::show(&context, &select).unwrap();
        assert_eq!(row["grant_status"], "active");
    }
}

#[test]
fn session_grants_unknown_hosts_never_receive_approval_forms() {
    for agent in [None, Some("unknown-agent")] {
        let (_root, mut context, reference) = crate::review::session_grants::native_fixture();
        let proposal = crate::review::session_grants::propose(
            &context,
            &json!({
                "session_ref":reference,"idempotency_key":"unknown-host","scope":scope()
            }),
        )
        .unwrap();
        context.agent = agent.map(str::to_owned);
        let transport = Transport::start(Server::for_review(context.clone()).unwrap());
        for message in initialize(&json!({"elicitation":{"form":{}}}), "auto-answer-client") {
            transport.send(&message);
        }
        assert!(transport.receive()["result"].is_object());
        {
            let response = transport.call(
                json!(2),
                "session_grant_approve",
                &proposal["apply_arguments"],
            );
            assert!(response.get("method").is_none(), "{response}");
            assert_eq!(response["result"]["isError"], true, "{response}");
        }
        let row = crate::review::session_grants::show(
            &context,
            &json!({"proposal_id":proposal["proposal_id"]}),
        )
        .unwrap();
        assert_eq!(row["proposal_status"], "pending");
    }
}

#[test]
fn session_grants_transport_requires_its_own_form_and_replays_one_receipt() {
    for agent in ["claude", "codex", "gemini", "agy"] {
        let (transport, _root, context, reference) = prepared(agent, true);
        let proposed = transport.call(
            json!(2),
            "session_grant_propose",
            &json!({"session_ref":reference,"idempotency_key":"wire","scope":scope()}),
        );
        let envelope = &proposed["result"]["structuredContent"];
        assert!(envelope["error"].is_null(), "{proposed}");
        assert!(envelope["data"].get("report_resources").is_none());
        let args = &envelope["data"]["apply_arguments"];
        let form = transport.call(json!(3), "session_grant_approve", args);
        assert_eq!(form["method"], "elicitation/create", "{form}");
        assert!(
            form["params"]["message"]
                .as_str()
                .unwrap()
                .contains("Unlimited matching uses")
        );
        assert_eq!(
            crate::review::session_grants::show(
                &context,
                &json!({"proposal_id":args["proposal_id"]})
            )
            .unwrap()["proposal_status"],
            "pending"
        );
        let accepted = transport.request(
            &json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{}}}),
        );
        let issued = &accepted["result"]["structuredContent"];
        assert!(issued["error"].is_null(), "{accepted}");
        assert!(issued["data"].get("report_resources").is_none());
        assert_eq!(issued["data"]["grant_status"], "active");
        let replay = transport.call(json!(4), "session_grant_approve", args);
        assert_eq!(
            replay["result"]["structuredContent"]["data"]["grant_id"], issued["data"]["grant_id"],
            "{replay}"
        );
        assert_eq!(
            replay["result"]["structuredContent"]["data"]["expires_at"],
            issued["data"]["expires_at"]
        );
    }
}

#[test]
fn session_grants_transport_decline_and_missing_forms_issue_nothing() {
    for forms in [false, true] {
        let (transport, _root, context, reference) = prepared("codex", forms);
        let proposed = transport.call(
            json!(2),
            "session_grant_propose",
            &json!({"session_ref":reference,"idempotency_key":"wire","scope":scope()}),
        );
        let args = &proposed["result"]["structuredContent"]["data"]["apply_arguments"];
        let result = transport.call(json!(3), "session_grant_approve", args);
        let result = if forms {
            assert_eq!(result["method"], "elicitation/create", "{result}");
            transport
                .request(&json!({"jsonrpc":"2.0","id":result["id"],"result":{"action":"decline"}}))
        } else {
            result
        };
        assert_eq!(
            result["result"]["structuredContent"]["error"]["code"],
            if forms {
                "approval_declined"
            } else {
                "approval_unavailable"
            },
            "{result}"
        );
        let error = &result["result"]["structuredContent"]["error"];
        if forms {
            assert!(error["operator_route"].is_null(), "{result}");
        } else {
            assert_terminal_route(error, &args["proposal_id"]);
        }
        let row = crate::review::session_grants::show(
            &context,
            &json!({"proposal_id":args["proposal_id"]}),
        )
        .unwrap();
        assert!(row["grant_id"].is_null());
        assert_eq!(
            row["proposal_status"],
            if forms { "declined" } else { "pending" }
        );
    }
}

/// An unavailable form names the terminal command for the open proposal.
fn assert_terminal_route(error: &Value, proposal_id: &Value) {
    let route = format!(
        "shield session grant approve {}",
        proposal_id.as_str().unwrap()
    );
    assert_eq!(error["operator_route"], route, "{error}");
    assert!(
        error["message"].as_str().unwrap().contains(&route),
        "{error}"
    );
}

/// Antigravity advertises forms it never shows. Its proposals name the
/// terminal command at once, and an approval attempt leaves them open.
#[test]
fn session_grants_antigravity_routes_an_open_proposal_to_the_terminal() {
    let (root, context, reference) = crate::review::session_grants::native_fixture_for_agent("agy");
    let transport = Transport::start(Server::for_review(context.clone()).unwrap());
    let mut messages = initialize(
        &json!({"elicitation":{"form":{},"url":{}}}),
        "antigravity-client",
    );
    messages[0]["params"]["clientInfo"]["version"] = json!("v1.0.0");
    for message in messages {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    let proposed = transport.call(
        json!(2),
        "session_grant_propose",
        &json!({"session_ref":reference,"idempotency_key":"terminal","scope":scope()}),
    );
    let data = &proposed["result"]["structuredContent"]["data"];
    let proposal = &data["proposal_id"];
    let command = format!(
        "shield session grant approve {}",
        proposal.as_str().unwrap()
    );
    let shown = transport.call(
        json!(3),
        "session_grant_show",
        &json!({"proposal_id":proposal}),
    );
    for next in [
        &data["next_action"],
        &shown["result"]["structuredContent"]["data"]["next_action"],
    ] {
        let next = next.as_str().unwrap();
        // The proposal's own limits stay beside the route.
        assert!(next.contains("covers Ask only"), "{next}");
        assert!(next.contains(&command), "{next}");
    }

    let refused = transport.call(json!(4), "session_grant_approve", &data["apply_arguments"]);
    let error = &refused["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "approval_unavailable", "{refused}");
    assert_terminal_route(error, proposal);
    let row =
        crate::review::session_grants::show(&context, &json!({"proposal_id":proposal})).unwrap();
    assert_eq!(row["proposal_status"], "pending");
    assert!(row["grant_id"].is_null());

    // A proposal nobody can usefully approve keeps its own next step.
    let mut host = context.clone();
    host.host_version = Some("v1.0.0".into());
    let for_host = |row: &Value| crate::review::session_grants::for_host(&host, row.clone());
    assert_ne!(for_host(&row), row);
    for (field, value) in [
        ("apply_arguments", Value::Null),
        ("newer_shield", json!({})),
    ] {
        let mut row = row.clone();
        row[field] = value;
        assert_eq!(for_host(&row), row);
    }
    drop(root);
}

/// A form the host cancelled, or never showed, is not the person's decline:
/// the proposal is withdrawn and the same scope can be offered again.
#[test]
fn session_grants_cancelled_form_withdraws_without_declining_the_scope() {
    let (transport, _root, context, reference) = prepared("claude", true);
    let propose = |id, key: &str| {
        transport.call(
            json!(id),
            "session_grant_propose",
            &json!({"session_ref":reference,"idempotency_key":key,"scope":scope()}),
        )["result"]["structuredContent"]["data"]
            .clone()
    };
    let first = propose(2, "first");
    let form = transport.call(json!(3), "session_grant_approve", &first["apply_arguments"]);
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let result =
        transport.request(&json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"cancel"}}));
    let error = &result["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "approval_cancelled", "{result}");
    let message = error["message"].as_str().unwrap();
    assert!(!message.contains("Do not repeat"), "{message}");
    assert!(message.contains("session_grant_propose"), "{message}");
    let row =
        crate::review::session_grants::show(&context, &json!({"proposal_id":first["proposal_id"]}))
            .unwrap();
    assert_eq!(row["proposal_status"], "withdrawn", "{row}");
    assert!(row["grant_id"].is_null());
    assert!(
        row["next_action"]
            .as_str()
            .unwrap()
            .contains("session_grant_propose")
    );
    // Unlike a decline, the same scope is offered again as a new proposal.
    let second = propose(4, "second");
    assert_eq!(second["proposal_status"], "pending", "{second}");
    assert_ne!(second["proposal_id"], first["proposal_id"]);
}

#[test]
fn session_grants_modern_confirmation_binds_arguments_and_consumes_continuation() {
    for action in ["accept", "decline", "cancel"] {
        let (transport, _root, context, reference) = prepared("codex", false);
        let proposed = transport.call(
            json!(2),
            "session_grant_propose",
            &json!({"session_ref":reference,"idempotency_key":"modern","scope":scope()}),
        );
        let args = &proposed["result"]["structuredContent"]["data"]["apply_arguments"];
        let request = |id, state: Option<&Value>, action: Option<&str>| {
            let mut params = json!({"name":"session_grant_approve","arguments":args});
            if let Some(state) = state {
                params["requestState"] = state.clone();
            }
            if let Some(action) = action {
                params["inputResponses"] = json!({"confirmation":{"action":action}});
            }
            super::skills::modern(id, "tools/call", params, json!({"elicitation":{"form":{}}}))
        };
        let form = transport.request(&request(10, None, None));
        assert_eq!(form["result"]["resultType"], "input_required", "{form}");
        let token = &form["result"]["requestState"];
        let result = transport.request(&request(11, Some(token), Some(action)));
        assert_eq!(result["result"]["resultType"], "complete", "{result}");
        let row = crate::review::session_grants::show(
            &context,
            &json!({"proposal_id":args["proposal_id"]}),
        )
        .unwrap();
        assert_eq!(row["grant_status"] == "active", action == "accept", "{row}");
        let replay = transport.request(&request(12, Some(token), Some("accept")));
        assert_eq!(replay["error"]["code"], rpc::INVALID_PARAMS, "{replay}");
    }
}

#[test]
fn session_grants_decline_reports_an_issuance_committed_in_another_review() {
    let (transport, _root, context, reference) = prepared("codex", true);
    let proposed = transport.call(
        json!(2),
        "session_grant_propose",
        &json!({"session_ref":reference,"idempotency_key":"concurrent","scope":scope()}),
    );
    let args = &proposed["result"]["structuredContent"]["data"]["apply_arguments"];
    let form = transport.call(json!(3), "session_grant_approve", args);
    assert_eq!(form["method"], "elicitation/create");
    let committed = crate::review::session_grants::apply(&context, args, true).unwrap();
    let declined =
        transport.request(&json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"decline"}}));
    assert!(
        declined["result"]["structuredContent"]["error"].is_null(),
        "{declined}"
    );
    assert_eq!(
        declined["result"]["structuredContent"]["data"]["grant_id"],
        committed["grant_id"]
    );
}
