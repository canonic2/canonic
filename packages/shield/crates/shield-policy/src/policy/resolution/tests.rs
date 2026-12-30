//! Exercises setting resolution, activation, templates, preconditions and overrides
//! through pack preparation and the shared resolver.

use super::super::{Decision, Pack, Request, evaluate};
use super::{Binding, Override, compiled::Plan};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn document(capabilities: &[&str], settings: Value, rules: Value, preconditions: Value) -> String {
    let mut doc = json!({"schema_version":2,"kind":"pack","id":"acme/tools","version":"0.1.0","description":"Acme tools","license":"MIT","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":capabilities});
    doc["rules"] = rules;
    if !settings.is_null() {
        doc["settings"] = settings;
    }
    if !preconditions.is_null() {
        doc["preconditions"] = preconditions;
    }
    doc.to_string()
}

fn argv(executable: &str, arguments: Value) -> Value {
    let mut conditions = json!({"domain":"argv","executable":executable});
    conditions["arguments"] = arguments;
    conditions
}

fn rule(id: &str, executable: Value, arguments: Value, decision: &str) -> Value {
    let mut conditions = json!({"domain":"argv"});
    conditions["executable"] = executable;
    conditions["arguments"] = arguments;
    json!({"id":id,"decision":decision,"conditions":conditions})
}

fn bound(settings: Value) -> Binding {
    Binding {
        settings: serde_json::from_value(settings).unwrap(),
        overrides: BTreeMap::new(),
    }
}

fn request(command: &[&str]) -> Request {
    Request {
        executable: command[0].into(),
        arguments: command[1..].iter().map(|a| (*a).into()).collect(),
        cwd: crate::test_support::absolute("/acme/project").into_owned(),
        project: crate::test_support::absolute("/acme/project").into_owned(),
    }
}

fn decide(pack: &Pack, command: &[&str]) -> Decision {
    evaluate(std::slice::from_ref(pack), None, &request(command))
        .unwrap()
        .decision
}

const NODE_CAPABILITIES: &[&str] = &[
    "structured-rules-v1",
    "argument-rules-v1",
    "settings-v1",
    "preconditions-v1",
    "templates-v1",
];

#[test]
fn retained_resolution_display_matches_prepared_entries_without_matcher_validation() {
    let source = document(
        &["structured-rules-v1", "argument-rules-v1", "settings-v1"],
        json!({"target":{"type":"string","description":"Selected target"}}),
        json!([rule(
            "inspect",
            json!("acme"),
            json!({"kind":"exact","values":[{"setting":"target"}]}),
            "allow"
        )]),
        Value::Null,
    );
    let binding = bound(json!({"target":"status"}));
    let prepared = Pack::from_yaml_bound(&source, &binding, true).unwrap();
    let display = super::super::inspect_resolution(&source, &binding).unwrap();
    assert_eq!(
        display["inspect"]["resolved"],
        serde_json::to_value(&prepared.document.rules[0]).unwrap()
    );
    assert_eq!(display["inspect"]["settings"]["target"], "status");
    let mut invalid_matcher: Value = serde_json::from_str(&source).unwrap();
    invalid_matcher["rules"][0]["conditions"]["arguments"] = json!({"kind":"unknown"});
    assert!(Pack::from_yaml_bound(&invalid_matcher.to_string(), &binding, true).is_err());
    // A display row never confers matcher authority. Schema-only extraction
    // must not silently turn inspection into full source preparation.
    assert!(super::super::inspect_resolution(&invalid_matcher.to_string(), &binding).is_ok());
    invalid_matcher["schema_version"] = json!(1);
    assert!(super::super::inspect_resolution(&invalid_matcher.to_string(), &binding).is_err());
}

#[test]
fn setting_parts_bind_literal_selectors_and_unset_keeps_gates_inactive() {
    let source = document(
        &[
            "structured-rules-v1",
            "argument-rules-v1",
            "settings-v1",
            "setting-parts-v1",
            "preconditions-v1",
        ],
        json!({"target":{"type":"string","description":"Explicit namespace/name"}}),
        json!([rule(
            "inspect",
            json!("acme"),
            json!({"kind":"any"}),
            "allow"
        )]),
        json!([{"id":"name","conditions":argv("acme",json!({"kind":"any"})),
            "requires_any":[{"arguments":{"kind":"exact","values":[{"setting":"target","split":{"separator":"/","index":1}}]}}],
            "on_unmet":{"decision":"deny"}}]),
    );
    let unset = Pack::from_yaml(&source).unwrap();
    assert_eq!(decide(&unset, &["acme", "other"]), Decision::Allow);
    let pack =
        Pack::from_yaml_bound(&source, &bound(json!({"target":"team/name.*"})), true).unwrap();
    assert_eq!(decide(&pack, &["acme", "name.*"]), Decision::Allow);
    assert_eq!(decide(&pack, &["acme", "nameXYZ"]), Decision::Deny);
    assert!(Pack::from_yaml_bound(&source, &bound(json!({"target":"team"})), true).is_err());
    assert!(Pack::from_yaml_bound(&source, &bound(json!({"target":"team/"})), true).is_err());
    let mut missing_cap: Value = serde_json::from_str(&source).unwrap();
    missing_cap["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "setting-parts-v1");
    assert!(Pack::from_yaml(&missing_cap.to_string()).is_err());
    for split in [
        json!({"separator":"","index":0}),
        json!({"separator":"/","index":16}),
        json!({"separator":"/","index":-1}),
        json!({"separator":"/","index":1,"extra":true}),
    ] {
        let mut invalid: Value = serde_json::from_str(&source).unwrap();
        invalid["preconditions"][0]["requires_any"][0]["arguments"]["values"][0]["split"] = split;
        assert!(Pack::from_yaml(&invalid.to_string()).is_err(), "{invalid}");
    }
    let mut invalid: Value = serde_json::from_str(&source).unwrap();
    invalid["settings"]["target"] =
        json!({"type":"list","description":"Names","items":{"type":"string"}});
    assert!(Pack::from_yaml(&invalid.to_string()).is_err());
}

/// The prefix part list of the first precondition's second argument selector.
fn parts(invalid: &mut Value) -> &mut Value {
    &mut invalid["preconditions"][0]["requires_any"][0]["arguments"]["values"][1]["prefix"]
}

#[test]
fn setting_prefixes_join_literal_and_bound_parts_into_one_literal_prefix() {
    let path = json!({"prefix":["repos/",{"setting":"repository"},"/"]});
    let source = document(
        &[
            "structured-rules-v1",
            "argument-rules-v1",
            "settings-v1",
            "setting-prefixes-v1",
            "preconditions-v1",
        ],
        json!({"repository":{"type":"string","description":"Explicit OWNER/REPO"}}),
        json!([rule(
            "inspect",
            json!("acme"),
            json!({"kind":"any"}),
            "allow"
        )]),
        json!([{"id":"repository","conditions":argv("acme",json!({"kind":"prefix","values":["api"]})),
            "requires_any":[{"arguments":{"kind":"prefix","values":["api",path]}}],
            "on_unmet":{"decision":"deny"}}]),
    );
    let unset = Pack::from_yaml(&source).unwrap();
    assert_eq!(
        decide(&unset, &["acme", "api", "repos/other/web/pulls"]),
        Decision::Allow
    );
    let pack =
        Pack::from_yaml_bound(&source, &bound(json!({"repository":"team/web"})), true).unwrap();
    assert_eq!(
        decide(&pack, &["acme", "api", "repos/team/web/pulls/12"]),
        Decision::Allow
    );
    // The literal separator after the bound value keeps sibling names out.
    for target in [
        "repos/team/web-other/pulls",
        "repos/team/web",
        "repos/other/web/pulls",
        "team/web/pulls",
    ] {
        assert_eq!(
            decide(&pack, &["acme", "api", target]),
            Decision::Deny,
            "{target}"
        );
    }
    let refused = |change: &dyn Fn(&mut Value)| {
        let mut invalid: Value = serde_json::from_str(&source).unwrap();
        change(&mut invalid);
        Pack::from_yaml(&invalid.to_string()).is_err()
    };
    assert!(refused(&|invalid| invalid["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "setting-prefixes-v1")));
    assert!(refused(
        &|invalid| *parts(invalid) = json!(["repos/", "team/"])
    ));
    assert!(refused(&|invalid| *parts(invalid) = json!([])));
    assert!(refused(
        &|invalid| *parts(invalid) = json!(["repos/", {"exact":"team"}, {"setting":"repository"}])
    ));
    assert!(refused(
        &|invalid| *parts(invalid) = json!(vec![json!({"setting":"repository"}); 17])
    ));
    assert!(refused(
        &|invalid| invalid["settings"]["repository"] =
            json!({"type":"list","description":"Names","items":{"type":"string"}})
    ));
    // Without settings the list form is not a selector, in packs or custom documents.
    let mut literal: Value = serde_json::from_str(&source).unwrap();
    literal["settings"] = json!({});
    *parts(&mut literal) = json!(["repos/", "team/"]);
    assert!(Pack::from_yaml(&literal.to_string()).is_err());
}

#[test]
fn setting_exact_parts_match_only_the_joined_text() {
    let path = json!({"exact":["repos/",{"setting":"repository"}]});
    let source = document(
        &[
            "structured-rules-v1",
            "argument-rules-v1",
            "settings-v1",
            "setting-exact-parts-v1",
            "preconditions-v1",
        ],
        json!({"repository":{"type":"string","description":"Explicit OWNER/REPO"}}),
        json!([rule(
            "inspect",
            json!("acme"),
            json!({"kind":"any"}),
            "allow"
        )]),
        json!([{"id":"repository","conditions":argv("acme",json!({"kind":"prefix","values":["api"]})),
            "requires_any":[{"arguments":{"kind":"prefix","values":["api",path]}}],
            "on_unmet":{"decision":"deny"}}]),
    );
    let pack =
        Pack::from_yaml_bound(&source, &bound(json!({"repository":"team/web"})), true).unwrap();
    assert_eq!(
        decide(&pack, &["acme", "api", "repos/team/web"]),
        Decision::Allow
    );
    // Unlike a prefix, the joined text admits no sibling name or longer path.
    for target in [
        "repos/team/web-other",
        "repos/team/web/pulls",
        "repos/team/we",
    ] {
        assert_eq!(
            decide(&pack, &["acme", "api", target]),
            Decision::Deny,
            "{target}"
        );
    }
    let mut missing: Value = serde_json::from_str(&source).unwrap();
    missing["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "setting-exact-parts-v1");
    assert!(Pack::from_yaml(&missing.to_string()).is_err());
}

#[test]
fn setting_regex_parts_match_literal_alternatives_at_each_occurrence() {
    let selector = json!({"regex":["(?x)(?:item=",{"setting":"items"},";)+"]});
    let source = document(
        &[
            "structured-rules-v1",
            "argument-rules-v1",
            "settings-v1",
            "setting-regex-parts-v1",
            "regex-v1",
            "preconditions-v1",
        ],
        json!({"items":{"type":"list","items":{"type":"string"},"description":"Allowed items"}}),
        json!([rule(
            "inspect",
            json!("acme"),
            json!({"kind":"any"}),
            "allow"
        )]),
        json!([{"id":"scope","conditions":argv("acme",json!({"kind":"any"})),
            "requires_any":[{"arguments":{"kind":"sequence","prefix":[selector],"rest":{"kind":"none"}}}],
            "on_unmet":{"decision":"ask"}}]),
    );
    let items = bound(json!({"items":["a.b", "x|.*", "two words", ")|.*("]}));
    let pack = Pack::from_yaml_bound(&source, &items, true).unwrap();
    let valid = "item=a.b;item=x|.*;item=two words;item=)|.*(;";
    assert_eq!(decide(&pack, &["acme", valid]), Decision::Allow);
    for arg in ["item=axb;", "item=a.b;item=x;", "item=twowords;", "any"] {
        assert_eq!(decide(&pack, &["acme", arg]), Decision::Ask, "{arg}");
    }
    let mut invalid: Value = serde_json::from_str(&source).unwrap();
    invalid["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "setting-regex-parts-v1");
    assert!(Pack::from_yaml(&invalid.to_string()).is_err());
    let mut invalid: Value = serde_json::from_str(&source).unwrap();
    let path = "/preconditions/0/requires_any/0/arguments/prefix/0/regex";
    for parts in [
        json!(["(" , {"setting":"items"}]),
        json!([".*"]),
        json!([{"setting":"items"}, 1]),
    ] {
        *invalid.pointer_mut(path).unwrap() = parts;
        assert!(Pack::from_yaml(&invalid.to_string()).is_err());
    }
    // Escaping doubles each dot, so the ninth valid item passes 4,096 bytes.
    let dotted = |count: usize| {
        let items: Vec<_> = (0..count)
            .map(|index| format!("{}{index}", ".".repeat(250)))
            .collect();
        Pack::from_yaml_bound(&source, &bound(json!({ "items": items })), true)
    };
    assert!(dotted(8).is_ok());
    assert!(dotted(9).is_err());
}

#[test]
fn typed_field_literals_keep_objects_that_look_like_settings() {
    // A field's `exact` value is a typed JSON literal, alone or under `not`:
    // an array holding `{setting: …}` is matched as written, never joined, and
    // needs no `setting-exact-parts-v1`.
    let literal = json!(["acme", {"setting":"repository"}]);
    let base = ["structured-rules-v1", "argument-rules-v1", "settings-v1"];
    let negated = [&base[..], &["field-negation-v1", "negated-selectors-v1"]].concat();
    for (predicate, capabilities) in [
        (json!({"exact":literal}), &base[..]),
        (json!({"not":{"exact":literal}}), &negated[..]),
    ] {
        let mcp = json!({"id":"literal","decision":"allow","conditions":{"domain":"mcp","server":"acme","tool":"inspect","fields":{"/items":predicate}}});
        let source = document(
            capabilities,
            json!({"repository":{"type":"string","description":"Explicit OWNER/REPO"}}),
            json!([
                rule(
                    "inspect",
                    json!("acme"),
                    json!({"kind":"prefix","values":[{"setting":"repository"}]}),
                    "allow"
                ),
                mcp
            ]),
            Value::Null,
        );
        let pack = Pack::from_yaml_bound(&source, &bound(json!({"repository":"team/web"})), true);
        assert!(pack.is_ok(), "{predicate}: {:?}", pack.err());
    }
}

#[test]
fn list_projections_repeat_requires_any_branches_per_item_and_keep_components_paired() {
    let owner = json!({"setting":"repositories","split":{"separator":"/","index":0}});
    let name = json!({"setting":"repositories","split":{"separator":"/","index":1}});
    let path = json!({"prefix":["repos/",{"setting":"repositories"},"/"]});
    let source = document(
        &[
            "structured-rules-v1",
            "argument-rules-v1",
            "settings-v1",
            "setting-parts-v1",
            "setting-prefixes-v1",
            "setting-list-branches-v1",
            "preconditions-v1",
            "templates-v1",
        ],
        json!({"repositories":{"type":"list","description":"Explicit OWNER/REPO values",
            "items":{"type":"string"},"max_items":8}}),
        json!([rule(
            "inspect",
            json!("acme"),
            json!({"kind":"any"}),
            "allow"
        )]),
        json!([
            {"id":"pair","conditions":argv("acme",json!({"kind":"prefix","values":["repo"]})),
                "requires_any":[{"arguments":{"kind":"exact","values":["repo",owner,name]}}],
                "on_unmet":{"decision":"deny","message":"Use one of {{repositories}}."}},
            {"id":"path","conditions":argv("acme",json!({"kind":"prefix","values":["api"]})),
                "requires_any":[{"arguments":{"kind":"prefix","values":["api",path]}}],
                "on_unmet":{"decision":"deny"}}
        ]),
    );
    let unset = Pack::from_yaml(&source).unwrap();
    assert_eq!(
        decide(&unset, &["acme", "repo", "other", "web"]),
        Decision::Allow
    );
    let pack = Pack::from_yaml_bound(
        &source,
        &bound(json!({"repositories":["team/web","acme/api"]})),
        true,
    )
    .unwrap();
    for allowed in [
        &["acme", "repo", "team", "web"][..],
        &["acme", "repo", "acme", "api"],
        &["acme", "api", "repos/team/web/pulls"],
        &["acme", "api", "repos/acme/api/issues/3"],
    ] {
        assert_eq!(decide(&pack, allowed), Decision::Allow, "{allowed:?}");
    }
    // Components of different items never combine into an unlisted repository.
    for denied in [
        &["acme", "repo", "team", "api"][..],
        &["acme", "repo", "acme", "web"],
        &["acme", "api", "repos/team/api/pulls"],
        &["acme", "api", "repos/acme/web-other/pulls"],
    ] {
        assert_eq!(decide(&pack, denied), Decision::Deny, "{denied:?}");
    }
    let pair = &pack.document.preconditions[0];
    assert_eq!(pair.requires_any.len(), 2);
    assert_eq!(
        pair.on_unmet.message.as_deref(),
        Some("Use one of team/web, acme/api.")
    );
    assert!(
        Pack::from_yaml_bound(&source, &bound(json!({"repositories":["team"]})), true).is_err()
    );
    // A binding written before the setting became a list keeps its meaning.
    let single =
        Pack::from_yaml_bound(&source, &bound(json!({"repositories":"team/web"})), true).unwrap();
    assert_eq!(
        decide(&single, &["acme", "repo", "team", "web"]),
        Decision::Allow
    );
    assert_eq!(
        decide(&single, &["acme", "repo", "acme", "api"]),
        Decision::Deny
    );
    assert!(Pack::from_yaml_bound(&source, &bound(json!({"repositories":"team"})), true).is_err());
    let refused = |change: &dyn Fn(&mut Value)| {
        let mut invalid: Value = serde_json::from_str(&source).unwrap();
        change(&mut invalid);
        Pack::from_yaml(&invalid.to_string()).is_err()
    };
    assert!(refused(&|invalid| invalid["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "setting-list-branches-v1")));
    // Copies at max_items must fit the alternatives limit: 9 + 9 would not.
    assert!(refused(&|invalid| {
        let branch = invalid["preconditions"][0]["requires_any"][0].clone();
        invalid["preconditions"][0]["requires_any"] = json!([branch.clone(), branch]);
        invalid["preconditions"][0]["requires_any"][1]["arguments"]["values"][0] = json!("other");
        invalid["settings"]["repositories"]["max_items"] = json!(9);
    }));
    assert!(refused(
        &|invalid| invalid["settings"]["repositories"]["max_items"] = json!(17)
    ));
    // A rule condition has no alternatives to repeat, so a list projection refuses.
    assert!(refused(
        &|invalid| invalid["rules"][0]["conditions"]["arguments"] = json!({"kind":"exact","values":[{"setting":"repositories","split":{"separator":"/","index":0}}]})
    ));
}

#[test]
fn ignore_case_applies_to_bound_values_projections_and_joined_text() {
    let ignoring = |selector: Value| json!({ "ignore_case": selector });
    let part = |index: usize| {
        ignoring(json!({"setting":"repositories","split":{"separator":"/","index":index}}))
    };
    let path = ignoring(json!({"prefix":["repos/",{"setting":"repositories"},"/"]}));
    let whole = ignoring(json!({"exact":["repos/",{"setting":"repositories"}]}));
    let option = json!({"kind":"options","prefix":["list"],"flags":[],
        "values":[{"name":"--repo","match":ignoring(json!({"setting":"repositories"}))}],
        "operands":false});
    let source = document(
        &[
            "structured-rules-v1",
            "argument-rules-v1",
            "settings-v1",
            "setting-parts-v1",
            "setting-prefixes-v1",
            "setting-exact-parts-v1",
            "setting-list-branches-v1",
            "preconditions-v1",
            "ignore-case-selectors-v1",
        ],
        json!({"repositories":{"type":"list","description":"Explicit OWNER/REPO values",
            "items":{"type":"string"},"max_items":4}}),
        json!([rule(
            "inspect",
            json!("acme"),
            json!({"kind":"any"}),
            "allow"
        )]),
        json!([
            {"id":"option","conditions":argv("acme",json!({"kind":"prefix","values":["list"]})),
                "requires_any":[{"arguments":option}],
                "on_unmet":{"decision":"deny"}},
            {"id":"pair","conditions":argv("acme",json!({"kind":"prefix","values":["repo"]})),
                "requires_any":[{"arguments":{"kind":"sequence","prefix":["repo",part(0),part(1)],"rest":{"kind":"none"}}}],
                "on_unmet":{"decision":"deny"}},
            {"id":"path","conditions":argv("acme",json!({"kind":"prefix","values":["api"]})),
                "requires_any":[{"arguments":{"kind":"prefix","values":["api",path]}},
                    {"arguments":{"kind":"sequence","prefix":["api",whole],"rest":{"kind":"none"}}}],
                "on_unmet":{"decision":"deny"}}
        ]),
    );
    let unset = Pack::from_yaml(&source).unwrap();
    assert_eq!(
        decide(&unset, &["acme", "list", "--repo", "other/web"]),
        Decision::Allow
    );
    let pack = Pack::from_yaml_bound(
        &source,
        &bound(json!({"repositories":["Team/web","acme/API"]})),
        true,
    )
    .unwrap();
    for allowed in [
        &["acme", "list", "--repo", "team/Web"][..],
        &["acme", "repo", "TEAM", "Web"],
        &["acme", "api", "repos/team/WEB/pulls"],
        &["acme", "api", "repos/Acme/api"],
    ] {
        assert_eq!(decide(&pack, allowed), Decision::Allow, "{allowed:?}");
    }
    for denied in [
        &["acme", "list", "--repo", "team/other"][..],
        &["acme", "repo", "team", "api"],
        &["acme", "api", "repos/team/web-other/pulls"],
        &["acme", "api", "repos/acme/api-other"],
    ] {
        assert_eq!(decide(&pack, denied), Decision::Deny, "{denied:?}");
    }
    // The refusal still lists the bound values as the project wrote them.
    let evaluation = evaluate(
        &[pack],
        None,
        &request(&["acme", "list", "--repo", "team/other"]),
    )
    .unwrap();
    let message = crate::agent_message::detail(&serde_json::to_value(evaluation).unwrap()).unwrap();
    assert!(
        message.contains("--repo must be one of Team/web, acme/API."),
        "{message}"
    );
}

#[test]
fn a_setting_match_declares_the_ignore_case_capability_it_uses() {
    let ignoring = json!({"ignore_case":{"prefix":"acme-"}});
    for setting in [
        json!({"type":"string","description":"Profile","match":ignoring}),
        json!({"type":"list","description":"Profiles","items":{"type":"string","match":ignoring}}),
        json!({"type":"string","description":"Profile",
            "match":{"not":{"ignore_case":"acme-prod"}}}),
    ] {
        let mut capabilities = vec!["structured-rules-v1", "argument-rules-v1", "settings-v1"];
        if setting["match"].get("not").is_some() {
            capabilities.push("negated-selectors-v1");
        }
        let source = |capabilities: &[&str]| {
            document(
                capabilities,
                json!({"profile":setting}),
                json!([rule("acme", json!("acme"), json!({"kind":"any"}), "allow")]),
                Value::Null,
            )
        };
        assert!(
            Pack::from_yaml(&source(&capabilities)).is_err(),
            "{setting}"
        );
        capabilities.push("ignore-case-selectors-v1");
        let bind = |value: &str| {
            Pack::from_yaml_bound(
                &source(&capabilities),
                &bound(json!({"profile":value})),
                true,
            )
            .is_ok()
        };
        assert!(bind("ACME-dev"), "{setting}");
        assert!(!bind("ACME-prod") || setting["match"].get("not").is_none());
    }
}

#[test]
fn list_equals_tests_compare_whole_lists_however_the_binding_writes_one_item() {
    let source = |expected: Value| {
        let mut deny = rule(
            "acme-push",
            json!("acme"),
            json!({"kind":"prefix","values":["push"]}),
            "deny",
        );
        deny["when"] = json!([{"setting":"repositories","equals":expected}]);
        document(
            &["structured-rules-v1", "argument-rules-v1", "settings-v1"],
            json!({"repositories":{"type":"list","description":"Explicit OWNER/REPO values",
                "items":{"type":"string"},"max_items":8}}),
            json!([
                rule("acme", json!("acme"), json!({"kind":"any"}), "allow"),
                deny
            ]),
            json!([]),
        )
    };
    // A lone item never equals a list, so it would silently disable the deny.
    assert!(Pack::from_yaml(&source(json!("team/web"))).is_err());
    let guarded = source(json!(["team/web"]));
    for binding in [json!("team/web"), json!(["team/web"])] {
        let pack =
            Pack::from_yaml_bound(&guarded, &bound(json!({"repositories":binding})), true).unwrap();
        assert_eq!(
            decide(&pack, &["acme", "push"]),
            Decision::Deny,
            "{binding}"
        );
    }
    let other = Pack::from_yaml_bound(&guarded, &bound(json!({"repositories":["acme/api"]})), true)
        .unwrap();
    assert_eq!(decide(&other, &["acme", "push"]), Decision::Allow);
}

fn node_pack() -> String {
    document(
        NODE_CAPABILITIES,
        json!({"package_manager":{"type":"choice","description":"Package manager agents use","values":["npm","pnpm","yarn"],"suggest":[{"file":"pnpm-lock.yaml","value":"pnpm"}]}}),
        json!([
            rule("install", json!({"one_of":["npm","pnpm","yarn"]}), json!({"kind":"exact","values":["install"]}), "allow"),
            rule("npx", json!("npx"), json!({"kind":"any"}), "allow"),
            {"id":"npx-with-pnpm","when":[{"setting":"package_manager","equals":"pnpm"}],"decision":"deny","reason":"Use {{package_manager}} dlx.","conditions":argv("npx", json!({"kind":"any"}))}
        ]),
        json!([{"id":"package-manager","conditions":argv("npm", json!({"kind":"any"})),"requires_any":[{"executable":{"setting":"package_manager"}}],"on_unmet":{"decision":"deny","message":"This project uses {{package_manager}}.","alternatives":["Run the same command with {{package_manager}}."]}}]),
    )
    .replace(
        r#""executable":"npm","arguments":{"kind":"any"}"#,
        r#""executable":{"one_of":["npm","pnpm","yarn"]},"arguments":{"kind":"any"}"#,
    )
}

#[test]
fn reused_matchers_do_not_reuse_setting_bindings_or_overrides() {
    let source = document(
        &[
            "structured-rules-v1",
            "argument-rules-v1",
            "settings-v1",
            "glob-v1",
        ],
        json!({"tool":{"type":"string","description":"Tool name"}}),
        json!([
            rule(
                "inspect",
                json!({"setting":"tool"}),
                json!({"kind":"prefix","values":["inspect"]}),
                "allow"
            ),
            rule(
                "family",
                json!({"glob":"acme-*"}),
                json!({"kind":"any"}),
                "ask"
            )
        ]),
        Value::Null,
    );
    let first = Pack::from_yaml_bound(&source, &bound(json!({"tool":"acme-old"})), false).unwrap();
    let mut binding = bound(json!({"tool":"acme-new"}));
    binding
        .overrides
        .insert("inspect".into(), Override::Decision(Decision::Deny));
    let reused = Pack::from_yaml_reusing(&source, &binding, false, Some(&first)).unwrap();
    let fresh = Pack::from_yaml_bound(&source, &binding, false).unwrap();
    for command in [
        ["acme-old", "inspect"],
        ["acme-new", "inspect"],
        ["acme-other", "inspect"],
    ] {
        assert_eq!(
            json!(evaluate(std::slice::from_ref(&reused), None, &request(&command)).unwrap()),
            json!(evaluate(std::slice::from_ref(&fresh), None, &request(&command)).unwrap()),
        );
    }
    assert_eq!(decide(&first, &["acme-old", "inspect"]), Decision::Allow);
    assert_eq!(decide(&reused, &["acme-old", "inspect"]), Decision::Ask);
    assert_eq!(decide(&reused, &["acme-new", "inspect"]), Decision::Deny);
    assert!(
        Pack::from_yaml_reusing(
            &source,
            &bound(json!({"unknown":"acme"})),
            false,
            Some(&first)
        )
        .is_err()
    );
}

#[test]
fn unset_settings_leave_their_entries_inactive_and_packs_unchanged() {
    let pack = Pack::from_yaml(&node_pack()).unwrap();
    for command in [["npm", "install"], ["pnpm", "install"], ["yarn", "install"]] {
        assert_eq!(decide(&pack, &command), Decision::Allow);
    }
    assert_eq!(decide(&pack, &["npx", "acme"]), Decision::Allow);
    let states: Vec<_> = pack
        .resolution()
        .iter()
        .map(|e| (e.id.as_str(), e.state, e.reason.clone()))
        .collect();
    assert!(states.contains(&(
        "package-manager",
        "inactive",
        Some("package_manager unset".into())
    )));
    assert!(states.contains(&(
        "npx-with-pnpm",
        "inactive",
        Some("when test on package_manager does not hold".into())
    )));
}

#[test]
fn bound_choice_gates_other_managers_and_activates_conditional_rules() {
    let source = node_pack();
    let pack =
        Pack::from_yaml_bound(&source, &bound(json!({"package_manager":"pnpm"})), true).unwrap();
    assert_eq!(decide(&pack, &["pnpm", "install"]), Decision::Allow);
    assert_eq!(decide(&pack, &["pnpm", "publish"]), Decision::Ask);
    assert_eq!(decide(&pack, &["npx", "acme"]), Decision::Deny);
    let denied = evaluate(
        std::slice::from_ref(&pack),
        None,
        &request(&["npm", "install"]),
    )
    .unwrap();
    assert_eq!(denied.decision, Decision::Deny);
    let reported = serde_json::to_value(&denied).unwrap();
    assert_eq!(
        reported["guidance"][0]["message"],
        "This project uses pnpm."
    );
    assert_eq!(
        reported["guidance"][0]["alternatives"][0],
        "Run the same command with pnpm."
    );
    let decided: Vec<_> = reported["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["rule_id"].clone(), m["precondition"].clone()))
        .collect();
    assert_eq!(decided, vec![(json!("package-manager"), json!(true))]);
    let npm =
        Pack::from_yaml_bound(&source, &bound(json!({"package_manager":"npm"})), true).unwrap();
    assert_eq!(decide(&npm, &["npm", "install"]), Decision::Allow);
    assert_eq!(decide(&npm, &["npx", "acme"]), Decision::Allow);
    assert_ne!(pack.digest, npm.digest);
}

#[test]
fn failed_preconditions_outrank_specific_allowances_and_never_allow() {
    let source = document(
        &["structured-rules-v1", "argument-rules-v1", "settings-v1", "preconditions-v1"],
        json!({"profile":{"type":"string","description":"AWS profile agents use","layer":"local","match":{"regex":"[a-z-]+"}}}),
        json!([
            rule("list", json!("aws"), json!({"kind":"exact","values":["s3","ls"]}), "allow"),
            rule("list-profiled", json!("aws"), json!({"kind":"options","prefix":["s3","ls"],"flags":[],"values":["--profile"],"operands":false}), "allow"),
            rule("remove", json!("aws"), json!({"kind":"prefix","values":["s3","rm"]}), "ask")
        ]),
        json!([{"id":"aws-profile","conditions":argv("aws", json!({"kind":"any"})),"requires_any":[{"arguments":{"kind":"options","prefix":[],"flags":[],"values":[{"name":"--profile","match":{"setting":"profile"}}],"operands":true,"require_all":["--profile"]}}],"on_unmet":{"decision":"deny","message":"Use the {{profile}} AWS profile."}}]),
    )
    .replace(r#""capabilities":["structured-rules-v1""#, r#""capabilities":["regex-v1","structured-rules-v1""#);
    let open = Pack::from_yaml(&source).unwrap();
    assert_eq!(decide(&open, &["aws", "s3", "ls"]), Decision::Allow);
    let pack =
        Pack::from_yaml_bound(&source, &bound(json!({"profile":"acme-read-only"})), true).unwrap();
    assert_eq!(decide(&pack, &["aws", "s3", "ls"]), Decision::Deny);
    assert_eq!(
        decide(&pack, &["aws", "s3", "ls", "--profile", "acme-read-only"]),
        Decision::Allow
    );
    assert_eq!(
        decide(
            &pack,
            &["aws", "s3", "rm", "x", "--profile", "acme-read-only"]
        ),
        Decision::Ask
    );
    assert_eq!(
        decide(&pack, &["aws", "s3", "ls", "--profile", "acme-admin"]),
        Decision::Deny
    );
    for invalid in [json!({"profile":"Admin"}), json!({"profile":"token=acme"})] {
        assert!(Pack::from_yaml_bound(&source, &bound(invalid), true).is_err());
    }
}

/// The option scan an argparse-style CLI needs: global options anywhere,
/// abbreviated, between service options the pack does not declare.
fn global_scan(profile: &Value, extra: &Value) -> Value {
    let mut scan = json!({"kind":"options","prefix":[],"flags":["--debug"],
        "values":[{"name":"--profile","match":profile},"--region"],
        "operands":true,"unknown_options":"skip","long_abbreviations":true,
        "require_all":["--profile"]});
    for (key, value) in extra.as_object().into_iter().flatten() {
        scan[key] = value.clone();
    }
    scan
}

fn profile_gate_source() -> String {
    let gate = |id: &str, var: &str, profile: Value, message: &str| {
        json!({"id":id,"when":[{"setting":var,"set":true}],
            "conditions":argv("aws", json!({"kind":"any"})),
            "requires_any":[{"arguments":global_scan(&profile, &json!({}))}],
            "on_unmet":{"decision":"deny","message":message}})
    };
    document(
        &[
            "structured-rules-v1",
            "argument-rules-v1",
            "settings-v1",
            "preconditions-v1",
            "unknown-options-v1",
            "option-abbreviations-v1",
            "negated-selectors-v1",
            "templates-v1",
        ],
        json!({
            "profile":{"type":"string","description":"AWS profile agents must use"},
            "blocked_profiles":{"type":"list","description":"AWS profiles agents must not use","items":{"type":"string"}}
        }),
        json!([rule(
            "describe",
            json!("aws"),
            json!({"kind":"any"}),
            "allow"
        )]),
        json!([
            gate(
                "required-profile",
                "profile",
                json!({"setting":"profile"}),
                "Use --profile {{profile}}."
            ),
            gate(
                "blocked-profiles",
                "blocked_profiles",
                json!({"not":{"setting":"blocked_profiles"}}),
                "Blocked AWS profiles: {{blocked_profiles}}."
            )
        ]),
    )
}

#[test]
fn profile_gates_scan_global_options_and_block_listed_values() {
    let source = profile_gate_source();
    let ec2 = [
        "aws",
        "ec2",
        "describe-instances",
        "--filters",
        "Name=x,Values=y",
    ];
    let with = |extra: &[&'static str]| [&ec2[..], extra].concat();
    let open = Pack::from_yaml(&source).unwrap();
    assert_eq!(decide(&open, &ec2), Decision::Allow);

    let required =
        Pack::from_yaml_bound(&source, &bound(json!({"profile":"acme-ro"})), true).unwrap();
    for (extra, expected) in [
        (&[][..], Decision::Deny),
        (&["--profile", "acme-ro"], Decision::Allow),
        (&["--prof=acme-ro"], Decision::Allow),
        (&["--profile", "acme-admin"], Decision::Deny),
        (
            &["--profile", "acme-ro", "--p", "acme-admin"],
            Decision::Deny,
        ),
    ] {
        assert_eq!(decide(&required, &with(extra)), expected, "{extra:?}");
    }

    let blocked = Pack::from_yaml_bound(
        &source,
        &bound(json!({"blocked_profiles":["acme-prod","acme-admin"]})),
        true,
    )
    .unwrap();
    for (extra, expected) in [
        (&[][..], Decision::Deny),
        (&["--profile", "acme-dev"], Decision::Allow),
        (&["--pro", "acme-prod"], Decision::Deny),
        (
            &["--profile", "acme-dev", "--profile=acme-admin"],
            Decision::Deny,
        ),
    ] {
        assert_eq!(decide(&blocked, &with(extra)), expected, "{extra:?}");
    }
    let refused = serde_json::to_value(
        evaluate(
            std::slice::from_ref(&blocked),
            None,
            &request(&with(&["--profile", "acme-prod"])),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        refused["guidance"][0]["message"],
        "Blocked AWS profiles: acme-prod, acme-admin."
    );
    // The same gate, compiled, decides identically.
    let plan = Plan::compile(vec![blocked], None, json!({})).unwrap();
    let plan = Plan::load(plan.bytes().to_vec()).unwrap();
    for (extra, expected) in [
        (&["--profile", "acme-dev"][..], Decision::Allow),
        (&["--profile", "acme-prod"], Decision::Deny),
    ] {
        assert_eq!(
            plan.evaluate(&request(&with(extra)), &|| Ok(()), true, true)
                .unwrap()
                .decision,
            expected
        );
    }
}

#[test]
fn compiled_plans_carry_preconditions_and_resolved_rules() {
    let pack = Pack::from_yaml_bound(
        &node_pack(),
        &bound(json!({"package_manager":"yarn"})),
        true,
    )
    .unwrap();
    let plan = Plan::compile(vec![pack], None, json!({})).unwrap();
    let plan = Plan::load(plan.bytes().to_vec()).unwrap();
    for (command, expected) in [
        (&["npm", "install"][..], Decision::Deny),
        (&["yarn", "install"], Decision::Allow),
        (&["npx", "acme"], Decision::Allow),
    ] {
        assert_eq!(
            plan.evaluate(&request(command), &|| Ok(()), true, true)
                .unwrap()
                .decision,
            expected,
            "{command:?}"
        );
    }
}

#[test]
fn lists_paths_and_tests_resolve_by_type() {
    let source = document(
        &[
            "structured-rules-v1",
            "argument-rules-v1",
            "location-v1",
            "settings-v1",
        ],
        json!({
            "tools":{"type":"list","description":"Build tools","items":{"type":"string","max_length":32},"max_items":4},
            "scratch":{"type":"path","description":"Scratch folder","default":"tmp/scratch"},
            "strict":{"type":"boolean","description":"Ask for every tool","default":false}
        }),
        json!([
            rule("tools", json!({"setting":"tools"}), json!({"kind":"any"}), "allow"),
            {"id":"strict-tools","when":[{"setting":"strict","equals":true},{"setting":"tools","contains":"make"}],"decision":"ask","conditions":argv("make", json!({"kind":"prefix","values":["install"]}))},
            {"id":"clean","decision":"deny","conditions":{"domain":"argv","executable":"rm","arguments":{"kind":"any"},"cwd":{"within":{"setting":"scratch"}}}}
        ]),
        Value::Null,
    );
    let unset = Pack::from_yaml(&source).unwrap();
    assert_eq!(decide(&unset, &["make"]), Decision::Ask);
    let tools =
        Pack::from_yaml_bound(&source, &bound(json!({"tools":["make","cargo"]})), true).unwrap();
    assert_eq!(decide(&tools, &["make"]), Decision::Allow);
    assert_eq!(decide(&tools, &["cargo", "build"]), Decision::Allow);
    assert_eq!(decide(&tools, &["make", "install"]), Decision::Allow);
    let strict = Pack::from_yaml_bound(
        &source,
        &bound(json!({"tools":["make"],"strict":true})),
        true,
    )
    .unwrap();
    assert_eq!(decide(&strict, &["make", "install"]), Decision::Ask);
    let entry = strict
        .resolution()
        .iter()
        .find(|e| e.id == "clean")
        .unwrap();
    assert_eq!(entry.settings["scratch"], json!("tmp/scratch"));
    // One list item written alone binds as a one-item list.
    let single = Pack::from_yaml_bound(&source, &bound(json!({"tools":"make"})), true).unwrap();
    let listed = Pack::from_yaml_bound(&source, &bound(json!({"tools":["make"]})), true).unwrap();
    for (command, decision) in [
        (&["make"][..], Decision::Allow),
        (&["cargo", "build"], Decision::Ask),
    ] {
        assert_eq!(decide(&single, command), decision, "{command:?}");
        assert_eq!(decide(&listed, command), decision, "{command:?}");
    }
    for invalid in [
        json!({"tools":[]}),
        json!({"tools":["make","make"]}),
        json!({"tools":["a","b","c","d","e"]}),
        json!({"scratch":"../outside"}),
        json!({"scratch":"/absolute"}),
        json!({"strict":"yes"}),
        json!({"unknown":"value"}),
    ] {
        assert!(
            Pack::from_yaml_bound(&source, &bound(invalid.clone()), true).is_err(),
            "{invalid}"
        );
    }
    // An oversized path refuses as a named binding, without the value.
    let long = format!("tmp/{}", "a".repeat(4096));
    match Pack::from_yaml_bound(&source, &bound(json!({"scratch":long})), true) {
        Err(error @ super::Error::Binding { .. }) => {
            let super::Error::Binding {
                setting, reason, ..
            } = &error
            else {
                unreachable!()
            };
            assert_eq!(
                (setting.as_str(), *reason),
                ("scratch", "setting value is too long")
            );
            assert!(!error.to_string().contains("aaaa"));
        }
        Err(other) => panic!("unexpected refusal: {other}"),
        Ok(_) => panic!("oversized path accepted"),
    }
}

#[test]
fn environment_variable_names_are_not_setting_references() {
    let environment = |id: &str, fields: Value| {
        let mut conditions = argv("acme", json!({"kind":"exact","values":[id]}));
        conditions["environment"] = json!({"fields":fields});
        json!({"id":id,"decision":"deny","conditions":conditions})
    };
    let source = document(
        &["structured-rules-v1", "argument-rules-v1", "settings-v1"],
        json!({"zone":{"type":"string","description":"Zone"}}),
        json!([
            environment("literal", json!({"setting":"zone"})),
            environment("selected", json!({"ZONE":{"setting":"zone"}})),
        ]),
        Value::Null,
    );
    let states = |pack: &Pack| -> Vec<(String, &'static str)> {
        pack.resolution()
            .iter()
            .map(|e| (e.id.clone(), e.state))
            .collect()
    };
    // Only entries that reference settings are listed: `literal` names none.
    let unset = Pack::from_yaml(&source).unwrap();
    assert_eq!(states(&unset), [("selected".to_owned(), "inactive")]);
    let bound = Pack::from_yaml_bound(&source, &bound(json!({"zone":"eu"})), true).unwrap();
    assert_eq!(states(&bound), [("selected".to_owned(), "active")]);
}

#[test]
fn declarations_references_and_capabilities_are_validated() {
    let caps = &["structured-rules-v1", "argument-rules-v1", "settings-v1"];
    let tool = json!({"tool":{"type":"string","description":"Tool"}});
    let uses = json!([rule(
        "tool",
        json!({"setting":"tool"}),
        json!({"kind":"any"}),
        "allow"
    )]);
    assert!(Pack::from_yaml(&document(caps, tool.clone(), uses.clone(), Value::Null)).is_ok());
    for (capabilities, variables, rules) in [
        (
            &["structured-rules-v1", "argument-rules-v1"][..],
            tool.clone(),
            uses.clone(),
        ),
        (caps, json!({}), uses.clone()),
        (
            caps,
            json!({"tool":{"type":"boolean","description":"Tool"}}),
            uses.clone(),
        ),
        (
            caps,
            json!({"Tool":{"type":"string","description":"Tool"}}),
            json!([]),
        ),
        (
            caps,
            json!({"tool":{"type":"string","description":""}}),
            json!([]),
        ),
        (
            caps,
            json!({"tool":{"type":"choice","description":"Tool"}}),
            json!([]),
        ),
        (
            caps,
            json!({"tool":{"type":"choice","description":"Tool","values":["a"],"default":"b"}}),
            json!([]),
        ),
        (
            caps,
            json!({"tool":{"type":"string","description":"Tool","items":{"type":"string"}}}),
            json!([]),
        ),
        (
            caps,
            json!({"tool":{"type":"list","description":"Tool","items":{"type":"boolean"}}}),
            json!([]),
        ),
        (
            caps,
            tool.clone(),
            json!([rule(
                "tool",
                json!({"exact":{"setting":"tool"}}),
                json!({"kind":"any"}),
                "allow"
            )]),
        ),
        (
            caps,
            json!({"tool":{"type":"list","description":"Tool","items":{"type":"string"}}}),
            json!([rule(
                "tool",
                json!("acme"),
                json!({"kind":"exact","values":[{"setting":"tool"}]}),
                "allow"
            )]),
        ),
        (
            caps,
            tool.clone(),
            json!([{"id":"t","when":[{"setting":"tool","contains":"x"}],"decision":"ask","conditions":argv("acme", json!({"kind":"any"}))}]),
        ),
        (
            caps,
            tool.clone(),
            json!([{"id":"t","when":[{"setting":"tool","set":true,"equals":"x"}],"decision":"ask","conditions":argv("acme", json!({"kind":"any"}))}]),
        ),
    ] {
        assert!(
            Pack::from_yaml(&document(
                capabilities,
                variables.clone(),
                rules.clone(),
                Value::Null
            ))
            .is_err(),
            "{variables} {rules}"
        );
    }
    let required = json!({"tool":{"type":"string","description":"Tool","required":true}});
    let source = document(caps, required, uses, Value::Null);
    assert!(Pack::from_yaml(&source).is_ok());
    assert!(Pack::from_yaml_bound(&source, &Binding::default(), true).is_err());
    assert!(Pack::from_yaml_bound(&source, &bound(json!({"tool":"make"})), true).is_ok());
}

#[test]
fn binding_refusals_name_the_setting_and_reason_but_not_the_value() {
    let source = node_pack();
    let refusal =
        |binding: &Binding, required: bool| match Pack::from_yaml_bound(&source, binding, required)
        {
            Err(super::Error::Binding {
                selection,
                setting,
                reason,
            }) => (selection, setting, reason),
            Err(other) => panic!("unexpected refusal: {other}"),
            Ok(_) => panic!("binding accepted"),
        };
    let (selection, setting, reason) =
        refusal(&bound(json!({"package_manager":"acme-bun"})), false);
    assert_eq!(
        (selection.as_str(), setting.as_str()),
        ("", "package_manager")
    );
    assert_ne!(reason, "");
    let (_, setting, reason) = refusal(&bound(json!({"runtime":"node"})), false);
    assert_eq!(setting, "runtime");
    assert_eq!(reason, "binding names an undeclared setting");
    let required = document(
        &["structured-rules-v1", "argument-rules-v1", "settings-v1"],
        json!({"tool":{"type":"string","description":"Tool","required":true}}),
        json!([rule(
            "tool",
            json!({"setting":"tool"}),
            json!({"kind":"any"}),
            "allow"
        )]),
        Value::Null,
    );
    match Pack::from_yaml_bound(&required, &Binding::default(), true) {
        Err(super::Error::Binding {
            setting, reason, ..
        }) => {
            assert_eq!(setting, "tool");
            assert_eq!(reason, "a required pack setting is unset");
        }
        _ => panic!("unset required setting accepted"),
    }
    let message = super::Error::binding("package_manager", "a required pack setting is unset")
        .in_selection("acme/tools")
        .to_string();
    assert!(
        message.contains("pack acme/tools setting package_manager"),
        "{message}"
    );
    assert!(
        !refusal(&bound(json!({"package_manager":"acme-bun"})), false)
            .2
            .contains("acme-bun")
    );
    let long = "x".repeat(200);
    let bounded = super::Error::binding(&long, "reason").in_selection(&long);
    let super::Error::Binding {
        selection, setting, ..
    } = bounded
    else {
        unreachable!()
    };
    assert!(selection.chars().count() <= 64 && setting.chars().count() <= 64);
}

#[test]
fn templates_render_bounded_text_only_with_their_capability() {
    let caps = &[
        "structured-rules-v1",
        "argument-rules-v1",
        "settings-v1",
        "templates-v1",
    ];
    let variables =
        json!({"name":{"type":"string","description":"Name","max_length":1024,"default":"acme"}});
    let guided = |message: &str| json!([{"id":"guided","decision":"deny","guidance":{"message":message},"conditions":argv("acme", json!({"kind":"any"}))}]);
    let message = |pack: &Pack| {
        let evaluation = evaluate(std::slice::from_ref(pack), None, &request(&["acme"])).unwrap();
        serde_json::to_value(evaluation).unwrap()["guidance"][0]["message"].clone()
    };
    let pack = Pack::from_yaml(&document(
        caps,
        variables.clone(),
        guided("Use {{name}} {here}."),
        Value::Null,
    ))
    .unwrap();
    assert_eq!(message(&pack), "Use acme {here}.");
    let literal = Pack::from_yaml(&document(
        &["structured-rules-v1", "argument-rules-v1", "settings-v1"],
        variables.clone(),
        guided("Use {{name}}."),
        Value::Null,
    ))
    .unwrap();
    assert_eq!(message(&literal), "Use {{name}}.");
    for text in [
        "Use {{Name}}.",
        "Use {{name}.",
        "Use }} here.",
        "Use {{other}}.",
        "No placeholders.",
    ] {
        assert!(
            Pack::from_yaml(&document(
                caps,
                variables.clone(),
                guided(text),
                Value::Null
            ))
            .is_err(),
            "{text}"
        );
    }
    let long = "x".repeat(600);
    let source = document(caps, variables, guided("Use {{name}}."), Value::Null);
    assert!(Pack::from_yaml_bound(&source, &bound(json!({"name":long})), true).is_err());
}

#[test]
fn overrides_change_or_remove_entries_without_new_conditions() {
    let source = node_pack();
    let overrides = |entries: Value| Binding {
        settings: serde_json::from_value(json!({"package_manager":"pnpm"})).unwrap(),
        overrides: serde_json::from_value(entries).unwrap(),
    };
    let off =
        Pack::from_yaml_bound(&source, &overrides(json!({"package-manager":"off"})), true).unwrap();
    assert_eq!(decide(&off, &["npm", "install"]), Decision::Allow);
    assert_eq!(
        off.resolution()
            .iter()
            .find(|e| e.id == "package-manager")
            .unwrap()
            .overridden,
        Some(Override::Off)
    );
    let ask = Pack::from_yaml_bound(
        &source,
        &overrides(json!({"package-manager":{"on_unmet":"ask"},"install":"deny"})),
        true,
    )
    .unwrap();
    assert_eq!(decide(&ask, &["npm", "install"]), Decision::Ask);
    assert_eq!(decide(&ask, &["pnpm", "install"]), Decision::Deny);
    for invalid in [
        json!({"missing":"off"}),
        json!({"install":"maybe"}),
        json!({"install":{}}),
        json!({"install":{"on_unmet":"ask"}}),
        json!({"package-manager":"allow"}),
        json!({"package-manager":{"on_unmet":"allow"}}),
    ] {
        let binding =
            serde_json::from_value::<BTreeMap<String, Override>>(invalid.clone()).map(|entries| {
                Binding {
                    settings: BTreeMap::new(),
                    overrides: entries,
                }
            });
        assert!(
            binding.map_or(true, |b| Pack::from_yaml_bound(&source, &b, true).is_err()),
            "{invalid}"
        );
    }
}

#[test]
fn static_packs_keep_their_artifact_digest_and_resolve_to_themselves() {
    let source = document(
        &["structured-rules-v1", "argument-rules-v1"],
        Value::Null,
        json!([rule("make", json!("make"), json!({"kind":"any"}), "allow")]),
        Value::Null,
    );
    let pack = Pack::from_yaml(&source).unwrap();
    assert_eq!(pack.digest, super::super::fingerprint(source.as_bytes()));
    assert!(pack.resolution().is_empty());
    let plain = Plan::compile(vec![pack], None, json!({})).unwrap();
    let bound = Plan::compile(
        vec![Pack::from_yaml_bound(&source, &Binding::default(), true).unwrap()],
        None,
        json!({}),
    )
    .unwrap();
    assert_eq!(plain.bytes(), bound.bytes());
}

/// A raw pack source whose `settings` keys keep the given order.
fn ordered(settings: &str) -> String {
    format!(
        r#"{{"schema_version":2,"kind":"pack","id":"acme/cloud","version":"0.1.0","description":"Acme cloud","license":"MIT","maintainers":["Acme"],"engines":{{"shield":"*"}},"capabilities":["structured-rules-v1","argument-rules-v1","settings-v1"],"settings":{{{settings}}},"rules":[{{"id":"cloud","decision":"allow","conditions":{{"domain":"argv","executable":"acme-cloud","arguments":{{"kind":"sequence","prefix":[{{"setting":"profile"}}],"rest":{{"kind":"any"}}}}}}}}]}}"#
    )
}

#[test]
fn setup_wording_and_ask_when_are_validated_in_declaration_order() {
    let profile = r#""profile":{"type":"string","description":"Profile","setup":{"question":"Restrict the profile?","unset":"Any profile","value":"Only this profile","placeholder":"acme-read-only"}}"#;
    let endpoint = r#""endpoint":{"type":"string","description":"Endpoint","setup":{"ask_when":[{"setting":"profile","set":true}]}}"#;
    let pack = ordered(&format!("{profile},{endpoint}"));
    Pack::from_yaml(&pack).unwrap();
    let names: Vec<_> = super::super::ordered_declarations(&pack)
        .unwrap()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        names,
        ["profile", "endpoint"],
        "declaration order, not by name"
    );
    let refused = [
        // ask_when on a setting declared later.
        format!("{endpoint},{profile}"),
        // Typed-row wording on a choice setting.
        format!(
            r#"{profile},"zone":{{"type":"choice","description":"Zone","values":["a"],"setup":{{"placeholder":"a"}}}}"#
        ),
        // A required setting could be skipped.
        format!(
            r#"{profile},"zone":{{"type":"string","description":"Zone","required":true,"setup":{{"ask_when":[{{"setting":"profile","set":true}}]}}}}"#
        ),
        // A required setting has no unset answer.
        r#""profile":{"type":"string","description":"Profile","required":true,"setup":{"unset":"Any"}}"#.to_owned(),
        // Wording limits and unknown fields.
        format!(r#""profile":{{"type":"string","description":"P","setup":{{"value":"{}"}}}}"#, "x".repeat(65)),
        r#""profile":{"type":"string","description":"P","setup":{"label":"x"}}"#.to_owned(),
        // A question cannot depend on itself.
        r#""profile":{"type":"string","description":"P","setup":{"ask_when":[{"setting":"profile","set":true}]}}"#.to_owned(),
    ];
    for variables in refused {
        assert!(
            Pack::from_yaml(&ordered(&variables)).is_err(),
            "{variables}"
        );
    }
}

#[test]
fn setting_groups_are_kept_for_inspection_and_bounded() {
    let grouped = |group: Value| {
        format!(
            r#""profile":{{"type":"string","description":"Profile","group":{group}}},"endpoint":{{"type":"string","description":"Endpoint"}}"#
        )
    };
    let source = ordered(&grouped(json!("Access")));
    Pack::from_yaml(&source).unwrap();
    let declarations = super::super::ordered_declarations(&source).unwrap();
    let shown = serde_json::to_value(&declarations[0].1).unwrap();
    assert_eq!(shown["group"], "Access");
    assert!(
        serde_json::to_value(&declarations[1].1)
            .unwrap()
            .get("group")
            .is_none()
    );
    assert!(Pack::from_yaml(&ordered(&grouped(json!("x".repeat(64))))).is_ok());
    for invalid in [
        json!(""),
        json!("   "),
        json!("x".repeat(65)),
        json!("Access\nControl"),
        json!(null),
        json!(1),
    ] {
        assert!(
            Pack::from_yaml(&ordered(&grouped(invalid.clone()))).is_err(),
            "{invalid}"
        );
    }
}

const LOGS_CAPABILITIES: &[&str] = &[
    "structured-rules-v1",
    "argument-rules-v1",
    "requirements-v1",
    "settings-v1",
    "agent-outputs-v1",
];

/// One rule that allows any profile and region until each is set.
fn logs_pack(requirements: &Value) -> String {
    let grammar = |values: Value| json!({"kind":"options","leading":{"flags":[],"values":values.clone()},"prefix":["logs","filter"],"flags":[],"values":values,"operands":false});
    let mut required = grammar(json!([
        {"name":"--profile","match":{"setting":"profile","unset":"any"}},
        {"name":"--region","match":{"setting":"region","unset":"any"}}
    ]));
    for (key, value) in requirements.as_object().unwrap() {
        required[key] = value.clone();
    }
    document(
        LOGS_CAPABILITIES,
        json!({"profile":{"type":"string","description":"Profile"},"region":{"type":"string","description":"Region"}}),
        json!([{"id":"logs-filter","decision":"allow","agents":{"codex":{"prefixes":[["acme","logs","filter"]]}},
            "conditions":argv("acme", grammar(json!(["--profile","--region"]))),
            "requirements":{"arguments":required},"on_unmet":{"decision":"deny"}}]),
        Value::Null,
    )
}

fn optional_pack() -> String {
    logs_pack(&json!({"require_all":[
        {"name":"--profile","when":[{"setting":"profile","set":true}]},
        {"name":"--region","when":[{"setting":"region","set":true}]}
    ]}))
}

#[test]
fn optional_checks_tighten_one_rule_as_settings_are_set() {
    let source = optional_pack();
    let none = Pack::from_yaml(&source).unwrap();
    for command in [
        &["acme", "logs", "filter"][..],
        &["acme", "logs", "filter", "--profile", "other"],
        &["acme", "--region", "eu", "logs", "filter"],
    ] {
        assert_eq!(decide(&none, command), Decision::Allow, "{command:?}");
    }
    assert_eq!(
        decide(&none, &["acme", "logs", "filter", "--debug"]),
        Decision::Ask
    );

    let profile =
        Pack::from_yaml_bound(&source, &bound(json!({"profile":"acme-ro"})), true).unwrap();
    for (command, expected) in [
        (
            &["acme", "logs", "filter", "--profile", "acme-ro"][..],
            Decision::Allow,
        ),
        (
            &[
                "acme",
                "--profile",
                "acme-ro",
                "logs",
                "filter",
                "--region",
                "eu",
            ],
            Decision::Allow,
        ),
        (&["acme", "logs", "filter"], Decision::Deny),
        (
            &["acme", "logs", "filter", "--profile", "acme-admin"],
            Decision::Deny,
        ),
    ] {
        assert_eq!(decide(&profile, command), expected, "{command:?}");
    }

    let both = Pack::from_yaml_bound(
        &source,
        &bound(json!({"profile":"acme-ro","region":"us"})),
        true,
    )
    .unwrap();
    for (command, expected) in [
        (
            &[
                "acme",
                "logs",
                "filter",
                "--profile",
                "acme-ro",
                "--region",
                "us",
            ][..],
            Decision::Allow,
        ),
        (
            &["acme", "logs", "filter", "--profile", "acme-ro"],
            Decision::Deny,
        ),
        (
            &[
                "acme",
                "logs",
                "filter",
                "--profile",
                "acme-ro",
                "--region",
                "eu",
            ],
            Decision::Deny,
        ),
    ] {
        assert_eq!(decide(&both, command), expected, "{command:?}");
    }
    let entry = both
        .resolution()
        .iter()
        .find(|e| e.id == "logs-filter")
        .unwrap();
    assert_eq!(entry.state, "active");
    assert_eq!(entry.settings.len(), 2);
}

#[test]
fn optional_checks_apply_to_forbidden_options_and_preconditions() {
    // --region is refused until the region setting is set, then must match it.
    let forbid = logs_pack(
        &json!({"forbid":[{"name":"--region","when":[{"setting":"region","set":false}]}]}),
    );
    let unset = Pack::from_yaml(&forbid).unwrap();
    assert_eq!(decide(&unset, &["acme", "logs", "filter"]), Decision::Allow);
    assert_eq!(
        decide(&unset, &["acme", "logs", "filter", "--region", "eu"]),
        Decision::Deny
    );
    let region = Pack::from_yaml_bound(&forbid, &bound(json!({"region":"eu"})), true).unwrap();
    assert_eq!(
        decide(&region, &["acme", "logs", "filter", "--region", "eu"]),
        Decision::Allow
    );
    assert_eq!(
        decide(&region, &["acme", "logs", "filter", "--region", "us"]),
        Decision::Deny
    );

    // The same forms inside a precondition's argument grammar.
    let source = document(
        &[
            "structured-rules-v1",
            "argument-rules-v1",
            "settings-v1",
            "preconditions-v1",
        ],
        json!({"profile":{"type":"string","description":"Profile"}}),
        json!([rule("any", json!("acme"), json!({"kind":"any"}), "allow")]),
        json!([{"id":"aws-profile","conditions":argv("acme", json!({"kind":"any"})),
            "requires_any":[{"arguments":{"kind":"options","prefix":[],"flags":[],
                "values":[{"name":"--profile","match":{"setting":"profile","unset":"any"}}],"operands":true,
                "require_all":[{"name":"--profile","when":[{"setting":"profile","set":true}]}]}}],
            "on_unmet":{"decision":"deny"}}]),
    );
    let unset = Pack::from_yaml(&source).unwrap();
    assert_eq!(decide(&unset, &["acme", "logs"]), Decision::Allow);
    let profile =
        Pack::from_yaml_bound(&source, &bound(json!({"profile":"acme-ro"})), true).unwrap();
    assert_eq!(decide(&profile, &["acme", "logs"]), Decision::Deny);
    assert_eq!(
        decide(&profile, &["acme", "--profile", "acme-ro", "logs"]),
        Decision::Allow
    );
}

#[test]
fn optional_check_forms_refuse_outside_option_values() {
    let invalid = [
        // Only `any` is a valid unset behavior.
        optional_pack().replace(r#""unset":"any""#, r#""unset":"deny""#),
        // A conditional item has exactly name and when.
        logs_pack(
            &json!({"require_all":[{"name":"--profile","when":[{"setting":"profile","set":true}],"extra":1}]}),
        ),
        logs_pack(&json!({"require_all":[{"name":"--profile"}]})),
        // Item tests name declared settings of the same pack.
        logs_pack(
            &json!({"require_all":[{"name":"--profile","when":[{"setting":"missing","set":true}]}]}),
        ),
        // `unset` belongs only to an option value's match.
        document(
            LOGS_CAPABILITIES,
            json!({"tool":{"type":"string","description":"Tool"}}),
            json!([{"id":"tool","decision":"allow",
                "conditions":argv("acme", json!({"kind":"prefix","values":[{"setting":"tool","unset":"any"}]}))}]),
            Value::Null,
        ),
    ];
    for source in invalid {
        assert!(Pack::from_yaml(&source).is_err(), "{source}");
    }
    // An emptied list imposes no presence condition.
    let source = logs_pack(
        &json!({"require_any":[{"name":"--profile","when":[{"setting":"profile","set":true}]}]}),
    );
    let pack = Pack::from_yaml(&source).unwrap();
    assert_eq!(decide(&pack, &["acme", "logs", "filter"]), Decision::Allow);
}

#[test]
fn compiled_plans_list_codex_prefixes_of_active_allowing_rules() {
    let compile = |binding: Binding| {
        let pack = Pack::from_yaml_bound(&optional_pack(), &binding, true).unwrap();
        Plan::compile(vec![pack], None, json!({})).unwrap()
    };
    let plan = compile(bound(json!({"profile":"acme-ro"})));
    let plan = Plan::load(plan.bytes().to_vec()).unwrap();
    let prefixes = plan.codex_prefixes();
    assert_eq!(prefixes.len(), 1);
    assert_eq!(prefixes[0].owner, "acme/tools");
    assert_eq!(prefixes[0].rule, "logs-filter");
    assert_eq!(
        prefixes[0].pattern,
        vec![vec!["acme"], vec!["logs"], vec!["filter"]]
    );

    for overrides in [json!({"logs-filter":"off"}), json!({"logs-filter":"ask"})] {
        let plan = compile(Binding {
            settings: BTreeMap::new(),
            overrides: serde_json::from_value(overrides).unwrap(),
        });
        assert_eq!(plan.codex_prefixes(), []);
    }
    let missing = optional_pack().replace(r#""agent-outputs-v1""#, r#""templates-v1""#);
    assert!(Pack::from_yaml(&missing).is_err());
}

#[test]
fn rules_without_messages_name_the_failed_option_for_agents() {
    let pack = Pack::from_yaml_bound(&optional_pack(), &bound(json!({"profile":"acme-ro"})), true)
        .unwrap();
    let message = |command: &[&str]| {
        let evaluation = evaluate(std::slice::from_ref(&pack), None, &request(command)).unwrap();
        crate::agent_message::detail(&serde_json::to_value(evaluation).unwrap()).unwrap()
    };
    assert!(
        message(&["acme", "logs", "filter", "--profile", "acme-admin"])
            .starts_with("--profile must be acme-ro.")
    );
    assert!(
        message(&["acme", "logs", "filter"]).starts_with("Missing required option: --profile.")
    );
}

/// A pack whose `~/` gate names its installed executable, beside ordinary rules
/// that would allow the same push (issue 221).
fn home_gate_pack(gate: &Value, requirement: &Value, on_unmet: &str) -> Pack {
    let push = json!({"kind":"prefix","values":["push"]});
    let mut capabilities = vec![
        "structured-rules-v1",
        "argument-rules-v1",
        "preconditions-v1",
    ];
    if gate.get("ignore_case").is_some() {
        capabilities.push("ignore-case-selectors-v1");
    }
    let source = document(
        &capabilities,
        Value::Null,
        json!([
            rule("push", json!("~/.local/bin/gate"), push.clone(), "allow"),
            rule("push-bare", json!("gate"), push.clone(), "allow"),
            rule(
                "push-other",
                json!(crate::test_support::absolute("/opt/acme/gate")),
                push.clone(),
                "allow"
            )
        ]),
        json!([{"id":"guard","conditions":{"domain":"argv","executable":gate,"arguments":push},
            "requires_any":[requirement],"on_unmet":{"decision":on_unmet}}]),
    );
    Pack::from_yaml(&source).unwrap()
}

#[test]
fn home_relative_precondition_executables_apply_to_the_installed_path() {
    if !crate::test_support::isolated_home(concat!(
        module_path!(),
        "::home_relative_precondition_executables_apply_to_the_installed_path"
    )) {
        return;
    }
    let home = std::env::home_dir().unwrap();
    let installed = home.join(".local").join("bin").join("gate");
    let installed = installed.to_str().unwrap();
    let other = crate::test_support::absolute("/opt/acme/gate");
    let feature = json!({"arguments":{"kind":"exact","values":["push","feature"]}});
    // Decide directly and through a loaded compiled plan, the form hooks
    // evaluate; only the plan applies the precondition candidate prefilter.
    let decide_both = |pack: &Pack, command: &[&str]| {
        let direct = decide(pack, command);
        let plan = Plan::compile(vec![pack.clone()], None, json!({})).unwrap();
        let plan = Plan::load(plan.bytes().to_vec()).unwrap();
        let compiled = plan
            .evaluate(&request(command), &|| Ok(()), true, true)
            .unwrap()
            .decision;
        assert_eq!(direct, compiled, "{command:?}");
        compiled
    };
    // The bare name is gated only where the selector lists it.
    for (gate, bare) in [
        (json!("~/.local/bin/gate"), Decision::Allow),
        (json!({"exact":"~/.local/bin/gate"}), Decision::Allow),
        (json!({"ignore_case":"~/.local/BIN/gate"}), Decision::Allow),
        (
            json!({"ignore_case":{"one_of":["GATE","~/.local/BIN/gate"]}}),
            Decision::Deny,
        ),
        (
            json!({"one_of":["gate","~/.local/bin/gate"]}),
            Decision::Deny,
        ),
    ] {
        let pack = home_gate_pack(&gate, &feature, "deny");
        let check = |command: &[&str], expected| {
            assert_eq!(decide_both(&pack, command), expected, "{gate} {command:?}");
        };
        check(&[installed, "push", "main"], Decision::Deny);
        check(&[installed, "push", "feature"], Decision::Allow);
        // The gate names no unrelated installation, so its ordinary rule decides.
        check(&[&other, "push", "main"], Decision::Allow);
        check(&["gate", "push", "main"], bare);
    }
    let bare_gate = home_gate_pack(&json!("gate"), &feature, "ask");
    assert_eq!(
        decide_both(&bare_gate, &["gate", "push", "main"]),
        Decision::Ask
    );
    assert_eq!(
        decide_both(&bare_gate, &[installed, "push", "main"]),
        Decision::Allow
    );

    // A requirement naming the `~/` executable is met by its installed path.
    let installed_only = home_gate_pack(
        &json!({"one_of":["gate","~/.local/bin/gate"]}),
        &json!({"executable":"~/.local/bin/gate"}),
        "ask",
    );
    assert_eq!(
        decide_both(&installed_only, &[installed, "push", "main"]),
        Decision::Allow
    );
    assert_eq!(
        decide_both(&installed_only, &["gate", "push", "main"]),
        Decision::Ask
    );
}
