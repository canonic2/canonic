use super::*;
use crate::{configuration::Candidate, policy::Scope};

fn test_rule() -> Value {
    // Node can expand quoted patterns itself, after shell parsing completes.
    let grammar = json!({"kind":"options", "prefix":["--test"],
        "flags":["--test-only"], "values":["--test-name-pattern"],
        "operands":{"match":{"regex":r"^[^!\-*?\[\]{}()][^*?\[\]{}()]*$"},"min":0,"max":256}});
    json!({"id":"project-tests", "decision":"allow",
        "trust_execution":true, "when":[{"setting":"project_tests","equals":"enabled"}],
        "conditions":{"domain":"argv","executable":"node","arguments":grammar,
                       "cwd":{"within":{"root":"project"}}},
        "requirements":{"environment":{"unset_or_empty":["NODE_OPTIONS"]},
                        "argument_paths":{"grammar":grammar,"operands":{"kind":"file","path":{"within":{"root":"project"}}}}},
        "on_unmet":{"decision":"ask"}})
}

fn argv_rule(id: &str, decision: &str, executable: &str, args: &[&str]) -> Value {
    json!({"id":id,"decision":decision,"conditions":{
        "domain":"argv","executable":executable,"arguments":{"kind":"exact","values":args}}})
}

fn pack(rule: &Value, enabled: bool, overrides: &Value, custom: Option<Value>) -> Evaluator {
    let mut custom_shape = rule.clone();
    custom_shape.as_object_mut().unwrap().remove("when");
    custom_shape["decision"] = json!("allow");
    let mut capabilities = crate::policy::rules::document(&[custom_shape]).unwrap()["capabilities"]
        .as_array()
        .unwrap()
        .clone();
    capabilities.push(json!("settings-v1"));
    let document = json!({"schema_version":2,"kind":"pack","id":"acme/runtime","version":"1.0.0",
        "description":"Review execution of project tests", "license":"MIT","maintainers":["Acme"],
        "engines":{"shield":env!("CARGO_PKG_VERSION")},
        "capabilities":capabilities,
        "settings":{"project_tests":{"type":"choice","values":["enabled"],
            "description":"Trust project tests."}},"rules":[rule]})
    .to_string();
    let mut config = json!({"schema_version":1,"packs":[{"id":"acme/runtime","version":"1.0.0",
        "path":"runtime.yml","overrides":overrides}]});
    if enabled {
        config["packs"][0]["settings"] = json!({"project_tests":"enabled"});
    }
    let custom = custom.map(|rule| {
        config["rules"] = json!("rules.yml");
        crate::policy::rules::document(&[rule]).unwrap().to_string()
    });
    let snapshot = Candidate::from_yaml(&config.to_string())
        .unwrap()
        .capture(&[document], custom.as_deref())
        .unwrap();
    Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap()
}

#[test]
fn regular_file_requirement_uses_current_shell_filesystem_evidence() {
    let project = assert_fs::TempDir::new().unwrap();
    std::fs::write(project.path().join("input"), "acme").unwrap();
    let cwd = project.path().to_str().unwrap();
    let grammar = json!({"kind":"options","prefix":["inspect"],
        "flags":[],"values":[],"operands":true});
    let tar = json!({"kind":"options","prefix":[],
        "flags":["-t","-x","-z"],"values":["-f"],"operands":true});
    let rules = crate::policy::rules::document(&[
        json!({"id":"remove-input","decision":"allow","conditions":{
            "domain":"argv","executable":"rm","arguments":{"kind":"exact","values":["input"]}}}),
        json!({"id":"replace-with-directory","decision":"allow","conditions":{
            "domain":"argv","executable":"mkdir","arguments":{"kind":"exact","values":["input"]}}}),
        json!({"id":"page","decision":"allow","conditions":{
            "domain":"argv","executable":"head","arguments":{"kind":"exact","values":[]}}}),
        json!({"id":"save","decision":"allow","conditions":{
            "domain":"argv","executable":"tee","arguments":{"kind":"exact","values":["out.txt"]}}}),
        json!({"id":"output","decision":"allow","conditions":{"domain":"file","action":"write"},
            "requirements":{"destination":{"within":{"root":"project"}}},"on_unmet":{"decision":"ask"}}),
        json!({"id":"status","decision":"allow","conditions":{
            "domain":"argv","executable":"git","arguments":{"kind":"exact","values":["status","--short"]}}}),
        json!({"id":"compare","decision":"allow","conditions":{
            "domain":"argv","executable":"test","arguments":{"kind":"any"}}}),
        json!({"id":"archive","decision":"allow","conditions":{
            "domain":"argv","executable":"tar","arguments":{"kind":"any"},
            "argument_paths":{"grammar":tar,
                "options":{"-f":{"kind":"file","path":{"within":{"root":"project"}}}}}}}),
        json!({"id":"inspect-file","decision":"allow","conditions":{
            "domain":"argv","executable":"acme-check","arguments":grammar},
            "requirements":{"argument_paths":{"grammar":grammar,
                "operands":{"kind":"file","path":{"within":{"root":"project"}}}}},
            "on_unmet":{"decision":"ask"}}),
        json!({"id":"run-input","decision":"allow","trust_execution":true,"conditions":{
            "domain":"argv","executable":"node","cwd":{"within":{"root":"project"}},
            "arguments":{"kind":"exact","values":["input"]}},
            "requirements":{"argument_paths":{
                "grammar":{"kind":"options","prefix":[],"flags":[],"values":[],"operands":true},
                "operands":{"kind":"file","path":{"within":{"root":"project"}}}}},
            "on_unmet":{"decision":"ask"}}),
    ])
    .unwrap()
    .to_string();
    let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&rules))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
    for (source, expected) in [
        ("acme-check inspect input", "allow"),
        ("rm input && mkdir input", "allow"),
        ("rm input && mkdir input && acme-check inspect input", "ask"),
        ("node input", "allow"),
        ("rm input && node input", "ask"),
        ("node input; acme-check inspect input", "ask"),
        // A stage keeps its file evidence while the other stages only read.
        ("node input | head", "allow"),
        ("head | node input", "allow"),
        ("git status --short | node input | head", "allow"),
        ("acme-check inspect input | head", "allow"),
        ("tar -xzf input | head", "allow"),
        // Stages run together, so one that may change files leaves the others
        // without evidence, on either side and at any distance.
        ("node input | tee out.txt", "ask"),
        ("node input | head | tee out.txt", "ask"),
        ("rm input | node input", "ask"),
        ("rm input | head | node input", "ask"),
        ("node input | acme-check inspect input", "ask"),
        ("node input | head > out.txt", "ask"),
        // What a stage changed is unknown to the commands after the pipeline.
        ("node input | head && node input", "ask"),
        ("head | node input; node input", "ask"),
        ("tar -xzf input | head && node input", "ask"),
        // Commands that only read keep the evidence, in pipelines and lists.
        ("tar -tzf input | head", "allow"),
        ("tar -tzf input | head && node input", "allow"),
        ("TAR_OPTIONS=-v tar -tzf input && node input", "ask"),
        ("TAR_OPTIONS=-v tar -tzf input | head && node input", "ask"),
        ("tar -xzf input && node input", "ask"),
        ("git status --short && node input", "allow"),
        // So does a check on their output, unless a command inside changes files.
        (
            r#"test "$(git status --short)" = "" && node input"#,
            "allow",
        ),
        (r#"test "$(rm input)" = "" && node input"#, "ask"),
    ] {
        let report = analyze(source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
        assert_eq!(report["decision"], expected, "{source}: {report}");
    }
}

#[test]
fn trusted_execution_needs_an_operation_beyond_the_option_terminator() {
    let rule = |arguments: Value| {
        json!({"id":"python-script","decision":"allow","trust_execution":true,
        "conditions":{"domain":"argv","executable":"python3","cwd":{"within":{"root":"project"}},
            "arguments":arguments}})
    };
    let grammar = json!({"kind":"options","prefix":["--"],"flags":[],"values":[],"operands":true});
    for arguments in [
        grammar.clone(),
        json!({"kind":"exact","values":[""]}),
        json!({"kind":"options","prefix":[{"one_of":["--","-m"]}],
            "flags":[],"values":[],"operands":true}),
    ] {
        assert!(
            crate::policy::rules::document(&[rule(arguments.clone())]).is_err(),
            "{arguments}"
        );
    }
    assert!(
        crate::policy::rules::document(&[rule(json!({"kind":"exact","values":["--","suite.py"]}))])
            .is_ok()
    );

    let mut bounded = grammar;
    bounded["operands"] = json!({"match":{"regex":"^[a-z]+[.]py$"},"min":1,"max":1});
    let mut checked = rule(bounded.clone());
    checked["requirements"] = json!({"argument_paths":{"grammar":bounded,
        "operands":{"kind":"file","path":{"within":{"root":"project"}}}}});
    checked["on_unmet"] = json!({"decision":"ask"});
    assert!(crate::policy::rules::document(&[checked]).is_ok());
}

#[test]
fn trusted_execution_rejects_unrestricted_positional_arguments() {
    let rule = |executable: &str, arguments: &Value| {
        json!({"id":"python-suite","decision":"allow","trust_execution":true,
            "conditions":{"domain":"argv","executable":executable,"cwd":{"within":{"root":"project"}},
                "arguments":arguments}})
    };
    for arguments in [
        json!({"kind":"options","prefix":["-c"],"flags":[],"values":[],"operands":true}),
        json!({"kind":"sequence","prefix":["-c",{"regex":".*"}],"rest":{"kind":"none"}}),
    ] {
        let result = crate::policy::rules::document(&[rule("python3", &arguments)]);
        assert!(result.is_err(), "{arguments}");
    }
    // After literal operation tokens, the rule author chooses the operand matcher.
    for arguments in [
        json!({"kind":"options","prefix":["-m","unittest"],"flags":["-v"],"values":[],
            "operands":{"match":{"regex":"^suite_[a-z]+$"},"min":1,"max":2}}),
        json!({"kind":"sequence","prefix":["-m","unittest"],
            "rest":{"kind":"each","match":{"regex":"^suite_[a-z]+$"},"min":1,"max":2}}),
        json!({"kind":"options","prefix":["-c"],"flags":[],"values":[],
            "operands":{"match":{"one_of":["pass","print(1)"]},"min":1,"max":1}}),
    ] {
        let result = crate::policy::rules::document(&[rule("python3", &arguments)]);
        assert!(result.is_ok(), "{arguments}: {result:?}");
    }
}

#[test]
fn trusted_execution_requires_an_operation_before_pattern_operands() {
    let matcher = json!({"match":{"regex":".*"},"min":1,"max":1});
    let inline_options =
        json!({"kind":"options","prefix":["-c"],"flags":[],"values":[],"operands":matcher});
    let cases = [
        ("python3", inline_options.clone()),
        (
            "python3",
            json!({"kind":"sequence","prefix":["-c"],
                "rest":{"kind":"each","match":matcher["match"],"min":1,"max":1}}),
        ),
        ("bash", inline_options),
        (
            "node",
            json!({"kind":"options","prefix":[{"one_of":["scripts/task.mjs","-e"]}],
                "flags":[],"values":[],"operands":matcher}),
        ),
    ];
    let accepted: Vec<_> = cases
        .iter()
        .filter(|(executable, arguments)| {
            crate::policy::rules::document(&[
                json!({"id":"project-task","decision":"allow","trust_execution":true,
                    "conditions":{"domain":"argv","executable":executable,
                        "cwd":{"within":{"root":"project"}},"arguments":arguments}}),
            ])
            .is_ok()
        })
        .collect();
    assert!(accepted.is_empty(), "unexpectedly admitted {accepted:?}");
}

#[test]
fn trusted_literal_operands_keep_an_independent_file_check() {
    // Literal operands already bound the operation, so a file check with its
    // own grammar is an extra requirement, not what admits trust.
    let rule = json!({"id":"acme-check","decision":"allow","trust_execution":true,
        "conditions":{"domain":"argv","executable":"node","cwd":{"within":{"root":"project"}},
            "arguments":{"kind":"options","prefix":["scripts/check.mjs"],"flags":[],"values":[],
                "operands":{"match":{"one_of":["fixtures/input.json"]},"min":1,"max":1}}},
        "requirements":{"argument_paths":{
            "grammar":{"kind":"options","prefix":[],"flags":[],"values":[],"operands":true},
            "operands":{"kind":"file","path":{"within":{"root":"project"}}}}},
        "on_unmet":{"decision":"ask"}});
    let result = crate::policy::rules::document(&[rule]);
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn trusted_execution_uses_native_observations_in_large_environments() {
    let project = assert_fs::TempDir::new().unwrap();
    let cwd = project.path().to_str().unwrap();
    let engine = pack(&test_rule(), true, &json!({}), None);
    let mut files = crate::location::WorkingFiles::default();
    files.observe_environment((0..300).map(|index| format!("ACME_VAR_{index}")));
    let evaluate = |files: &crate::location::WorkingFiles| {
        analyze_with_working_files(
            "node --test",
            Dialect::Bash,
            cwd,
            None,
            cwd,
            &engine,
            &|| Ok(()),
            Some(files),
        )
        .unwrap()
    };

    assert_eq!(evaluate(&files)["decision"], "allow");
    files.observe_environment(std::iter::once("NODE_OPTIONS".into()));
    assert_eq!(evaluate(&files)["decision"], "ask");
}

#[test]
fn trusted_execution_uses_pack_arguments_paths_and_environment() {
    let temporary = assert_fs::TempDir::new().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir(&project).unwrap();
    for file in ["first.test.mjs", "second.test.mjs", "!literal.test.mjs"] {
        std::fs::write(project.join(file), "").unwrap();
    }
    std::fs::create_dir(project.join("directory")).unwrap();
    std::fs::write(temporary.path().join("outside.test.mjs"), "").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("../outside.test.mjs", project.join("escape.test.mjs")).unwrap();
    let cwd = project.to_str().unwrap();
    let rule = test_rule();
    let version = json!({"id":"node-version","decision":"allow","conditions":{"domain":"argv",
        "executable":"node","arguments":{"kind":"exact","values":["--version"]}}});
    let enabled = pack(&rule, true, &json!({}), Some(version));
    let empty = BTreeMap::new();
    let evaluate =
        |engine: &Evaluator, source: &str, environment: Option<&BTreeMap<String, String>>| {
            analyze_controlled(
                source,
                Dialect::Bash,
                cwd,
                environment,
                cwd,
                engine,
                &|| Ok(()),
            )
            .unwrap()
        };
    for command in [
        "node --test",
        "node --test first.test.mjs",
        "node --test --test-only second.test.mjs",
        "node --test && node --version",
    ] {
        assert_eq!(
            evaluate(&enabled, command, Some(&empty))["decision"],
            "allow",
            "{command}"
        );
    }
    assert_eq!(enabled.codex_prefixes(), []);
    for command in [
        "node --test missing.test.mjs",
        "node --test directory",
        "node --test escape.test.mjs",
        "node --test ../outside.test.mjs",
        "node --test --import first.test.mjs",
        "node --test '!literal.test.mjs'",
        "node --test '*.test.mjs'",
        "node --test first.test.mjs --unexpected",
        "node --test > output.txt",
        "node --test $(ls)",
        "env node --test",
        "NODE_OPTIONS= node --test",
    ] {
        assert_eq!(
            evaluate(&enabled, command, Some(&empty))["decision"],
            "ask",
            "{command}"
        );
    }
    assert_eq!(evaluate(&enabled, "node --test", None)["decision"], "ask");
    let preload = BTreeMap::from([("NODE_OPTIONS".into(), "--require=other.cjs".into())]);
    assert_eq!(
        evaluate(&enabled, "node --test", Some(&preload))["decision"],
        "ask"
    );

    let deny = json!({"id":"deny-tests","decision":"deny","conditions":{"domain":"argv",
        "executable":"node","arguments":{"kind":"exact","values":["--test"]}}});
    let ordinary = json!({"id":"ordinary-tests","decision":"allow","conditions":{"domain":"argv",
        "executable":"node","arguments":{"kind":"exact","values":["--test"]}}});
    for (active, overrides, custom, expected) in [
        (false, json!({}), None, "ask"),
        (true, json!({"project-tests":"ask"}), None, "ask"),
        (true, json!({"project-tests":"off"}), None, "ask"),
        (true, json!({}), Some(ordinary), "ask"),
        (true, json!({}), Some(deny), "deny"),
    ] {
        let engine = pack(&rule, active, &overrides, custom);
        assert_eq!(
            evaluate(&engine, "node --test", Some(&empty))["decision"],
            expected
        );
    }
}

#[test]
fn trusted_execution_project_scripts_override_a_generic_pack_ask() {
    let temporary = assert_fs::TempDir::new().unwrap();
    let project = temporary.path().join("project");
    let tools = project.join("tools");
    std::fs::create_dir_all(tools.join("nested")).unwrap();
    std::fs::create_dir(tools.join("directory.mjs")).unwrap();
    for file in ["tools/status.mjs", "tools/nested/check.cjs", "outside.js"] {
        std::fs::write(project.join(file), "").unwrap();
    }
    let outside = temporary.path().join("external.mjs");
    std::fs::write(&outside, "").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("../outside.js", tools.join("escape.js")).unwrap();

    let grammar = json!({"kind":"options","prefix":[],"flags":[],"values":[],
        "operands":{"match":{"regex":r"^(?:[.]/)?tools/.+[.](?:js|cjs|mjs)$"},"min":1,"max":1}});
    let ask = json!({"id":"review-node","decision":"ask","conditions":{
        "domain":"argv","executable":"node","arguments":{"kind":"any"}}});
    let mut custom = json!({"id":"project-tools","decision":"allow","conditions":{
        "domain":"argv","executable":"node","cwd":{"exact":{"root":"project"}},
        "arguments":grammar},
        "requirements":{"environment":{"unset_or_empty":["NODE_OPTIONS"]},
            "argument_paths":{"grammar":grammar,
                "operands":{"kind":"file","path":{"within":{"root":"project"},
                    "match":{"regex":r"^tools/.+[.](?:js|cjs|mjs)$"}}}}},
        "on_unmet":{"decision":"ask"}});
    let cwd = project.to_str().unwrap();
    let empty = BTreeMap::new();
    let evaluate = |engine: &Evaluator, source: &str, environment| {
        analyze_controlled(
            source,
            Dialect::Bash,
            cwd,
            environment,
            cwd,
            engine,
            &|| Ok(()),
        )
        .unwrap()
    };
    let source = "node tools/status.mjs";
    let pack_only = pack(&ask, true, &json!({}), None);
    let ordinary = pack(&ask, true, &json!({}), Some(custom.clone()));
    assert_eq!(
        evaluate(&pack_only, source, Some(&empty))["decision"],
        "ask"
    );
    assert_eq!(evaluate(&ordinary, source, Some(&empty))["decision"], "ask");

    custom["trust_execution"] = json!(true);
    let trusted = pack(&ask, true, &json!({}), Some(custom));
    for command in [source, "node ./tools/nested/check.cjs"] {
        let report = evaluate(&trusted, command, Some(&empty));
        assert_eq!(report["decision"], "allow", "{command}: {report}");
    }
    let outside = format!("node '{}'", outside.display());
    for command in [
        outside.as_str(),
        "node tools/../outside.js",
        "node tools/missing.mjs",
        "node tools/directory.mjs",
        "node --import tools/status.mjs tools/status.mjs",
        "node tools/status.mjs extra",
        "node tools/status.mjs > output.txt",
        "node $(printf tools/status.mjs)",
        "NODE_OPTIONS= node tools/status.mjs",
        "env node tools/status.mjs",
        #[cfg(unix)]
        "node tools/escape.js",
    ] {
        let report = evaluate(&trusted, command, Some(&empty));
        assert_eq!(report["decision"], "ask", "{command}: {report}");
    }
    let preload = BTreeMap::from([("NODE_OPTIONS".into(), "--require=outside.js".into())]);
    assert_eq!(
        evaluate(&trusted, source, Some(&preload))["decision"],
        "ask"
    );
    assert_eq!(evaluate(&trusted, source, None)["decision"], "ask");

    #[cfg(unix)]
    {
        std::fs::rename(&tools, project.join("moved-tools")).unwrap();
        std::os::unix::fs::symlink(temporary.path(), &tools).unwrap();
        let report = evaluate(&trusted, "node tools/external.mjs", Some(&empty));
        assert_eq!(report["decision"], "ask", "{report}");
    }
}

#[test]
fn trusted_execution_covers_scripts_and_folders_the_agent_may_write() {
    let temporary = assert_fs::TempDir::new().unwrap();
    let [project, scratch, readable] = ["project", "scratch", "readable"].map(|name| {
        let folder = temporary.path().join(name);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("scan.mjs"), "").unwrap();
        folder.canonicalize().unwrap()
    });
    #[cfg(unix)]
    std::os::unix::fs::symlink(readable.join("scan.mjs"), scratch.join("escape.mjs")).unwrap();
    let grammar = json!({"kind":"options","prefix":[],"flags":[],"values":[],
        "parse":"stop_at_operand","operands":{"match":{"regex":".+"},"min":1}});
    let rule = |root: &str| {
        json!({"id":"working-scripts","decision":"allow","trust_execution":true,
            "conditions":{"domain":"argv","executable":"node",
                "cwd":{"within":{"root":root}},"arguments":grammar,
                "argument_paths":{"grammar":grammar,"operand_indices":[0],
                    "operands":{"kind":"file","path":{"within":{"root":root}}}}}})
    };
    // A folder the agent may only read can hold code nobody reviewed for it.
    assert!(crate::policy::rules::document(&[rule("read")]).is_err());

    let rules = crate::policy::rules::document(&[rule("write")])
        .unwrap()
        .to_string();
    let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&rules))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
    let files = crate::location::WorkingFiles {
        read: vec![readable.clone()],
        write: vec![scratch.clone()],
        ..Default::default()
    };
    let run =
        |folder: &std::path::Path, file: &str| format!("node '{}'", folder.join(file).display());
    let root = project.to_str().unwrap();
    for (cwd, source, expected) in [
        (&project, run(&scratch, "scan.mjs"), "allow"),
        (
            &project,
            format!("{} src", run(&scratch, "scan.mjs")),
            "allow",
        ),
        (&project, "node scan.mjs".into(), "allow"),
        (&scratch, "node scan.mjs".into(), "allow"),
        (&project, run(&readable, "scan.mjs"), "ask"),
        (&project, run(&scratch, "missing.mjs"), "ask"),
        (&readable, "node scan.mjs".into(), "ask"),
        #[cfg(unix)]
        (&project, run(&scratch, "escape.mjs"), "ask"),
    ] {
        let report = analyze_with_working_files(
            &source,
            Dialect::Bash,
            cwd.to_str().unwrap(),
            None,
            root,
            &evaluator,
            &|| Ok(()),
            Some(&files),
        )
        .unwrap();
        assert_eq!(report["decision"], expected, "{source}: {report}");
    }
}

#[test]
fn trusted_execution_checks_only_the_script_when_it_takes_its_own_arguments() {
    let temporary = assert_fs::TempDir::new().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(project.join("tools")).unwrap();
    for file in ["tools/check.mjs", "inspect"] {
        std::fs::write(project.join(file), "").unwrap();
    }
    std::fs::write(temporary.path().join("outside.mjs"), "").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("../../outside.mjs", project.join("tools/escape.mjs")).unwrap();

    let grammar = json!({"kind":"options","prefix":[],"flags":[],"values":[],
        "parse":"stop_at_operand","operands":{"match":{"regex":".+"},"min":1}});
    let rule = json!({"id":"project-tools","decision":"allow","trust_execution":true,
        "conditions":{"domain":"argv","executable":"node",
            "cwd":{"within":{"root":"project"}},"arguments":grammar},
        "requirements":{"environment":{"unset_or_empty":["NODE_OPTIONS"]},
            "argument_paths":{"grammar":grammar,"operand_indices":[0],
                "operands":{"kind":"file","path":{"within":{"root":"project"},
                    "match":{"regex":r"^tools/.+[.]mjs$"}}}}},
        "on_unmet":{"decision":"ask"}});
    let rules = crate::policy::rules::document(&[rule]).unwrap().to_string();
    let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&rules))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
    let cwd = project.to_str().unwrap();
    let empty = BTreeMap::new();
    let absolute = format!("node '{cwd}/tools/check.mjs' ../out.json");
    for (source, expected) in [
        (absolute.as_str(), "allow"),
        ("node tools/check.mjs status ../out.json", "allow"),
        ("node tools/check.mjs --import ../outside.mjs", "allow"),
        ("node -- tools/check.mjs -- -x", "allow"),
        ("node ../outside.mjs tools/check.mjs", "ask"),
        ("node --import ../outside.mjs tools/check.mjs", "ask"),
        ("node --test tools/check.mjs ../outside.mjs", "ask"),
        ("node inspect ../outside.mjs", "ask"),
        ("node - tools/check.mjs", "ask"),
        ("node tools/missing.mjs status", "ask"),
        ("node", "ask"),
        #[cfg(unix)]
        ("node tools/escape.mjs status", "ask"),
    ] {
        let report = analyze_controlled(
            source,
            Dialect::Bash,
            cwd,
            Some(&empty),
            cwd,
            &evaluator,
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(report["decision"], expected, "{source}: {report}");
    }
}

#[test]
fn trusted_execution_accepts_declared_flags_before_the_script() {
    let temporary = assert_fs::TempDir::new().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(project.join("tools")).unwrap();
    std::fs::write(project.join("tools/check.py"), "").unwrap();
    std::fs::write(temporary.path().join("outside.py"), "").unwrap();

    let grammar = json!({"kind":"options","prefix":[],"flags":["-B","-u"],"values":[],
        "parse":"stop_at_operand","operands":{"match":{"regex":".+"},"min":1}});
    let rules = crate::policy::rules::document(&[json!({"id":"project-tools",
        "decision":"allow","trust_execution":true,
        "conditions":{"domain":"argv","executable":"python3",
            "cwd":{"within":{"root":"project"}},"arguments":grammar},
        "requirements":{"argument_paths":{"grammar":grammar,"operand_indices":[0],
            "operands":{"kind":"file","path":{"within":{"root":"project"}}}}},
        "on_unmet":{"decision":"ask"}})])
    .unwrap()
    .to_string();
    let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&rules))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
    let cwd = project.to_str().unwrap();
    for (source, expected) in [
        ("python3 tools/check.py --verbose", "allow"),
        ("python3 -B tools/check.py --verbose ../out.json", "allow"),
        ("python3 -u -B -- tools/check.py", "allow"),
        ("python3 -B tools/check.py -i", "allow"),
        ("python3 -B ../outside.py tools/check.py", "ask"),
        ("python3 -i tools/check.py", "ask"),
        ("python3 -B -i tools/check.py", "ask"),
        ("python3 -B -c pass tools/check.py", "ask"),
        ("python3 -B - tools/check.py", "ask"),
        ("python3 -B", "ask"),
    ] {
        let report = analyze(source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
        assert_eq!(report["decision"], expected, "{source}: {report}");
    }
}

#[cfg(unix)]
#[test]
fn trusted_execution_covers_virtual_environments_in_folders_the_agent_may_write() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        path::Path,
    };

    let temporary = assert_fs::TempDir::new().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let base = root.join("python3.14");
    fs::write(&base, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
    // As `python -m venv` does, each interpreter links to one outside the project.
    let environment = |folder: &Path| {
        fs::create_dir_all(folder.join("bin")).unwrap();
        fs::write(folder.join("pyvenv.cfg"), "").unwrap();
        symlink(&base, folder.join("bin/python")).unwrap();
    };
    let [project, scratch, readable] = ["project", "scratch", "readable"].map(|name| {
        environment(&root.join(name).join("envs/tests"));
        root.join(name)
    });
    fs::write(project.join("check.py"), "").unwrap();
    fs::create_dir(project.join("bin")).unwrap();
    symlink(&base, project.join("bin/python")).unwrap();
    symlink(readable.join("envs/tests"), project.join("linked")).unwrap();
    // The rule excludes this folder by the name of a link to it.
    environment(&project.join("restricted"));
    symlink(project.join("restricted"), project.join("blocked")).unwrap();
    environment(&project.join("dangling"));
    fs::remove_file(project.join("dangling/bin/python")).unwrap();
    symlink(root.join("missing"), project.join("dangling/bin/python")).unwrap();

    let evaluator = |resolve: bool| {
        let mut location = json!({"path":{"within":{"root":"write"},
                "exclude":[{"root":"project","path":"blocked"}],
                "match":{"regex":"(?:.+/)?bin/python"}},
            "marker":{"file":"pyvenv.cfg","levels_above":2}});
        if resolve {
            location["resolve"] = json!("folder");
        }
        let rules = crate::policy::rules::document(&[json!({"id":"environment-python",
            "decision":"allow","trust_execution":true,
            "conditions":{"domain":"argv","executable":{"regex":"(?:.*/)?bin/python[0-9.]*"},
                "cwd":{"within":{"root":"project"}},
                "arguments":{"kind":"exact","values":["check.py"]}},
            "requirements":{"executable_location":location},
            "on_unmet":{"decision":"ask"}})])
        .unwrap()
        .to_string();
        let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
            .unwrap()
            .capture(&[], Some(&rules))
            .unwrap();
        Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap()
    };
    let folder = evaluator(true);
    let cwd = project.to_str().unwrap();
    let decide = |source: &str, evaluator: &Evaluator, protected: &[std::path::PathBuf]| {
        let files = crate::location::WorkingFiles {
            read: vec![readable.clone()],
            write: vec![scratch.clone()],
            protected: protected.to_vec(),
            ..Default::default()
        };
        analyze_with_working_files(
            source,
            Dialect::Bash,
            cwd,
            None,
            cwd,
            evaluator,
            &|| Ok(()),
            Some(&files),
        )
        .unwrap()
    };
    let run = |folder: &Path| format!("'{}/envs/tests/bin/python' check.py", folder.display());
    let source = "envs/tests/bin/python check.py";
    for source in [source, &run(&project), &run(&scratch)] {
        let report = decide(source, &folder, &[]);
        assert_eq!(report["decision"], "allow", "{source}: {report}");
    }
    let asks = |report: Value, code: &str| {
        assert_eq!(report["decision"], "ask", "{report}");
        let code = format!("\"code\":\"{code}\"");
        assert!(report.to_string().contains(&code), "{code}: {report}");
    };
    for (source, code) in [
        (run(&readable).as_str(), "location_outside"),
        ("linked/bin/python check.py", "location_outside"),
        ("blocked/bin/python check.py", "location_excluded"),
        ("restricted/bin/python check.py", "location_excluded"),
        // No pyvenv.cfg above it, and a link to nothing.
        ("bin/python check.py", "evidence_unavailable"),
        ("dangling/bin/python check.py", "evidence_unavailable"),
    ] {
        asks(decide(source, &folder, &[]), code);
    }
    // Neither the environment nor the program it links to can be protected.
    for protected in [project.join("envs/tests"), base.clone()] {
        asks(decide(source, &folder, &[protected]), "location_excluded");
    }
    // Without `resolve: folder` the check follows the link out of the project.
    asks(decide(source, &evaluator(false), &[]), "location_outside");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of list and pipeline forms shares the rule fixture"
)]
fn trusted_execution_covers_only_its_own_direct_command_in_lists() {
    let project = assert_fs::TempDir::new().unwrap();
    let cwd = project.path().to_str().unwrap();
    let mut trusted = argv_rule("build", "allow", "node", &["scripts/build.mjs"]);
    trusted["trust_execution"] = json!(true);
    trusted["conditions"]["cwd"] = json!({"exact":{"root":"project"}});
    trusted["requirements"] = json!({"environment":{"unset_or_empty":["NODE_OPTIONS"]}});
    trusted["on_unmet"] = json!({"decision":"ask"});
    let rules = crate::policy::rules::document(&[
        trusted,
        argv_rule("status", "allow", "git", &["status", "--short"]),
        argv_rule("review", "ask", "git", &["diff"]),
        argv_rule("block", "deny", "git", &["push"]),
        argv_rule("script-name", "allow", "printf", &["scripts/build.mjs"]),
        argv_rule("head", "allow", "head", &[]),
    ])
    .unwrap()
    .to_string();
    let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&rules))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
    let empty = BTreeMap::new();
    let preload = BTreeMap::from([("NODE_OPTIONS".into(), "--require=other.cjs".into())]);
    let listed = "node scripts/build.mjs && git status --short";
    let check = |source: &str, dialect, environment, expected: &str| {
        let report =
            analyze_controlled(source, dialect, cwd, environment, cwd, &evaluator, &|| {
                Ok(())
            })
            .unwrap();
        assert_eq!(
            report["decision"], expected,
            "{dialect:?} {source}: {report}"
        );
        if source == listed && expected == "allow" {
            assert_eq!(report["coverage"], "structured-literal-operations");
            for (executable, rule) in [("node", "build"), ("git", "status")] {
                let operation = shell_operation(&report, executable);
                assert_eq!(operation["decision"], "allow");
                assert!(applied_rule_matches(operation, rule).next().is_some());
            }
        }
    };
    for dialect in [Dialect::Bash, Dialect::Posix] {
        for (source, expected) in [
            (listed, "allow"),
            ("git status --short; node scripts/build.mjs", "allow"),
            (
                "node scripts/build.mjs && git status --short; node scripts/build.mjs",
                "allow",
            ),
            ("node scripts/build.mjs && git diff", "ask"),
            ("node scripts/build.mjs; git push", "deny"),
            ("node scripts/unknown.mjs && git status --short", "ask"),
            (
                "node scripts/build.mjs >/dev/null; git status --short",
                "ask",
            ),
            (
                "NODE_OPTIONS= node scripts/build.mjs; git status --short",
                "ask",
            ),
            ("command node scripts/build.mjs; git status --short", "ask"),
            (
                "node $(printf scripts/build.mjs); git status --short",
                "ask",
            ),
            ("node scripts/build.mjs || git status --short", "ask"),
            ("(node scripts/build.mjs); git status --short", "ask"),
            // A trusted command keeps trust as a pipeline stage, and in lists
            // whose other members are pipelines or redirected.
            ("node scripts/build.mjs | head", "allow"),
            ("node scripts/build.mjs | git status --short", "allow"),
            (
                "node scripts/build.mjs && git status --short | head",
                "allow",
            ),
            ("git status --short | head; node scripts/build.mjs", "allow"),
            ("node scripts/build.mjs && git status --short 2>&1", "allow"),
            // Piped input is data for the code the rule trusts.
            ("git status --short | node scripts/build.mjs", "allow"),
            ("printf scripts/build.mjs | node scripts/build.mjs", "allow"),
            (
                "git status --short 2>/dev/null | node scripts/build.mjs",
                "allow",
            ),
            // Every other stage still needs its own coverage.
            ("node scripts/build.mjs | git diff", "ask"),
            ("node scripts/build.mjs | git push", "deny"),
            ("node scripts/unknown.mjs | head", "ask"),
            // The trusted stage itself stays a plain, direct launch.
            ("node scripts/build.mjs 2>&1 | head", "ask"),
            ("node scripts/build.mjs |& head", "ask"),
            ("node scripts/build.mjs | (head)", "ask"),
            ("NODE_OPTIONS= node scripts/build.mjs | head", "ask"),
            ("command node scripts/build.mjs | head", "ask"),
        ] {
            check(source, dialect, Some(&empty), expected);
        }
        check(listed, dialect, None, "ask");
        for source in [
            "node scripts/build.mjs; git status --short",
            "node scripts/build.mjs | head",
        ] {
            check(source, dialect, Some(&preload), "ask");
        }
    }
    check(listed, Dialect::Unsupported, Some(&empty), "ask");
}

#[test]
fn trusted_execution_covers_a_wildcard_as_the_files_it_lists() {
    let project = assert_fs::TempDir::new().unwrap();
    for folder in ["tests", "mixed/folder.test.mjs"] {
        std::fs::create_dir_all(project.path().join(folder)).unwrap();
    }
    for file in ["tests/first.test.mjs", "tests/second.test.mjs"] {
        std::fs::write(project.path().join(file), "").unwrap();
    }
    let cwd = project.path().to_str().unwrap();
    let pwd = argv_rule("pwd", "allow", "pwd", &[]);
    let engine = pack(&test_rule(), true, &json!({}), Some(pwd));
    let empty = BTreeMap::new();
    let preload = BTreeMap::from([("NODE_OPTIONS".into(), "--require=other.cjs".into())]);
    let evaluate = |source: &str, dialect, environment| {
        analyze_controlled(source, dialect, cwd, environment, cwd, &engine, &|| Ok(())).unwrap()
    };
    for dialect in [Dialect::Bash, Dialect::Posix] {
        for source in [
            "node --test tests/*.test.mjs",
            "pwd && node --test tests/*.test.mjs",
            "pwd; node --test tests/*.test.mjs",
            "node --test tests/*.test.mjs && pwd",
            // The shell lists the files before this stage's program starts.
            "node --test tests/*.test.mjs | pwd",
            #[cfg(unix)]
            "cd . && node --test tests/*.test.mjs",
        ] {
            let report = evaluate(source, dialect, Some(&empty));
            assert_eq!(report["decision"], "allow", "{source}: {report}");
            assert_eq!(
                shell_operation(&report, "node")["request"]["arguments"],
                json!(["--test", "tests/first.test.mjs", "tests/second.test.mjs"]),
                "{source}"
            );
            let report = evaluate(source, dialect, Some(&preload));
            assert_eq!(report["decision"], "ask", "{source}: {report}");
        }
        for source in [
            // A folder matches, and the rule accepts only files.
            "pwd && node --test mixed/*.test.mjs",
            // The request can change which files match.
            "touch tests/new.test.mjs && node --test tests/*.test.mjs",
            "touch tests/new.test.mjs | node --test tests/*.test.mjs",
            "node --test tests/*.test.mjs | tee tests/new.test.mjs",
            "shopt -s dotglob; node --test tests/*.test.mjs",
            "GLOBIGNORE=acme; node --test tests/*.test.mjs",
            // The position and redirection rules stay the same.
            "pwd || node --test tests/*.test.mjs",
            "pwd && node --test tests/*.test.mjs > output.txt",
        ] {
            let report = evaluate(source, dialect, Some(&empty));
            assert_eq!(
                shell_operation(&report, "node")["decision"],
                "ask",
                "{source}: {report}"
            );
        }
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of withheld-trust reasons shares the rule fixture"
)]
fn trusted_execution_guidance_names_why_it_does_not_apply() {
    let project = assert_fs::TempDir::new().unwrap();
    let cwd = project.path().to_str().unwrap();
    let trusted = |id: &str, script: &str, environment: bool| {
        let mut rule = argv_rule(id, "allow", "node", &[script]);
        rule["trust_execution"] = json!(true);
        rule["conditions"]["cwd"] = json!({"exact":{"root":"project"}});
        if environment {
            rule["requirements"] = json!({"environment":{"unset_or_empty":["NODE_OPTIONS"]}});
            rule["on_unmet"] = json!({"decision":"ask"});
        }
        rule
    };
    std::fs::write(project.path().join("input.mjs"), "").unwrap();
    let mut checked = trusted("input", "input.mjs", false);
    checked["requirements"] = json!({"argument_paths":{
        "grammar":{"kind":"options","prefix":[],"flags":[],"values":[],"operands":true},
        "operands":{"kind":"file","path":{"within":{"root":"project"}}}}});
    checked["on_unmet"] = json!({"decision":"ask"});
    let rules = crate::policy::rules::document(&[
        trusted("build", "scripts/build.mjs", true),
        trusted("check", "scripts/check.mjs", false),
        trusted("home", &format!("{cwd}/home.mjs"), false),
        checked,
        argv_rule("status", "allow", "git", &["status", "--short"]),
        argv_rule("head", "allow", "head", &[]),
        argv_rule("touch", "allow", "touch", &["other.mjs"]),
        json!({"id":"output","decision":"allow","conditions":{"domain":"file","action":"write"},
            "requirements":{"destination":{"within":{"root":"project"}}},"on_unmet":{"decision":"ask"}}),
    ])
    .unwrap()
    .to_string();
    let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&rules))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
    let empty = BTreeMap::new();
    #[cfg(unix)]
    let home = BTreeMap::from([("HOME".into(), cwd.into())]);
    let positions = "stands alone, joins a `;` or `&&` list, or is a stage of a plain `|` pipeline";
    for (source, environment, expected, fragments) in [
        // A preview without the reported environment names the variable the
        // decision depends on instead of claiming the code is uninspectable.
        (
            "node scripts/build.mjs",
            None,
            "ask",
            &[
                "rule `build`",
                "`NODE_OPTIONS` unset or empty",
                "reported no environment",
                "context.environment",
            ][..],
        ),
        ("node scripts/build.mjs", Some(&empty), "allow", &[][..]),
        (
            "node scripts/build.mjs | head",
            Some(&empty),
            "allow",
            &[][..],
        ),
        (
            "node scripts/build.mjs || git status --short",
            Some(&empty),
            "ask",
            &["Shield applies execution trust only to", positions][..],
        ),
        (
            "ACME=1 node scripts/build.mjs",
            Some(&empty),
            "ask",
            &[
                "`NODE_OPTIONS` unset or empty",
                "this request may change the environment before it runs",
            ][..],
        ),
        (
            "node scripts/build.mjs 2>&1 | head",
            Some(&empty),
            "ask",
            &["without a redirection of its own"][..],
        ),
        (
            "node scripts/check.mjs || git status --short",
            Some(&empty),
            "ask",
            &["Shield applies execution trust only to", positions][..],
        ),
        (
            "node scripts/check.mjs |& head",
            Some(&empty),
            "ask",
            &[positions][..],
        ),
        (
            "node scripts/check.mjs 2>&1; git status --short",
            Some(&empty),
            "ask",
            &["Shield applies execution trust only to a command without a redirection"][..],
        ),
        ("node input.mjs", Some(&empty), "allow", &[][..]),
        ("node input.mjs | head", Some(&empty), "allow", &[][..]),
        // The stage that may change files is named when there is one.
        (
            "node input.mjs | head | touch other.mjs",
            Some(&empty),
            "ask",
            &[
                "rule `input`",
                "file requirement",
                "the `touch` stage of its pipeline may change files",
            ][..],
        ),
        (
            "touch other.mjs | node input.mjs",
            Some(&empty),
            "ask",
            &["the `touch` stage of its pipeline may change files"][..],
        ),
        (
            "node input.mjs | (touch other.mjs)",
            Some(&empty),
            "ask",
            &[
                "file requirement",
                "another command in this request may change files before or while it runs",
            ][..],
        ),
        // Script interpreters do not reuse disjoint-output exemptions because
        // a script may import or read other files created by an earlier redirection.
        (
            "node input.mjs > out.txt",
            Some(&empty),
            "ask",
            &[
                "rule `input`",
                "file requirement",
                "an output redirection in this request may change files before or while it runs",
            ][..],
        ),
        (
            "node input.mjs > input.mjs",
            Some(&empty),
            "ask",
            &[
                "rule `input`",
                "file requirement",
                "an output redirection in this request may change files before or while it runs",
            ][..],
        ),
        (
            "git status --short > helper.mjs; node input.mjs",
            Some(&empty),
            "ask",
            &[
                "rule `input`",
                "file requirement",
                "an output redirection in this request may change files before or while it runs",
            ][..],
        ),
        (
            "touch other.mjs; git status --short | node input.mjs",
            Some(&empty),
            "ask",
            &["an earlier `touch` in this request may change files before it runs"][..],
        ),
        // A wildcard is judged by the files it lists, or named when it can't be.
        (
            "git status --short && node in*.mjs",
            Some(&empty),
            "allow",
            &[][..],
        ),
        (
            "touch other.mjs && node in*.mjs",
            Some(&empty),
            "ask",
            &[
                "shell wildcard `in*.mjs`",
                "an earlier `touch` in this request may change before the command runs",
                "name the files",
            ][..],
        ),
        ("node in*.mjs | head", Some(&empty), "allow", &[][..]),
        (
            "node in*.mjs | touch other.mjs",
            Some(&empty),
            "ask",
            &[
                "shell wildcard `in*.mjs`",
                "the `touch` stage of its pipeline may change while the command runs",
                "Run the command with the wildcard on its own",
            ][..],
        ),
        // Any other expansion is the reason, not the command's position.
        (
            "script=scripts/check.mjs; node \"$script\"",
            Some(&empty),
            "ask",
            &[
                "Shield applies execution trust only to a command whose words use no expansion except file wildcards",
                "Write the expanded words out in full",
            ][..],
        ),
        (
            "script=scripts/build.mjs; node \"$script\"",
            Some(&empty),
            "ask",
            &["only to a command whose words use no expansion"][..],
        ),
        #[cfg(unix)]
        (
            "node \"$HOME/home.mjs\"",
            Some(&home),
            "ask",
            &["only to a command whose words use no expansion"][..],
        ),
        // Writing the words out would not help in these positions.
        (
            "script=scripts/check.mjs; git status --short || node \"$script\"",
            Some(&empty),
            "ask",
            &[positions][..],
        ),
    ] {
        let (value, detail) = explain(&evaluator, cwd, "bash", source, environment);
        assert_eq!(value["decision"], expected, "{source}: {value}");
        for fragment in fragments {
            assert!(detail.contains(fragment), "{source}: {detail}");
        }
        assert!(!detail.contains("cannot inspect"), "{source}: {detail}");
    }
}

// Shield does not follow `cd` on Windows, so every command after it asks.
#[cfg(unix)]
#[test]
fn trusted_execution_keeps_the_reported_environment_after_cd() {
    let project = assert_fs::TempDir::new().unwrap();
    std::fs::create_dir(project.path().join("subdir")).unwrap();
    let cwd = project.path().to_str().unwrap();
    let evaluator = pack(&test_rule(), true, &json!({}), None);
    let evaluate = |source: &str, dialect, observed: &str, reported: bool| {
        let environment = BTreeMap::from([(observed.to_owned(), "acme".to_owned())]);
        let mut files = crate::location::WorkingFiles::default();
        files.observe_environment(std::iter::once(observed.into()));
        analyze_with_working_files(
            source,
            dialect,
            cwd,
            reported.then_some(&environment),
            cwd,
            &evaluator,
            &|| Ok(()),
            Some(&files),
        )
        .unwrap()
    };
    for dialect in [Dialect::Bash, Dialect::Posix] {
        for reported in [true, false] {
            for (source, observed, expected) in [
                ("cd -P ./subdir && node --test", "ACME", "allow"),
                ("cd . && node --test", "ACME", "allow"),
                ("cd subdir; node --test", "ACME", "allow"),
                ("cd subdir && node --test", "NODE_OPTIONS", "ask"),
                (
                    "export NODE_OPTIONS=acme && cd subdir && node --test",
                    "ACME",
                    "ask",
                ),
            ] {
                let report = evaluate(source, dialect, observed, reported);
                assert_eq!(
                    report["decision"], expected,
                    "{dialect:?} {source} {observed} {reported}: {report}"
                );
            }
        }
    }
}

#[test]
fn environment_requirements_use_the_reported_environment_in_every_position() {
    let project = assert_fs::TempDir::new().unwrap();
    let cwd = project.path().to_str().unwrap();
    // Not an interpreter, so its rule needs no execution trust.
    let mut install = argv_rule("install", "allow", "acme-pm", &["install"]);
    install["requirements"] = json!({"environment":{"unset_or_empty":["ACME_REGISTRY"]}});
    install["on_unmet"] = json!({"decision":"ask","message":"Unset ACME_REGISTRY first."});
    let rules = crate::policy::rules::document(&[
        install,
        argv_rule("status", "allow", "git", &["status", "--short"]),
        argv_rule("head", "allow", "head", &[]),
    ])
    .unwrap()
    .to_string();
    let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&rules))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
    let evaluate = |source: &str, dialect: &str, environment: Option<&BTreeMap<_, _>>| {
        let (value, detail) = explain(&evaluator, cwd, dialect, source, environment);
        (value["decision"].clone(), detail)
    };
    let empty = BTreeMap::new();
    let set = BTreeMap::from([("ACME_REGISTRY".to_owned(), "https://example.com".to_owned())]);
    for dialect in ["bash", "posix"] {
        for source in [
            "acme-pm install",
            "acme-pm install | head",
            "git status --short | acme-pm install",
            "acme-pm install 2>&1 | head",
            "git status --short && acme-pm install",
            "acme-pm install || git status --short",
            "(acme-pm install)",
            "{ acme-pm install; }",
        ] {
            let (decision, detail) = evaluate(source, dialect, Some(&empty));
            assert_eq!(decision, "allow", "{dialect} {source}: {detail}");
            // A value that is set fails the requirement in the same places.
            let (decision, detail) = evaluate(source, dialect, Some(&set));
            assert_eq!(decision, "ask", "{dialect} {source}: {detail}");
            assert!(detail.contains("Unset ACME_REGISTRY first"), "{detail}");
            let (decision, detail) = evaluate(source, dialect, None);
            assert_eq!(decision, "ask", "{dialect} {source}: {detail}");
            for fragment in ["`ACME_REGISTRY`", "reported no environment"] {
                assert!(detail.contains(fragment), "{source}: {detail}");
            }
        }
        for source in [
            "ACME=1 acme-pm install",
            "env acme-pm install",
            "ACME=1 acme-pm install | head",
        ] {
            let (decision, detail) = evaluate(source, dialect, Some(&empty));
            assert_eq!(decision, "ask", "{dialect} {source}: {detail}");
            for fragment in ["`ACME_REGISTRY`", "may change the environment"] {
                assert!(detail.contains(fragment), "{source}: {detail}");
            }
        }
        for source in [
            "export ACME_REGISTRY=https://example.com; acme-pm install",
            "export ACME_REGISTRY=https://example.com && acme-pm install | head",
        ] {
            let (value, _) = explain(&evaluator, cwd, dialect, source, Some(&empty));
            // `export` asks too, so check the later command's own decision.
            let install = value["analysis_coverage"]["operations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|operation| operation["request"]["executable"] == "acme-pm")
                .unwrap();
            assert_eq!(install["decision"], "ask", "{dialect} {source}: {value}");
        }
    }
}

#[test]
fn trusted_execution_is_shared_by_other_interpreters_and_separate_from_prefixes() {
    let project = assert_fs::TempDir::new().unwrap();
    let cwd = project.path().to_str().unwrap();
    let mut rule = json!({"id":"python-suite","decision":"allow","trust_execution":true,
        "conditions":{"domain":"argv","executable":"python3","cwd":{"within":{"root":"project"}},
                      "arguments":{"kind":"exact","values":["-I","-m","unittest"]}}});
    let engine = pack(&rule, true, &json!({}), None);
    let source = "python3 -I -m unittest";
    assert_eq!(
        analyze(source, Dialect::Bash, cwd, cwd, &engine).unwrap()["decision"],
        "allow"
    );
    assert_eq!(engine.codex_prefixes(), []);

    rule.as_object_mut().unwrap().remove("trust_execution");
    rule["agents"] = json!({"codex":{"prefixes":[["python3","-I","-m","unittest"]]}});
    let pwd = argv_rule("pwd", "allow", "pwd", &[]);
    let engine = pack(&rule, true, &json!({}), Some(pwd));
    for source in [source, "python3 -I -m unittest && pwd"] {
        assert_eq!(
            analyze(source, Dialect::Bash, cwd, cwd, &engine).unwrap()["decision"],
            "ask"
        );
    }
    assert_eq!(engine.codex_prefixes().len(), 1);

    rule.as_object_mut().unwrap().remove("agents");
    rule["trust_execution"] = json!(true);
    let mut broad = rule.clone();
    broad["conditions"]["arguments"] = json!({"kind":"prefix","values":["-I"]});
    assert!(crate::policy::rules::document(&[broad]).is_err());
    rule["conditions"].as_object_mut().unwrap().remove("cwd");
    assert!(crate::policy::rules::document(&[rule]).is_err());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies shell script trust across sh, bash, and zsh"
)]
fn trusted_execution_covers_shell_script_files() {
    let temporary = assert_fs::TempDir::new().unwrap();
    let project = temporary.path().join("project");
    let scripts = project.join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("check.sh"), "echo ok\n").unwrap();
    std::fs::write(scripts.join("secret.sh"), "echo secret\n").unwrap();
    std::fs::write(project.join("+e"), "echo decoy\n").unwrap();
    let outside_script = temporary.path().join("outside.sh");
    std::fs::write(&outside_script, "echo outside\n").unwrap();
    let cwd = project.to_str().unwrap();
    let grammar = json!({
        "kind":"options",
        "prefix":[],
        "flags":[],
        "values":[],
        "parse":"stop_at_operand",
        "operands":{"match":{"regex":"(?s)[^-].*|-.+"},"min":1,"max":256}
    });
    let shell_rule = json!({
        "id":"shell-script",
        "decision":"allow",
        "trust_execution":true,
        "conditions":{
            "domain":"argv",
            "executable":{"one_of":["sh","bash","zsh"]},
            "cwd":{"within":{"root":"write"}},
            "arguments":grammar,
            "environment":{"unset_or_empty":["BASH_ENV","ENV"]},
            "argument_paths":{
                "grammar":grammar,
                "operand_indices":[0],
                "operands":{"kind":"file","path":{"within":{"root":"write"}}}
            }
        }
    });
    let flagged_shell = json!({
        "id":"bash-strict-script",
        "decision":"allow",
        "trust_execution":true,
        "conditions":{
            "domain":"argv",
            "executable":"bash",
            "cwd":{"within":{"root":"project"}},
            "arguments":{"kind":"exact","values":["-eo","pipefail","scripts/check.sh"]},
            "environment":{"unset_or_empty":["BASH_ENV","ENV"]}
        }
    });
    let head_rule = argv_rule("head", "allow", "head", &[]);
    let output_rule = json!({"id":"output","decision":"allow","conditions":{"domain":"file","action":"write"},
        "requirements":{"destination":{"within":{"root":"project"}}},"on_unmet":{"decision":"ask"}});
    let echo_rule = json!({"id":"echo","decision":"allow","conditions":{
        "domain":"argv","executable":"echo","arguments":{"kind":"any"}}});
    let rules = crate::policy::rules::document(&[
        shell_rule,
        flagged_shell,
        head_rule,
        output_rule,
        echo_rule,
    ])
    .unwrap()
    .to_string();
    let config = "schema_version: 1\npacks: []\nrules: rules.yml\naccess_paths:\n  deny_read:\n    - scripts/secret.sh\n";
    let snapshot = Candidate::from_yaml(config)
        .unwrap()
        .capture(&[], Some(&rules))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
    let clean_env = BTreeMap::new();
    let mut bash_env = BTreeMap::new();
    bash_env.insert("BASH_ENV".into(), "/tmp/hook.sh".into());
    let mut posix_env = BTreeMap::new();
    posix_env.insert("ENV".into(), "/tmp/hook.sh".into());

    for dialect in ["posix", "bash"] {
        for source in [
            "sh scripts/check.sh",
            "bash scripts/check.sh",
            "zsh ./scripts/check.sh",
            "bash scripts/check.sh --flag value",
            "bash -eo pipefail scripts/check.sh",
            "bash scripts/check.sh | head",
            "head | sh scripts/check.sh",
        ] {
            let (value, detail) = explain(&evaluator, cwd, dialect, source, Some(&clean_env));
            assert_eq!(value["decision"], "allow", "{dialect} {source}: {detail}");
        }
        // A read-excluded script is denied even when the trust rule matches.
        let (excluded, detail) = explain(
            &evaluator,
            cwd,
            dialect,
            "bash scripts/secret.sh",
            Some(&clean_env),
        );
        assert_eq!(excluded["decision"], "deny", "{dialect}: {detail}");
        // `+e` must not bypass operand_indices: [0] to execute an outside script.
        let decoy = format!("bash +e '{}'", outside_script.display());
        let (decoy_result, detail) = explain(&evaluator, cwd, dialect, &decoy, Some(&clean_env));
        assert_eq!(
            decoy_result["decision"], "ask",
            "{dialect} {decoy}: {detail}"
        );
        for (env, label) in [
            (None, "unreported"),
            (Some(&bash_env), "BASH_ENV"),
            (Some(&posix_env), "ENV"),
        ] {
            let (value, detail) = explain(&evaluator, cwd, dialect, "bash scripts/check.sh", env);
            assert_eq!(value["decision"], "ask", "{dialect} {label}: {detail}");
        }
        let (disjoint, detail) = explain(
            &evaluator,
            cwd,
            dialect,
            "echo x > out.txt && bash scripts/check.sh",
            Some(&clean_env),
        );
        assert_eq!(disjoint["decision"], "ask", "{dialect}: {detail}");
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies non-file shell forms and startup env vars remain asking"
)]
fn trusted_execution_keeps_non_file_shell_forms_and_startup_env_asking() {
    let temporary = assert_fs::TempDir::new().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(project.join("scripts")).unwrap();
    std::fs::write(project.join("scripts/check.sh"), "echo ok\n").unwrap();
    std::fs::write(project.join("+e"), "echo plus\n").unwrap();
    let cwd = project.to_str().unwrap();
    let shells = json!({"one_of":["sh","bash","zsh"]});
    let trusted_rule = |id: &str, executable: Value, arguments: Value| {
        json!({
            "id":id,
            "decision":"allow",
            "trust_execution":true,
            "conditions":{
                "domain":"argv",
                "executable":executable,
                "cwd":{"within":{"root":"project"}},
                "arguments":arguments
            }
        })
    };
    let rules = crate::policy::rules::document(&[
        trusted_rule(
            "shell-script",
            shells.clone(),
            json!({"kind":"options","prefix":["scripts/check.sh"],"flags":[],"values":[],"operands":false}),
        ),
        trusted_rule(
            "zsh-no-rcs",
            json!("zsh"),
            json!({"kind":"exact","values":["-f","scripts/check.sh"]}),
        ),
        trusted_rule(
            "bash-plus-file",
            json!("bash"),
            json!({"kind":"exact","values":["--","+e"]}),
        ),
        trusted_rule(
            "shell-stdin",
            shells.clone(),
            json!({"kind":"exact","values":["-s"]}),
        ),
        trusted_rule(
            "shell-interactive",
            shells.clone(),
            json!({"kind":"exact","values":["-i","scripts/check.sh"]}),
        ),
        trusted_rule("shell-dash", shells, json!({"kind":"exact","values":["-"]})),
        trusted_rule(
            "zsh-inline",
            json!("zsh"),
            json!({"kind":"exact","values":["-c","$foo"]}),
        ),
    ])
    .unwrap()
    .to_string();
    let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&rules))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
    let clean_env = BTreeMap::new();
    let mut bash_env = BTreeMap::new();
    bash_env.insert("BASH_ENV".into(), "/tmp/hook.sh".into());
    let mut posix_env = BTreeMap::new();
    posix_env.insert("ENV".into(), "/tmp/hook.sh".into());
    let mut zdotdir_env = BTreeMap::new();
    zdotdir_env.insert("ZDOTDIR".into(), "/tmp/zdotdir".into());

    for source in ["bash scripts/check.sh", "bash -- +e"] {
        let (value, detail) = explain(&evaluator, cwd, "bash", source, Some(&clean_env));
        assert_eq!(value["decision"], "allow", "{source}: {detail}");
    }
    // Even without an environment predicate on the rule, observed startup variables
    // block shell trust and explain which variable caused the Ask.
    for (source, env, expected_var) in [
        ("bash scripts/check.sh", &bash_env, "BASH_ENV"),
        ("bash scripts/check.sh", &posix_env, "ENV"),
        ("zsh scripts/check.sh", &zdotdir_env, "ZDOTDIR"),
    ] {
        let (value, detail) = explain(&evaluator, cwd, "bash", source, Some(env));
        assert_eq!(
            value["decision"], "ask",
            "{source} {expected_var}: {detail}"
        );
        assert!(
            detail.contains(&format!("`{expected_var}`")),
            "{source} {expected_var}: {detail}"
        );
    }
    // `zsh -f` disables `.zshenv`, so ZDOTDIR does not block it.
    let (zsh_f, detail) = explain(
        &evaluator,
        cwd,
        "bash",
        "zsh -f scripts/check.sh",
        Some(&zdotdir_env),
    );
    assert_eq!(zsh_f["decision"], "allow", "zsh -f: {detail}");
    for source in [
        "bash -s",
        "sh -s",
        "bash -i scripts/check.sh",
        "sh -",
        "zsh -c '$foo'",
        "BASH_ENV=/tmp/hook.sh bash scripts/check.sh",
    ] {
        let (value, detail) = explain(&evaluator, cwd, "bash", source, Some(&clean_env));
        assert_eq!(value["decision"], "ask", "{source}: {detail}");
    }
}
