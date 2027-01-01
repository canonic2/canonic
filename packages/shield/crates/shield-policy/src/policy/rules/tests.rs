//! Behavioral admission, predicate, unmet-branch and prepared-plan acceptance.
use super::*;
use crate::{
    configuration,
    policy::{CustomRules, Pack, Request, Scope, resolution::compiled::Plan},
};

fn rule(arguments: Value) -> Value {
    let mut row = json!({"id":"inspect","decision":"allow","conditions":{"domain":"argv","executable":"acme"}});
    row["conditions"]["arguments"] = arguments;
    row
}
fn custom(rows: Vec<Value>) -> CustomRules {
    let mut source = document(&rows).unwrap();
    source["rules"] = Value::Array(rows);
    CustomRules::from_yaml(&source.to_string()).unwrap()
}
fn request(args: &[&str]) -> Request {
    let cwd = std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    Request {
        executable: "acme".into(),
        arguments: args.iter().map(|s| (*s).into()).collect(),
        cwd: cwd.clone(),
        project: cwd,
    }
}

#[test]
fn command_environment_requirement_admits_only_exact_values_and_read_roots() {
    let mut row = rule(json!({"kind":"exact","values":["inspect"]}));
    row["on_unmet"] = json!({"decision":"deny"});
    row["requirements"] = json!({"command_environment":{
        "ACME_MODE":{"exact":""},
        "ACME_REGISTRY":{"within":{"root":"read"}}
    }});
    let source = document(std::slice::from_ref(&row)).unwrap();
    for capability in ["command-environment-v1", "access-paths-v1", "location-v1"] {
        assert!(
            source["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(capability))
        );
    }
    assert_eq!(
        prepared(vec![row.clone()])
            .evaluate(&request(&["inspect"]))
            .unwrap()
            .decision,
        Decision::Allow
    );
    for invalid in [
        json!({}),
        json!({"": {"exact":"value"}}),
        json!({"1ACME": {"exact":"value"}}),
        json!({"ACME-MODE": {"exact":"value"}}),
        json!({"ACME_MODE": {"exact":true}}),
        json!({"ACME_MODE": {"exact":"value","within":{"root":"read"}}}),
        json!({"ACME_MODE": {"glob":"*"}}),
        json!({"ACME_REGISTRY": {"within":{"root":"write"}}}),
        json!({"ACME_REGISTRY": {"within":{"root":"read","path":"fixtures"}}}),
    ] {
        let mut rejected = row.clone();
        rejected["requirements"]["command_environment"] = invalid;
        assert!(document(&[rejected.clone()]).is_err(), "{rejected}");
    }
    let requirements = row["requirements"].clone();
    row["conditions"]["command_environment"] = requirements["command_environment"].clone();
    assert!(document(&[row]).is_err());
}

#[test]
fn executable_blake3_requirement_validates_contract_and_pins_canonical_project_file() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let binary = root.join("target/debug/acme");
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, b"approved-build").unwrap();
    let digest = blake3::hash(b"approved-build").to_hex().to_string();
    let binary_str = binary.to_str().unwrap().to_owned();
    let root_str = root.to_str().unwrap().to_owned();
    let base = || {
        json!({
            "id": "pinned-build",
            "decision": "allow",
            "conditions": {
                "domain": "argv",
                "executable": binary_str,
                "arguments": {"kind": "exact", "values": ["--json", "suite", "run"]},
                "cwd": {"exact": {"root": "project"}}
            },
            "requirements": {
                "executable_blake3": digest
            },
            "on_unmet": {"decision": "ask"}
        })
    };
    let source = document(&[base()]).unwrap();
    for capability in ["executable-blake3-v1", "location-v1"] {
        assert!(
            source["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(capability)),
            "{source}"
        );
    }
    let rules = custom(vec![base()]);
    let req = Request {
        executable: binary_str.clone(),
        arguments: vec!["--json".into(), "suite".into(), "run".into()],
        cwd: root_str.clone(),
        project: root_str.clone(),
    };
    assert_eq!(
        rules.evaluate_observed(&req).unwrap().decision,
        Decision::Allow
    );
    std::fs::write(&binary, b"rebuilt-binary").unwrap();
    assert_eq!(
        rules.evaluate_observed(&req).unwrap().decision,
        Decision::Ask
    );
    std::fs::write(&binary, b"approved-build").unwrap();
    #[cfg(unix)]
    {
        let alias = root.join("target/debug/acme-link");
        std::os::unix::fs::symlink(&binary, &alias).unwrap();
        let mut aliased = base();
        aliased["conditions"]["executable"] = json!(alias.to_str().unwrap());
        let aliased_rules = custom(vec![aliased]);
        let aliased_req = Request {
            executable: alias.to_str().unwrap().into(),
            ..req.clone()
        };
        assert_eq!(
            aliased_rules
                .evaluate_observed(&aliased_req)
                .unwrap()
                .decision,
            Decision::Ask
        );
    }
    let mut bad_hex = base();
    bad_hex["requirements"]["executable_blake3"] = json!("not-a-digest");
    assert!(document(&[bad_hex]).is_err());

    let mut rel_exe = base();
    rel_exe["conditions"]["executable"] = json!("target/debug/acme");
    assert!(document(&[rel_exe]).is_err());

    let mut non_exact_args = base();
    non_exact_args["conditions"]["arguments"] = json!({"kind": "prefix", "values": ["--json"]});
    assert!(document(&[non_exact_args]).is_err());

    let mut within_cwd = base();
    within_cwd["conditions"]["cwd"] = json!({"within": {"root": "project"}});
    assert!(document(&[within_cwd]).is_err());

    let mut in_conditions = base();
    in_conditions["conditions"]["executable_blake3"] = json!(digest);
    in_conditions
        .as_object_mut()
        .unwrap()
        .remove("requirements");
    in_conditions.as_object_mut().unwrap().remove("on_unmet");
    assert!(document(&[in_conditions]).is_err());
}

#[test]
fn prefix_leading_matches_operations_without_scanning_values_or_suffixes() {
    let row = json!({"id":"administration","decision":"deny","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["login"],"leading":{"flags":["-q"],"values":[{"name":"--format","match":{"one_of":["text","login"]},"repeat":"forbid"}]}}}});
    let source = document(std::slice::from_ref(&row)).unwrap();
    assert!(
        source["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("prefix-leading-v1"))
    );
    let evaluator = prepared(vec![row.clone()]);
    let restored =
        configuration::Evaluator::from_authenticated_compiled(evaluator.compiled_bytes().to_vec())
            .unwrap();
    for (args, expected) in [
        (vec!["login"], Decision::Deny),
        (
            vec!["-qq", "--format=text", "login", "--unknown"],
            Decision::Deny,
        ),
        (vec!["--", "login", "--unknown"], Decision::Deny),
        (vec!["--format", "login", "test", "login"], Decision::Ask),
        (vec!["test", "login"], Decision::Ask),
        (vec!["--format", "login"], Decision::Ask),
        (vec!["--format=invalid", "login"], Decision::Ask),
        (
            vec!["--format=text", "--format=text", "login"],
            Decision::Ask,
        ),
        (vec!["--unknown", "login"], Decision::Ask),
    ] {
        let req = request(&args);
        assert_eq!(
            crate::policy::evaluate(&[], Some(&custom(vec![row.clone()])), &req,)
                .unwrap()
                .decision,
            expected,
            "reference {args:?}"
        );
        for candidate in [&evaluator, &restored] {
            assert_eq!(
                candidate.evaluate(&req).unwrap().decision,
                expected,
                "{args:?}"
            );
        }
    }
    let mut missing = source;
    missing["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "prefix-leading-v1");
    assert!(CustomRules::from_yaml(&missing.to_string()).is_err());
    let mut invalid = row;
    invalid["conditions"]["arguments"]["leading"]["operands"] = json!(true);
    assert!(document(&[invalid]).is_err());
}
/// Decides each request with the reference resolver, the compiled plan and a
/// plan restored from its bytes, which must agree.
fn assert_decisions(rows: &[Value], cases: &[(Vec<&str>, Decision)]) {
    let evaluator = prepared(rows.to_vec());
    let restored =
        configuration::Evaluator::from_authenticated_compiled(evaluator.compiled_bytes().to_vec())
            .unwrap();
    for (args, expected) in cases {
        let req = request(args);
        let reference = crate::policy::evaluate(&[], Some(&custom(rows.to_vec())), &req)
            .unwrap()
            .decision;
        assert_eq!(reference, *expected, "reference {args:?}");
        for candidate in [&evaluator, &restored] {
            assert_eq!(
                candidate.evaluate(&req).unwrap().decision,
                *expected,
                "{args:?}"
            );
        }
    }
}

#[test]
fn interleaved_leading_options_match_between_prefix_words_only_when_declared() {
    let leading = json!({"flags":["-q","--json"],"values":[{"name":"--format","match":{"one_of":["json","text"]},"repeat":"forbid"},"-C",
            {"name":"--color","match":"never","repeat":"last"},{"name":"--level","match":"1"}],
        "long_abbreviations":true,"interleaved":true});
    let restriction = json!({"id":"remove","decision":"deny","conditions":{"domain":"argv","executable":"acme",
        "arguments":{"kind":"prefix","values":["branch","remove"],"leading":leading}}});
    let broad = json!({"id":"broad","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}});
    let rows = vec![restriction.clone(), broad.clone()];
    let source = document(&rows).unwrap();
    assert!(
        source["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("interleaved-leading-v1"))
    );
    assert_decisions(
        &rows,
        &[
            (vec!["branch", "remove", "old"], Decision::Deny),
            (vec!["branch", "--json", "remove", "old"], Decision::Deny),
            (vec!["--json", "branch", "-q", "remove"], Decision::Deny),
            (vec!["branch", "--format=json", "remove"], Decision::Deny),
            (vec!["branch", "--format", "text", "remove"], Decision::Deny),
            (vec!["branch", "--form", "text", "remove"], Decision::Deny),
            (vec!["branch", "-qCdir", "remove"], Decision::Deny),
            // A valued option consumes its value even when it spells the next word.
            (vec!["branch", "-C", "remove", "remove"], Decision::Deny),
            (vec!["branch", "remove", "--verbose"], Decision::Deny),
            (vec!["branch", "-C", "remove"], Decision::Allow),
            (vec!["branch", "--verbose", "remove"], Decision::Allow),
            (vec!["branch", "-qv", "remove"], Decision::Allow),
            (vec!["branch", "--", "remove"], Decision::Allow),
            (vec!["branch", "--json=1", "remove"], Decision::Allow),
            (vec!["branch", "--format=xml", "remove"], Decision::Allow),
            (
                vec!["--format=json", "branch", "--format=text", "remove"],
                Decision::Allow,
            ),
            (vec!["branch", "--format"], Decision::Allow),
            // Repetition spans the leading phase and the gaps, in argv order.
            (
                vec!["--color=always", "branch", "--color=never", "remove"],
                Decision::Deny,
            ),
            (
                vec!["--color=never", "branch", "--color=always", "remove"],
                Decision::Allow,
            ),
            (
                vec!["--level=1", "branch", "--level=1", "remove"],
                Decision::Deny,
            ),
            (
                vec!["--level=1", "branch", "--level=2", "remove"],
                Decision::Allow,
            ),
        ],
    );

    // Without the setting, a global between words misses as before.
    let mut plain = restriction.clone();
    plain["conditions"]["arguments"]["leading"]
        .as_object_mut()
        .unwrap()
        .remove("interleaved");
    assert_decisions(
        &[plain, broad.clone()],
        &[
            (vec!["--json", "branch", "remove"], Decision::Deny),
            (vec!["branch", "--json", "remove"], Decision::Allow),
        ],
    );

    // Options grammars count gap records toward their requirements.
    let required = json!({"id":"quiet-remove","decision":"deny","conditions":{"domain":"argv","executable":"acme",
        "arguments":{"kind":"options","prefix":["branch","remove"],"leading":{"flags":["-q"],"values":[],"interleaved":true},
            "flags":[],"values":[],"operands":true,"require_all":["-q"]}}});
    assert_decisions(
        &[required, broad.clone()],
        &[
            (vec!["branch", "-q", "remove", "old"], Decision::Deny),
            (vec!["branch", "remove", "old"], Decision::Allow),
        ],
    );

    let mut missing = source;
    missing["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "interleaved-leading-v1");
    assert!(CustomRules::from_yaml(&missing.to_string()).is_err());
    let mut main_phase = json!({"kind":"options","prefix":["branch","remove"],"flags":[],"values":[],"operands":true,"interleaved":true});
    assert!(document(&[rule(main_phase.clone())]).is_err());
    main_phase["leading"] = json!({"flags":[],"values":[],"interleaved":"yes"});
    main_phase.as_object_mut().unwrap().remove("interleaved");
    assert!(document(&[rule(main_phase)]).is_err());
    assert!(
        document(&[rule(
            json!({"kind":"sequence","prefix":["branch"],"rest":{"kind":"any"},
        "leading":{"flags":[],"values":[],"interleaved":true}})
        )])
        .is_err()
    );
}

#[test]
#[cfg(unix)]
fn base64_checks_input_and_output_paths_including_standard_streams() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("input"), "QWNtZQ==").unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("escape")).unwrap();
    let within = json!({"within":{"root":"project"},"exclude":[{"root":"project","path":".aws"},{"root":"project","path":".git"}]});
    let evaluator = prepared(vec![
        json!({"id":"base64","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["base64","/usr/bin/base64"]},"arguments":{"kind":"any"}},"requirements":{"targets":[{"action":"read","all":within},{"action":"write","all":within}]},"on_unmet":{"decision":"deny"}}),
    ]);
    let restored =
        configuration::Evaluator::from_authenticated_compiled(evaluator.compiled_bytes().to_vec())
            .unwrap();
    for (words, expected) in [
        (vec![], Decision::Allow),
        (vec!["-d"], Decision::Allow),
        (vec!["-D", "-"], Decision::Allow),
        (vec!["--decode", "input"], Decision::Allow),
        (vec!["-w0", "input"], Decision::Allow),
        (vec!["--wrap=72", "input", "--decode"], Decision::Allow),
        (vec!["--input=input", "--output=out"], Decision::Allow),
        (vec!["-d", "-oout"], Decision::Allow),
        (vec!["--input=-", "--output=-"], Decision::Allow),
        (vec!["--", "-input"], Decision::Allow),
        (vec!["--input=../outside"], Decision::Deny),
        (vec!["--output=../outside"], Decision::Deny),
        (vec!["input", "-o.git/config"], Decision::Deny),
        (vec!["--input=.aws/credentials"], Decision::Deny),
        (vec!["--input=escape/input"], Decision::Deny),
        (vec!["--output=escape/output"], Decision::Deny),
        (vec!["-o../outside", "-oout"], Decision::Deny),
        (vec!["--input=../outside", "--input=input"], Decision::Deny),
        (vec!["--unknown"], Decision::Deny),
        (vec!["-o"], Decision::Deny),
        (vec!["-w"], Decision::Deny),
        (vec!["-wno"], Decision::Deny),
        (vec!["input", "second"], Decision::Deny),
    ] {
        for executable in ["base64", "/usr/bin/base64"] {
            let req = Request {
                executable: executable.into(),
                arguments: words.iter().map(|w| (*w).into()).collect(),
                cwd: root.to_string_lossy().into(),
                project: root.to_string_lossy().into(),
            };
            for candidate in [&evaluator, &restored] {
                assert_eq!(
                    candidate.evaluate(&req).unwrap().decision,
                    expected,
                    "{executable} {words:?}"
                );
            }
        }
    }
    let words = if cfg!(target_os = "macos") {
        vec!["-diinput", "-b64"]
    } else {
        vec!["-di", "input"]
    };
    let req = Request {
        executable: "base64".into(),
        arguments: words.iter().map(|w| (*w).into()).collect(),
        cwd: root.to_string_lossy().into(),
        project: root.to_string_lossy().into(),
    };
    assert_eq!(evaluator.evaluate(&req).unwrap().decision, Decision::Allow);
}

#[test]
fn argument_paths_validate_declared_values_and_do_not_claim_runtime_footprints() {
    let root = assert_fs::TempDir::new().unwrap();
    let root = root.path().canonicalize().unwrap();
    let grammar = json!({"kind":"options","prefix":["build"],"flags":["--locked"],"values":["--manifest-path","--target-dir","-o"],"operands":true});
    let inside = json!({"path":{"within":{"root":"project"},"exclude":[{"root":"project","path":".shield"}]}});
    let mut row = json!({"id":"explicit-paths","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}},"requirements":{"argument_paths":{"grammar":grammar,"options":{"--manifest-path":inside,"--target-dir":{"path":{"within":{"root":"project"},"exclude":[{"root":"project","path":".shield"}]},"recursive":true},"-o":inside},"operands":inside}},"on_unmet":{"decision":"deny"}});
    let evaluator = prepared(vec![row.clone()]);
    let restored =
        configuration::Evaluator::from_authenticated_compiled(evaluator.compiled_bytes().to_vec())
            .unwrap();
    let mut req = Request {
        executable: "acme".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (args, decision) in [
        (vec!["build", "--locked"], Decision::Allow),
        (
            vec![
                "build",
                "--manifest-path",
                "crate/Cargo.toml",
                "--target-dir=target",
                "-oout",
            ],
            Decision::Allow,
        ),
        (
            vec!["build", "--manifest-path=../Cargo.toml"],
            Decision::Deny,
        ),
        (
            vec!["build", "--manifest-path=in", "--manifest-path=../out"],
            Decision::Deny,
        ),
        (vec!["build", "--target-dir", "."], Decision::Deny),
        (vec!["build", "--", ".shield/config.yml"], Decision::Deny),
        (vec!["build", "--manifest-path"], Decision::Deny),
        (vec!["build", "--unknown", "file"], Decision::Deny),
        (vec!["build", "-"], Decision::Deny),
    ] {
        req.arguments = args.iter().map(|a| (*a).into()).collect();
        for candidate in [&evaluator, &restored] {
            assert_eq!(
                candidate.evaluate(&req).unwrap().decision,
                decision,
                "{args:?}"
            );
        }
    }
    // Explicit paths do not invent a complete resource model for this program.
    row["requirements"]["targets"] = json!({"action":"write","all":{"within":{"root":"project"}}});
    req.arguments = vec!["build".into()];
    assert_eq!(
        prepared(vec![row.clone()]).evaluate(&req).unwrap().decision,
        Decision::Deny
    );
    row["requirements"]
        .as_object_mut()
        .unwrap()
        .remove("targets");
    let mut exact = row.clone();
    exact["requirements"]["argument_paths"] = json!({"grammar":grammar,"options":{"-o":{"path":{"exact":{"root":"write","path":"out"}}}}});
    let exact = document(&[exact]).unwrap();
    assert!(
        exact["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("access-paths-v1"))
    );
    assert!(
        exact["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("location-v1"))
    );
    row["requirements"]["argument_paths"]["options"]["--unknown"] = inside;
    assert!(document(&[row]).is_err());
}

/// Allows `acme` when its paths, resolved from `--cwd` or `-d`, are in the project.
fn folder_rule() -> Value {
    let inside = json!({"path":{"within":{"root":"project"}}});
    let from_folder = json!({"path":{"within":{"root":"project"}},"relative_to":["--cwd","-d"]});
    json!({"id":"folder","decision":"allow",
        "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}},
        "requirements":{"argument_paths":{
            "grammar":{"kind":"options","prefix":[],"flags":[],"values":["--cwd","-d","--config"],"operands":true,
                "unknown_options":"refuse"},
            "options":{"--cwd":inside,"-d":inside,"--config":from_folder},
            "operands":from_folder}},
        "on_unmet":{"decision":"ask"}})
}

#[test]
fn argument_paths_resolve_from_the_folder_another_option_names() {
    let root = assert_fs::TempDir::new().unwrap();
    let root = root.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("packages/example")).unwrap();
    let absolute = root.join("acme.config.mjs").to_str().unwrap().to_owned();
    let folder = root.join("packages/example").to_str().unwrap().to_owned();
    let evaluator = prepared(vec![folder_rule()]);
    let mut request = Request {
        executable: "acme".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (arguments, expected) in [
        (
            vec![
                "--cwd",
                "packages/example",
                "--config",
                "../../acme.config.mjs",
            ],
            Decision::Allow,
        ),
        (
            vec!["--config=../../acme.config.mjs", "-d", &folder],
            Decision::Allow,
        ),
        (
            vec!["--cwd=packages/example", "../../notes.txt"],
            Decision::Allow,
        ),
        (
            vec!["--cwd=packages/example", "--config", &absolute],
            Decision::Allow,
        ),
        (vec!["--config", "acme.config.mjs"], Decision::Allow),
        // Outside the project from that folder, or from the request's.
        (
            vec![
                "--cwd=packages/example",
                "--config",
                "../../../acme.config.mjs",
            ],
            Decision::Ask,
        ),
        (
            vec!["--cwd=packages/example", "../../../notes.txt"],
            Decision::Ask,
        ),
        (vec!["--config", "../../acme.config.mjs"], Decision::Ask),
        // The folder option keeps its own check.
        (vec!["--cwd", "..", "--config", &absolute], Decision::Ask),
        // Tools differ on which folder applies.
        (
            vec![
                "--cwd=packages",
                "-d",
                "packages/example",
                "--config",
                "acme.config.mjs",
            ],
            Decision::Ask,
        ),
        (
            vec![
                "--cwd=packages",
                "--cwd=packages",
                "--config",
                "acme.config.mjs",
            ],
            Decision::Ask,
        ),
        (vec!["--cwd=", "--config", "acme.config.mjs"], Decision::Ask),
    ] {
        request.arguments = arguments.iter().map(|word| (*word).into()).collect();
        assert_eq!(
            evaluator.evaluate(&request).unwrap().decision,
            expected,
            "{arguments:?}"
        );
    }
}

#[test]
fn argument_path_folders_need_their_capability_and_a_grammar_that_finds_them() {
    let row = folder_rule();
    let mut source = document(std::slice::from_ref(&row)).unwrap();
    assert!(
        source["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("argument-path-folder-v1"))
    );
    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|capability| capability != "argument-path-folder-v1");
    source["rules"] = json!([row]);
    let error = CustomRules::from_yaml(&source.to_string()).err().unwrap();
    assert!(
        error.to_string().contains("argument-path-folder-v1"),
        "{error}"
    );
    for (pointer, value) in [
        ("/options/--config/relative_to", json!([])),
        ("/options/--config/relative_to", json!("--cwd")),
        ("/options/--config/relative_to", json!(["--cwd", "--cwd"])),
        ("/options/--config/relative_to", json!(["--folder"])),
        ("/options/--config/relative_to", json!(["--config"])),
        (
            "/options/--cwd",
            row["requirements"]["argument_paths"]["options"]["--config"].clone(),
        ),
        ("/grammar/unknown_options", json!("skip")),
        // A prefix word could take the folder option before it is parsed.
        ("/grammar/prefix", json!([{"glob":"*"}])),
        ("/grammar/prefix", json!(["--cwd=.."])),
    ] {
        let mut invalid = row.clone();
        *invalid["requirements"]["argument_paths"]
            .pointer_mut(pointer)
            .unwrap() = value.clone();
        assert!(document(&[invalid]).is_err(), "{pointer}: {value}");
    }
    // The folder needs its own check.
    let mut unchecked = row;
    unchecked["requirements"]["argument_paths"]["options"]
        .as_object_mut()
        .unwrap()
        .remove("-d");
    assert!(document(&[unchecked]).is_err());
}

#[test]
fn argument_paths_apply_makes_directory_options_once() {
    let root = assert_fs::TempDir::new().unwrap();
    let root = root.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("sub/sub")).unwrap();
    let inside = json!({"path":{"within":{"root":"project"}}});
    let evaluator = prepared(vec![json!({"id":"make","decision":"allow",
        "conditions":{"domain":"argv","executable":"make","arguments":{"kind":"any"}},
        "requirements":{"argument_paths":{
            "grammar":{"kind":"options","prefix":[],"flags":[],"values":["-C","--directory","-f"],"operands":false},
            "options":{"-C":inside,"--directory":inside,
                "-f":{"path":{"within":{"root":"project"}},"relative_to":["-C","--directory"]}}}},
        "on_unmet":{"decision":"ask"}})]);
    for (arguments, expected) in [
        (vec!["-C", "sub", "-f", "../Makefile"], Decision::Allow),
        (
            vec!["-C", "sub", "--directory=sub", "-f", "../../Makefile"],
            Decision::Allow,
        ),
        (vec!["-C", "sub", "-f", "../../Makefile"], Decision::Ask),
        (
            vec!["--directory=sub", "-f", "../../Makefile"],
            Decision::Ask,
        ),
    ] {
        let request = Request {
            executable: "make".into(),
            arguments: arguments.iter().map(|word| (*word).into()).collect(),
            cwd: root.to_string_lossy().into_owned(),
            project: root.to_string_lossy().into_owned(),
        };
        assert_eq!(
            evaluator.evaluate(&request).unwrap().decision,
            expected,
            "{arguments:?}"
        );
    }
}

#[test]
#[cfg(unix)]
fn argument_paths_check_a_linked_folder_both_ways_a_tool_may_join_it() {
    let root = assert_fs::TempDir::new().unwrap();
    let root = root.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("a/b/c")).unwrap();
    std::os::unix::fs::symlink(root.join("a/b/c"), root.join("link")).unwrap();
    let inside = json!({"path":{"within":{"root":"project"}}});
    let evaluator = prepared(vec![json!({"id":"linked","decision":"allow",
        "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}},
        "requirements":{"argument_paths":{
            "grammar":{"kind":"options","prefix":[],"flags":[],"values":["--cwd","--config"],"operands":false},
            "options":{"--cwd":inside,
                "--config":{"path":{"within":{"root":"project"}},"relative_to":["--cwd"]}}}},
        "on_unmet":{"decision":"ask"}})]);
    for (config, expected) in [
        ("acme.config.mjs", Decision::Allow),
        ("../acme.config.mjs", Decision::Allow),
        // Following the link stays inside; joining as text leaves the project.
        ("../../acme.config.mjs", Decision::Ask),
    ] {
        let request = Request {
            executable: "acme".into(),
            arguments: ["--cwd", "link", "--config", config]
                .map(str::to_owned)
                .to_vec(),
            cwd: root.to_string_lossy().into_owned(),
            project: root.to_string_lossy().into_owned(),
        };
        assert_eq!(
            evaluator.evaluate(&request).unwrap().decision,
            expected,
            "{config}"
        );
    }
}

#[test]
fn fallback_requirements_never_outrank_their_packs_regular_rules() {
    let root = assert_fs::TempDir::new().unwrap();
    let root = root.path().canonicalize().unwrap();
    let mut review = rule(json!({"kind":"any"}));
    review["id"] = json!("review");
    review["fallback"] = json!(true);
    review["requirements"] = json!({"argument_paths":{
        "grammar":{"kind":"options","prefix":[],"flags":[],"values":[],"operands":true,"unknown_options":"skip"},
        "operands":{"path":{"within":{"root":"read"}}}}});
    review["on_unmet"] = json!({"decision":"ask"});
    let mut global = rule(json!({"kind":"prefix","values":["global"]}));
    global["id"] = json!("global");
    global["decision"] = json!("ask");
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/tool","version":"1.0.0",
        "description":"Acme fallback ranking fixture","license":"MIT","maintainers":["Acme"],
        "engines":{"shield":env!("CARGO_PKG_VERSION")},
        "capabilities":["access-paths-v1","argument-paths-v1","argument-rules-v1","fallback-rules-v1","location-v1",
            "requirements-v1","structured-rules-v1","unknown-options-v1"],
        "rules":[review, global]});
    let evaluator = configuration::Evaluator::new(vec![(
        Scope::Project,
        configuration::Candidate::from_yaml(
            r#"{"schema_version":1,"packs":[{"id":"acme/tool","version":"1.0.0","path":"acme-tool.yml"}]}"#,
        )
        .unwrap()
        .capture(&[pack.to_string()], None)
        .unwrap(),
    )])
    .unwrap();
    let decide = |args: &[&str]| {
        let req = Request {
            executable: "acme".into(),
            arguments: args.iter().map(|a| (*a).into()).collect(),
            cwd: root.to_string_lossy().into_owned(),
            project: root.to_string_lossy().into_owned(),
        };
        evaluator.evaluate(&req).unwrap().decision
    };
    // Other forms keep the fallback's checked default.
    assert_eq!(decide(&["list", "example"]), Decision::Allow);
    assert_eq!(decide(&["list", "/"]), Decision::Ask);
    // The pack's own Ask rule decides the form it names, though the fallback's
    // requirement is met, as it does when the fallback has no requirement.
    assert_eq!(decide(&["global", "install", "example"]), Decision::Ask);
}

#[test]
fn argument_path_indices_check_selected_operands_and_fail_when_absent() {
    let root = assert_fs::TempDir::new().unwrap();
    let root = root.path().canonicalize().unwrap();
    let mut row = rule(json!({"kind":"any"}));
    row["requirements"] = json!({"argument_paths":{
        "grammar":{"kind":"options","prefix":[],"flags":[],"values":[],"operands":true,"parse":"stop_at_operand"},
        "operand_indices":[0],"operands":{"path":{"within":{"root":"project"}}}
    }});
    row["on_unmet"] = json!({"decision":"deny"});
    let source = document(std::slice::from_ref(&row)).unwrap();
    assert!(
        source["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("argument-path-indices-v1"))
    );
    // A selected but absent operand cannot pass vacuously. Without indices,
    // every operand is checked.
    for (indices, args, expected) in [
        (
            Some(json!([0])),
            vec!["check.mjs", "../output.json", "--flag"],
            Decision::Allow,
        ),
        (
            Some(json!([0])),
            vec!["../check.mjs", "status"],
            Decision::Deny,
        ),
        (Some(json!([0])), vec![], Decision::Deny),
        (
            Some(json!([1])),
            vec!["check.mjs", "../output.json"],
            Decision::Deny,
        ),
        (Some(json!([1])), vec!["check.mjs"], Decision::Deny),
        (None, vec!["check.mjs", "../output.json"], Decision::Deny),
        (None, vec!["check.mjs"], Decision::Allow),
    ] {
        let mut row = row.clone();
        let paths = row["requirements"]["argument_paths"]
            .as_object_mut()
            .unwrap();
        paths.remove("operand_indices");
        paths.extend(indices.map(|indices| ("operand_indices".into(), indices)));
        let evaluator = prepared(vec![row.clone()]);
        let restored = configuration::Evaluator::from_authenticated_compiled(
            evaluator.compiled_bytes().to_vec(),
        )
        .unwrap();
        let mut req = request(&args);
        req.cwd = root.to_string_lossy().into();
        req.project.clone_from(&req.cwd);
        for evaluator in [&evaluator, &restored] {
            assert_eq!(
                evaluator.evaluate(&req).unwrap().decision,
                expected,
                "{args:?} {row}"
            );
        }
    }
    for indices in [
        json!([]),
        json!([0, 0]),
        json!([-1]),
        json!([256]),
        json!(["0"]),
    ] {
        row["requirements"]["argument_paths"]["operand_indices"] = indices;
        assert!(document(std::slice::from_ref(&row)).is_err());
    }
}

#[test]
fn argument_path_indices_cannot_leave_dynamic_execution_inputs_unchecked() {
    let grammar = json!({"kind":"options","prefix":[],"flags":[],"values":[],"parse":"stop_at_operand",
        "operands":{"match":{"regex":".+"},"min":1,"max":256}});
    let mut row = rule(grammar.clone());
    row["trust_execution"] = json!(true);
    row["conditions"]["cwd"] = json!({"within":{"root":"project"}});
    row["conditions"]["argument_paths"] = json!({"grammar":grammar,"operand_indices":[0],
        "operands":{"kind":"file","path":{"within":{"root":"project"}}}});
    assert!(document(std::slice::from_ref(&row)).is_ok());
    let mut empty_default = row.clone();
    empty_default["conditions"]["arguments"]["optional_values"] = json!([]);
    assert!(document(&[empty_default]).is_ok());
    for indices in [json!([1]), json!([0, 1])] {
        row["conditions"]["argument_paths"]["operand_indices"] = indices;
        assert!(document(std::slice::from_ref(&row)).is_err());
    }
    row["conditions"]["argument_paths"]["operand_indices"] = json!([0]);
    // Declared flags carry no value, so the first operand is still the script.
    let mut grammar = grammar;
    grammar["flags"] = json!(["--check", "-q"]);
    let mut flags = row.clone();
    flags["conditions"]["arguments"] = grammar.clone();
    assert!(
        document(std::slice::from_ref(&flags)).is_err(),
        "the path check parses other flags"
    );
    flags["conditions"]["argument_paths"]["grammar"] = grammar.clone();
    assert!(document(&[flags]).is_ok());
    // A test runner prefix cannot use a first-file check to skip its other
    // test files, and an earlier option cannot carry unverified code.
    for (field, value) in [
        ("prefix", json!(["--test"])),
        ("values", json!(["--import"])),
        ("optional_values", json!(["--inspect"])),
        ("leading", json!({"flags":["--check"],"values":[]})),
        ("parse", json!("intermixed")),
    ] {
        let mut grammar = grammar.clone();
        grammar[field] = value;
        let mut row = row.clone();
        row["conditions"]["arguments"] = grammar.clone();
        row["conditions"]["argument_paths"]["grammar"] = grammar;
        assert!(document(&[row]).is_err(), "{field}");
    }
}

#[test]
fn a_refused_trusted_rule_names_the_condition_it_fails() {
    let mut trusted = rule(json!({"kind":"exact","values":["check"]}));
    trusted["trust_execution"] = json!(true);
    trusted["conditions"]["cwd"] = json!({"exact":{"root":"project"}});
    assert!(document(std::slice::from_ref(&trusted)).is_ok());
    let options =
        json!({"kind":"options","prefix":["check"],"flags":[],"values":[],"operands":true});
    let mut skipping = options.clone();
    skipping["unknown_options"] = json!("skip");
    for (field, value, expected) in [
        (
            "arguments",
            json!({"kind":"prefix","values":["check"]}),
            "arguments.kind: prefix accepts any trailing arguments",
        ),
        (
            "arguments",
            json!({"kind":"any"}),
            "arguments.kind: any accepts every argument",
        ),
        (
            "arguments",
            json!({"kind":"sequence","prefix":["check"],"rest":{"kind":"any"}}),
            "arguments.rest accepts any trailing arguments",
        ),
        (
            "arguments",
            options,
            "arguments.operands: true accepts any operands",
        ),
        (
            "arguments",
            skipping,
            "arguments.operands: true and arguments.unknown_options: skip accept any operands",
        ),
        (
            "arguments",
            json!({"kind":"sequence","prefix":[{"regex":"^check$"}],"rest":{"kind":"none"}}),
            "literal arguments.prefix tokens",
        ),
        (
            "arguments",
            json!({"kind":"exact","values":[]}),
            "names the operation",
        ),
        (
            "executable",
            json!({"regex":"^acme$"}),
            "literal conditions.executable",
        ),
        (
            "cwd",
            json!({"within":{"root":"read"}}),
            "conditions.cwd to be exact or within the project or write root",
        ),
    ] {
        let mut row = trusted.clone();
        row["conditions"][field] = value;
        let error = document(&[row]).unwrap_err().to_string();
        assert!(error.contains(expected), "{expected}: {error}");
        assert_eq!(
            error.contains("sequence with rest.kind none or each"),
            expected.contains("accept"),
            "{error}"
        );
    }
    trusted["decision"] = json!("ask");
    let error = document(&[trusted]).unwrap_err().to_string();
    assert!(error.contains("requires decision: allow"), "{error}");
}

#[test]
fn a_trusted_executable_pattern_needs_a_checked_writable_folder() {
    let location = json!({"path":{"within":{"root":"project"}},
        "marker":{"file":"pyvenv.cfg","levels_above":2},"resolve":"folder"});
    let mut trusted = rule(json!({"kind":"exact","values":["tools/check.py"]}));
    trusted["trust_execution"] = json!(true);
    trusted["conditions"]["executable"] = json!({"regex":".*/bin/python3?"});
    trusted["conditions"]["cwd"] = json!({"within":{"root":"project"}});
    assert!(document(std::slice::from_ref(&trusted)).is_err());

    let mut required = trusted.clone();
    required["requirements"] = json!({"executable_location":location});
    required["on_unmet"] = json!({"decision":"ask"});
    trusted["conditions"]["executable_location"] = location;
    let mut schema = json!({"$defs":crate::policy::model::schema::definitions(),
        "$ref":"#/$defs/rule_custom"});
    schema["$defs"]["normalized_input"] = json!({"type":"object"});
    for row in [&trusted, &required] {
        canonic_mcp_kit::schema::validate(&schema, row).unwrap();
        let mut source = document(std::slice::from_ref(row)).unwrap();
        let capabilities = source["capabilities"].as_array_mut().unwrap();
        for name in ["executable-location-v1", "executable-location-v2"] {
            assert!(capabilities.contains(&json!(name)), "{name}");
        }
        capabilities.retain(|name| name != "executable-location-v2");
        assert!(CustomRules::from_yaml(&source.to_string()).is_err());
    }

    for (pointer, value) in [
        // The agent can't have written or reviewed a folder it may only read.
        (
            "/conditions/executable_location/path/within/root",
            json!("read"),
        ),
        ("/conditions/executable_location/resolve", json!("file")),
        // A launcher rule trusts whatever program its operand names.
        (
            "/conditions/arguments",
            json!({"kind":"options","prefix":[],"flags":[],"values":[],
                "parse":"stop_at_operand","operands":true}),
        ),
    ] {
        let mut row = trusted.clone();
        *row.pointer_mut(pointer).unwrap() = value;
        assert!(document(&[row]).is_err(), "{pointer}");
    }
    let mut inline = trusted.clone();
    inline.as_object_mut().unwrap().remove("trust_execution");
    inline["trust_inline_code"] = json!(true);
    assert!(document(&[inline]).is_err());

    // `resolve` needs the second capability in an Ask rule too.
    let mut ask = trusted;
    ask.as_object_mut().unwrap().remove("trust_execution");
    ask["decision"] = json!("ask");
    let source = document(&[ask]).unwrap();
    let capabilities = source["capabilities"].as_array().unwrap();
    assert!(capabilities.contains(&json!("executable-location-v2")));
}

#[test]
#[cfg(unix)]
fn argument_paths_follow_symlinks_and_preserve_native_component_order() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::fs::create_dir(outside.path().join("nested")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("nested"), root.join("escape")).unwrap();
    let evaluator = prepared(vec![
        json!({"id":"paths","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}},"requirements":{"argument_paths":{"grammar":{"kind":"options","prefix":[],"flags":[],"values":["--output"],"operands":true},"options":{"--output":{"path":{"within":{"root":"project"}}}},"operands":{"path":{"within":{"root":"project"}}}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let mut req = Request {
        executable: "acme".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (args, expected) in [
        (vec!["src/new.rs"], Decision::Allow),
        (vec!["--output=escape/new.rs"], Decision::Deny),
        (vec!["escape/../new.rs"], Decision::Deny),
        (vec!["src/new.rs", "escape/read.rs"], Decision::Deny),
    ] {
        req.arguments = args.iter().map(|a| (*a).into()).collect();
        assert_eq!(
            evaluator.evaluate(&req).unwrap().decision,
            expected,
            "{args:?}"
        );
    }
}

fn evaluate(row: Value, args: &[&str]) -> Value {
    let c = custom(vec![row]);
    json!(crate::policy::evaluate(&[], Some(&c), &request(args)).unwrap())
}
fn prepared(rows: Vec<Value>) -> configuration::Evaluator {
    let mut source = document(&rows).unwrap();
    source["rules"] = Value::Array(rows);
    let source = source.to_string();
    let snapshot = configuration::Candidate::from_yaml(
        r#"{"schema_version":1,"packs":[],"rules":"rules.yml"}"#,
    )
    .unwrap()
    .capture(&[], Some(&source))
    .unwrap();
    configuration::Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap()
}

#[test]
fn documents_require_metadata_and_refuse_unknown_fields_and_source_nulls() {
    for source in [
        r#"{"schema_version":1,"rules":[]}"#,
        r#"{"schema_version":1,"kind":"custom","capabilities":["structured-rules-v1"],"rules":[],"scope":"project"}"#,
    ] {
        assert!(CustomRules::from_yaml(source).is_err());
    }
    for field in [
        "requirements",
        "on_unmet",
        "guidance",
        "reason",
        "expires_at",
    ] {
        let mut row = rule(json!({"kind":"any"}));
        row[field] = Value::Null;
        assert!(document(&[row]).is_err(), "{field}");
    }
    let source = document(&[rule(json!({"kind":"any"}))]).unwrap();
    let mut missing = source.clone();
    missing["capabilities"] = json!(["structured-rules-v1"]);
    assert!(CustomRules::from_yaml(&missing.to_string()).is_err());
    let mut duplicate = source.clone();
    duplicate["capabilities"] = json!([
        "structured-rules-v1",
        "argument-rules-v1",
        "argument-rules-v1"
    ]);
    assert!(CustomRules::from_yaml(&duplicate.to_string()).is_err());
    assert!(CustomRules::from_yaml("schema_version: 1\nkind: custom\ncapabilities: [structured-rules-v1]\nrules: &rules []\n").is_err());
    assert!(CustomRules::from_yaml(r#"{"schema_version":1,"schema_version":1,"kind":"custom","capabilities":["structured-rules-v1"],"rules":[]}"#).is_err());
}

#[test]
fn sequences_preserve_tokens_and_regex_boundaries() {
    let row = rule(
        json!({"kind":"sequence","prefix":[{"regex":"get|describe"},{"one_of":["json","text"]}],"rest":{"kind":"each","match":{"glob":"*.report"},"min":1,"max":2}}),
    );
    for (args, decision) in [
        (vec!["get", "json", "a.report"], "allow"),
        (vec!["describe", "text", ".report", "b.report"], "allow"),
        (vec!["get-more", "json", "a.report"], "ask"),
        (vec!["get json", "a.report"], "ask"),
        (vec!["get", "json"], "ask"),
        (vec!["get", "json", "nested/a.report"], "ask"),
    ] {
        assert_eq!(evaluate(row.clone(), &args)["decision"], decision);
    }
}

#[test]
fn requirements_emit_real_failures_and_candidate_only_guidance() {
    let row = json!({"id":"readonly","decision":"allow","conditions":{"domain":"argv","executable":"acme"},"requirements":{"arguments":{"kind":"options","prefix":[],"flags":["--read-only"],"values":["--user"],"operands":false,"require_all":["--read-only"]}},"on_unmet":{"decision":"deny","message":"Use the required read-only option.","alternatives":["Add --read-only and submit a revised request."]}});
    assert_eq!(evaluate(row.clone(), &["--read-only"])["decision"], "allow");
    for args in [
        &[][..],
        &["--user", "--read-only"][..],
        &["--", "--read-only"][..],
    ] {
        let result = evaluate(row.clone(), args);
        assert_eq!(result["decision"], "deny");
        assert!(
            result["requirement_checks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["code"] == "required_option_missing")
        );
        assert_eq!(result["guidance"][0]["candidate_only"], true);
        assert_eq!(result["matches"][0]["branch"], "unmet");
    }
    let mut out_of_scope = request(&[]);
    out_of_scope.executable = "other".into();
    let c = custom(vec![row]);
    let result = json!(crate::policy::evaluate(&[], Some(&c), &out_of_scope).unwrap());
    assert_eq!(result["decision"], "ask");
    assert_eq!(result["guidance"], json!([]));
}

#[test]
fn options_have_explicit_arity_repetition_phases_and_separators() {
    let options = json!({"kind":"options","leading":{"flags":["-v"],"values":["--region"]},"prefix":["inspect"],"flags":["-a","-b"],"values":[{"name":"--format","match":{"one_of":["json","text"]},"repeat":"forbid"},"-o"],"optional_values":["--color"],"operands":false,"require_all":["--format"]});
    let row = rule(options);
    for args in [
        vec![
            "-v",
            "--region",
            "ca",
            "inspect",
            "-ab",
            "--format=json",
            "-ovalue",
        ],
        vec!["inspect", "--format", "text", "--color"],
        vec!["inspect", "--format=text", "--color=always"],
    ] {
        assert_eq!(evaluate(row.clone(), &args)["decision"], "allow");
    }
    for args in [
        vec!["inspect", "--format=json", "--format=text"],
        vec!["inspect", "--format=xml"],
        vec!["--unknown", "inspect", "--format=json"],
        vec!["inspect", "--format=json", "--", "-a"],
        vec!["inspect", "--format=json", "--color", "always"],
    ] {
        assert_eq!(evaluate(row.clone(), &args)["decision"], "ask");
    }
    let store = crate::policy::rules::patterns::Store::default();
    let parsed = argument_rules::matches(
        &row["conditions"]["arguments"],
        &["-v", "inspect", "--format=json"].map(String::from),
        &store,
    )
    .unwrap();
    assert_eq!((parsed.records[0].index, parsed.records[0].phase), (0, 0));
    assert_eq!((parsed.records[1].index, parsed.records[1].phase), (2, 1));
}

#[test]
fn prepared_patterns_match_unicode_boundaries_and_glob_byte_semantics() {
    for (selector, value, allowed) in [
        (json!({"regex":r"\b\p{L}+\b"}), "Éclair", true),
        (json!({"regex":"(?m:get|describe)"}), "get\ndescribe", false),
        (json!({"glob":"?"}), "é", false),
        (json!({"glob":"??"}), "é", true),
        (json!({"glob":"**/report"}), "a/b/report", true),
        (json!({"glob":"**/report"}), "report", true),
        (json!({"glob":"**"}), "a/b/report", true),
        (json!({"glob":"dir/**"}), "dir/a/b", true),
        (json!({"glob":"dir/**"}), "dir", false),
        (json!({"glob":"dir/**/report"}), "dir/report", true),
        (json!({"glob":"dir/**/report"}), "dir/a/report", true),
        (json!({"glob":"{**/report,notes}"}), "a/report", true),
        (json!({"glob":"{dir/**,notes}"}), "dir/a/b", true),
        (json!({"glob":"{[ab],c}"}), "a", true),
        (json!({"glob":"{a,[bc]}"}), "c", true),
        (json!({"glob":"{[]**],c}"}), "*", true),
        (json!({"glob":"{[!]*],c}"}), "a", true),
        (json!({"glob":"[*][*]"}), "**", true),
    ] {
        let row = rule(json!({"kind":"sequence","prefix":[selector],"rest":{"kind":"none"}}));
        let c = custom(vec![row]);
        let expected =
            json!(crate::policy::evaluate_selected(&[], &[&c], &request(&[value])).unwrap());
        let plan = Plan::compile(vec![], Some(c), json!({})).unwrap();
        assert_eq!(
            &plan.bytes()[..8],
            crate::policy::resolution::compiled::FORMAT.as_bytes()
        );
        let restored = Plan::load_authenticated(plan.bytes().to_vec()).unwrap();
        let actual = json!(
            restored
                .evaluate(&request(&[value]), &|| Ok(()), true, true)
                .unwrap()
        );
        assert_eq!(actual, expected);
        assert_eq!(actual["decision"], if allowed { "allow" } else { "ask" });
    }
    for source in [
        "a{,b}",
        "a{b,}",
        "[unclosed",
        "{a,{b,c}}",
        "{[ab],}",
        "{,[ab]}",
        "a**b",
        "***",
        "***/report",
        "dir/***",
        "dir/**suffix",
        "prefix**/report",
        "{a**b,c}",
        "{**,c}",
        "{a,**}",
        "{[]**],}",
    ] {
        let row =
            rule(json!({"kind":"sequence","prefix":[{"glob":source}],"rest":{"kind":"none"}}));
        assert!(CustomRules::from_yaml(&document(&[row]).unwrap().to_string()).is_err());
    }
    // Unbalanced groups would escape the full-field anchors once wrapped.
    for source in ["(?=x)", r"(x)\1", "x)|(?s:.*", "a)|(b", ")(", "x)|.*|(y"] {
        let row =
            rule(json!({"kind":"sequence","prefix":[{"regex":source}],"rest":{"kind":"none"}}));
        assert!(CustomRules::from_yaml(&document(&[row]).unwrap().to_string()).is_err());
    }
}

#[test]
fn cache_scope_index_keeps_unmet_arguments() {
    let row = json!({"id":"required","decision":"allow","conditions":{"domain":"argv","executable":"acme"},"requirements":{"arguments":{"kind":"exact","values":["safe"]}},"on_unmet":{"decision":"deny","message":"Use the exact safe operation."}});
    let evaluator = prepared(vec![row]);
    assert_eq!(
        evaluator.evaluate(&request(&["unsafe"])).unwrap().decision,
        Decision::Deny
    );
    assert_eq!(
        evaluator.evaluate(&request(&["safe"])).unwrap().decision,
        Decision::Allow
    );
    let restored =
        configuration::Evaluator::from_authenticated_compiled(evaluator.compiled_bytes().to_vec())
            .unwrap();
    assert_eq!(
        restored.evaluate(&request(&["unsafe"])).unwrap().decision,
        Decision::Deny
    );
}

#[test]
fn expiry_uses_actual_instants_and_clock_failure_blocks() {
    assert!(timestamp("2028-02-29T12:00:00.123456789Z").is_some());
    for invalid in [
        "0000-02-29T12:00:00Z",
        "2027-02-29T12:00:00Z",
        "2028-02-29T12:00:60Z",
        "2028-02-29T12:00:00.Z",
    ] {
        assert!(timestamp(invalid).is_none());
    }
    let mut row = rule(json!({"kind":"any"}));
    row["expires_at"] = json!("2000-01-01T00:00:00.1Z");
    assert_eq!(evaluate(row, &[])["decision"], "ask");
}

#[test]
fn typed_mcp_field_negation_matches_only_present_unequal_json_values() {
    let row = json!({"id":"override","decision":"deny","conditions":{"domain":"mcp","server":"acme","tool":"build","fields":{"/env":{"not":{"exact":{}}}}}});
    let source = document(std::slice::from_ref(&row)).unwrap();
    for capability in [FIELD_NEGATION, NEGATED_SELECTORS] {
        assert!(
            source["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(capability))
        );
        let mut missing = source.clone();
        missing["capabilities"]
            .as_array_mut()
            .unwrap()
            .retain(|value| value != capability);
        assert!(CustomRules::from_yaml(&missing.to_string()).is_err());
    }
    let evaluator = prepared(vec![row]);
    let restored =
        configuration::Evaluator::from_authenticated_compiled(evaluator.compiled_bytes().to_vec())
            .unwrap();
    let context = Context {
        cwd: request(&[]).cwd,
        environment: None,
        working_files: None,
    };
    for (arguments, expected) in [
        (json!({}), "ask"),
        (json!({"env":{}}), "ask"),
        (json!({"env":{"PATH":"/acme/bin"}}), "deny"),
        (json!({"env":null}), "deny"),
        (json!({"env":[]}), "deny"),
        (json!({"env":false}), "deny"),
    ] {
        let input = Input::Mcp {
            server: "acme".into(),
            tool: "build".into(),
            arguments,
            connection: None,
            original_input: json!({}),
        };
        for candidate in [&evaluator, &restored] {
            let result = candidate
                .evaluate_normalized(
                    &input,
                    &context,
                    &context.cwd,
                    None,
                    &crate::evidence::now(),
                    &|| Ok(()),
                )
                .unwrap();
            assert_eq!(result["decision"], expected);
        }
    }
    let fields = json!({"/inline":{"not":{"exact":null}}});
    assert!(!crate::policy::matches_mcp_fields(&fields, &json!({})).unwrap());
    assert!(!crate::policy::matches_mcp_fields(&fields, &json!({"inline":null})).unwrap());
    assert!(crate::policy::matches_mcp_fields(&fields, &json!({"inline":{}})).unwrap());
    let nested = json!({"/overrides/launch_env":{"not":{"exact":{}}}});
    for absent in [
        json!({}),
        json!({"overrides":{}}),
        json!({"overrides":{"launch_env":{}}}),
    ] {
        assert!(!crate::policy::matches_mcp_fields(&nested, &absent).unwrap());
    }
    assert!(
        crate::policy::matches_mcp_fields(
            &nested,
            &json!({"overrides":{"launch_env":{"NODE_OPTIONS":"--require=/acme/init.cjs"}}})
        )
        .unwrap()
    );
    for invalid in [
        json!({"not":{}}),
        json!({"not":{"text":"x"}}),
        json!({"not":{"not":{"exact":{}}}}),
        json!({"not":{"exact":{},"text":"x"}}),
        json!({"not":{"exact":{}} ,"exact":{}}),
    ] {
        assert!(crate::policy::validate_mcp_fields(&json!({"/env":invalid})).is_err());
    }
    let literal = json!({"id":"literal","decision":"deny","conditions":{"domain":"mcp","server":"acme","tool":"build","fields":{"/env":{"not":{"exact":{"regex":"literal","fields":{"/x":{"not":{"exact":{}}}}}}}}}});
    assert_eq!(
        document(&[literal]).unwrap()["capabilities"],
        json!([
            "field-negation-v1",
            "negated-selectors-v1",
            "structured-rules-v1"
        ])
    );
}

#[test]
fn a_home_path_in_listed_mcp_arguments_matches_the_absolute_path_and_nothing_else() {
    let listed = json!({"kind":"mcp","program":"~/.local/bin/acme","args":["serve"],
        "mounts":[{"path":"~/acme"}]});
    let evaluator = prepared(vec![
        json!({"id":"connect","decision":"allow","conditions":{
        "domain":"mcp","server":"host:acme","tool":"connect","arguments":listed}}),
    ]);
    let home = std::env::home_dir().unwrap();
    let in_home = |path: &str| {
        let mut absolute = home.clone();
        absolute.extend(path.split('/'));
        absolute.to_str().unwrap().to_owned()
    };
    let absolute = json!({"kind":"mcp","program":in_home(".local/bin/acme"),"args":["serve"],
        "mounts":[{"path":in_home("acme")}]});
    let with = |name: &str, value: Value| {
        let mut arguments = absolute.clone();
        arguments[name] = value;
        arguments
    };
    for environment in [
        None,
        Some(std::collections::BTreeMap::from([(
            "HOME".to_owned(),
            home.to_str().unwrap().to_owned(),
        )])),
    ] {
        let context = Context {
            cwd: request(&[]).cwd,
            environment,
            working_files: None,
        };
        for (arguments, expected) in [
            (absolute.clone(), "allow"),
            (listed.clone(), "allow"),
            (with("program", json!(in_home(".local/bin/other"))), "ask"),
            (with("program", json!("/srv/acme/.local/bin/acme")), "ask"),
            (with("program", json!("acme")), "ask"),
            (with("args", json!(["serve", "--all"])), "ask"),
            (with("env", json!({})), "ask"),
            (with("root", json!("/srv/acme")), "ask"),
        ] {
            let input = Input::Mcp {
                server: "host:acme".into(),
                tool: "connect".into(),
                arguments,
                connection: None,
                original_input: json!({}),
            };
            let result = evaluator
                .evaluate_normalized(
                    &input,
                    &context,
                    &context.cwd,
                    None,
                    &crate::evidence::now(),
                    &|| Ok(()),
                )
                .unwrap();
            assert_eq!(result["decision"], expected, "{}", json!(input));
        }
    }
}

#[test]
fn typed_mcp_fields_distinguish_missing_null_and_unlisted_fields() {
    let row = json!({"id":"publish","decision":"allow","conditions":{"domain":"mcp","server":{"glob":"acme-*"},"tool":"publish"},"requirements":{"fields":{"/force":{"exact":false},"/label":{"text":{"regex":"[a-z]+"}}}},"on_unmet":{"decision":"deny","message":"Use ordinary publication with a lowercase label."}});
    let evaluator = prepared(vec![row]);
    let context = Context {
        cwd: request(&[]).cwd,
        environment: None,
        working_files: None,
    };
    for (args, decision) in [
        (
            json!({"force":false,"label":"release","extra":true}),
            "allow",
        ),
        (json!({"force":null,"label":"release"}), "deny"),
        (json!({"label":"release"}), "deny"),
        (json!({"force":false,"label":"Release"}), "deny"),
    ] {
        let input = Input::Mcp {
            server: "acme-publish".into(),
            tool: "publish".into(),
            arguments: args,
            connection: None,
            original_input: json!({}),
        };
        let result = evaluator
            .evaluate_normalized(
                &input,
                &context,
                &context.cwd,
                None,
                &crate::evidence::now(),
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(result["decision"], decision);
    }
}

#[test]
fn mcp_field_paths_check_physical_roots_and_require_observation() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), root.join("escape")).unwrap();
    let row = json!({"id":"paths","decision":"allow",
        "conditions":{"domain":"mcp","server":"acme","tool":"create"},
        "requirements":{"field_paths":{"/path":{"path":{"within":{"root":"write"},"exclude":[{"root":"project","path":".shield"}]}}}},
        "on_unmet":{"decision":"ask"}});
    let source = document(std::slice::from_ref(&row)).unwrap();
    assert!(
        source["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("field-paths-v1"))
    );
    let evaluator = prepared(vec![row.clone()]);
    let restored =
        configuration::Evaluator::from_authenticated_compiled(evaluator.compiled_bytes().to_vec())
            .unwrap();
    let context = Context {
        cwd: root.to_string_lossy().into_owned(),
        environment: None,
        working_files: None,
    };
    for (arguments, expected) in [
        (json!({"path":"new/file"}), "ask"),
        (json!({"path":root.join("new/file")}), "allow"),
        (json!({"path":outside.path().join("file")}), "ask"),
        (json!({"path":"../outside"}), "ask"),
        (json!({"path":".shield/config.yml"}), "ask"),
        (json!({"path":null}), "ask"),
        (json!({}), "ask"),
        (json!({"path":""}), "ask"),
        #[cfg(unix)]
        (json!({"path":"escape/new"}), "ask"),
        #[cfg(unix)]
        (json!({"path":"escape/../new"}), "ask"),
    ] {
        let input = Input::Mcp {
            server: "acme".into(),
            tool: "create".into(),
            arguments,
            connection: None,
            original_input: json!({}),
        };
        for candidate in [&evaluator, &restored] {
            let result = candidate
                .evaluate_normalized(
                    &input,
                    &context,
                    &context.cwd,
                    None,
                    &crate::evidence::now(),
                    &|| Ok(()),
                )
                .unwrap();
            assert_eq!(result["decision"], expected);
        }
    }
    for pointer in ["bad", "/bad~2pointer"] {
        let mut invalid = row.clone();
        invalid["requirements"]["field_paths"] =
            json!({pointer:{"path":{"within":{"root":"write"}}}});
        assert!(document(&[invalid]).is_err());
    }
    check_project_relative_field_paths(&root, &row);
    let mut missing = source;
    missing["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "field-paths-v1");
    assert!(CustomRules::from_yaml(&missing.to_string()).is_err());
}

#[test]
fn mcp_field_path_arrays_check_every_present_path_within_a_bound() {
    let root = assert_fs::TempDir::new().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let row = json!({"id":"paths","decision":"allow",
        "conditions":{"domain":"mcp","server":"acme","tool":"upload"},
        "requirements":{"field_paths":{"/items":{"each":"/path","path":{"within":{"root":"read"}}}}},
        "on_unmet":{"decision":"ask"}});
    let mut source = document(std::slice::from_ref(&row)).unwrap();
    assert!(
        source["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("field-path-arrays-v1"))
    );
    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "field-path-arrays-v1");
    assert!(CustomRules::from_yaml(&source.to_string()).is_err());

    let evaluator = prepared(vec![row]);
    let context = Context {
        cwd: root_path.to_string_lossy().into_owned(),
        environment: None,
        working_files: None,
    };
    let text = json!({"text":"fixture"});
    let mut mixed = vec![text.clone(); 127];
    mixed.push(json!({"path":root_path.join("allowed.txt")}));
    let allowed = json!(mixed);
    mixed[127]["path"] = json!(outside.path().join("unapproved.txt"));
    for (arguments, expected) in [
        (json!({"items":vec![text.clone(); 128]}), "allow"),
        (json!({"items":allowed}), "allow"),
        (json!({"items":mixed}), "ask"),
        (json!({"items":vec![text; 129]}), "ask"),
        (json!({"items":[{"path":null}]}), "ask"),
        (json!({"items":{}}), "ask"),
        (json!({}), "ask"),
    ] {
        let input = Input::Mcp {
            server: "acme".into(),
            tool: "upload".into(),
            arguments,
            connection: None,
            original_input: json!({}),
        };
        let result = evaluator
            .evaluate_normalized(
                &input,
                &context,
                &context.cwd,
                None,
                &crate::evidence::now(),
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(result["decision"], expected);
    }
}

#[test]
fn argument_path_git_file_opt_in_is_declared_and_bounded() {
    let grammar =
        json!({"kind":"options","prefix":[],"flags":[],"values":["--git-dir"],"operands":true});
    let selection = json!({"path":{"within":{"root":"project"}},"accept":"verified_main_checkout"});
    let row = |selection: &Value| {
        json!({"id":"git","decision":"allow","conditions":{"domain":"argv","executable":"git",
            "arguments":{"kind":"any"}},"requirements":{"argument_paths":{"grammar":grammar,
            "options":{"--git-dir":selection}}},"on_unmet":{"decision":"ask"}})
    };
    let mut source = document(&[row(&selection)]).unwrap();
    assert!(CustomRules::from_yaml(&source.to_string()).is_ok());
    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "argument-path-git-file-v1");
    assert!(CustomRules::from_yaml(&source.to_string()).is_err());
    // The opt-in names one Git directory, not a tree or a file kind.
    for change in [
        json!({"recursive":true}),
        json!({"kind":"file"}),
        json!({"accept":"main_checkout"}),
    ] {
        let mut invalid = selection.clone();
        for (key, value) in change.as_object().unwrap() {
            invalid[key] = value.clone();
        }
        assert!(document(&[row(&invalid)]).is_err(), "{change}");
    }
}

#[test]
fn mcp_field_path_main_checkout_opt_in_is_declared_and_bounded() {
    let root = assert_fs::TempDir::new().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let selection = json!({"absolute":true,"accept":"verified_main_checkout",
        "path":{"within":{"root":"read"}}});
    let row = json!({"id":"status","decision":"allow",
        "conditions":{"domain":"mcp","server":"acme","tool":"status"},
        "requirements":{"field_paths":{"/project":selection}},
        "on_unmet":{"decision":"ask"}});
    let mut source = document(std::slice::from_ref(&row)).unwrap();
    assert!(
        source["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("field-path-main-checkout-v1"))
    );
    assert!(CustomRules::from_yaml(&source.to_string()).is_ok());
    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "field-path-main-checkout-v1");
    assert!(CustomRules::from_yaml(&source.to_string()).is_err());

    // The opt-in names only Gate's explicit project directory.
    for (pointer, change) in [
        ("/path", json!({})),
        ("/project", json!({"recursive":true})),
        ("/project", json!({"accept":"main_checkout"})),
        ("/project", json!({"each":""})),
    ] {
        let mut invalid = selection.clone();
        for (key, value) in change.as_object().unwrap() {
            invalid[key] = value.clone();
        }
        let mut row = row.clone();
        row["requirements"]["field_paths"] = json!({pointer:invalid});
        assert!(document(&[row]).is_err(), "{pointer} {change}");
    }

    // Without a verified Gate connection the opt-in proves nothing.
    let evaluator = prepared(vec![row]);
    let context = Context {
        cwd: root_path.to_string_lossy().into_owned(),
        environment: None,
        working_files: None,
    };
    for (project, expected) in [
        (root_path.clone(), "allow"),
        (outside.path().canonicalize().unwrap(), "ask"),
    ] {
        let input = Input::Mcp {
            server: "acme".into(),
            tool: "status".into(),
            arguments: json!({"project":project}),
            connection: None,
            original_input: json!({}),
        };
        let result = evaluator
            .evaluate_normalized(
                &input,
                &context,
                &context.cwd,
                None,
                &crate::evidence::now(),
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(result["decision"], expected);
    }
}

fn check_project_relative_field_paths(root: &std::path::Path, row: &Value) {
    // A server launched at the project root does not follow the agent into
    // its current subfolder. Preserve that coordinate system explicitly.
    let child = root.join("child");
    std::fs::create_dir(&child).unwrap();
    let child_context = Context {
        cwd: child.to_string_lossy().into_owned(),
        environment: None,
        working_files: None,
    };
    for absolute in [false, true] {
        let mut anchored = row.clone();
        anchored["requirements"]["field_paths"]["/path"]["relative_to"] = json!("project");
        anchored["requirements"]["field_paths"]["/path"]["absolute"] = json!(absolute);
        let evaluator = prepared(vec![anchored]);
        for (path, expected) in [
            (json!("new/file"), if absolute { "ask" } else { "allow" }),
            (json!(root.join("new/file")), "allow"),
            (json!("../file"), "ask"),
            #[cfg(unix)]
            (json!("escape/file"), "ask"),
        ] {
            let input = Input::Mcp {
                server: "acme".into(),
                tool: "create".into(),
                arguments: json!({"path":path}),
                connection: None,
                original_input: json!({}),
            };
            let result = evaluator
                .evaluate_normalized(
                    &input,
                    &child_context,
                    root.to_str().unwrap(),
                    None,
                    &crate::evidence::now(),
                    &|| Ok(()),
                )
                .unwrap();
            assert_eq!(result["decision"], expected);
        }
    }
}

#[test]
fn mcp_field_evidence_omits_sensitive_expected_values() {
    let expected = "tok-acme-sensitive-fixture";
    let context = Context {
        cwd: request(&[]).cwd,
        environment: None,
        working_files: None,
    };
    for constraint in [
        json!({"exact":expected}),
        json!({"text":{"exact":expected}}),
    ] {
        for (pointer, arguments, sensitive) in [
            (
                "/credentials/token",
                json!({"credentials":{"token":"different"}}),
                true,
            ),
            (
                "/credentials/password",
                json!({"credentials":{"password":"different"}}),
                true,
            ),
            ("/token/0", json!({"token":["different"]}), true),
            (
                "/credential~1store/token",
                json!({"credential/store":{"token":"different"}}),
                true,
            ),
            (
                "/credentials/region",
                json!({"credentials":{"region":"different"}}),
                false,
            ),
        ] {
            let row = json!({"id":"field","decision":"allow",
                "conditions":{"domain":"mcp","server":"acme","tool":"inspect"},
                "requirements":{"fields":{pointer:constraint}},"on_unmet":{"decision":"deny"}});
            let input = Input::Mcp {
                server: "acme".into(),
                tool: "inspect".into(),
                arguments,
                connection: None,
                original_input: json!({}),
            };
            let result = prepared(vec![row])
                .evaluate_normalized(
                    &input,
                    &context,
                    &context.cwd,
                    None,
                    &crate::evidence::now(),
                    &|| Ok(()),
                )
                .unwrap();
            assert_eq!(result["decision"], "deny");
            let field = &result["explanation"]["requirement_checks"][0]["evidence"]["fields"][0];
            assert_eq!(field["pointer"], pointer);
            assert_eq!(field.get("expected").is_none(), sensitive, "{result}");
            if sensitive {
                assert!(!result.to_string().contains(expected), "{result}");
                let message = crate::agent_message::detail(&result["explanation"]).unwrap();
                assert!(message.contains(pointer), "{message}");
                assert!(!message.contains(expected), "{message}");
            } else {
                assert_eq!(field["expected"], constraint);
            }
        }
    }
    // This spelling is already rejected at admission; slash-separated terminal
    // names above were admitted and need evidence-level protection as well.
    let rejected: Rule = serde_json::from_value(json!({"id":"field","decision":"allow",
        "conditions":{"domain":"mcp","server":"acme","tool":"inspect"},
        "requirements":{"fields":{"/effective/env/API_TOKEN":{"exact":expected}}},
        "on_unmet":{"decision":"deny"}}))
    .unwrap();
    assert!(rejected.validate().is_err());
}

fn evaluate_argv(evaluator: &configuration::Evaluator, args: &[&str], context: &Context) -> Value {
    let input = Input::Argv {
        executable: "acme".into(),
        arguments: args.iter().map(|s| (*s).into()).collect(),
        original_input: json!({}),
    };
    evaluator
        .evaluate_normalized(
            &input,
            context,
            &context.cwd,
            None,
            &crate::evidence::now(),
            &|| Ok(()),
        )
        .unwrap()
}

#[test]
fn met_branch_ranks_exact_context_split_across_conditions_and_requirements() {
    let exact = json!({"kind":"exact","values":["read"]});
    let mut scoped = rule(exact.clone());
    scoped["id"] = json!("scoped");
    scoped["requirements"] =
        json!({"cwd":{"exact":{"root":"project"}},"environment":{"exact":{"ACME":"1"}}});
    scoped["on_unmet"] = json!({"decision":"ask"});
    let mut broad = rule(exact);
    broad["id"] = json!("broad");
    broad["decision"] = json!("deny");
    let evaluator = prepared(vec![scoped, broad]);
    let mut context = Context {
        cwd: request(&[]).cwd,
        environment: Some(std::collections::BTreeMap::from([(
            "ACME".into(),
            "1".into(),
        )])),
        working_files: None,
    };
    assert_eq!(
        evaluate_argv(&evaluator, &["read"], &context)["decision"],
        "allow"
    );
    context.environment = Some(std::collections::BTreeMap::new());
    assert_eq!(
        evaluate_argv(&evaluator, &["read"], &context)["decision"],
        "deny"
    );
}

#[test]
fn environment_variable_names_are_data_not_predicate_keys() {
    let context = |name: &str, value: &str| Context {
        cwd: request(&[]).cwd,
        environment: Some(std::collections::BTreeMap::from([(
            name.into(),
            value.into(),
        )])),
        working_files: None,
    };
    for (name, selector, capability, matching, other) in [
        ("regex", json!("a("), None, "a(", "a"),
        ("glob", json!("*"), None, "*", "a"),
        (
            "exact",
            json!({"glob":"acme-*"}),
            Some("glob-v1"),
            "acme-1",
            "other",
        ),
        (
            "context",
            json!({"regex":"^v[0-9]$"}),
            Some("regex-v1"),
            "v1",
            "v10",
        ),
    ] {
        let mut row = rule(json!({"kind":"exact","values":["read"]}));
        row["conditions"]["environment"] = json!({"fields":{name:selector}});
        let capabilities = document(std::slice::from_ref(&row)).unwrap()["capabilities"].clone();
        for pattern in ["regex-v1", "glob-v1"] {
            assert_eq!(
                capabilities.as_array().unwrap().contains(&json!(pattern)),
                capability == Some(pattern),
                "{name}: {capabilities}"
            );
        }
        let evaluator = prepared(vec![row]);
        for (value, decision) in [(matching, "allow"), (other, "ask")] {
            assert_eq!(
                evaluate_argv(&evaluator, &["read"], &context(name, value))["decision"],
                decision,
                "{name}={value}"
            );
        }
    }
}

#[test]
fn web_rules_parse_url_authority_and_typed_fields() {
    let row = json!({"id":"reports","decision":"allow","conditions":{"domain":"web","action":"fetch"},"requirements":{"url":{"schemes":["https"],"hosts":["api.example.com"],"ports":[443],"path":{"prefix":"/reports/"}},"method":"GET"},"on_unmet":{"decision":"deny"}});
    for (field, empty) in [
        ("ports", json!([])),
        ("hosts", json!([])),
        ("schemes", json!([])),
    ] {
        let mut invalid = row.clone();
        invalid["requirements"]["url"][field] = empty;
        assert!(document(&[invalid]).is_err(), "empty {field}");
    }
    let evaluator = prepared(vec![row]);
    let context = Context {
        cwd: request(&[]).cwd,
        environment: None,
        working_files: None,
    };
    for (url, method, decision) in [
        ("https://API.EXAMPLE.COM/reports/today", "GET", "allow"),
        (
            "https://api.example.com.evil.test/reports/today",
            "GET",
            "deny",
        ),
        ("https://api.example.com:8443/reports/today", "GET", "deny"),
        ("https://api.example.com/reports/today", "POST", "deny"),
        ("https://api.example.com/a%2Freports/today", "GET", "deny"),
    ] {
        let input = Input::Web {
            action: "fetch".into(),
            url: Some(url.into()),
            query: None,
            method: Some(method.into()),
            conditions: json!({}),
            original_input: json!({}),
        };
        assert_eq!(
            evaluator
                .evaluate_normalized(
                    &input,
                    &context,
                    &context.cwd,
                    None,
                    &crate::evidence::now(),
                    &|| Ok(())
                )
                .unwrap()["decision"],
            decision
        );
    }
}

#[test]
fn local_http_hostname_resolution_allow_requires_one_endpoint() {
    let rule = json!({"id":"metrics","decision":"allow","conditions":{
        "domain":"web","action":"request","method":"POST",
        "url":{"schemes":["http"],"hosts":["metrics.workspace.localhost"],"ports":[8080],"path":{"exact":"/mcp"}},
        "request_fields":{"/hostname_resolution":{"exact":"system"},"/rpc_method":{"exact":"tools/list"}}
    }});
    let policy = document(std::slice::from_ref(&rule)).unwrap();
    assert!(policy["capabilities"].as_array().unwrap().contains(&json!(
        crate::http_client::local::HOSTNAME_RESOLUTION_CAPABILITY
    )));
    for (field, invalid) in [
        ("schemes", json!(["http", "https"])),
        ("hosts", json!(["metrics.workspace.localhost", "localhost"])),
        ("hosts", json!(["localhost.example.com"])),
        ("subdomains", json!(true)),
        ("ports", json!([8080, 8081])),
        ("path", json!({"prefix":"/mcp"})),
    ] {
        let mut row = rule.clone();
        row["conditions"]["url"][field] = invalid;
        assert!(document(&[row]).is_err(), "invalid {field} scope");
    }
    for field in ["ports", "path"] {
        let mut row = rule.clone();
        row["conditions"]["url"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert!(document(&[row]).is_err(), "missing {field}");
    }
}

#[test]
fn web_subdomains_require_a_declared_capability_and_a_dns_label_boundary() {
    let rule = json!({"id":"site","decision":"allow","conditions":{"domain":"web","action":"fetch",
        "url":{"schemes":["https"],"hosts":["example.com","127.0.0.1"],"subdomains":true}}});
    let document = document(std::slice::from_ref(&rule)).unwrap();
    assert!(
        document["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("url-subdomains-v1"))
    );
    let mut undeclared = document.clone();
    undeclared["capabilities"] = json!(["structured-rules-v1"]);
    assert!(CustomRules::from_yaml(&undeclared.to_string()).is_err());
    for bad in [json!("true"), json!([]), Value::Null] {
        let mut invalid = rule.clone();
        invalid["conditions"]["url"]["subdomains"] = bad;
        assert!(super::document(&[invalid]).is_err());
    }
    let evaluator = prepared(vec![rule]);
    let context = Context {
        cwd: request(&[]).cwd,
        environment: None,
        working_files: None,
    };
    for (url, expected) in [
        ("https://example.com/a", "allow"),
        ("https://api.example.com:8443/b", "allow"),
        ("https://deep.api.example.com/", "allow"),
        ("https://notexample.com/", "ask"),
        ("https://example.com.evil.test/", "ask"),
        ("https://127.0.0.1/", "allow"),
        ("https://evil.127.0.0.1/", "ask"),
    ] {
        let input = Input::Web {
            action: "fetch".into(),
            url: Some(url.into()),
            query: None,
            method: Some("GET".into()),
            conditions: json!({}),
            original_input: json!({}),
        };
        assert_eq!(
            evaluator
                .evaluate_normalized(
                    &input,
                    &context,
                    &context.cwd,
                    None,
                    &crate::evidence::now(),
                    &|| Ok(())
                )
                .unwrap()["decision"],
            expected,
            "{url}"
        );
    }
}

#[test]
fn pack_decisions_cover_both_outcomes_and_keep_custom_authority() {
    let row = json!({"id":"required","decision":"ask","conditions":{"domain":"argv","executable":"acme"},"requirements":{"arguments":{"kind":"exact","values":["inspect"]}},"on_unmet":{"decision":"deny"}});
    let source = json!({"schema_version":2,"kind":"pack","id":"acme/inspect","version":"1.0.0","description":"Acme inspection","license":"MIT","maintainers":["Acme"],"engines":{"shield":"*"},"capabilities":["structured-rules-v1","argument-rules-v1","requirements-v1"],"rules":[row]});
    let pack = Pack::from_yaml(&source.to_string()).unwrap();
    let decide = |pack: &Pack, argument: &str| {
        crate::policy::evaluate(std::slice::from_ref(pack), None, &request(&[argument]))
            .unwrap()
            .decision
    };
    assert_eq!(decide(&pack, "inspect"), Decision::Ask);
    assert_eq!(decide(&pack, "write"), Decision::Deny);
    let mut scalar = source.clone();
    scalar["rules"][0]["decision"] = json!("allow");
    let scalar = Pack::from_yaml(&scalar.to_string()).unwrap();
    assert_eq!(decide(&scalar, "inspect"), Decision::Allow);
    assert_eq!(decide(&scalar, "write"), Decision::Deny);
    // A met branch that does not restrict its unmet branch is refused.
    let mut invalid = source.clone();
    invalid["rules"][0]["decision"] = json!("allow");
    invalid["rules"][0]["on_unmet"]["decision"] = json!("allow");
    assert!(Pack::from_yaml(&invalid.to_string()).is_err());
    let override_rule = custom(vec![rule(json!({"kind":"exact","values":["write"]}))]);
    assert_eq!(
        crate::policy::evaluate(&[pack], Some(&override_rule), &request(&["write"]))
            .unwrap()
            .decision,
        Decision::Allow
    );
}

#[test]
fn pack_decisions_refuse_per_profile_maps() {
    let row = json!({"id":"required","decision":"ask","conditions":{"domain":"argv","executable":"acme"},"requirements":{"arguments":{"kind":"exact","values":["inspect"]}},"on_unmet":{"decision":"deny"}});
    let source = json!({"schema_version":2,"kind":"pack","id":"acme/inspect","version":"1.0.0","description":"Acme inspection","license":"MIT","maintainers":["Acme"],"engines":{"shield":"*"},"capabilities":["structured-rules-v1","argument-rules-v1","requirements-v1"],"rules":[row]});
    assert!(Pack::from_yaml(&source.to_string()).is_ok());
    let profiles = json!({"loose":"allow","recommended":"ask","strict":"deny"});
    for pointer in ["/rules/0/decision", "/rules/0/on_unmet/decision"] {
        for map in [profiles.clone(), json!({"recommended":"ask"})] {
            let mut invalid = source.clone();
            *invalid.pointer_mut(pointer).unwrap() = map.clone();
            assert!(
                Pack::from_yaml(&invalid.to_string()).is_err(),
                "{pointer} {map}"
            );
        }
    }
}

#[test]
#[cfg(unix)]
fn search_models_check_paths_and_reject_explicit_helpers() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("item"), "Acme").unwrap();
    std::fs::create_dir(root.join(".aws")).unwrap();
    std::fs::write(root.join(".aws/credentials"), "Acme").unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::fs::write(outside.path().join("item"), "Acme").unwrap();
    std::os::unix::fs::symlink(outside.path().join("item"), root.join("escape")).unwrap();
    let evaluator = prepared(vec![
        json!({"id":"search","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["grep","rg","/usr/bin/grep"]},"arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":".aws"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let mut req = Request {
        executable: "grep".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (executable, arguments, decision) in [
        ("grep", vec!["-nF", "Acme", "item"], Decision::Allow),
        (
            "/usr/bin/grep",
            vec!["--", "-Acme", "item"],
            Decision::Allow,
        ),
        ("grep", vec!["Acme", "item", "escape"], Decision::Deny),
        ("grep", vec!["Acme", ".aws/credentials"], Decision::Deny),
        // A directory is checked as the walk an ambient GREP_OPTIONS=-r would
        // make, so an existing excluded folder below it blocks.
        ("grep", vec!["Acme", "."], Decision::Deny),
        ("grep", vec!["-r", "Acme", "."], Decision::Deny),
        // A pattern file is read like an explicit file.
        ("grep", vec!["-f", "item", "item"], Decision::Allow),
        (
            "grep",
            vec!["-f", ".aws/credentials", "item"],
            Decision::Deny,
        ),
        // Without file operands grep reads only its standard input.
        ("grep", vec!["Acme"], Decision::Allow),
        ("grep", vec!["Acme", "item", "-f/outside"], Decision::Deny),
        (
            "rg",
            vec!["--no-config", "--no-ignore", "-n", "Acme", "item"],
            Decision::Allow,
        ),
        ("rg", vec!["Acme", "item"], Decision::Allow),
        // Config-free searches remain supported as an optional form.
        ("rg", vec!["--no-config", "Acme", "item"], Decision::Allow),
        // Without --no-ignore, an existing excluded directory blocks the walk.
        ("rg", vec!["--no-config", "Acme"], Decision::Deny),
        ("rg", vec!["--no-config", "--files"], Decision::Deny),
        // After -- this is a literal search pattern, not a required flag.
        ("rg", vec!["--", "--no-config", "item"], Decision::Allow),
        (
            "rg",
            vec!["--no-config", "--no-ignore", "--pre", "sh", "Acme", "item"],
            Decision::Deny,
        ),
        (
            "rg",
            vec!["--no-config", "--no-ignore", "Acme", "missing"],
            Decision::Allow,
        ),
        (
            "rg",
            vec!["--no-config", "--no-ignore", "Acme", ".aws/missing"],
            Decision::Deny,
        ),
    ] {
        req.executable = executable.into();
        req.arguments = arguments.into_iter().map(str::to_owned).collect();
        assert_eq!(
            evaluator.evaluate(&req).unwrap().decision,
            decision,
            "{req:?}"
        );
    }
}

#[test]
#[cfg(unix)]
fn grep_parses_its_option_table_and_checks_only_what_it_reads() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("item"), "Acme").unwrap();
    std::fs::create_dir(root.join(".aws")).unwrap();
    std::fs::write(root.join(".aws/credentials"), "Acme").unwrap();
    let evaluator = prepared(vec![
        json!({"id":"search","decision":"allow","conditions":{"domain":"argv","executable":"grep","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":".aws"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let mut req = Request {
        executable: "grep".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (arguments, decision) in [
        // Output and matching options need no listing, alone or clustered,
        // with separate or attached values that are never taken as patterns.
        (vec!["-n", "-A1", "Acme", "item"], Decision::Allow),
        (vec!["-nA1", "Acme", "item"], Decision::Allow),
        (vec!["-A", "1", "Acme", "item"], Decision::Allow),
        // A context option after the pattern, with a separate value.
        (vec!["-n", "Acme", "-A", "45", "item"], Decision::Allow),
        (vec!["-n", "Acme", "-A", "item", "item"], Decision::Deny),
        (
            vec!["-ob", "-m", "3", "--color=always", "Acme", "item"],
            Decision::Allow,
        ),
        (
            vec!["-P", "-5", "--label", "Acme", "Acme", "item"],
            Decision::Allow,
        ),
        (vec!["--after-context=2", "Acme", "item"], Decision::Allow),
        // Unique abbreviations name their option, as getopt_long does.
        (vec!["--after", "2", "Acme", "item"], Decision::Allow),
        (vec!["--context=3", "-C3", "Acme", "item"], Decision::Allow),
        // A piped search reads only its input; its pattern is no path.
        (vec!["-n", "-A1", "^\"acme@"], Decision::Allow),
        (vec!["-e", "Acme", "-"], Decision::Allow),
        (vec!["-f", "-", "item"], Decision::Allow),
        (vec!["-d", "read", "Acme"], Decision::Allow),
        (vec!["--directories=skip", "Acme"], Decision::Allow),
        // Unsupported directory modes must not become stdin-only success.
        (vec!["-d", "rec", "Acme"], Decision::Deny),
        (vec!["--directories=recu", "Acme"], Decision::Deny),
        (vec!["-d", "RECURSE", "Acme"], Decision::Deny),
        (vec!["--directories=unknown", "Acme"], Decision::Deny),
        (vec!["-d", "recurse", "Acme"], Decision::Deny),
        // The files named by options or operands are still checked.
        (vec!["-A1", "Acme", ".aws/credentials"], Decision::Deny),
        (vec!["--file=.aws/credentials"], Decision::Deny),
        (vec!["-f.aws/credentials", "item"], Decision::Deny),
        // GNU and BSD grep parse a bare context option differently.
        (vec!["-C", "3", "Acme", "item"], Decision::Deny),
        (vec!["--context", "3", "Acme", "item"], Decision::Deny),
        // Ambiguous or unknown options, and link-following walks, are unmodeled.
        (vec!["--re", "Acme", "item"], Decision::Deny),
        (vec!["--deref", "Acme", "item"], Decision::Deny),
        (vec!["-S", "Acme", "item"], Decision::Deny),
        (vec!["--acme", "Acme", "item"], Decision::Deny),
        (vec!["--count=1", "Acme", "item"], Decision::Deny),
    ] {
        req.arguments = arguments.into_iter().map(str::to_owned).collect();
        assert_eq!(
            evaluator.evaluate(&req).unwrap().decision,
            decision,
            "{req:?}"
        );
    }
}

#[test]
#[cfg(unix)]
fn recursive_grep_checks_existing_descendants_without_following_links() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("models/nested")).unwrap();
    std::fs::write(root.join("models/item.prisma"), "Acme").unwrap();
    std::fs::write(root.join("models/nested/.hidden"), "Acme").unwrap();
    std::fs::write(root.join("-n"), "Acme").unwrap();
    std::fs::create_dir(root.join(".aws")).unwrap();
    std::fs::write(root.join(".aws/credentials"), "Acme").unwrap();
    std::fs::create_dir_all(root.join("secrets/.aws")).unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::fs::write(outside.path().join("item"), "Acme").unwrap();
    // grep -r does not follow descendant links, so this one is never read.
    std::os::unix::fs::symlink(outside.path(), root.join("models/escape")).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("linked")).unwrap();
    let evaluator = prepared(vec![
        json!({"id":"search","decision":"allow","conditions":{"domain":"argv","executable":"grep","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":".aws"},{"root":"project","path":"secrets/.aws"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let mut req = Request {
        executable: "grep".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (arguments, decision) in [
        (vec!["-rn", "-i", "Tag {", "models"], Decision::Allow),
        (vec!["--recursive", "Acme", "models"], Decision::Allow),
        // Later options are moved to the front, as GNU and BSD grep do.
        (
            vec!["-rn", "-i", "Acme", "models", "--include=*.prisma"],
            Decision::Allow,
        ),
        // POSIXLY_CORRECT would make these operands: a later option or its
        // separate value naming an existing file is unverified. Words naming no
        // path read the same files either way.
        (vec!["-r", "Acme", "models", "-n"], Decision::Deny),
        (
            vec!["-r", "Acme", "models", "--include", "*.prisma"],
            Decision::Allow,
        ),
        (vec!["-r", "models", "-e", "Acme"], Decision::Allow),
        (
            vec!["-r", "Acme", "models", "--exclude-dir", "models"],
            Decision::Deny,
        ),
        (
            vec!["-rn", "--include=*.prisma", "Acme", "models"],
            Decision::Allow,
        ),
        (
            vec![
                "-r",
                "--include",
                "*.prisma",
                "--exclude-dir",
                "nested",
                "Acme",
                "models",
            ],
            Decision::Allow,
        ),
        (vec!["-r", "-e", "Acme", "-eTag", "models"], Decision::Allow),
        (
            vec!["-r", "--regexp=Acme", "models/item.prisma"],
            Decision::Allow,
        ),
        (vec!["-e", "Acme", "models/item.prisma"], Decision::Allow),
        // Without -r a directory is checked as the walk -r would make.
        (vec!["Acme", "models"], Decision::Allow),
        // Filters do not narrow the footprint: an existing excluded folder blocks.
        (
            vec!["-r", "--include=*.prisma", "Acme", "."],
            Decision::Deny,
        ),
        (vec!["-r", "Acme", "secrets"], Decision::Deny),
        // An explicit operand still follows its own link.
        (vec!["-r", "Acme", "linked"], Decision::Deny),
        (vec!["-R", "Acme", "models"], Decision::Deny),
        // Without a path the walk of the working directory is checked.
        (vec!["-r", "Acme"], Decision::Deny),
        (
            vec!["-r", "-f", "models/item.prisma", "models"],
            Decision::Allow,
        ),
        (
            vec!["-r", "-f", ".aws/credentials", "models"],
            Decision::Deny,
        ),
        (
            vec!["--directories=recurse", "Acme", "models"],
            Decision::Allow,
        ),
        (vec!["-d", "recurse", "Acme", "secrets"], Decision::Deny),
        (
            vec!["-r", "--exclude-from=.aws/credentials", "Acme", "models"],
            Decision::Deny,
        ),
        (vec!["-r", "Acme", "missing"], Decision::Allow),
    ] {
        req.arguments = arguments.into_iter().map(str::to_owned).collect();
        assert_eq!(
            evaluator.evaluate(&req).unwrap().decision,
            decision,
            "{req:?}"
        );
    }
}

#[test]
#[cfg(unix)]
fn grep_directories_and_absences_keep_containment_and_exclusions() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("models")).unwrap();
    std::fs::write(root.join("models/item.prisma"), "Acme").unwrap();
    std::fs::create_dir_all(root.join("secrets/.aws")).unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("linked")).unwrap();
    let evaluator = prepared(vec![
        json!({"id":"search","decision":"allow","conditions":{"domain":"argv","executable":"grep","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":"secrets/.aws"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let mut req = Request {
        executable: "grep".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (arguments, decision) in [
        (
            vec!["Acme", "models/item.prisma", "missing"],
            Decision::Allow,
        ),
        (vec!["-f", "missing", "models/item.prisma"], Decision::Allow),
        // An ambient GREP_OPTIONS=-r would walk into the excluded folder.
        (vec!["Acme", "secrets"], Decision::Deny),
        (vec!["Acme", "secrets/.aws"], Decision::Deny),
        (vec!["Acme", "linked"], Decision::Deny),
        (vec!["-r", "Acme", "secrets/.aws/missing"], Decision::Deny),
        (vec!["Acme", "linked/missing"], Decision::Deny),
        (
            vec!["-f", "linked/missing", "models/item.prisma"],
            Decision::Deny,
        ),
    ] {
        req.arguments = arguments.into_iter().map(str::to_owned).collect();
        assert_eq!(
            evaluator.evaluate(&req).unwrap().decision,
            decision,
            "{req:?}"
        );
    }
}

#[test]
#[cfg(unix)]
fn ripgrep_visible_trees_preserve_exclusions_without_following_descendant_links() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".aws")).unwrap();
    std::fs::create_dir(root.join("private")).unwrap();
    std::fs::write(root.join("rules"), "!.aws\n").unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("escape")).unwrap();
    let policy = |excluded: &str| {
        prepared(vec![
            json!({"id":"tree","decision":"allow","conditions":{"domain":"argv","executable":"rg","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":excluded}]}}},"on_unmet":{"decision":"deny"}}),
        ])
    };
    let evaluator = policy(".aws");
    let mut req = Request {
        executable: "rg".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (args, decision) in [
        (vec!["Acme", "."], Decision::Allow),
        (vec!["Acme", ".aws"], Decision::Deny),
        (vec!["Acme", "escape"], Decision::Deny),
        (vec!["--hidden", "Acme", "."], Decision::Deny),
        (vec!["--follow", "Acme", "."], Decision::Deny),
        (vec!["-uu", "Acme", "."], Decision::Deny),
        (vec!["--glob", "*", "Acme", "."], Decision::Deny),
        (vec!["--ignore-file", "config", "Acme", "."], Decision::Deny),
        // --no-ignore keeps --ignore-file in force, and its `!` lines can
        // include hidden entries, so the whole tree is checked.
        (vec!["--ignore-file", "rules", "Acme", "."], Decision::Deny),
        (
            vec!["--ignore-file", "rules", "Acme", "private"],
            Decision::Allow,
        ),
    ] {
        req.arguments = ["--no-config", "--no-ignore"]
            .into_iter()
            .chain(args)
            .map(str::to_owned)
            .collect();
        assert_eq!(
            evaluator.evaluate(&req).unwrap().decision,
            decision,
            "{req:?}"
        );
    }
    req.arguments = vec![
        "--no-config".into(),
        "--no-ignore".into(),
        "Acme".into(),
        ".".into(),
    ];
    assert_eq!(
        policy("private").evaluate(&req).unwrap().decision,
        Decision::Deny
    );
    // Canonical aliases can expose a nominally hidden exclusion as a visible tree.
    std::fs::remove_dir(root.join(".aws")).unwrap();
    std::os::unix::fs::symlink(root.join("private"), root.join(".aws")).unwrap();
    assert_eq!(evaluator.evaluate(&req).unwrap().decision, Decision::Deny);
}

#[test]
#[cfg(unix)]
fn ripgrep_parses_options_anywhere_and_keeps_helpers_and_links_unmodeled() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("models/nested")).unwrap();
    std::fs::write(root.join("models/item.prisma"), "Acme").unwrap();
    std::fs::write(root.join("models/nested/.hidden"), "Acme").unwrap();
    std::fs::write(root.join("patterns"), "Acme").unwrap();
    std::fs::create_dir(root.join(".aws")).unwrap();
    std::fs::write(root.join(".aws/credentials"), "Acme").unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let outside_file = outside.path().join("patterns");
    std::fs::write(&outside_file, "Acme").unwrap();
    let outside_file = outside_file.to_string_lossy().into_owned();
    let evaluator = prepared(vec![
        json!({"id":"search","decision":"allow","conditions":{"domain":"argv","executable":"rg","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":".aws"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let mut req = Request {
        executable: "rg".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (arguments, decision) in [
        // Options may follow the paths, as ripgrep parses them anywhere.
        (
            vec!["-n", "Acme", "models", "-g", "*.prisma"],
            Decision::Allow,
        ),
        (vec!["--files", "models", "-g", "*.prisma"], Decision::Allow),
        (
            vec!["-l", "Acme", "--max-depth", "3", "models"],
            Decision::Allow,
        ),
        (vec!["-g*.prisma", "-A3", "Acme", "models"], Decision::Allow),
        (vec!["--glob=*.prisma", "Acme", "models"], Decision::Allow),
        // Options that only shape matching or output need no listing.
        (
            vec!["--sort", "path", "-n", "Acme", "models"],
            Decision::Allow,
        ),
        (
            vec!["-o", "-N", "Acme", "models/item.prisma"],
            Decision::Allow,
        ),
        (vec!["-U", "--json", "Acme", "models"], Decision::Allow),
        // Every ripgrep short flag that shapes matching, alone or clustered.
        (vec!["-F", "Acme", "models"], Decision::Allow),
        (vec!["-nFi", "Acme", "models"], Decision::Allow),
        (
            vec!["-sivxFUPSawbnN0opqHIcl", "Acme", "models"],
            Decision::Allow,
        ),
        (
            vec!["--files-without-match", "Acme", "models"],
            Decision::Allow,
        ),
        (
            vec!["--no-follow", "--no-pre", "Acme", "models"],
            Decision::Allow,
        ),
        // -e and -f supply the pattern, so every operand is a path.
        (
            vec!["-n", "-e", "Acme", "-e", "Tag", "models"],
            Decision::Allow,
        ),
        (vec!["-f", "patterns", "models"], Decision::Allow),
        // A hidden search reads every existing descendant.
        (vec!["--hidden", "Acme", "models"], Decision::Allow),
        (vec!["-.", "Acme", "models"], Decision::Allow),
        (vec!["--hidden", "Acme", "."], Decision::Deny),
        (vec!["-g", "*", "Acme", "."], Decision::Deny),
        // Pattern and ignore files are read like explicit files.
        (vec!["-f", ".aws/credentials", "models"], Decision::Deny),
        (vec!["-f", outside_file.as_str(), "models"], Decision::Deny),
        (
            vec!["--ignore-file", ".aws/credentials", "Acme", "models"],
            Decision::Deny,
        ),
        (vec!["-f", "missing", "models"], Decision::Allow),
        (
            vec!["--ignore-file", "missing", "Acme", "models"],
            Decision::Allow,
        ),
        // Helper programs, link following and undefined options stay unmodeled,
        // wherever they appear.
        (vec!["--pre", "cat", "Acme", "models"], Decision::Deny),
        (vec!["--pre-glob", "*", "Acme", "models"], Decision::Deny),
        (vec!["-z", "Acme", "models"], Decision::Deny),
        (vec!["-nz", "Acme", "models"], Decision::Deny),
        (vec!["--search-zip", "Acme", "models"], Decision::Deny),
        (
            vec!["--hostname-bin", "hostname", "Acme", "models"],
            Decision::Deny,
        ),
        (vec!["Acme", "models", "-L"], Decision::Deny),
        (vec!["--follow", "Acme", "models"], Decision::Deny),
        (vec!["--future-option", "Acme", "models"], Decision::Deny),
        (vec!["--line-number=yes", "Acme", "models"], Decision::Deny),
        (vec!["Acme", "models", "--glob"], Decision::Deny),
        // After -- every word is an operand.
        (vec!["Acme", "models", "--", "-n"], Decision::Allow),
    ] {
        req.arguments = arguments.into_iter().map(str::to_owned).collect();
        assert_eq!(
            evaluator.evaluate(&req).unwrap().decision,
            decision,
            "{req:?}"
        );
    }
}

#[test]
fn ripgrep_missing_search_roots_preserve_descendant_exclusions() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let evaluator = prepared(vec![
        json!({"id":"search","decision":"allow","conditions":{"domain":"argv","executable":"rg","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":"future/secret"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let mut req = Request {
        executable: "rg".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (arguments, decision) in [
        (vec!["Acme", "future/file.ts"], Decision::Allow),
        (vec!["Acme", "future/secret/missing.ts"], Decision::Deny),
        // A missing search root could be a directory when the tool runs.
        (vec!["--hidden", "Acme", "future"], Decision::Deny),
        (vec!["--files", "future"], Decision::Deny),
    ] {
        req.arguments = arguments.into_iter().map(str::to_owned).collect();
        assert_eq!(
            evaluator.evaluate(&req).unwrap().decision,
            decision,
            "{req:?}"
        );
    }
}

#[test]
fn ripgrep_attached_short_values_drop_one_equals_sign_like_ripgrep() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("models")).unwrap();
    std::fs::write(root.join("models/item.prisma"), "Acme").unwrap();
    std::fs::write(root.join("patterns"), "Acme").unwrap();
    // A planted `=.aws/credentials` must not stand in for the real file.
    for folder in [".aws", "=.aws"] {
        std::fs::create_dir(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("credentials"), "Acme").unwrap();
    }
    let evaluator = prepared(vec![
        json!({"id":"search","decision":"allow","conditions":{"domain":"argv","executable":"rg","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":".aws"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let mut req = Request {
        executable: "rg".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (arguments, decision) in [
        (vec!["-f=.aws/credentials", "models"], Decision::Deny),
        (vec!["-if=.aws/credentials", "models"], Decision::Deny),
        (vec!["-nf", ".aws/credentials", "models"], Decision::Deny),
        (
            vec!["--ignore-file=.aws/credentials", "Acme", "models"],
            Decision::Deny,
        ),
        (vec!["-f=patterns", "models"], Decision::Allow),
        (vec!["-A=3", "Acme", "models"], Decision::Allow),
    ] {
        req.arguments = arguments.into_iter().map(str::to_owned).collect();
        assert_eq!(
            evaluator.evaluate(&req).unwrap().decision,
            decision,
            "{req:?}"
        );
    }
}

#[test]
#[cfg(unix)]
fn find_walks_check_present_exclusions_and_fail_actions() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("src/nested")).unwrap();
    std::fs::write(root.join("item"), "Acme").unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let outside_ref = outside.path().join("ref");
    std::fs::write(&outside_ref, "Outside").unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("escape")).unwrap();
    std::os::unix::fs::symlink(&outside_ref, root.join("escape-file")).unwrap();
    std::os::unix::fs::symlink("absent-target", root.join("dangling-ref")).unwrap();
    let outside_ref = outside_ref.to_string_lossy().into_owned();
    let evaluator = prepared(vec![
        json!({"id":"walk","decision":"allow","conditions":{"domain":"argv","executable":"find","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":".aws"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let mut req = Request {
        executable: "find".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    let cases = |req: &mut Request, cases: &[(&[&str], Decision)]| {
        for (args, decision) in cases {
            req.arguments = args.iter().map(|&a| a.to_owned()).collect();
            assert_eq!(
                evaluator.evaluate(req).unwrap().decision,
                *decision,
                "{req:?}"
            );
        }
    };
    cases(
        &mut req,
        &[
            (&[], Decision::Allow),
            (&[".", "-name", "*.rs", "-type", "f"], Decision::Allow),
            (
                &["-P", "src", ".", "-maxdepth", "2", "-print0"],
                Decision::Allow,
            ),
            (&["src", "escape", "-print"], Decision::Deny),
            (
                &[
                    "src", "(", "-name", "a", "-o", "-iname", "b", ")", "!", "-empty",
                ],
                Decision::Allow,
            ),
            (
                &["src", "-type", "f", "-exec", "cat", "{}", ";"],
                Decision::Deny,
            ),
            (&["src", "-delete"], Decision::Deny),
            (&["src", "-fprint", "list"], Decision::Deny),
            // Following links lists more names but reads no contents.
            (&["-L", "src", "-name", "*.pro"], Decision::Allow),
            (&["-H", "src"], Decision::Allow),
            (
                &["src", "-maxdepth", "4", "-name", "*.pro", "-follow"],
                Decision::Allow,
            ),
            (&["-L", "escape"], Decision::Deny),
            (&["-L", "src", "-delete"], Decision::Deny),
            (&["src", "-name"], Decision::Deny),
            (
                &["src", "-maxdepth", "1", "-newer", "item"],
                Decision::Allow,
            ),
            (&["src", "-anewer", "item"], Decision::Allow),
            (&["src", "-cnewer", "item"], Decision::Allow),
            (&["src", "-Bnewer", "item"], Decision::Allow),
            (&["src", "-mnewer", "item"], Decision::Allow),
            (&["src", "-newer", "missing"], Decision::Allow),
            (
                &["src", "-newerma", "item", "!", "-newermB", "src/nested"],
                Decision::Allow,
            ),
            (&["src", "-newer", &outside_ref], Decision::Deny),
            (&["src", "-newer", "escape-file"], Decision::Deny),
            (&["src", "-newer", "dangling-ref"], Decision::Deny),
            (&["src", "-newer"], Decision::Deny),
            (&["src", "-newer", ""], Decision::Deny),
            (&["src", "-newermt", "2026-12-13"], Decision::Deny),
            (&["src", "-newertm", "item"], Decision::Deny),
            (&["src", "-newer", "item", "-delete"], Decision::Deny),
            (&["escape"], Decision::Deny),
        ],
    );
    // A walk reaches an exclusion only once it exists; a reference-file test
    // checks its own path without walking children.
    std::fs::create_dir(root.join(".aws")).unwrap();
    cases(
        &mut req,
        &[
            (&["."], Decision::Deny),
            (&["src"], Decision::Allow),
            (&[".aws"], Decision::Deny),
            (&["src", "-newer", "."], Decision::Allow),
            (&["src", "-newer", ".aws"], Decision::Deny),
            (&["src", "-newer", ".aws/credentials"], Decision::Deny),
        ],
    );
}

#[test]
#[cfg(unix)]
fn touch_reference_reads_and_every_destination_write_share_location_checks() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::fs::write(root.join("reference"), "Acme").unwrap();
    std::fs::write(outside.path().join("reference"), "Outside").unwrap();
    std::os::unix::fs::symlink(outside.path().join("reference"), root.join("escape")).unwrap();
    let within = json!({"within":{"root":"project"},"exclude":[{"root":"project","path":".git"}]});
    let evaluator = prepared(vec![
        json!({"id":"touch","decision":"allow","conditions":{"domain":"argv","executable":"touch","arguments":{"kind":"any"}},"requirements":{"targets":[{"action":"read","all":within},{"action":"write","all":within}]},"on_unmet":{"decision":"deny"}}),
    ]);
    for (words, expected) in [
        (vec!["-r", "reference", "one", "two"], Decision::Allow),
        (
            vec!["-amc", "-r", "reference", "--", "-one", "two"],
            Decision::Allow,
        ),
        (vec!["-r", "escape", "one"], Decision::Deny),
        (
            vec!["-r", "reference", "one", ".git/config"],
            Decision::Deny,
        ),
        (vec!["-r", "reference", "one", "../outside"], Decision::Deny),
        (
            vec!["-r", "reference", "-r", "escape", "one"],
            Decision::Deny,
        ),
    ] {
        let request = Request {
            executable: "touch".into(),
            arguments: words.iter().map(|word| (*word).into()).collect(),
            cwd: root.to_string_lossy().into_owned(),
            project: root.to_string_lossy().into_owned(),
        };
        assert_eq!(
            evaluator.evaluate(&request).unwrap().decision,
            expected,
            "{words:?}"
        );
    }
}

#[test]
#[cfg(unix)]
fn mkdir_and_touch_models_check_writes_and_fail_unknown_effects() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("escape")).unwrap();
    let evaluator = prepared(vec![
        json!({"id":"write","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["mkdir","touch","/bin/mkdir"]},"arguments":{"kind":"any"}},"requirements":{"targets":{"action":"write","all":{"within":{"root":"project"},"match":{"regex":".+"},"exclude":[{"root":"project","path":".git"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let mut req = Request {
        executable: "mkdir".into(),
        arguments: vec![],
        cwd: root.to_string_lossy().into_owned(),
        project: root.to_string_lossy().into_owned(),
    };
    for (executable, arguments, decision) in [
        ("mkdir", vec!["-p", "generated/nested"], Decision::Allow),
        ("/bin/mkdir", vec!["generated"], Decision::Allow),
        ("mkdir", vec!["."], Decision::Deny),
        ("mkdir", vec!["-p", ".git/new"], Decision::Deny),
        ("mkdir", vec!["-p", ".git/../generated"], Decision::Deny),
        ("mkdir", vec!["-m", "777", "generated"], Decision::Deny),
        ("mkdir", vec!["-p", "escape/new"], Decision::Deny),
        ("touch", vec!["-amc", "generated"], Decision::Allow),
        ("touch", vec!["--", "-generated"], Decision::Allow),
        ("touch", vec!["generated", "escape/new"], Decision::Deny),
        ("touch", vec![".git/config"], Decision::Deny),
        (
            "touch",
            vec!["-r", "reference", "generated"],
            Decision::Deny,
        ),
        ("touch", vec!["--", "-"], Decision::Deny),
        (
            "touch",
            vec!["generated", "--reference=/outside"],
            Decision::Deny,
        ),
        ("touch", vec![], Decision::Deny),
    ] {
        req.executable = executable.into();
        req.arguments = arguments.into_iter().map(str::to_owned).collect();
        assert_eq!(
            evaluator.evaluate(&req).unwrap().decision,
            decision,
            "{req:?}"
        );
    }
    assert!(!root.join("generated").exists());
}

#[test]
fn location_requirements_resolve_cwd_mixed_targets_and_recursive_exclusions() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::create_dir(root.join("data")).unwrap();
    std::fs::write(root.join("data/item"), "Acme").unwrap();
    let row = json!({"id":"project-remove","decision":"allow","conditions":{"domain":"argv","executable":"rm"},"requirements":{"arguments":{"kind":"options","prefix":[],"flags":["-f","-r","-R"],"values":[],"operands":true},"targets":{"action":"remove","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":".git"}]}}},"on_unmet":{"decision":"deny","message":"Preserve .git and remove only project paths."}});
    let evaluator = prepared(vec![row]);
    let mut req = request(&[]);
    req.project = root.to_string_lossy().into_owned();
    req.cwd = req.project.clone();
    req.executable = "rm".into();
    for (args, decision) in [
        (vec!["data/item"], Decision::Allow),
        (vec!["data/item", "../outside"], Decision::Deny),
        (vec!["-r", "."], Decision::Deny),
        (vec![".git"], Decision::Deny),
        (vec!["-r", "data"], Decision::Allow),
    ] {
        req.arguments = args.iter().map(|s| (*s).into()).collect();
        assert_eq!(evaluator.evaluate(&req).unwrap().decision, decision);
    }
    #[cfg(unix)]
    {
        let outside = assert_fs::TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("escape")).unwrap();
        req.arguments = vec!["escape/new".into()];
        assert_eq!(evaluator.evaluate(&req).unwrap().decision, Decision::Deny);
        req.arguments = vec!["escape".into()];
        assert_eq!(evaluator.evaluate(&req).unwrap().decision, Decision::Allow);
    }
}

#[test]
fn move_checks_effective_destination_and_overwrite_removals() {
    let dir = assert_fs::TempDir::new().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(project.join(".git")).unwrap();
    let ordinary = dir.path().join("acme.txt");
    std::fs::write(&ordinary, "Acme").unwrap();
    let within = json!({"within":{"root":"project"},"exclude":[{"root":"project","path":".git"}]});
    let row = json!({"id":"move","decision":"allow","conditions":{"domain":"argv","executable":"mv","arguments":{"kind":"any"}},"requirements":{"targets":[{"action":"remove","all":{"within":{"root":"absolute","path":dir.path().to_str().unwrap()},"exclude":[{"root":"project","path":".git"}]}},{"action":"write","all":within}]},"on_unmet":{"decision":"deny","message":"Move only into ordinary project paths."}});
    let evaluator = prepared(vec![row]);
    let mut request = Request {
        executable: "mv".into(),
        arguments: vec![ordinary.to_str().unwrap().into(), ".".into()],
        cwd: project.to_str().unwrap().into(),
        project: project.to_str().unwrap().into(),
    };
    assert_eq!(
        evaluator.evaluate(&request).unwrap().decision,
        Decision::Allow
    );
    request.arguments[1] = ".git".into();
    assert_eq!(
        evaluator.evaluate(&request).unwrap().decision,
        Decision::Deny
    );
    request.arguments[1] = "../outside".into();
    assert_eq!(
        evaluator.evaluate(&request).unwrap().decision,
        Decision::Deny
    );
    request.arguments = vec![
        "--unknown".into(),
        ordinary.to_str().unwrap().into(),
        ".".into(),
    ];
    assert_eq!(
        evaluator.evaluate(&request).unwrap().decision,
        Decision::Deny
    );
    // A source-only allow cannot establish coverage for the write destination.
    let partial = json!({"id":"partial","decision":"allow","conditions":{"domain":"argv","executable":"mv","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"remove","all":{"within":{"root":"absolute","path":dir.path().to_str().unwrap()}}}},"on_unmet":{"decision":"deny"}});
    request.arguments.remove(0);
    let value = json!(prepared(vec![partial]).evaluate(&request).unwrap());
    assert_eq!(value["decision"], "deny");
    assert!(
        value["evaluation"]["requirement_checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["code"] == "evidence_unavailable")
    );
}

#[test]
#[cfg(unix)]
fn copy_follows_leaf_links_and_cached_locations_observe_each_request() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::fs::write(root.join("source"), "Acme").unwrap();
    std::fs::write(outside.path().join("other"), "Other").unwrap();
    std::os::unix::fs::symlink(outside.path().join("other"), root.join("leaf")).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("alias")).unwrap();
    let within = json!({"within":{"root":"project"}});
    let row = json!({"id":"copy","decision":"allow","conditions":{"domain":"argv","executable":"cp","arguments":{"kind":"any"}},"requirements":{"targets":[{"action":"read","all":within},{"action":"write","all":within}]},"on_unmet":{"decision":"deny"}});
    let evaluator = prepared(vec![row]);
    let restored =
        configuration::Evaluator::from_authenticated_compiled(evaluator.compiled_bytes().to_vec())
            .unwrap();
    let mut request = Request {
        executable: "cp".into(),
        arguments: vec!["source".into(), "new".into()],
        cwd: root.to_str().unwrap().into(),
        project: root.to_str().unwrap().into(),
    };
    for candidate in [&evaluator, &restored] {
        assert_eq!(
            candidate.evaluate(&request).unwrap().decision,
            Decision::Allow
        );
        request.arguments[0] = "leaf".into();
        assert_eq!(
            candidate.evaluate(&request).unwrap().decision,
            Decision::Deny
        );
        request.arguments[0] = "source".into();
        request.arguments[1] = "alias/../escape".into();
        assert_eq!(
            candidate.evaluate(&request).unwrap().decision,
            Decision::Deny
        );
        request.arguments[1] = "new".into();
    }
    std::os::unix::fs::symlink(outside.path().join("other"), root.join("new")).unwrap();
    assert_eq!(
        restored.evaluate(&request).unwrap().decision,
        Decision::Deny
    );
}

#[test]
fn shell_file_redirections_and_nested_requirements_reach_agent_diagnostics() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir
        .path()
        .canonicalize()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    std::fs::create_dir(std::path::Path::new(&root).join(".git")).unwrap();
    let file = json!({"id":"writes","decision":"allow","conditions":{"domain":"file","action":"write"},"requirements":{"destination":{"within":{"root":"project"},"exclude":[{"root":"project","path":".git"}]}},"on_unmet":{"decision":"deny","message":"Preserve .git; choose an ordinary project file."}});
    let readonly = json!({"id":"mysql","decision":"allow","conditions":{"domain":"argv","executable":"mysql"},"requirements":{"arguments":{"kind":"options","prefix":[],"flags":["--read-only"],"values":[],"operands":false,"require_all":["--read-only"]}},"on_unmet":{"decision":"deny","message":"Add --read-only and submit again.","alternatives":["mysql --read-only"]}});
    let allow = json!({"id":"echo","decision":"allow","conditions":{"domain":"argv","executable":"echo","arguments":{"kind":"any"}}});
    let evaluator = prepared(vec![file, readonly, allow]);
    let context = Context {
        cwd: root.clone(),
        environment: None,
        working_files: None,
    };
    for (source, decision, message) in [
        ("echo hi > report.txt", "allow", None),
        ("echo hi > .git/config", "deny", Some("Preserve .git")),
        ("mysql", "deny", Some("Add --read-only")),
        ("mysql --read-only", "allow", None),
    ] {
        let input = Input::Shell {
            source: source.into(),
            dialect: "posix".into(),
            dialect_version: None,
            original_input: json!({"command":source}),
        };
        let value = evaluator
            .evaluate_normalized(
                &input,
                &context,
                &root,
                None,
                &crate::evidence::now(),
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(value["decision"], decision, "{source}");
        if let Some(message) = message {
            let details = crate::agent_message::detail(&value["explanation"]).unwrap();
            assert!(details.contains(message));
            assert!(
                details.contains("Revised requests receive a new policy evaluation."),
                "{details}"
            );
            assert!(
                value["explanation"]["requirement_checks"][0]["operation_ref"]
                    .as_str()
                    .unwrap()
                    .starts_with("shell:")
            );
        }
    }
}

#[test]
fn shell_explanations_carry_the_rules_that_decided_their_commands() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir
        .path()
        .canonicalize()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let evaluator = prepared(vec![
        json!({"id":"text","decision":"allow","reason":"Text output is routine.","conditions":{"domain":"argv","executable":"echo","arguments":{"kind":"any"}}}),
        json!({"id":"acme-config","decision":"deny","reason":"Configuration changes need the user.","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["config"]}}}),
    ]);
    let context = Context {
        cwd: root.clone(),
        environment: None,
        working_files: None,
    };
    for (source, decision, rule) in [
        ("echo hi", "allow", "text"),
        ("echo hi && acme config set x", "deny", "acme-config"),
    ] {
        let input = Input::Shell {
            source: source.into(),
            dialect: "bash".into(),
            dialect_version: None,
            original_input: json!({"command":source}),
        };
        let value = evaluator
            .evaluate_normalized(
                &input,
                &context,
                &root,
                None,
                &crate::evidence::now(),
                &|| Ok(()),
            )
            .unwrap();
        let explanation = &value["explanation"];
        assert_eq!(value["decision"], decision, "{source}");
        assert_eq!(explanation["reason"], "matched-policy", "{source}");
        let matches = explanation["matches"].as_array().unwrap();
        assert!(
            matches.iter().any(|m| m["rule_id"] == rule
                && m["applied"] == true
                && m["operation_ref"]
                    .as_str()
                    .is_some_and(|r| r.starts_with("shell:"))),
            "{source}: {explanation}"
        );
        // Only commands with the final decision explain it.
        assert!(
            matches.iter().all(|m| m["decision"] == decision),
            "{source}: {explanation}"
        );
    }
    let value = evaluator
        .evaluate_normalized(
            &Input::Shell {
                source: "acme config set x".into(),
                dialect: "bash".into(),
                dialect_version: None,
                original_input: json!({"command":"acme config set x"}),
            },
            &context,
            &root,
            None,
            &crate::evidence::now(),
            &|| Ok(()),
        )
        .unwrap();
    assert_eq!(
        crate::agent_message::detail(&value["explanation"]).as_deref(),
        Some(
            "Rule `acme-config` denies this request: Configuration changes need the user. Revised requests receive a new policy evaluation."
        )
    );
}

#[test]
fn every_literal_command_that_asks_in_a_chain_keeps_its_own_guidance() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir
        .path()
        .canonicalize()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let evaluator = prepared(vec![
        json!({"id":"text","decision":"allow","conditions":{"domain":"argv","executable":"echo","arguments":{"kind":"any"}}}),
    ]);
    let context = Context {
        cwd: root.clone(),
        environment: None,
        working_files: None,
    };
    let source = "acme-format && echo hi && acme-lint --fix && acme-format";
    let value = evaluator
        .evaluate_normalized(
            &Input::Shell {
                source: source.into(),
                dialect: "bash".into(),
                dialect_version: None,
                original_input: json!({"command":source}),
            },
            &context,
            &root,
            None,
            &crate::evidence::now(),
            &|| Ok(()),
        )
        .unwrap();
    assert_eq!(value["decision"], "ask");
    let guidance = value["explanation"]["guidance"].as_array().unwrap();
    // Feedback leads with the first; each asked command can get a rule.
    assert!(
        guidance[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("`acme-format`")
    );
    let commands: Vec<_> = guidance
        .iter()
        .filter_map(crate::proposal_draft::decisive_command)
        .map(|change| change["rule"]["conditions"]["executable"].clone())
        .collect();
    assert_eq!(
        commands,
        [
            json!("acme-format"),
            json!("acme-lint"),
            json!("acme-format")
        ]
    );
}

#[test]
fn uninspectable_shell_parts_explain_their_decision_to_agents() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let evaluator = prepared(vec![
        json!({"id":"text","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["echo","cat","find","node"]},"arguments":{"kind":"any"}}}),
        json!({"id":"review","decision":"ask","conditions":{"domain":"argv","executable":"acme-review","arguments":{"kind":"any"}},"guidance":{"alternatives":["acme-review --dry-run"]}}),
    ]);
    let context = Context {
        cwd: root.to_str().unwrap().to_owned(),
        environment: None,
        working_files: None,
    };
    for (source, decision, guidance) in [
        ("echo hi | cat", "allow", None),
        (
            "cat \"$(acme-unlisted)\"",
            "ask",
            Some("`cat \"$(acme-unlisted)\"` uses `\"$(acme-unlisted)\"`, whose output"),
        ),
        ("eval \"echo hi\"", "ask", Some("`eval \"echo hi\"`")),
        ("F=acme.txt; cat $F", "allow", None),
        // An exported or zsh-tied name would reach later commands.
        (
            "path=/tmp/bin; cat acme.txt",
            "ask",
            Some("Write the value directly"),
        ),
        // A literal value of a variable that runs nothing is the command's own.
        ("NODE_ENV=test cat", "allow", None),
        (
            "PATH=/tmp/bin cat",
            "ask",
            Some("This command sets `PATH` (changes which programs a command finds)"),
        ),
        ("NODE_ENV=\"$ACME\" cat", "ask", Some("sets `NODE_ENV`")),
        // A value known only when it runs cannot be written in instead.
        (
            "cat & pid=$!; cat",
            "ask",
            Some("`pid=$!` sets a shell variable from a value known only when it runs"),
        ),
        ("find . -name '*.txt' -type f | cat", "allow", None),
        // An unchecked find child is blocked and the guidance names a retry.
        (
            "find . -exec cat {} \\;",
            "deny",
            Some(
                "List files with `find PATH -type f -print`, then run the intended command directly with explicit file paths",
            ),
        ),
        (
            "node acme.js",
            "ask",
            Some(
                "`node acme.js` requires shell analysis review because Shield cannot inspect the code the interpreter runs",
            ),
        ),
        ("node -v", "allow", None),
        ("node --version && cat", "allow", None),
        (
            "acme-review",
            "ask",
            Some(
                "`acme-review` asks for approval under rule review. Candidate: acme-review --dry-run",
            ),
        ),
        // In a long command, the message names the one part that asks.
        (
            "cat acme.txt && echo hi > acme.txt && acme-review && echo done",
            "ask",
            Some("`acme-review` asks for approval"),
        ),
        (
            "acme-unlisted",
            "ask",
            Some("`acme-unlisted` matches no rule"),
        ),
    ] {
        let input = Input::Shell {
            source: source.into(),
            dialect: "bash".into(),
            dialect_version: None,
            original_input: json!({"command":source}),
        };
        let value = evaluator
            .evaluate_normalized(
                &input,
                &context,
                &context.cwd,
                None,
                &crate::evidence::now(),
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(value["decision"], decision, "{source}: {value}");
        let detail = crate::agent_message::detail(&value["explanation"]);
        match guidance {
            Some(text) => assert!(
                detail.as_ref().unwrap().contains(text),
                "{source}: {detail:?}"
            ),
            None => assert!(detail.is_none(), "{source}: {detail:?}"),
        }
    }
}

#[test]
fn option_parsing_controls_keep_arity_and_repetition_authoritative() {
    let options = json!({"kind":"options","prefix":[],"flags":["-a","-b"],"values":[{"name":"--format","match":"json","repeat":"last"}],"optional_values":["--color"],"operands":false,"short_clusters":false,"long_equals":false,"short_attached":false,"require_all":["--format"],"forbid":["-b"]});
    for (arguments, allowed) in [
        (vec!["--format", "text", "--format", "json"], true),
        (vec!["--format", "json", "--format", "text"], false),
        (vec!["--format=json"], false),
        (vec!["-ab", "--format", "json"], false),
        (vec!["-b", "--format", "json"], false),
    ] {
        assert_eq!(
            evaluate(rule(options.clone()), &arguments)["decision"],
            if allowed { "allow" } else { "ask" }
        );
    }
}

#[test]
fn skipped_options_find_declared_global_options_anywhere() {
    // An argparse-style tool reads its global options anywhere and accepts any
    // unique prefix of their long names.
    let scan = json!({"kind":"options","prefix":[],"flags":["--debug","--no-paginate"],
        "values":[{"name":"--profile","match":"acme-ro"},"--region","--output"],
        "operands":true,"unknown_options":"skip","long_abbreviations":true,
        "require_all":["--profile"]});
    for (args, allowed) in [
        (
            vec![
                "logs",
                "filter-log-events",
                "--log-group-name",
                "g",
                "--profile",
                "acme-ro",
            ],
            true,
        ),
        (
            vec!["--profile=acme-ro", "s3", "ls", "-x", "--page-size", "5"],
            true,
        ),
        (vec!["s3", "ls", "--prof", "acme-ro"], true),
        (vec!["s3", "ls", "--p=acme-ro"], true),
        (vec!["s3", "ls", "--prof", "acme-admin"], false),
        (
            vec!["s3", "ls", "--profile", "acme-ro", "--pr=acme-admin"],
            false,
        ),
        (vec!["s3", "ls", "--filter", "x"], false),
        // "--profile" after a separator is an operand, so the option is missing.
        (vec!["s3", "ls", "--", "--profile", "acme-ro"], false),
        // An undeclared option cannot hide the next token from the scan.
        (vec!["s3", "ls", "--query", "--profile", "acme-ro"], true),
    ] {
        assert_eq!(
            evaluate(rule(scan.clone()), &args)["decision"],
            if allowed { "allow" } else { "ask" },
            "{args:?}"
        );
    }
    // A prefix of one declared name selects it; a prefix of several is
    // refused rather than guessed.
    let unique = argument_rules::matches(
        &scan,
        &["--p", "acme-ro"].map(String::from),
        &crate::policy::rules::patterns::Store::default(),
    )
    .unwrap();
    assert_eq!(unique.failures, [] as [&str; 0]);
    assert_eq!(unique.records[0].name, "--profile");
    let mut both = scan.clone();
    both["values"] = json!(["--profile", "--prefix"]);
    let parsed = argument_rules::matches(
        &both,
        &["--pr", "acme-ro"].map(String::from),
        &crate::policy::rules::patterns::Store::default(),
    )
    .unwrap();
    assert_eq!(
        parsed.failures,
        ["ambiguous_option", "required_option_missing"]
    );
    // Without the setting, abbreviations stay unknown options.
    let mut exact = scan.clone();
    exact.as_object_mut().unwrap().remove("long_abbreviations");
    exact["unknown_options"] = json!("refuse");
    exact["operands"] = json!(true);
    assert_eq!(
        evaluate(rule(exact), &["--prof", "acme-ro"])["decision"],
        "ask"
    );
    // Skipping needs operands: true and intermixed parsing.
    for invalid in [
        json!({"kind":"options","prefix":[],"flags":[],"values":[],"operands":false,"unknown_options":"skip"}),
        json!({"kind":"options","prefix":[],"flags":[],"values":[],"operands":true,"unknown_options":"skip","parse":"stop_at_operand"}),
        json!({"kind":"options","prefix":[],"flags":[],"values":[],"operands":true,"unknown_options":"ignore"}),
        json!({"kind":"prefix","values":["x"],"leading":{"flags":[],"values":[],"unknown_options":"skip"}}),
    ] {
        assert!(argument_rules::validate(&invalid).is_err(), "{invalid}");
    }
    let source = document(&[rule(scan)]).unwrap();
    assert_eq!(
        source["capabilities"],
        json!([
            "argument-rules-v1",
            "option-abbreviations-v1",
            "structured-rules-v1",
            "unknown-options-v1"
        ])
    );
}

#[test]
fn skipped_options_refuse_long_prefixes_when_abbreviations_are_off() {
    let scan = json!({"kind":"options","prefix":[],"flags":["--debug"],
        "values":[{"name":"--profile","match":{"not":"acme-prod"},"repeat":"last"},"--prefix"],
        "operands":true,"unknown_options":"skip","require_all":["--profile"]});
    for explicit_false in [false, true] {
        let mut grammar = scan.clone();
        if explicit_false {
            grammar["long_abbreviations"] = json!(false);
        }
        let row = json!({"id":"profile","decision":"allow",
            "conditions":{"domain":"argv","executable":"acme"},
            "requirements":{"arguments":grammar},"on_unmet":{"decision":"deny"}});
        for (suffix, allowed) in [
            (vec![], true),
            (vec!["--unrelated", "value"], true),
            (vec!["--profile-extra=acme-prod"], true),
            (vec!["--prof", "acme-prod"], false),
            (vec!["--prof=acme-prod"], false),
            (vec!["--pr=acme-prod"], false),
            (vec!["--d"], false),
            (vec!["--", "--prof", "acme-prod"], true),
        ] {
            let mut args = vec!["s3", "ls", "--profile", "acme-dev"];
            args.extend(suffix);
            let result = evaluate(row.clone(), &args);
            assert_eq!(
                result["decision"],
                if allowed { "allow" } else { "deny" },
                "explicit_false={explicit_false}, {args:?}"
            );
        }
    }
}

#[test]
fn skipped_options_refuse_short_clusters_that_hide_declared_options() {
    let grammar = json!({"kind":"options","prefix":[],"flags":["-v"],
        "values":[{"name":"-X","match":"GET","repeat":"last"},"-o"],
        "operands":true,"unknown_options":"skip","require_all":["-X"],"forbid":["-v"]});
    let row = json!({"id":"method","decision":"allow",
        "conditions":{"domain":"argv","executable":"acme"},
        "requirements":{"arguments":grammar},"on_unmet":{"decision":"deny"}});
    let image = prepared(vec![row.clone()]);
    let restored =
        configuration::Evaluator::from_authenticated_compiled(image.compiled_bytes().to_vec())
            .unwrap();
    for (suffix, allowed) in [
        (vec![], true),
        (vec!["-k"], true),
        (vec!["-kzz", "value"], true),
        (vec!["--unrelated=XPOST"], true),
        (vec!["-oXPOST"], true),
        (vec!["--", "-kXPOST"], true),
        (vec!["-kXPOST"], false),
        (vec!["-kX", "POST"], false),
        (vec!["-kkXPOST"], false),
        (vec!["-kv"], false),
        (vec!["-XPOST"], false),
    ] {
        let mut args = vec!["-X", "GET"];
        args.extend(suffix);
        let expected = if allowed {
            Decision::Allow
        } else {
            Decision::Deny
        };
        assert_eq!(
            evaluate(row.clone(), &args)["decision"],
            json!(expected),
            "{args:?}"
        );
        for image in [&image, &restored] {
            assert_eq!(
                image.evaluate(&request(&args)).unwrap().decision,
                expected,
                "{args:?}"
            );
        }
    }
}

#[test]
fn skipped_options_respect_disabled_short_clusters() {
    let grammar = json!({"kind":"options","prefix":[],"flags":["-v"],
        "values":[{"name":"-r","match":"safe"}],"short_clusters":false,
        "operands":true,"unknown_options":"skip","forbid":["-v"]});
    let row = json!({"id":"no-clusters","decision":"allow",
        "conditions":{"domain":"argv","executable":"acme"},
        "requirements":{"arguments":grammar},"on_unmet":{"decision":"deny"}});
    let image = prepared(vec![row.clone()]);
    let restored =
        configuration::Evaluator::from_authenticated_compiled(image.compiled_bytes().to_vec())
            .unwrap();
    for (args, expected) in [
        (vec!["-future-display", "main.go"], Decision::Allow),
        (vec!["-subtest-mode=exclude-parents"], Decision::Allow),
        (vec!["-krunsafe"], Decision::Allow),
        (vec!["-r", "safe"], Decision::Allow),
        (vec!["-rsafe"], Decision::Allow),
        (vec!["--", "-v"], Decision::Allow),
        (vec!["-v"], Decision::Deny),
        (vec!["-r"], Decision::Deny),
        (vec!["-r", "unsafe"], Decision::Deny),
        (vec!["-future-display", "-runsafe"], Decision::Deny),
        (vec!["-future-display", "-v"], Decision::Deny),
    ] {
        assert_eq!(evaluate(row.clone(), &args)["decision"], json!(expected));
        for evaluator in [&image, &restored] {
            assert_eq!(
                evaluator.evaluate(&request(&args)).unwrap().decision,
                expected,
                "{args:?}"
            );
        }
    }
}

#[test]
fn negated_selectors_match_present_values_outside_their_inner_selector() {
    let blocked = json!({"kind":"options","prefix":[],"flags":[],
        "values":[{"name":"--profile","match":{"not":{"one_of":["acme-prod","acme-admin"]}}}],
        "operands":true,"unknown_options":"skip","require_all":["--profile"]});
    assert_eq!(
        evaluate(rule(blocked.clone()), &["s3", "ls", "--profile", "acme-ro"])["decision"],
        "allow"
    );
    for args in [
        vec!["s3", "ls", "--profile", "acme-prod"],
        vec![
            "s3",
            "ls",
            "--profile",
            "acme-ro",
            "--profile",
            "acme-admin",
        ],
        vec!["s3", "ls"],
    ] {
        assert_eq!(
            evaluate(rule(blocked.clone()), &args)["decision"],
            "ask",
            "{args:?}"
        );
    }
    let row = json!({"id":"blocked","decision":"allow","conditions":{"domain":"argv","executable":"acme"},
        "requirements":{"arguments":blocked},"on_unmet":{"decision":"deny"}});
    let message =
        |args: &[&str]| crate::agent_message::detail(&evaluate(row.clone(), args)).unwrap();
    assert!(
        message(&["--profile", "acme-prod"])
            .contains("--profile must not be any of acme-prod, acme-admin.")
    );
    let mut one = row.clone();
    one["requirements"]["arguments"]["values"][0]["match"] = json!({"not":"acme-prod"});
    assert!(
        crate::agent_message::detail(&evaluate(one, &["--profile", "acme-prod"]))
            .unwrap()
            .contains("--profile must not be acme-prod.")
    );
    // Patterns inside a negation are prepared and declared like any other.
    let pattern = rule(json!({"kind":"prefix","values":[{"not":{"regex":"prod-.*"}}]}));
    assert_eq!(evaluate(pattern.clone(), &["dev-1"])["decision"], "allow");
    assert_eq!(evaluate(pattern.clone(), &["prod-1"])["decision"], "ask");
    assert_eq!(
        document(&[pattern]).unwrap()["capabilities"],
        json!([
            "argument-rules-v1",
            "negated-selectors-v1",
            "regex-v1",
            "structured-rules-v1"
        ])
    );
    for invalid in [
        json!({"not":{"not":"x"}}),
        json!({"not":"x","exact":"y"}),
        json!({"not":[]}),
    ] {
        assert!(selectors::text(&invalid, false).is_err(), "{invalid}");
    }
}

#[test]
fn ignore_case_selectors_compare_ascii_letters_without_case() {
    let matches = |selector: Value, value: &str| {
        evaluate(rule(json!({"kind":"prefix","values":[selector]})), &[value])["decision"]
            == "allow"
    };
    for selector in [
        json!({"ignore_case":"acme/Web"}),
        json!({"ignore_case":{"exact":"acme/web"}}),
        json!({"ignore_case":{"one_of":["other/api","ACME/web"]}}),
    ] {
        assert!(matches(selector.clone(), "Acme/WEB"), "{selector}");
        assert!(!matches(selector.clone(), "acme/web-other"), "{selector}");
    }
    let prefix = json!({"ignore_case":{"prefix":"repos/acme/web/"}});
    assert!(matches(prefix.clone(), "repos/Acme/Web/pulls"));
    for other in ["repos/acme/web-other/pulls", "repos/acme/web", "é"] {
        assert!(!matches(prefix.clone(), other), "{other}");
    }
    // The Kelvin sign folds to k in Unicode, but it is a different character.
    assert!(!matches(json!({"ignore_case":"k"}), "\u{212a}"));
    // Compiled plans index literal words; a wrapped word must still be found.
    let row = |id: &str, executable: Value, arguments: Value, decision: &str| {
        json!({"id":id,"decision":decision,"conditions":{"domain":"argv",
            "executable":executable,"arguments":arguments}})
    };
    let delete = json!({"kind":"prefix","values":["repo",{"ignore_case":"Delete"}]});
    let purge = json!({"kind":"prefix","values":["purge"]});
    assert_decisions(
        &[
            row("open", json!("acme"), json!({"kind":"any"}), "allow"),
            row("delete", json!("acme"), delete, "deny"),
            row("purge", json!({"ignore_case":"ACME"}), purge, "deny"),
        ],
        &[
            (vec!["repo", "delete"], Decision::Deny),
            (vec!["repo", "DELETE", "web"], Decision::Deny),
            (vec!["repo", "view"], Decision::Allow),
            (vec!["purge"], Decision::Deny),
        ],
    );
    let blocked = json!({"not":{"ignore_case":"acme-prod"}});
    assert!(!matches(blocked.clone(), "ACME-prod"));
    assert!(matches(blocked, "acme-dev"));
    assert_eq!(
        document(&[rule(
            json!({"kind":"prefix","values":[{"ignore_case":"acme"}]})
        )])
        .unwrap()["capabilities"],
        json!([
            "argument-rules-v1",
            "ignore-case-selectors-v1",
            "structured-rules-v1"
        ])
    );
    for invalid in [
        json!({"ignore_case":{"regex":"acme"}}),
        json!({"ignore_case":{"glob":"acme*"}}),
        json!({"ignore_case":{"not":"acme"}}),
        json!({"ignore_case":{"ignore_case":"acme"}}),
        json!({"ignore_case":true}),
    ] {
        assert!(selectors::text(&invalid, false).is_err(), "{invalid}");
    }
}

#[test]
fn generated_requirement_feedback_names_missing_options_without_values() {
    let row = json!({"id":"required","decision":"allow","conditions":{"domain":"argv","executable":"acme"},"requirements":{"arguments":{"kind":"options","prefix":[],"flags":["--read-only"],"values":["--password"],"operands":false,"require_all":["--read-only"]}},"on_unmet":{"decision":"deny"}});
    let value = evaluate(row, &["--password", "Acme-private-value"]);
    assert_eq!(value["decision"], "deny");
    assert!(!value.to_string().contains("Acme-private-value"));
    assert!(
        crate::agent_message::detail(&value)
            .unwrap()
            .contains("--read-only")
    );
    let row = json!({"id":"literal","decision":"allow","conditions":{"domain":"mcp","server":"acme","tool":"inspect","fields":{"/metadata":{"exact":{"root":"project","regex":"literal"}}}}});
    let source = document(&[row]).unwrap();
    assert_eq!(source["capabilities"], json!(["structured-rules-v1"]));
    assert!(CustomRules::from_yaml(&source.to_string()).is_ok());
}

#[test]
fn unknown_options_are_named_without_their_values() {
    let row = json!({"id":"copy","decision":"allow","conditions":{"domain":"argv","executable":"acme"},"requirements":{"arguments":{"kind":"options","prefix":[],"flags":["-p","--force"],"values":[],"operands":true,"short_clusters":true}},"on_unmet":{"decision":"deny"}});
    for (arguments, expected) in [
        (&["-R", "docs"][..], json!("-R")),
        (&["-pR", "-a"][..], json!("-R")),
        (&["--label=Acme-private-value"][..], json!("--label")),
        // The word after an undeclared option can be its value.
        (&["--label", "--Acme-private-value"][..], json!("--label")),
        (&["--bad`name", "--Acme-private-value"][..], Value::Null),
        // A declared option in an unsupported form is not an unknown one.
        (&["--force=Acme-private-value"][..], Value::Null),
        (&["--bad`name"][..], Value::Null),
    ] {
        let value = evaluate(row.clone(), arguments);
        assert_eq!(value["decision"], "deny");
        let check = &value["requirement_checks"][0];
        assert_eq!(check["code"], "unknown_option", "{arguments:?}");
        assert_eq!(
            check["evidence"]["unknown_option"], expected,
            "{arguments:?}"
        );
        assert!(!value.to_string().contains("Acme-private-value"));
    }
}

#[test]
fn feedback_offers_the_alternative_in_the_form_the_request_used() {
    let row = json!({"id":"search","decision":"allow","conditions":{"domain":"argv","executable":"acme"},"requirements":{"arguments":{"kind":"options","prefix":[],"flags":["--no-config","--files","-n"],"values":[],"operands":true,"require_all":["--no-config"]}},"on_unmet":{"decision":"deny","alternatives":["acme --no-config -n PATTERN","acme --no-config --files"]}});
    for (arguments, expected) in [
        (&["--files"][..], "Candidate: acme --no-config --files."),
        (
            &["-n", "acme"][..],
            "Candidate: acme --no-config -n PATTERN.",
        ),
        (&["acme"][..], "Candidate: acme --no-config -n PATTERN."),
    ] {
        let value = evaluate(row.clone(), arguments);
        assert_eq!(value["decision"], "deny");
        let detail = crate::agent_message::detail(&value).unwrap();
        assert!(detail.contains(expected), "{arguments:?}: {detail}");
    }
}

#[test]
fn alternatives_only_guidance_is_delivered_without_inventing_a_failure() {
    let row = json!({"id":"candidate","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}},"guidance":{"alternatives":["acme inspect --read-only"]}});
    let value = evaluate(row, &[]);
    assert_eq!(value["decision"], "allow");
    assert_eq!(value["requirement_checks"], json!([]));
    assert_eq!(
        crate::agent_message::detail(&value).as_deref(),
        Some(
            "Candidate: acme inspect --read-only. Revised requests receive a new policy evaluation."
        )
    );
    assert!(crate::agent_message::detail(&json!({})).is_none());
}

#[test]
fn cache_repair_command_preserves_the_project_as_one_literal_argument() {
    let project = crate::test_support::absolute("/workspace/acme's $(echo private); project");
    let route = crate::agent_message::cache_repair(&project).unwrap();
    for invalid in [
        "relative",
        "/workspace/acme\nproject",
        "/workspace/acme\0project",
    ] {
        assert!(crate::agent_message::cache_repair(invalid).is_none());
    }
    if cfg!(windows) {
        assert_eq!(
            route,
            "shield doctor --project 'C:/workspace/acme''s $(echo private); project'"
        );
        return;
    }
    let bundle =
        configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let evaluator =
        configuration::Evaluator::new(vec![(Scope::Project, bundle.snapshot().unwrap())]).unwrap();
    let parsed = crate::shell::analyze(
        &route,
        crate::shell::Dialect::Posix,
        &crate::test_support::absolute("/workspace"),
        &crate::test_support::absolute("/workspace"),
        &evaluator,
    )
    .unwrap();
    let operations = parsed["operations"].as_array().unwrap();
    assert_eq!(operations.len(), 1, "{parsed}");
    assert_eq!(
        operations[0]["request"]["arguments"],
        json!(["doctor", "--project", project])
    );
}

#[test]
#[cfg(unix)]
fn ripgrep_accepts_ordinary_searches_and_checks_visible_options_and_paths() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/app.js"), "Acme").unwrap();
    let evaluator = prepared(vec![
        json!({"id":"tree","decision":"allow","conditions":{"domain":"argv","executable":"rg","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":".aws"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let decide = |args: &[&str]| {
        let req = Request {
            executable: "rg".into(),
            arguments: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: root.to_string_lossy().into_owned(),
            project: root.to_string_lossy().into_owned(),
        };
        evaluator.evaluate(&req).unwrap().decision
    };
    for args in [
        &["Acme"][..],
        &["--files"],
        &["-n", "Acme", "src/app.js"],
        &["-g", "*.js", "Acme", "src"],
        &["--files", "-g", "*.js"],
        &["--files", "--hidden", "-g", "!.git", "."],
        &["--hidden", "--files"],
        &["--no-ignore", "--hidden", "--files"],
        &["--no-config", "--no-ignore", "Acme"][..],
        &[
            "--no-config",
            "--no-ignore",
            "-n",
            "-S",
            "-C",
            "2",
            "-tjs",
            "Acme",
            "src",
        ],
        &["--no-config", "-g", "*.js", "-m3", "Acme", "src/app.js"],
        &["--no-config", "--files"],
        &["--no-config", "--files", "src"],
        &["--no-config", "-l", "--", "-Acme", "src/app.js"],
        &["--no-config", "Acme"],
        &["--no-config", "Acme", "src"],
        &["--no-config", "-g", "*.js", "Acme", "src"],
        &["--no-config", "--files", "-g", "*.js"],
        &["--no-config", "--no-ignore", "-g", "*.js", "Acme", "src"],
        &["--no-config", "--no-ignore", "--glob=*.js", "Acme"],
        // Hidden content searches read every existing descendant.
        &["--hidden", "Acme", "src"],
        &["--no-config", "--hidden", "Acme"],
        // Ripgrep parses options after paths.
        &["--no-config", "Acme", "src", "-n"],
        &["--no-config", "Acme", "missing"],
    ] {
        assert_eq!(decide(args), Decision::Allow, "{args:?}");
    }
    for args in [
        &["--pre", "sh", "Acme"][..],
        &["--follow", "Acme", "src"],
        &["--no-config", "--pre", "sh", "Acme"],
        &["--no-config", "-g"],
        &["--no-config", "Acme", ".aws/missing"],
    ] {
        assert_eq!(decide(args), Decision::Deny, "{args:?}");
    }
    // A listing without --no-ignore counts every existing entry, so an existing
    // credential directory blocks it; the visible content walk skips it.
    std::fs::create_dir(root.join(".aws")).unwrap();
    assert_eq!(decide(&["Acme", ".aws"]), Decision::Deny);
    assert_eq!(decide(&["Acme"]), Decision::Deny);
    assert_eq!(decide(&["--hidden", "Acme"]), Decision::Deny);
    assert_eq!(decide(&["--no-config", "--files"]), Decision::Deny);
    assert_eq!(decide(&["--files", "--hidden"]), Decision::Deny);
    assert_eq!(
        decide(&["--no-ignore", "--files", "--hidden"]),
        Decision::Deny
    );
    assert_eq!(
        decide(&["--no-config", "--no-ignore", "Acme", "."]),
        Decision::Allow
    );
    assert_eq!(
        decide(&["--no-config", "Acme", "src/app.js"]),
        Decision::Allow
    );
}

#[test]
#[cfg(unix)]
fn fixed_text_filters_bind_each_file_and_reject_effectful_programs() {
    let root = assert_fs::TempDir::new().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::fs::write(root.path().join("item"), "Acme").unwrap();
    std::fs::write(outside.path().join("secret"), "Acme").unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret"), root.path().join("escape")).unwrap();
    std::fs::create_dir(root.path().join(".aws")).unwrap();
    std::fs::write(root.path().join(".aws/config"), "Acme").unwrap();
    let evaluator = prepared(vec![
        json!({"id":"read","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["sed","awk","jq","sort","uniq","cut","diff","cmp"]},"arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":".aws"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    for (executable, arguments, expected) in [
        ("sed", vec!["-n", "1,20p", "item"], Decision::Allow),
        ("sed", vec!["-n", "/acme/{n;p;}", "item"], Decision::Allow),
        (
            "sed",
            vec!["-n", "1{r .aws/config\n}", "item"],
            Decision::Deny,
        ),
        ("sed", vec!["-n", "1{w out\n}", "item"], Decision::Deny),
        ("sed", vec!["-n", "1{e id}", "item"], Decision::Deny),
        (
            "awk",
            vec!["-F:", "{print $1, $2}", "item"],
            Decision::Allow,
        ),
        (
            "jq",
            vec!["-r", ".items[0].name | tostring", "item"],
            Decision::Allow,
        ),
        ("sort", vec!["-k1,1", "item"], Decision::Allow),
        ("uniq", vec!["-c", "item"], Decision::Allow),
        ("cut", vec!["-d:", "-f1", "item"], Decision::Allow),
        ("diff", vec!["-U3", "item", "item"], Decision::Allow),
        ("cmp", vec!["-s", "item", "item"], Decision::Allow),
        ("sed", vec!["-i", "1,20p", "item"], Decision::Deny),
        ("sed", vec!["-n", "1p; e id", "item"], Decision::Deny),
        (
            "awk",
            vec!["{print $1 > \"output\"}", "item"],
            Decision::Deny,
        ),
        ("jq", vec!["env", "item"], Decision::Deny),
        ("jq", vec!["-f", "item", "item"], Decision::Deny),
        ("sort", vec!["-o", "item", "item"], Decision::Deny),
        ("uniq", vec!["item", "output"], Decision::Deny),
        ("sed", vec!["p", "escape"], Decision::Deny),
        ("awk", vec!["{print $1}", ".aws/config"], Decision::Deny),
        ("jq", vec![".", "missing"], Decision::Allow),
        ("diff", vec!["-u", "item", "escape"], Decision::Deny),
    ] {
        let request = Request {
            executable: executable.into(),
            arguments: arguments.iter().map(|s| (*s).into()).collect(),
            cwd: root.path().to_string_lossy().into_owned(),
            project: root.path().to_string_lossy().into_owned(),
        };
        assert_eq!(
            evaluator.evaluate(&request).unwrap().decision,
            expected,
            "{request:?}"
        );
    }
}

#[test]
fn missing_text_filter_inputs_keep_read_boundaries() {
    let root = assert_fs::TempDir::new().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::fs::write(root.path().join("item"), "{}").unwrap();
    std::fs::create_dir(root.path().join(".aws")).unwrap();
    std::fs::create_dir(root.path().join("directory")).unwrap();
    let outside_missing = outside
        .path()
        .join("missing.json")
        .to_string_lossy()
        .into_owned();
    let evaluator = prepared(vec![
        json!({"id":"read","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["sed","awk","jq","sort","uniq","cut","diff","cmp"]},"arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":".aws"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    for (executable, arguments, expected) in [
        (
            "jq",
            vec![
                ".version",
                "packages/backend/node_modules/acme/package.json",
            ],
            Decision::Allow,
        ),
        (
            "jq",
            vec![".version", "item", "missing.json"],
            Decision::Allow,
        ),
        ("sed", vec!["-n", "1p", "missing"], Decision::Allow),
        ("awk", vec!["{print $1}", "missing"], Decision::Allow),
        ("sort", vec!["missing"], Decision::Allow),
        ("uniq", vec!["missing"], Decision::Allow),
        ("cut", vec!["-f1", "missing"], Decision::Allow),
        ("diff", vec!["item", "missing"], Decision::Allow),
        ("cmp", vec!["item", "missing"], Decision::Allow),
        ("jq", vec![".version", ".aws/missing.json"], Decision::Deny),
        (
            "jq",
            vec![".version", outside_missing.as_str()],
            Decision::Deny,
        ),
        (
            "jq",
            vec![".version", "item", outside_missing.as_str()],
            Decision::Deny,
        ),
        ("jq", vec![".version", "directory"], Decision::Deny),
        ("jq", vec!["env", "missing"], Decision::Deny),
        ("jq", vec!["-f", "missing", "item"], Decision::Deny),
        ("sed", vec!["-i", "s/a/b/", "missing"], Decision::Deny),
    ] {
        let request = Request {
            executable: executable.into(),
            arguments: arguments.into_iter().map(str::to_owned).collect(),
            cwd: root.path().to_string_lossy().into_owned(),
            project: root.path().to_string_lossy().into_owned(),
        };
        assert_eq!(
            evaluator.evaluate(&request).unwrap().decision,
            expected,
            "{request:?}"
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.path().join("absent"), root.path().join("dangling"))
            .unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("outside-link")).unwrap();
        std::os::unix::fs::symlink("absent-parent", root.path().join("dangling-parent")).unwrap();
        for operand in [
            "dangling",
            "outside-link/missing.json",
            "dangling-parent/missing.json",
        ] {
            let request = Request {
                executable: "jq".into(),
                arguments: vec![".version".into(), operand.into()],
                cwd: root.path().to_string_lossy().into_owned(),
                project: root.path().to_string_lossy().into_owned(),
            };
            assert_eq!(
                evaluator.evaluate(&request).unwrap().decision,
                Decision::Deny,
                "{operand}"
            );
        }
    }
}

#[test]
fn jq_binding_and_program_files_follow_read_target_policy() {
    let root = assert_fs::TempDir::new().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let outside_file = outside.path().join("outside.json");
    std::fs::write(&outside_file, "{}").unwrap();
    std::fs::write(root.path().join("item"), "{}").unwrap();
    std::fs::create_dir(root.path().join("private")).unwrap();
    std::fs::create_dir(root.path().join("directory")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_file, root.path().join("escape")).unwrap();
        std::os::unix::fs::symlink("missing", root.path().join("dangling")).unwrap();
    }
    let evaluator = prepared(vec![
        json!({"id":"read","decision":"allow","conditions":{"domain":"argv","executable":"jq","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":"private"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let check = |arguments: &[&str], expected| {
        let request = Request {
            executable: "jq".into(),
            arguments: arguments.iter().map(|value| (*value).into()).collect(),
            cwd: root.path().to_string_lossy().into_owned(),
            project: root.path().to_string_lossy().into_owned(),
        };
        assert_eq!(
            evaluator.evaluate(&request).unwrap().decision,
            expected,
            "{request:?}"
        );
    };
    for flag in ["--slurpfile", "--rawfile"] {
        check(&["-n", flag, "data", "item", "$data"], Decision::Allow);
        for (file, expected) in [
            ("item", Decision::Allow),
            ("missing", Decision::Allow),
            ("private/missing", Decision::Deny),
            ("directory", Decision::Deny),
            (outside_file.to_str().unwrap(), Decision::Deny),
            #[cfg(unix)]
            ("escape", Decision::Deny),
            #[cfg(unix)]
            ("dangling", Decision::Deny),
        ] {
            check(&[flag, "data", file, "$data", "item"], expected);
        }
        check(&[flag, "data", "item", "inputs"], Decision::Deny);
    }
    let program = |name: &str, source: &str| std::fs::write(root.path().join(name), source);
    program("select.jq", "# Acme rules\n.rules[] | select(.id)\n").unwrap();
    program("environment.jq", ".id, env.HOME").unwrap();
    program("module.jq", "include \"acme\"; .id").unwrap();
    program("large.jq", &format!(".id{}| env", " ".repeat(65_536))).unwrap();
    std::fs::write(root.path().join("binary.jq"), b".id \xff").unwrap();
    program("private/select.jq", ".id").unwrap();
    std::fs::write(outside.path().join("select.jq"), ".id").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("select.jq", root.path().join("link.jq")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("select.jq"),
            root.path().join("escape.jq"),
        )
        .unwrap();
    }
    for flag in ["-f", "--from-file", "-rf"] {
        for (file, expected) in [
            ("select.jq", Decision::Allow),
            #[cfg(unix)]
            ("link.jq", Decision::Allow),
            ("environment.jq", Decision::Deny),
            ("module.jq", Decision::Deny),
            ("large.jq", Decision::Deny),
            ("binary.jq", Decision::Deny),
            ("missing.jq", Decision::Deny),
            ("directory", Decision::Deny),
            ("private/select.jq", Decision::Deny),
            (
                outside.path().join("select.jq").to_str().unwrap(),
                Decision::Deny,
            ),
            #[cfg(unix)]
            ("escape.jq", Decision::Deny),
        ] {
            check(&[flag, file, "item", "-c"], expected);
        }
        check(
            &["--slurpfile", "data", "item", flag, "select.jq"],
            Decision::Allow,
        );
        check(&[flag, "select.jq", "private/missing"], Decision::Deny);
        check(&["item", flag, "select.jq"], Decision::Deny);
    }
}

#[cfg(unix)]
#[test]
fn diff_accepts_only_the_null_device_as_an_empty_input() {
    let root = assert_fs::TempDir::new().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let outside_file = outside.path().join("acme.txt");
    std::fs::write(&outside_file, "acme\n").unwrap();
    std::fs::write(root.path().join("new.txt"), "acme\n").unwrap();
    std::fs::create_dir_all(root.path().join("dev")).unwrap();
    std::fs::create_dir(root.path().join("private")).unwrap();
    std::fs::write(root.path().join("private/key"), "acme\n").unwrap();
    std::os::unix::fs::symlink("/dev/null", root.path().join("dev/null")).unwrap();
    std::os::unix::fs::symlink(&outside_file, root.path().join("escape")).unwrap();
    let evaluator = prepared(vec![
        json!({"id":"read","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["diff","cmp"]},"arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":"private"}]}}},"on_unmet":{"decision":"deny"}}),
    ]);
    let outside_file = outside_file.to_str().unwrap();
    for (executable, arguments, expected) in [
        ("diff", ["-u", "/dev/null", "new.txt"], Decision::Allow),
        ("diff", ["-u", "new.txt", "/dev/null"], Decision::Allow),
        ("diff", ["-u", "/dev/null", "private/key"], Decision::Deny),
        ("diff", ["-u", "/dev/null", outside_file], Decision::Deny),
        ("diff", ["-u", "/dev/null", "escape"], Decision::Deny),
        ("diff", ["-u", "/dev/zero", "new.txt"], Decision::Deny),
        ("diff", ["-u", "dev/null", "new.txt"], Decision::Deny),
        (
            "diff",
            ["-u", "/dev/../dev/null", "new.txt"],
            Decision::Deny,
        ),
        ("cmp", ["-l", "/dev/null", "new.txt"], Decision::Deny),
    ] {
        let request = Request {
            executable: executable.into(),
            arguments: arguments.iter().map(|word| (*word).into()).collect(),
            cwd: root.path().to_string_lossy().into_owned(),
            project: root.path().to_string_lossy().into_owned(),
        };
        assert_eq!(
            evaluator.evaluate(&request).unwrap().decision,
            expected,
            "{request:?}"
        );
    }
}

#[test]
fn session_temp_root_and_argument_path_opt_in_are_declared_and_bounded() {
    let grammar = json!({"kind":"options","prefix":["test"],"flags":[],"values":["--config"],"operands":true});
    let selection = json!({"path":{"within":{"root":"project"}},"kind":"file","accept":"verified_session_temp"});
    let row = |selection: &Value| {
        json!({"id":"yarn-test","decision":"allow","conditions":{"domain":"argv","executable":"yarn",
            "arguments":{"kind":"any"}},"requirements":{"argument_paths":{"grammar":grammar,
            "options":{"--config":selection}}},"on_unmet":{"decision":"ask"}})
    };
    let mut source = document(&[row(&selection)]).unwrap();
    let caps = source["capabilities"].as_array().unwrap();
    assert!(caps.contains(&json!("session-temp-root-v1")), "{caps:?}");
    assert!(
        !caps.contains(&json!("argument-path-git-file-v1")),
        "{caps:?}"
    );
    assert!(!caps.contains(&json!("access-paths-v1")), "{caps:?}");
    assert!(CustomRules::from_yaml(&source.to_string()).is_ok());
    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "session-temp-root-v1");
    assert!(CustomRules::from_yaml(&source.to_string()).is_err());

    // Standalone `root: session_temp` (including `exact`) requires `session-temp-root-v1` + `location-v1`, not `access-paths-v1`.
    for direct in [
        json!({"id":"session-config","decision":"allow",
            "conditions":{"domain":"file","action":"read"},
            "requirements":{"sources":{"all":{"within":{"root":"session_temp"}}}},
            "on_unmet":{"decision":"ask"}}),
        json!({"id":"session-exact-source","decision":"allow",
            "conditions":{"domain":"file","action":"read"},
            "requirements":{"sources":{"all":{"exact":{"root":"session_temp","path":"vitest.config.mjs"}}}},
            "on_unmet":{"decision":"ask"}}),
        json!({"id":"session-exact-cwd","decision":"allow",
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["check"]},
                "cwd":{"exact":{"root":"session_temp"}}}}),
    ] {
        let mut direct_doc = document(&[direct]).unwrap();
        let direct_caps = direct_doc["capabilities"].as_array().unwrap();
        assert!(
            direct_caps.contains(&json!("session-temp-root-v1")),
            "{direct_caps:?}"
        );
        assert!(
            direct_caps.contains(&json!("location-v1")),
            "{direct_caps:?}"
        );
        assert!(
            !direct_caps.contains(&json!("access-paths-v1")),
            "{direct_caps:?}"
        );
        assert!(CustomRules::from_yaml(&direct_doc.to_string()).is_ok());
        direct_doc["capabilities"]
            .as_array_mut()
            .unwrap()
            .retain(|cap| cap != "session-temp-root-v1");
        assert!(CustomRules::from_yaml(&direct_doc.to_string()).is_err());
    }
    // `trust_execution` also accepts the narrower `session_temp` writable scope.
    let trusted_session = json!({"id":"trusted-session-script","decision":"allow","trust_execution":true,
        "conditions":{"domain":"argv","executable":"node","arguments":{"kind":"exact","values":["check.mjs"]},
            "cwd":{"within":{"root":"session_temp"}}}});
    assert!(document(&[trusted_session]).is_ok());

    // `accept: verified_session_temp` requires bare `path.within: {root: project}`.
    for invalid in [
        json!({"path":{"within":{"root":"write"}},"accept":"verified_session_temp"}),
        json!({"path":{"within":{"root":"project","path":"config"}},"accept":"verified_session_temp"}),
        json!({"path":{"outside":{"root":"project"}},"accept":"verified_session_temp"}),
        json!({"path":{"exact":{"root":"project"}},"accept":"verified_session_temp"}),
        json!({"path":{"within":{"root":"project"}},"accept":"session_temp"}),
    ] {
        assert!(document(&[row(&invalid)]).is_err(), "{invalid}");
    }
    // `recursive: true` and `exclude` / `match` are allowed with `accept: verified_session_temp`.
    let extended = json!({"path":{"within":{"root":"project"},"exclude":[{"root":"project","path":".shield"}],"match":{"glob":"*.mjs"}},"recursive":true,"accept":"verified_session_temp"});
    assert!(document(&[row(&extended)]).is_ok());
}

#[test]
fn git_fast_import_pipeline_admission_requires_capability_and_bounded_shape() {
    let rule = json!({
        "id": "fast-import-local",
        "decision": "allow",
        "conditions": {
            "domain": "argv",
            "executable": "git",
            "arguments": {"kind": "prefix", "values": ["fast-import"]}
        },
        "requirements": {
            "git_fast_import_pipeline": {
                "producer": "local_git_fast_export",
                "destination": {"within": {"root": "write"}}
            }
        },
        "on_unmet": {"decision": "ask"}
    });
    let mut source = document(std::slice::from_ref(&rule)).unwrap();
    let caps = source["capabilities"].as_array().unwrap();
    assert!(
        caps.contains(&json!("git-fast-import-pipeline-v1")),
        "{caps:?}"
    );
    assert!(caps.contains(&json!("location-v1")), "{caps:?}");
    assert!(caps.contains(&json!("access-paths-v1")), "{caps:?}");
    assert!(CustomRules::from_yaml(&source.to_string()).is_ok());

    source["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "git-fast-import-pipeline-v1");
    assert!(CustomRules::from_yaml(&source.to_string()).is_err());

    for invalid in [
        json!({"producer": "any_pipe", "destination": {"within": {"root": "project"}}}),
        json!({"producer": "local_git_fast_export", "destination": {"outside": {"root": "project"}}}),
        json!({"producer": "local_git_fast_export", "destination": {"exact": {"root": "project"}}}),
        json!({"producer": "local_git_fast_export"}),
        json!({"producer": "local_git_fast_export", "destination": {"within": {"root": "project"}}, "extra": true}),
    ] {
        let mut bad = rule.clone();
        bad["requirements"]["git_fast_import_pipeline"] = invalid.clone();
        assert!(document(&[bad]).is_err(), "{invalid}");
    }
    let mut in_conditions = rule;
    in_conditions["conditions"]["git_fast_import_pipeline"] =
        in_conditions["requirements"]["git_fast_import_pipeline"].clone();
    in_conditions
        .as_object_mut()
        .unwrap()
        .remove("requirements");
    in_conditions.as_object_mut().unwrap().remove("on_unmet");
    assert!(document(&[in_conditions]).is_err());

    // Proposal JSON schema matches admission: `destination` requires `within`.
    let defs = crate::policy::model::schema::definitions();
    let argv_req = defs["requirements"]["anyOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| {
            entry["properties"]
                .get("git_fast_import_pipeline")
                .is_some()
        })
        .unwrap();
    let dest = &argv_req["properties"]["git_fast_import_pipeline"]["properties"]["destination"];
    assert_eq!(dest["required"], json!(["within"]));
    assert!(dest["properties"].get("within").is_some());
    assert!(dest["properties"].get("outside").is_none());
    assert!(dest["properties"].get("exact").is_none());
}
