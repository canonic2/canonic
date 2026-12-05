//! Full explanation parity and checked-record rejection, including broad candidates.
use super::*;
use crate::policy::{self, Decision};
use serde_json::{Value, json};

fn executable_location_pack() -> Value {
    let mut pack: Value = serde_json::from_str(&sources().0).unwrap();
    pack["capabilities"].as_array_mut().unwrap().extend([
        json!("executable-location-v1"),
        json!("location-v1"),
        json!("access-paths-v1"),
        json!("requirements-v1"),
        json!("regex-v1"),
    ]);
    pack["rules"] = json!([{
        "id": "inspect-output",
        "conditions": {
            "domain": "argv",
            "executable": {"regex": ".*"},
            "arguments": {"kind": "any"}
        },
        "requirements": {"executable_location": {
            "path": {
                "within": {"root": "write"},
                "exclude": [{"root": "project", "path": "protected"}],
                "match": {"regex": "target/debug/bin"}
            },
            "marker": {"file": "Cargo.toml", "levels_above": 3}
        }},
        "decision": "ask",
        "on_unmet": {"decision": "deny"}
    }]);
    pack
}

#[test]
fn executable_location_schema_rejects_invalid_or_authorizing_rules() {
    let pack = executable_location_pack();
    assert!(Pack::from_yaml(&pack.to_string()).is_ok());
    for (pointer, invalid) in [
        ("/rules/0/decision", json!("allow")),
        (
            "/rules/0/decision",
            json!({"loose":"allow","recommended":"ask","strict":"deny"}),
        ),
        ("/rules/0/on_unmet/decision", json!("allow")),
        (
            "/rules/0/requirements/executable_location/path/within",
            json!({"root":"absolute","path":"/opt"}),
        ),
        (
            "/rules/0/requirements/executable_location/path/within",
            json!({"root":"write","path":"target"}),
        ),
        (
            "/rules/0/requirements/executable_location/marker/file",
            json!("../Cargo.toml"),
        ),
        (
            "/rules/0/requirements/executable_location/marker/file",
            json!("foo\\bar"),
        ),
        (
            "/rules/0/requirements/executable_location/marker/levels_above",
            json!(0),
        ),
        (
            "/rules/0/requirements/executable_location/marker/levels_above",
            json!(17),
        ),
    ] {
        let mut invalid_pack = pack.clone();
        *invalid_pack.pointer_mut(pointer).unwrap() = invalid;
        assert!(
            Pack::from_yaml(&invalid_pack.to_string()).is_err(),
            "{pointer}"
        );
    }
    let mut gate = pack.clone();
    gate["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("preconditions-v1"));
    gate["preconditions"] = json!([{
        "id": "check-runner",
        "conditions": {"domain": "argv", "executable": "./runner"},
        "requires_any": [pack["rules"][0]["requirements"].clone()],
        "on_unmet": {"decision": "deny"}
    }]);
    assert!(matches!(
        Pack::from_yaml(&gate.to_string()),
        Err(Error::Contract(
            "executable location cannot control preconditions"
        ))
    ));

    let mut no_capability = pack;
    no_capability["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "executable-location-v1");
    assert!(Pack::from_yaml(&no_capability.to_string()).is_err());
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one filesystem fixture covers both resolvers across observed and missing evidence"
)]
fn executable_location_compiled_and_direct_explain_resolved_requirements() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    let folder = assert_fs::TempDir::new().unwrap();
    let root = folder.path().join("project");
    let binary = root.join("target/debug/bin");
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::write(&binary, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let marker = root.join("Cargo.toml");
    fs::write(&marker, "").unwrap();
    let outside = folder.path().join("outside");
    fs::copy(&binary, &outside).unwrap();
    fs::create_dir(root.join("protected")).unwrap();
    fs::copy(&binary, root.join("protected/bin")).unwrap();
    fs::create_dir(root.join(".shield")).unwrap();
    fs::copy(&binary, root.join(".shield/bin")).unwrap();
    for (to, from) in [
        (binary.clone(), "alias"),
        (outside.clone(), "escape"),
        (root.join("protected/bin"), "excluded"),
        (root.join(".shield/bin"), "shield-files"),
    ] {
        symlink(to, root.join(from)).unwrap();
    }

    let pack = Pack::from_yaml(&executable_location_pack().to_string()).unwrap();
    let plan = Plan::compile(vec![(pack.clone(), Profile::Recommended)], None, json!({})).unwrap();
    let loaded = Plan::load(plan.bytes().to_vec()).unwrap();
    let check = |token: &str, known_cwd, code, decision| {
        let request = Request {
            executable: token.into(),
            arguments: vec![],
            cwd: root.to_str().unwrap().into(),
            project: root.to_str().unwrap().into(),
        };
        let input = normalized::Input::Argv {
            executable: token.into(),
            arguments: vec![],
            original_input: json!({}),
        };
        let context = normalized::Context {
            cwd: request.cwd.clone(),
            working_files: None,
            environment: None,
        };
        // The decoy observation models PATH discovery. Location uses argv itself.
        let observer =
            crate::location::Observer::new(&input, &request.project, &request.cwd, binary.to_str());
        let facts = Facts {
            input: &input,
            context: &context,
            executable: binary.to_str(),
            now: "",
            known_cwd,
            known_arguments: true,
            command_environment: None,
            locations: Some(&observer),
            container_read: None,
            effects: None,
        };
        let expected = policy::evaluate_facts(
            &[(&pack, Profile::Recommended)],
            &[],
            &request,
            &facts,
            false,
            &|| Ok(()),
            None,
            None,
        )
        .unwrap();
        let actual = loaded.evaluate_input(&request, &facts, &|| Ok(())).unwrap();
        assert_eq!(actual.decision, decision, "{token}");
        let actual = json!(actual);
        assert_eq!(actual, json!(expected), "{token}");
        assert_eq!(actual["matches"][0]["specificity"], 2, "{actual}");
        assert!(
            actual.to_string().contains(&format!("\"code\":\"{code}\"")),
            "{actual}"
        );
    };
    for token in ["target/debug/bin", "./alias", binary.to_str().unwrap()] {
        check(token, true, "requirement_met", Decision::Ask);
    }
    check(
        "target/debug/bin",
        false,
        "evidence_unavailable",
        Decision::Deny,
    );
    check("bin", true, "executable_not_explicit", Decision::Deny);
    check("./missing", true, "evidence_unavailable", Decision::Deny);
    check(
        "./missing/../alias",
        true,
        "evidence_unavailable",
        Decision::Deny,
    );
    check("./target", true, "executable_not_regular", Decision::Deny);
    check("./escape", true, "location_outside", Decision::Deny);
    check("./excluded", true, "location_excluded", Decision::Deny);
    check("./shield-files", true, "location_excluded", Decision::Deny);
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o600)).unwrap();
    check("./alias", true, "executable_not_executable", Decision::Deny);
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(&marker).unwrap();
    check("./alias", true, "evidence_unavailable", Decision::Deny);
    symlink(&outside, marker).unwrap();
    check("./alias", true, "location_outside", Decision::Deny);
}

fn sources() -> (String, String) {
    let rule = |id, arguments, decision| json!({"id":id,"reason":"Acme inspection","conditions":{"domain":"argv","executable":"acme","arguments":arguments},"decision":{"loose":decision,"recommended":decision,"strict":decision}});
    let mut rows = vec![
        rule("broad", json!({"kind":"any"}), "ask"),
        rule(
            "ancestor",
            json!({"kind":"prefix","values":["read"]}),
            "deny",
        ),
        rule(
            "exact",
            json!({"kind":"exact","values":["read",""]}),
            "allow",
        ),
        rule(
            "options",
            json!({"kind":"options","prefix":["read","safe"],"flags":["-n"],"values":["--format"],"operands":false}),
            "allow",
        ),
        rule(
            "risk",
            json!({"kind":"risk_tokens","prefix":["read"],"any_of":["--force",{"prefix":"/outside"}]}),
            "deny",
        ),
    ];
    rows[2]["conditions"]["arguments"] = json!({"kind":"exact","values":["read", "context-bound"]});
    let pack = json!({"schema_version":1,"id":"acme/a","version":"0.1.0","description":"Acme","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["argument-rules-v1","structured-rules-v1"],"rules":rows,"kind":"pack"}).to_string();
    let custom = json!({"schema_version":1,"rules":[{"id":"custom","decision":"allow","reason":"Acme custom","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["read","custom"]}}},{"id":"custom-risk","decision":"deny","reason":"Acme custom risk","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["read","custom","risk"]}}}],"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"]}).to_string();
    (pack, custom)
}

#[test]
fn finite_executable_choices_preserve_aliases_patterns_denies_and_unknown_context() {
    let mut pack: Value = serde_json::from_str(&sources().0).unwrap();
    pack["capabilities"].as_array_mut().unwrap().extend([
        json!("regex-v1"),
        json!(crate::policy::rules::NEGATED_SELECTORS),
    ]);
    pack["rules"] = json!([
        {"id":"inspect","decision":"allow","reason":"Acme aliases","conditions":{"domain":"argv","executable":{"one_of":["acme","/usr/bin/acme"]},"arguments":{"kind":"prefix","values":["read"]}}},
        {"id":"unrelated","decision":"deny","reason":"Other tool","conditions":{"domain":"argv","executable":{"one_of":["other","/usr/bin/other"]},"arguments":{"kind":"any"}}},
        {"id":"deny-pattern","decision":"deny","reason":"Pattern restriction","conditions":{"domain":"argv","executable":{"regex":".*acme"},"arguments":{"kind":"exact","values":["read","secret"]}}},
        {"id":"deny-inverse","decision":"deny","reason":"Inverse restriction","conditions":{"domain":"argv","executable":{"not":{"one_of":["acme","/usr/bin/acme"]}},"arguments":{"kind":"exact","values":["restricted"]}}}
    ]);
    assert_executable_evidence(&pack, &["acme", "/usr/bin/acme", "other", "unrelated"]);

    pack["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("glob-v1"));
    let rows = pack["rules"].as_array_mut().unwrap();
    for index in 0..240 {
        let tool = format!("acme-tool-{index:03}");
        let selector = match index % 12 {
            0 => json!({"regex":format!("^(?:/opt/acme/bin/)?{tool}$")}),
            1 => json!({"glob":format!("*{tool}")}),
            _ => {
                json!({"one_of":[tool,format!("/usr/bin/{tool}"),format!("/opt/acme/bin/{tool}")]})
            }
        };
        rows.push(json!({"id":tool,"decision":"deny","reason":"Acme tool restrictions",
            "conditions":{"domain":"argv","executable":selector,"arguments":{"kind":"prefix","values":["read"]}}}));
    }
    assert_executable_evidence(
        &pack,
        &[
            "acme",
            "/usr/bin/acme",
            "other",
            "unrelated",
            "/opt/acme/bin/acme-tool-000",
            "acme-tool-001",
            "/usr/bin/acme-tool-002",
        ],
    );
}

fn assert_executable_evidence(pack: &Value, executables: &[&str]) {
    let text = pack.to_string();
    let reference = Pack::from_yaml(&text).unwrap();
    let plan = Plan::compile(
        vec![(Pack::from_yaml(&text).unwrap(), Profile::Recommended)],
        None,
        json!({}),
    )
    .unwrap();
    let loaded = Plan::load(plan.bytes().to_vec()).unwrap();
    for &executable in executables {
        for arguments in [vec!["read"], vec!["read", "secret"], vec!["restricted"]] {
            for known in [true, false] {
                let request = Request {
                    executable: executable.into(),
                    arguments: arguments.iter().map(|arg| (*arg).into()).collect(),
                    cwd: "/acme".into(),
                    project: "/acme".into(),
                };
                let expected = crate::policy::evaluate_selected_context(
                    &[(&reference, Profile::Recommended)],
                    &[],
                    &request,
                    false,
                    &|| Ok(()),
                    known,
                )
                .unwrap();
                let actual = loaded.evaluate(&request, &|| Ok(()), known, true).unwrap();
                assert_eq!(
                    serde_json::to_value(actual).unwrap(),
                    serde_json::to_value(expected).unwrap(),
                    "{executable} {arguments:?} known={known}"
                );
            }
        }
    }
}

#[test]
fn unrelated_finite_executable_rules_do_not_require_full_rule_decoding() {
    use clap::Parser as _;
    let mut pack: Value = serde_json::from_str(&sources().0).unwrap();
    pack["rules"] = json!([]);
    for index in 0..100 {
        pack["rules"].as_array_mut().unwrap().push(json!({
            "id":format!("other-{index}"),"decision":"deny","reason":"Unrelated command",
            "conditions":{"domain":"argv","executable":{"one_of":[format!("other-{index}"),format!("/usr/bin/other-{index}")]},"arguments":{"kind":"any"}}
        }));
    }
    pack["rules"].as_array_mut().unwrap().push(json!({
        "id":"inspect","decision":"allow","reason":"Acme inspection",
        "conditions":{"domain":"argv","executable":{"one_of":["acme","/usr/bin/acme"]},"arguments":{"kind":"any"}}
    }));
    let plan = Plan::compile(
        vec![(
            Pack::from_yaml(&pack.to_string()).unwrap(),
            Profile::Recommended,
        )],
        None,
        json!({}),
    )
    .unwrap();
    let logs = assert_fs::TempDir::new().unwrap();
    let cli = crate::cli::Cli::parse_from([
        "shield",
        "--debug-log-dir",
        logs.path().to_str().unwrap(),
        "status",
    ]);
    let log = std::sync::Arc::new(crate::diagnostics::Log::open(&cli));
    let trace = log.request("test", "compiled", None, None).unwrap();
    let _scope = trace.enter();
    let request = Request {
        executable: "acme".into(),
        arguments: vec![],
        cwd: "/acme".into(),
        project: "/acme".into(),
    };
    let result = plan.evaluate(&request, &|| Ok(()), true, true).unwrap();
    assert_eq!(result.decision, Decision::Allow);
    assert_eq!(result.matches.len(), 1);
    assert_eq!(trace.recorded_count("policy.collected_rules"), 1);
}

#[test]
fn compiled_metadata_requires_current_policy_schema_and_document_kind() {
    let (source, custom_source) = sources();
    let plan = Plan::compile(
        vec![(Pack::from_yaml(&source).unwrap(), Profile::Recommended)],
        Some(CustomRules::from_yaml(&custom_source).unwrap()),
        json!({}),
    )
    .unwrap();
    let length = read_number(plan.bytes(), 8).unwrap();
    let original: Value = serde_json::from_slice(&plan.bytes()[HEADER..HEADER + length]).unwrap();
    for pointer in ["/packs/0/document", "/custom/document"] {
        let kind = if pointer.starts_with("/packs") {
            "junk"
        } else {
            "broken"
        };
        for (field, invalid) in [("schema_version", json!(2)), ("kind", json!(kind))] {
            let mut metadata = original.clone();
            metadata.pointer_mut(pointer).unwrap()[field] = invalid;
            let encoded = serde_json::to_vec(&metadata).unwrap();
            // Keep offsets intact while replacing only the metadata descriptor.
            assert_eq!(encoded.len(), length);
            let mut bytes = plan.bytes().to_vec();
            bytes[HEADER..HEADER + length].copy_from_slice(&encoded);
            assert!(Plan::load(bytes.clone()).is_err(), "{pointer} {field}");
            assert!(
                Plan::load_authenticated(bytes).is_err(),
                "{pointer} {field}"
            );
        }
    }
}

#[test]
fn persisted_postings_preserve_complete_reference_evidence_and_unknown_context() {
    let (source, custom_source) = sources();
    let reference = Pack::from_yaml(&source).unwrap();
    let custom = CustomRules::from_yaml(&custom_source).unwrap();
    let plan = Plan::compile(
        vec![(Pack::from_yaml(&source).unwrap(), Profile::Recommended)],
        Some(CustomRules::from_yaml(&custom_source).unwrap()),
        json!({}),
    )
    .unwrap();
    let loaded = Plan::load(plan.bytes().to_vec()).unwrap();
    let authenticated = Plan::load_authenticated(plan.bytes().to_vec()).unwrap();
    for cwd in ["/acme", "/acme/other"] {
        for args in [
            vec![],
            vec!["read"],
            vec!["read", ""],
            vec!["read", "safe", "-n"],
            vec!["read", "safe", "--format", "--force"],
            vec!["read", "--", "--force"],
            vec!["read", "custom"],
            vec!["read", "custom", "risk"],
            vec!["read", "/outside"],
            vec!["unknown"],
        ] {
            for (known_cwd, known_arguments) in
                [(true, true), (false, true), (true, false), (false, false)]
            {
                let request = Request {
                    executable: "acme".into(),
                    arguments: args.iter().map(|s| (*s).into()).collect(),
                    cwd: crate::test_support::absolute(cwd).into_owned(),
                    project: crate::test_support::absolute("/acme").into_owned(),
                };
                let expected = policy::evaluate_evidence(
                    &[(&reference, Profile::Recommended)],
                    &[&custom],
                    &request,
                    false,
                    &|| Ok(()),
                    policy::Knowledge {
                        cwd: known_cwd,
                        arguments: known_arguments,
                    },
                    None,
                )
                .unwrap();
                let actual = loaded
                    .evaluate(&request, &|| Ok(()), known_cwd, known_arguments)
                    .unwrap();
                assert_eq!(
                    json!(actual),
                    json!(expected),
                    "{args:?} {cwd} {known_cwd}/{known_arguments}"
                );
                assert_eq!(
                    json!(
                        plan.evaluate(&request, &|| Ok(()), known_cwd, known_arguments)
                            .unwrap()
                    ),
                    json!(expected),
                    "freshly compiled plan must retain full source evidence"
                );
                assert_eq!(
                    json!(
                        authenticated
                            .evaluate(&request, &|| Ok(()), known_cwd, known_arguments)
                            .unwrap()
                    ),
                    json!(expected)
                );
            }
        }
    }
    let value: Value = json!(
        loaded
            .evaluate(
                &Request {
                    executable: "acme".into(),
                    arguments: vec!["read".into(), "custom".into()],
                    cwd: crate::test_support::absolute("/acme").into_owned(),
                    project: crate::test_support::absolute("/acme").into_owned()
                },
                &|| Ok(()),
                true,
                true
            )
            .unwrap()
    );
    assert_eq!(value["decision"], json!(Decision::Allow));
    assert_eq!(value["matches"].as_array().unwrap().len(), 3);
}

#[test]
fn environment_field_patterns_decide_alike_through_plans_and_sources() {
    // Variables named like selector keys stay data; their selectors are patterns.
    let fields =
        json!({"regex":{"glob":"acme-*"},"exact":{"regex":"^v[0-9]$"},"ACME_MODE":"literal"});
    let source = json!({"schema_version":1,"id":"acme/env","version":"0.1.0","description":"Acme","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["argument-rules-v1","structured-rules-v1","glob-v1","regex-v1"],"kind":"pack",
        "rules":[{"id":"env","decision":"allow","reason":"Acme environment","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["read"]},"environment":{"fields":fields}}}]}).to_string();
    let reference = Pack::from_yaml(&source).unwrap();
    let plan = Plan::load(
        Plan::compile(
            vec![(Pack::from_yaml(&source).unwrap(), Profile::Recommended)],
            None,
            json!({}),
        )
        .unwrap()
        .bytes()
        .to_vec(),
    )
    .unwrap();
    let request = Request {
        executable: "acme".into(),
        arguments: vec!["read".into()],
        cwd: crate::test_support::absolute("/acme").into_owned(),
        project: crate::test_support::absolute("/acme").into_owned(),
    };
    let input = normalized::Input::Argv {
        executable: request.executable.clone(),
        arguments: request.arguments.clone(),
        original_input: json!({}),
    };
    let now = crate::evidence::now();
    let mut decisions = Vec::new();
    for environment in [
        Some([
            ("regex", "acme-1"),
            ("exact", "v1"),
            ("ACME_MODE", "literal"),
        ]),
        Some([
            ("regex", "acme-1"),
            ("exact", "v10"),
            ("ACME_MODE", "literal"),
        ]),
        Some([
            ("regex", "other"),
            ("exact", "v1"),
            ("ACME_MODE", "literal"),
        ]),
        Some([
            ("regex", "acme-*"),
            ("exact", "^v[0-9]$"),
            ("ACME_MODE", "lit"),
        ]),
        None,
    ] {
        let context = normalized::Context {
            working_files: None,
            cwd: request.cwd.clone(),
            environment: environment.map(|pairs| {
                pairs
                    .iter()
                    .map(|(name, value)| ((*name).into(), (*value).into()))
                    .collect()
            }),
        };
        let facts = Facts {
            input: &input,
            context: &context,
            executable: None,
            now: &now,
            known_cwd: true,
            known_arguments: true,
            command_environment: None,
            locations: Some(&policy::rules::resources::Unavailable),
            container_read: None,
            effects: None,
        };
        let expected = policy::evaluate_facts(
            &[(&reference, Profile::Recommended)],
            &[],
            &request,
            &facts,
            false,
            &|| Ok(()),
            None,
            None,
        )
        .unwrap();
        let actual = plan.evaluate_input(&request, &facts, &|| Ok(())).unwrap();
        assert_eq!(json!(actual), json!(expected), "{environment:?}");
        decisions.push(expected.decision);
    }
    assert_eq!(
        decisions,
        [
            Decision::Allow,
            Decision::Ask,
            Decision::Ask,
            Decision::Ask,
            Decision::Ask
        ]
    );
}

#[test]
fn truncated_overflowed_reordered_and_trailing_images_are_refused() {
    let (source, _) = sources();
    let plan = Plan::compile(
        vec![(Pack::from_yaml(&source).unwrap(), Profile::Loose)],
        None,
        json!({}),
    )
    .unwrap();
    let original = plan.bytes();
    for length in [0, 7, 15, original.len() - 1] {
        assert!(Plan::load(original[..length].to_vec()).is_err());
    }
    for at in [0, 8, 12, HEADER + read_number(original, 8).unwrap()] {
        let mut bytes = original.to_vec();
        bytes[at..at + 4].fill(255);
        assert!(Plan::load(bytes).is_err());
    }
    let mut bytes = original.to_vec();
    bytes.push(0);
    assert!(
        Plan::load_authenticated(bytes.clone())
            .unwrap()
            .validate_rows(false)
            .is_err()
    );
    assert!(Plan::load(bytes).is_err());
    let table = HEADER + read_number(original, 8).unwrap();
    let mut bytes = original.to_vec();
    let first = bytes[table..table + ENTRY].to_vec();
    let second = bytes[table + ENTRY..table + 2 * ENTRY].to_vec();
    bytes[table..table + ENTRY].copy_from_slice(&second);
    bytes[table + ENTRY..table + 2 * ENTRY].copy_from_slice(&first);
    assert!(
        Plan::load_authenticated(bytes.clone())
            .unwrap()
            .validate_rows(false)
            .is_err()
    );
    assert!(Plan::load(bytes).is_err());
}

#[test]
fn valid_wide_unreachable_argv_rules_are_retained_without_changing_source_admission() {
    let (source, _) = sources();
    let mut value: Value = serde_json::from_str(&source).unwrap();
    value["rules"][0]["conditions"]["arguments"] =
        json!({"kind":"exact","values":vec!["a".repeat(4096);32]});
    let pack = Pack::from_yaml(&value.to_string()).unwrap();
    let plan = Plan::compile(vec![(pack, Profile::Recommended)], None, json!({})).unwrap();
    assert!(Plan::load(plan.bytes().to_vec()).is_ok());
}
