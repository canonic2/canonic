//! Real enrolled MCP inspection of large admitted packs and compact rule references.
use super::*;
use crate::{
    configuration::Bundle,
    review::{self, mcp, storage::Store},
};
use std::collections::BTreeMap;

const SELECTOR: &str = "pack:00000000-0000-0000-0000-000000000001";

#[test]
fn cli_and_mcp_inspect_effective_local_custom_rules() {
    let root = assert_fs::TempDir::new().unwrap();
    let document = |rules: Value| {
        json!({
            "schema_version":1,"kind":"custom",
            "capabilities":["structured-rules-v1","argument-rules-v1"],"rules":rules
        })
        .to_string()
    };
    let rule = |id: &str, decision: &str| {
        json!({
            "id":id,"decision":decision,
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":[id]}}
        })
    };
    let shared = document(json!([rule("shared", "allow"), rule("replaced", "deny")]));
    let local = document(json!([rule("replaced", "allow"), rule("personal", "deny")]));
    let bundle = Bundle::capture_layers(
        r#"{"schema_version":1,"packs":[],"rules":"rules.yml"}"#,
        Some(r#"{"schema_version":1,"packs":[],"rules":"rules.local.yml"}"#),
        &[],
        Some(&shared),
        Some(&local),
        &[],
    )
    .unwrap();
    let context = mcp::initialize_fixture(root.path(), &bundle);
    let listed = rules(&context, None).unwrap();
    assert_eq!(listed["rules"].as_array().unwrap().len(), 3);
    let connection = mcp::Connection::new("local-inspection".into());
    for (id, decision) in [
        ("shared", "allow"),
        ("replaced", "allow"),
        ("personal", "deny"),
    ] {
        let selector = json!({"scope":"custom","rule_id":id});
        let cli = rules(&context, Some(&selector)).unwrap();
        assert_eq!(cli["decision"], decision);
        let inspected = mcp::call(
            &context,
            &connection,
            "rule_list",
            &json!({"rule_ref":selector}),
            &|| Ok(()),
        );
        assert!(inspected["error"].is_null(), "{inspected}");
        assert_eq!(inspected["data"], cli);
        let evaluated = mcp::call(
            &context,
            &connection,
            "policy_evaluate",
            &json!({
                "input":{"kind":"argv","executable":"acme","arguments":[id],"original_input":{}},
                "context":{"cwd":context.project_root,"environment":null}
            }),
            &|| Ok(()),
        );
        assert_eq!(evaluated["data"]["decision"], decision, "{evaluated}");
    }
}

fn enroll(source: &str) -> (assert_fs::TempDir, Context) {
    enroll_sources(&[(SELECTOR, "acme/inspection", source)], None)
}

fn enroll_sources(
    packs: &[(&str, &str, &str)],
    custom: Option<&str>,
) -> (assert_fs::TempDir, Context) {
    let root = assert_fs::TempDir::new().unwrap();
    let mut config = json!({"schema_version":1,"packs":packs.iter().enumerate().map(|(i, (_, id, _))|
        json!({"id":id,"version":"0.1.0","path":format!("pack-{i}.json")})
    ).collect::<Vec<_>>()});
    if custom.is_some() {
        config["rules"] = json!("rules.yml");
    }
    let sources: Vec<_> = packs.iter().map(|&(_, _, source)| source.into()).collect();
    let bundle = Bundle::capture(&config.to_string(), &sources, custom).unwrap();
    let candidates = BTreeMap::from([("project".into(), json!(bundle))]);
    let revision = crate::configuration::Evaluator::new(review::snapshots(&candidates).unwrap())
        .unwrap()
        .revision()
        .to_owned();
    let installed: Vec<_> = packs.iter().map(|(selector, id, source)|
        json!({"selector":selector,"id":id,"version":"0.1.0","digest":crate::policy::fingerprint(source.as_bytes())})
    ).collect();
    Store::initialize_active(root.path(),candidates,&revision,json!({"sources":{},"default":null,"installed":installed,"projection":null,"compiled_cache_root":root.path().join("cache")})).unwrap();
    let mut context = review::open(root.path()).unwrap();
    context.surface = "mcp".into();
    context.connection_id = Some("inspection".into());
    (root, context)
}

fn pack(rules: Value) -> Value {
    let mut pack = json!({"schema_version":2,"kind":"pack","id":"acme/inspection","version":"0.1.0","description":"Acme inspection fixture","license":"MIT","maintainers":["Acme"],"engines":{"shield":"*"},"capabilities":["structured-rules-v1","argument-rules-v1"]});
    pack["rules"] = rules;
    pack
}

#[test]
fn admitted_ten_thousand_rule_pack_round_trips_its_last_rule_through_mcp() {
    let source = pack(json!((0..10_000).map(|n| json!({"id":format!("r{n}"),"conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"sequence","prefix":[format!("op{n}"),"inspect"],"rest":{"kind":"none"}}},"decision":"allow","reason":"Inspect Acme"})).collect::<Vec<_>>())).to_string();
    let (_root, context) = enroll(&source);
    let connection = mcp::Connection::new("inspection".into());
    let result = mcp::call(
        &context,
        &connection,
        "rule_list",
        &json!({"rule_ref":{"scope":"pack","pack_selector":SELECTOR,"rule_id":"r9999"}}),
        &|| Ok(()),
    );
    assert_eq!(result["data"]["id"], "r9999", "{result}");
    assert_eq!(
        result["data"]["conditions"]["arguments"]["prefix"],
        json!(["op9999", "inspect"])
    );
    assert_eq!(result["data"]["decision"], "allow");
    assert!(result["error"].is_null());
}

#[test]
fn compact_mcp_preview_references_materialize_and_lists_keep_shared_definitions() {
    let mut source = pack(
        json!([{"id":"inspection","invocation":"globals","command_set":"safe","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}},"decision":"allow","reason":"Inspect Acme"}]),
    );
    source["capabilities"] = json!([
        "structured-rules-v1",
        "argument-rules-v1",
        "invocation-groups-v1",
        "command-sets-v1"
    ]);
    source["invocations"] = json!({"globals":{"id_prefix":"w","segments":[[[],["--plain"]]]}});
    source["command_sets"] = json!({"safe":{"status":"base-status","diff":"base-diff"}});
    let (_root, context) = enroll(&source.to_string());
    let connection = mcp::Connection::new("inspection".into());
    let preview = mcp::call(
        &context,
        &connection,
        "policy_evaluate",
        &json!({"input":{"kind":"argv","executable":"acme","arguments":["--plain","status"],"original_input":{}},"context":{"cwd":context.project_root,"environment":null}}),
        &|| Ok(()),
    );
    assert_eq!(preview["data"]["decision"], "allow", "{preview}");
    let reference = preview["data"]["rules"][0]["rule_ref"].clone();
    let row = mcp::call(
        &context,
        &connection,
        "rule_list",
        &json!({"rule_ref":reference}),
        &|| Ok(()),
    );
    assert_eq!(row["data"]["id"], "w1-base-status", "{row}");
    assert_eq!(
        row["data"]["conditions"]["arguments"],
        json!({"kind":"prefix","values":["--plain","status"]})
    );
    // A refusal names the generated ID; searching for it finds the written rule.
    for (query, found) in [
        ("w1-base-status", 1),
        ("w1-unknown", 0),
        ("x1-base-status", 0),
    ] {
        let page = mcp::call(
            &context,
            &connection,
            "rule_list",
            &json!({"query":query}),
            &|| Ok(()),
        );
        assert_eq!(
            page["data"]["rules"].as_array().unwrap().len(),
            found,
            "{query}: {page}"
        );
    }
    let listed = mcp::call(&context, &connection, "rule_list", &json!({}), &|| Ok(()));
    assert_eq!(listed["data"]["rules"].as_array().unwrap().len(), 1);
    assert_eq!(listed["data"]["shared_total"], 1);
    let listed = mcp::call(
        &context,
        &connection,
        "rule_list",
        &json!({"section":"shared"}),
        &|| Ok(()),
    );
    assert_eq!(
        listed["data"]["shared"][0]["command_sets"]["safe"]["status"],
        "base-status"
    );
    let filtered = mcp::call(
        &context,
        &connection,
        "rule_list",
        &json!({"pack_selector":SELECTOR,"limit":1}),
        &|| Ok(()),
    );
    assert!(filtered["error"].is_null(), "{filtered}");
    assert_eq!(filtered["data"]["total"], 1);
    let mut route = filtered["data"]["shared_list"].clone();
    assert_eq!(route["pack_selector"], SELECTOR);
    route.as_object_mut().unwrap().remove("tool");
    let shared = mcp::call(&context, &connection, "rule_list", &route, &|| Ok(()));
    assert_eq!(shared["data"]["shared"], listed["data"]["shared"]);
    let definitions = mcp::call(
        &context,
        &connection,
        "rule_list",
        &json!({"section":"command_sets","pack_selector":SELECTOR}),
        &|| Ok(()),
    );
    assert_eq!(
        definitions["data"]["command_sets"],
        shared["data"]["shared"][0]["command_sets"]
    );
}

#[test]
fn pack_filtered_rule_pages_keep_their_owner_and_cursor() {
    const OTHER_SELECTOR: &str = "pack:00000000-0000-0000-0000-000000000002";
    let rule = |id: &str| {
        json!({"id":id,"decision":"allow","reason":"Inspect Acme",
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":[id]}}})
    };
    let mut selected = pack(json!([rule("status")]));
    selected["capabilities"] = json!([
        "structured-rules-v1",
        "argument-rules-v1",
        "preconditions-v1"
    ]);
    selected["preconditions"] = json!([{
        "id":"gate","conditions":{"domain":"argv","executable":"acme"},
        "requires_any":[{"arguments":{"kind":"exact","values":["status"]}}],
        "on_unmet":{"decision":"deny","message":"Use status."}
    }]);
    let mut other = pack(json!([rule("another")]));
    other["id"] = json!("acme/other");
    let custom = json!({"schema_version":1,"kind":"custom",
        "capabilities":["structured-rules-v1","argument-rules-v1"],"rules":[rule("custom")]});
    let (_root, context) = enroll_sources(
        &[
            (SELECTOR, "acme/inspection", &selected.to_string()),
            (OTHER_SELECTOR, "acme/other", &other.to_string()),
        ],
        Some(&custom.to_string()),
    );
    let connection = mcp::Connection::new("pack-filter".into());
    let list = |args| mcp::call(&context, &connection, "rule_list", &args, &|| Ok(()));
    assert_eq!(list(json!({}))["data"]["total"], 4);
    let first = list(json!({"pack_selector":SELECTOR,"limit":1}));
    assert!(first["error"].is_null(), "{first}");
    assert_eq!(first["data"]["total"], 2);
    assert_eq!(first["data"]["rules"][0]["id"], "gate");
    assert_eq!(first["data"]["rules"][0]["kind"], "precondition");
    let cursor = &first["data"]["next_cursor"];
    assert!(cursor.is_string(), "{first}");
    let second = list(json!({"pack_selector":SELECTOR,"limit":1,"cursor":cursor}));
    assert_eq!(second["data"]["total"], 2);
    assert_eq!(second["data"]["rules"][0]["id"], "status");
    assert_eq!(
        second["data"]["rules"][0]["rule_ref"]["pack_selector"],
        SELECTOR
    );
    assert!(second["data"]["next_cursor"].is_null());
    assert_eq!(
        list(json!({"pack_selector":OTHER_SELECTOR,"limit":1,"cursor":cursor}))["error"]["code"],
        "invalid_cursor"
    );
    assert_eq!(
        list(json!({"pack_selector":"acme/inspection"}))["error"]["code"],
        "not_found"
    );
    assert_eq!(
        list(json!({"section":"command_sets"}))["error"]["code"],
        "invalid_input"
    );
    // A refusal names a rule by ID, so a lookup in the wrong scope returns the
    // reference that finds it.
    let misplaced = list(json!({"rule_ref":{"scope":"custom","rule_id":"another"}}));
    assert_eq!(
        misplaced["error"]["code"], "ambiguous_reference",
        "{misplaced}"
    );
    let owner = misplaced["error"]["alternatives"][0].as_str().unwrap();
    let found = list(json!({"rule_ref":serde_json::from_str::<Value>(owner).unwrap()}));
    assert_eq!(found["data"]["id"], "another", "{found}");
    assert_eq!(
        list(json!({"rule_ref":{"scope":"custom","rule_id":"unknown"}}))["error"]["code"],
        "not_found"
    );
}

#[test]
fn rule_pages_filter_by_owner_and_text_and_keep_their_cursor() {
    const OTHER_SELECTOR: &str = "pack:00000000-0000-0000-0000-000000000002";
    let rule = |id: &str, executable: &str, reason: &str| {
        json!({"id":id,"decision":"allow","reason":reason,
            "conditions":{"domain":"argv","executable":executable,"arguments":{"kind":"any"}}})
    };
    let first = pack(json!([rule("acme-status", "acme", "Inspect Acme")]));
    let mut other = pack(json!([rule("node-run", "node", "Run scripts")]));
    other["id"] = json!("acme/other");
    let custom = json!({"schema_version":1,"kind":"custom",
        "capabilities":["structured-rules-v1","argument-rules-v1"],
        "rules":[rule("deploy", "acme-deploy", "Deploy Acme"), rule("lint", "eslint", "Lint with Node")]});
    let (_root, context) = enroll_sources(
        &[
            (SELECTOR, "acme/inspection", &first.to_string()),
            (OTHER_SELECTOR, "acme/other", &other.to_string()),
        ],
        Some(&custom.to_string()),
    );
    let connection = mcp::Connection::new("rule-filter".into());
    let list = |args| mcp::call(&context, &connection, "rule_list", &args, &|| Ok(()));
    let ids = |page: &Value| -> Vec<String> {
        page["data"]["rules"]
            .as_array()
            .unwrap_or_else(|| panic!("rules: {page}"))
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect()
    };

    // The unfiltered list is unchanged; each scope selects one owner.
    assert_eq!(list(json!({}))["data"]["total"], 4);
    let custom = list(json!({"scope":"custom"}));
    assert_eq!(ids(&custom), ["deploy", "lint"]);
    assert_eq!(custom["data"]["total"], 2);
    assert!(
        custom["data"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["source"] == "custom")
    );
    let packs = list(json!({"scope":"pack"}));
    assert_eq!(ids(&packs), ["acme-status", "node-run"]);
    assert_eq!(packs["data"]["total"], 2);

    // Text matches ID, executable or reason, case-insensitively, across owners.
    assert_eq!(ids(&list(json!({"query":"NODE"}))), ["lint", "node-run"]);
    assert_eq!(ids(&list(json!({"query":"acme-deploy"}))), ["deploy"]);
    assert_eq!(
        ids(&list(json!({"query":"node","scope":"custom"}))),
        ["lint"]
    );
    assert_eq!(
        ids(&list(json!({"query":"acme","pack_selector":SELECTOR}))),
        ["acme-status"]
    );
    let none = list(json!({"query":"absent"}));
    assert!(
        ids(&none).is_empty() && none["data"]["next_cursor"].is_null(),
        "{none}"
    );
    assert!(none["data"].get("total").is_none(), "{none}");

    // Filtered pages continue with the same filters and refuse others.
    let page = list(json!({"query":"node","limit":1}));
    assert_eq!(ids(&page), ["lint"]);
    let cursor = page["data"]["next_cursor"].clone();
    assert!(cursor.is_string(), "{page}");
    assert_eq!(
        ids(&list(json!({"query":"node","limit":1,"cursor":cursor}))),
        ["node-run"]
    );
    assert_eq!(
        list(json!({"query":"acme","limit":1,"cursor":cursor}))["error"]["code"],
        "invalid_cursor"
    );

    for refused in [
        json!({"scope":"custom","pack_selector":SELECTOR}),
        json!({"scope":"shared"}),
        json!({"section":"shared","query":"node"}),
        json!({"query":""}),
    ] {
        assert_eq!(
            list(refused.clone())["error"]["code"],
            "invalid_input",
            "{refused}"
        );
    }
}
