//! Custom rule changes too large for an inline result keep their exact review.
use super::*;
use crate::review::preparation_tasks::Runtime;

/// An Allow rule naming 76 scripts twice: for matching and for Codex.
fn script_rule(id: &str) -> Value {
    let scripts: Vec<_> = (0..76)
        .map(|index| format!("tools/acme-workflows/maintenance/generate-report-{index:02}.mjs"))
        .collect();
    let prefixes: Vec<_> = scripts
        .chunks(32)
        .map(|scripts| json!(["node", scripts]))
        .collect();
    json!({"id":id,"decision":"allow",
        "agents":{"codex":{"prefixes":prefixes,"trust_project_node_scripts":true}},
        "conditions":{"domain":"argv","executable":"node","cwd":{"within":{"root":"project"}},
            "arguments":{"kind":"sequence","prefix":[{"one_of":scripts}],"rest":{"kind":"any"}}}})
}

/// The reported edit: one added field and one changed argument matcher.
fn script_edit(id: &str) -> Value {
    let mut rule = script_rule(id);
    rule["trust_execution"] = json!(true);
    rule["conditions"]["arguments"]["rest"] = json!({"kind":"each","match":{"regex":"^[a-z]+$"}});
    rule
}

fn script_additions(ids: &[&str]) -> Value {
    let changes: Vec<_> = ids
        .iter()
        .map(|id| json!({"kind":"rule_add","rule":script_edit(id)}))
        .collect();
    json!({"changes":changes})
}

fn check(project: &Project, argument: &str, expected: &str) -> Value {
    let script = "tools/acme-workflows/maintenance/generate-report-75.mjs";
    json!({"input":{"kind":"argv","executable":"node","arguments":[script, argument],
            "original_input":{}},
        "context":{"cwd":project.review.project_root},"expected":expected})
}

/// A connected project whose policy already holds `acme-scripts`.
fn connected(agent: &str) -> (Transport, Project, Arc<Runtime>) {
    connected_with(
        agent,
        &json!({"schema_version":1,"kind":"custom",
        "capabilities":["agent-outputs-v1","argument-rules-v1","location-v1",
            "project-node-scripts-v1","structured-rules-v1"],
        "rules":[script_rule("acme-scripts")]}),
    )
}

fn connected_with(agent: &str, rules: &Value) -> (Transport, Project, Arc<Runtime>) {
    let config = "schema_version: 1\npacks: []\nrules: rules.yml\n";
    connected_bundle(
        agent,
        &Bundle::capture(config, &[], Some(&rules.to_string())).unwrap(),
    )
}

fn connected_bundle(agent: &str, bundle: &Bundle) -> (Transport, Project, Arc<Runtime>) {
    let root = assert_fs::TempDir::new().unwrap();
    let mut context = crate::review::mcp::initialize_fixture(root.path(), bundle);
    context.agent = Some(agent.into());
    let server = Server::for_review(context).unwrap();
    let (review, jobs) = (server.review(), server.preparations.clone());
    (start(server, agent), Project { root, review }, jobs)
}

fn start(server: Server, agent: &str) -> Transport {
    let transport = Transport::start(server);
    for message in initialize(&json!({"elicitation":{"form":{}}}), agent) {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    transport
}

/// Another interaction on the same project.
fn peer(project: &Project) -> Transport {
    start(
        Server::for_review(project.review.as_ref().clone()).unwrap(),
        "claude",
    )
}

/// The proposal a result routes to `policy_review`, without inline arguments.
fn routed(response: &Value) -> Value {
    let result = &data(response)["data"];
    let route = json!({"tool":"policy_review","arguments":{"proposal_id":result["proposal_id"]}});
    assert_eq!(result["review_action"], route, "{response}");
    assert!(result["proposal_id"].is_string());
    assert!(result.get("apply_arguments").is_none());
    assert!(crate::json::fits(result, 16 * 1024));
    route["arguments"].clone()
}

/// The changes a person reads by opening the link in the form.
fn linked_changes(transport: &Transport, form: &Value) -> Value {
    let message = form["params"]["message"].as_str().unwrap();
    let uri = message
        .lines()
        .find_map(|line| line.strip_prefix("Full changes: "))
        .unwrap_or_else(|| panic!("no link to the full changes: {message}"));
    let report = transport.request(&json!({"jsonrpc":"2.0","id":90,
        "method":"resources/read","params":{"uri":uri}}));
    let report: Value =
        serde_json::from_str(report["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    report["data"]["changes"].clone()
}

#[test]
fn oversized_rule_edit_reviews_the_exact_retained_proposal() {
    for route in ["direct", "task", "guided"] {
        let (transport, project, jobs) = connected("claude");
        let before = project.revision();
        let rule = script_edit("acme-scripts");
        let change = json!({"change":{"kind":"rule_edit","rule_id":"acme-scripts","rule":rule},
            "command_checks":[check(&project, "daily", "allow"), check(&project, "weekly", "allow"),
                check(&project, "--force", "ask")]});
        let form = if route == "guided" {
            transport.call(
                json!(10),
                "rule_edit",
                &json!({"rule_id":"acme-scripts","rule":rule,"review":true}),
            )
        } else {
            let arguments = if route == "task" {
                let created = transport.request(&crate::mcp::tests::skills::modern(
                    8,
                    "tools/call",
                    json!({"name":"policy_propose","arguments":change}),
                    json!({"extensions":{"io.modelcontextprotocol/tasks":{}}}),
                ));
                jobs.join();
                json!({"preparation_task_id":created["result"]["taskId"]})
            } else {
                change
            };
            let proposed = transport.call(json!(10), "policy_propose", &arguments);
            let review = routed(&proposed);
            let shown = transport.call(json!(11), "policy_show", &review);
            assert_eq!(routed(&shown), review);

            let peer = peer(&project);
            let foreign = peer.call(json!(12), "policy_review", &review);
            assert!(data(&foreign)["error"].is_object(), "{foreign}");
            transport.call(json!(13), "policy_review", &review)
        };
        assert_eq!(form["method"], "elicitation/create", "{form}");
        let message = form["params"]["message"].as_str().unwrap();
        assert!(
            message.contains("not a complete scope description"),
            "{message}"
        );
        let changes = linked_changes(&transport, &form);
        assert_eq!(changes[0]["change"], "edited");
        assert_eq!(changes[0]["before"], script_rule("acme-scripts"));
        assert_eq!(changes[0]["rule"], rule);
        assert_eq!(project.revision(), before);

        let applied = transport.request(&answer(&form, "accept", json!({})));
        assert_eq!(data(&applied)["data"]["status"], "applied", "{applied}");
        assert_eq!(data(&applied)["data"]["receipt"]["changes"], changes);
        let revision = project.revision();
        assert_ne!(revision, before);
        let id = &data(&applied)["data"]["proposal_id"];
        let replay = transport.call(json!(14), "policy_review", &json!({"proposal_id":id}));
        assert_eq!(data(&replay)["data"]["status"], "applied", "{replay}");
        assert_eq!(project.revision(), revision);
    }
}

#[test]
fn oversized_rule_additions_and_batches_change_nothing_unless_accepted_while_current() {
    for (arguments, count) in [
        (script_additions(&["acme-one", "acme-two"]), 2),
        (
            json!({"change":{"kind":"rule_add","rule":{"id":"acme-large","decision":"allow",
                "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"sequence",
                    "prefix":[{"one_of":(0..128).map(|index| format!("{index:0>120}")).collect::<Vec<_>>()}],
                    "rest":{"kind":"any"}}}}}}),
            1,
        ),
    ] {
        for (action, stale) in [("decline", false), ("accept", true)] {
            let (transport, project, _jobs) = connected("claude");
            let mut before = project.revision();
            let review = routed(&transport.call(json!(10), "policy_propose", &arguments));
            let form = transport.call(json!(11), "policy_review", &review);
            assert_eq!(form["method"], "elicitation/create", "{form}");
            let changes = linked_changes(&transport, &form);
            assert_eq!(changes.as_array().unwrap().len(), count);
            if stale {
                let peer = peer(&project);
                let other = crate::mcp::tests::confirmation::rule("acme-peer", "acme");
                let other = peer.call(json!(20), "policy_propose", &other);
                crate::mcp::tests::confirmation::commit_elsewhere(
                    &project,
                    &data(&other)["data"]["apply_arguments"],
                );
                before = project.revision();
            }
            let settled = transport.request(&answer(&form, action, json!({})));
            assert!(data(&settled)["error"].is_object(), "{settled}");
            let retried = transport.call(json!(12), "policy_review", &review);
            assert!(data(&retried)["error"].is_object(), "{retried}");
            assert_eq!(project.revision(), before);
        }
    }
}

#[test]
fn oversized_native_approval_refuses_without_keeping_a_proposal() {
    let (transport, project, _jobs) = connected("codex");
    let changes = script_additions(&["one", "two", "three", "four"]);
    let refused = transport.call(json!(10), "policy_propose", &changes);
    assert_eq!(
        data(&refused)["error"]["code"],
        "proposal_review_too_large",
        "{refused}"
    );
    assert_eq!(proposals(&project), 0);
}

#[test]
fn a_change_too_large_for_the_form_refuses_before_replacing_a_pending_review() {
    let (transport, project, _jobs) = connected("claude");
    let pending = crate::mcp::tests::confirmation::rule("acme-0", "acme");
    let pending = transport.call(json!(10), "policy_propose", &pending);
    let pending = &data(&pending)["data"]["proposal_id"];
    assert!(pending.is_string());

    let ids: Vec<_> = (0..12).map(|index| format!("acme-{index}")).collect();
    let ids: Vec<_> = ids.iter().map(String::as_str).collect();
    let refused = transport.call(json!(11), "policy_propose", &script_additions(&ids));
    assert_eq!(
        data(&refused)["error"]["code"],
        "proposal_review_too_large",
        "{refused}"
    );
    assert_eq!(proposals(&project), 1);
    let shown = transport.call(json!(12), "policy_show", &json!({"proposal_id":pending}));
    assert_eq!(data(&shown)["data"]["status"], "pending", "{shown}");
}

/// Removing a small pack also reviews the local connection it was tied to. Only
/// the form shows those settings, so inline arguments don't bound its size.
#[test]
fn local_connection_settings_count_toward_the_form_and_stay_out_of_the_changes_report() {
    let pack = json!({"schema_version":1,"kind":"pack","id":"acme/cloud","version":"1.0.0",
        "description":"Acme cloud","license":"MIT","maintainers":["Acme"],"engines":{"shield":"*"},
        "capabilities":["structured-rules-v1","mcp-integrations-v1"],"rules":[],
        "mcp_integrations":{"cloud":{"transport":"stdio","fields":{"/command":{"exact":"acme-connector"}}}}});
    for (count, opens) in [(1, true), (20, false)] {
        let local = json!({"schema_version":1,"mcp":{"cloud":{
            "transport":{"type":"stdio","command":"acme-connector",
                "args":vec!["acme-personal-".repeat(70); count]},
            "agents":{"claude":"cloud"},"packs":{"acme/cloud":"cloud"}}}});
        let bundle = Bundle::capture_layers(
            "schema_version: 1\npacks:\n  - id: acme/cloud\n    version: 1.0.0\n    profile: recommended\n    path: pack.yml\n",
            Some(&local.to_string()),
            &[pack.to_string()],
            None,
            None,
            &[],
        )
        .unwrap();
        let (transport, project, _jobs) = connected_bundle("claude", &bundle);
        let pending = crate::mcp::tests::confirmation::rule("acme-pending", "acme");
        let pending = transport.call(json!(10), "policy_propose", &pending);
        let pending = &data(&pending)["data"]["proposal_id"];
        let removal = transport.call(
            json!(11),
            "policy_propose",
            &json!({"change":{"kind":"pack_remove","reference":"acme/cloud"},
                "supersedes_proposal_id":pending}),
        );
        if opens {
            let arguments = &data(&removal)["data"]["apply_arguments"];
            assert!(arguments.is_object(), "{removal}");
            let form = transport.call(
                json!(12),
                "policy_review",
                &json!({"proposal_id":arguments["proposal_id"]}),
            );
            let message = form["params"]["message"].as_str().unwrap();
            assert!(message.contains("acme-personal"), "{message}");
            let changes = linked_changes(&transport, &form).to_string();
            assert!(changes.contains(r#""id":"cloud""#), "{changes}");
            assert!(!changes.contains("acme-personal"), "{changes}");
        } else {
            assert_eq!(
                data(&removal)["error"]["code"],
                "proposal_review_too_large",
                "{removal}"
            );
            assert_eq!(proposals(&project), 1);
            let shown = transport.call(json!(12), "policy_show", &json!({"proposal_id":pending}));
            assert_eq!(data(&shown)["data"]["status"], "pending", "{shown}");
        }
    }
}

#[test]
fn small_proposals_keep_their_rule_preview_in_a_project_with_many_rules() {
    let rules: Vec<_> = (0..60)
        .map(|index| {
            json!({"id":format!("acme-rule-{index:02}"),"decision":"allow",
                "reason":"Allow this reviewed Acme command for the project. ".repeat(3),
                "conditions":{"domain":"argv","executable":format!("acme-{index:02}"),
                    "arguments":{"kind":"any"}}})
        })
        .collect();
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["argument-rules-v1","structured-rules-v1"],"rules":rules});
    assert!(!crate::json::fits(&rules, 16 * 1024));
    let (transport, _project, _jobs) = connected_with("claude", &rules);
    let added = crate::mcp::tests::confirmation::rule("acme-small", "acme");
    let proposed = transport.call(json!(10), "policy_propose", &added);
    let proposed = &data(&proposed)["data"];
    let shown = transport.call(
        json!(11),
        "policy_show",
        &json!({"proposal_id":proposed["proposal_id"]}),
    );
    let shown = &data(&shown)["data"];
    assert_eq!(shown["apply_arguments"], proposed["apply_arguments"]);
    assert_eq!(shown["rules"]["rules"].as_array().map(Vec::len), Some(16));
    assert_eq!(shown["rules_total"], 61);
}

#[test]
fn reviews_near_the_inline_limit_stay_inspectable_on_both_sides_of_the_route() {
    let (transport, _project, _jobs) = connected("claude");
    let mut routes = Vec::new();
    for (index, count) in (20..128).step_by(4).enumerate() {
        let values = vec!["x".repeat(100); count];
        let change = json!({"change":{"kind":"rule_add","rule":{"id":format!("acme-edge-{index}"),
            "decision":"allow","conditions":{"domain":"argv","executable":"acme",
                "arguments":{"kind":"exact","values":values}}}}});
        let proposed = transport.call(json!(index + 10), "policy_propose", &change);
        assert!(data(&proposed)["error"].is_null(), "{proposed}");
        let id = &data(&proposed)["data"]["proposal_id"];
        let shown = transport.call(json!(index + 50), "policy_show", &json!({"proposal_id":id}));
        assert!(data(&shown)["error"].is_null(), "{shown}");
        for key in ["apply_arguments", "review_action"] {
            assert_eq!(data(&shown)["data"][key], data(&proposed)["data"][key]);
        }
        routes.push(data(&shown)["data"]["review_action"].is_object());
    }
    assert!(
        !routes[0] && routes[routes.len() - 1] && routes.is_sorted(),
        "the sweep crosses the inline limit once: {routes:?}"
    );
}
