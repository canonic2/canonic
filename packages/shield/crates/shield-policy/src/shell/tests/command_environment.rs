use super::*;
use crate::{configuration::Candidate, policy::Scope};
use std::path::Path;

fn rule(executable: &str, arguments: &[&str]) -> Value {
    json!({
        "id":"command-environment","decision":"allow",
        "conditions":{"domain":"argv","executable":executable,
            "arguments":{"kind":"exact","values":arguments}},
        "requirements":{"command_environment":{
            "ACME_MODE":{"exact":"test mode"},
            "ACME_REGISTRY":{"within":{"root":"read"}},
            "ACME_EMPTY":{"exact":""},
            "HOME":{"within":{"root":"read"}}
        }},
        "on_unmet":{"decision":"ask"}
    })
}

fn engine(rules: &[Value], read_root: Option<&Path>) -> Evaluator {
    let config = json!({
        "schema_version":1,"packs":[],"rules":"rules.yml",
        "access_paths":{"read":read_root.into_iter().collect::<Vec<_>>()}
    });
    let document = crate::policy::rules::document(rules).unwrap().to_string();
    let snapshot = Candidate::from_yaml(&config.to_string())
        .unwrap()
        .capture(&[], Some(&document))
        .unwrap();
    Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap()
}

fn evaluate(evaluator: &Evaluator, source: &str, cwd: &str) -> Value {
    evaluator
        .evaluate_normalized(
            &crate::policy::resolution::normalized::Input::Shell {
                dialect: "bash".into(),
                dialect_version: None,
                source: source.into(),
                original_input: json!({}),
            },
            &crate::policy::resolution::normalized::Context {
                cwd: cwd.into(),
                environment: None,
                working_files: None,
            },
            cwd,
            None,
            &crate::evidence::now(),
            &|| Ok(()),
        )
        .unwrap()
}

#[test]
fn command_environment_guidance_names_only_the_assignment_that_failed() {
    let cwd = assert_fs::TempDir::new().unwrap();
    let cwd = cwd.path().to_str().unwrap();
    let mut selected = rule("acme", &["inspect"]);
    selected["requirements"]["command_environment"]["HOME"] = json!({"exact":"reviewed-home"});
    let evaluator = engine(&[selected], None);
    for launcher in ["", "env "] {
        for (prefix, decision, variable, code) in [
            ("HOME=reviewed-home", "allow", "", ""),
            (
                "HOME=reviewed-home TMPDIR=unused-value",
                "ask",
                "TMPDIR",
                "field_missing",
            ),
            (
                "TMPDIR=unused-value HOME=reviewed-home",
                "ask",
                "TMPDIR",
                "field_missing",
            ),
            ("TMPDIR=unused-value", "ask", "TMPDIR", "field_missing"),
            ("HOME=unused-value", "ask", "HOME", "predicate_mismatch"),
            (
                "HOME=reviewed-home HOME=unused-value",
                "ask",
                "HOME",
                "predicate_mismatch",
            ),
        ] {
            let source = format!("{launcher}{prefix} acme inspect");
            let result = evaluate(&evaluator, &source, cwd);
            assert_eq!(result["decision"], decision, "{source}: {result}");
            if decision == "ask" {
                let explanation = &result["explanation"];
                let matched = &explanation["matches"][0];
                assert_eq!(matched["rule_id"], "command-environment", "{result}");
                assert_eq!(matched["applied"], true, "{result}");
                let check = &explanation["requirement_checks"][0];
                assert_eq!(check["code"], code, "{result}");
                assert_eq!(check["evidence"], json!({"variable": variable}), "{result}");
                let message = crate::agent_message::diagnostics(explanation)["message"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                assert!(message.contains(&format!("sets `{variable}`")), "{message}");
                assert!(!message.contains("unused-value"), "{message}");
                assert!(!message.contains("reviewed-home"), "{message}");
                if variable == "TMPDIR" {
                    assert!(!message.contains("HOME"), "{message}");
                }
            }
        }
    }
}

#[test]
fn command_environment_guidance_uses_applied_failure_evidence() {
    let cwd = assert_fs::TempDir::new().unwrap();
    let cwd = cwd.path().to_str().unwrap();
    let mut selected = rule("acme", &["inspect"]);
    selected["conditions"]["arguments"]["kind"] = json!("prefix");
    selected["requirements"]["command_environment"]["HOME"] = json!({"exact":"reviewed-home"});
    let override_rule = |decision| {
        json!({"id":"override","decision":decision,
        "conditions":{"domain":"argv","executable":"acme",
            "arguments":{"kind":"exact","values":["inspect"]}}})
    };
    for decision in ["allow", "deny"] {
        let evaluator = engine(&[selected.clone(), override_rule(decision)], None);
        let source = "HOME=reviewed-home TMPDIR=unused-value acme inspect";
        let result = evaluate(&evaluator, source, cwd);
        if decision == "deny" {
            assert_eq!(result["decision"], "deny", "{result}");
        } else {
            assert_eq!(result["decision"], "ask", "{result}");
            let message = result["explanation"]["guidance"][0]["message"]
                .as_str()
                .unwrap();
            assert!(
                message.contains("sets `HOME` (changes which configuration"),
                "{message}"
            );
            assert!(!message.contains("requirement does not name"), "{message}");
        }
    }
    selected["requirements"]["arguments"] = json!({"kind":"exact","values":["test"]});
    let evaluator = engine(&[selected], None);
    let result = evaluate(&evaluator, "HOME=reviewed-home acme inspect", cwd);
    assert_eq!(result["decision"], "ask", "{result}");
    assert_eq!(
        result["explanation"]["requirement_checks"][0]["predicate_path"],
        "/requirements/arguments"
    );
    let message = result["explanation"]["guidance"][0]["message"]
        .as_str()
        .unwrap();
    assert!(
        message.contains("sets `HOME` (changes which configuration"),
        "{message}"
    );
}

#[test]
fn command_environment_guidance_keeps_the_deciding_rule_and_wrapper_feedback() {
    let cwd = assert_fs::TempDir::new().unwrap();
    let cwd = cwd.path().to_str().unwrap();
    let mut selected = rule("acme", &["inspect"]);
    selected["requirements"]["command_environment"]["HOME"] = json!({"exact":"reviewed-home"});
    selected["on_unmet"]["message"] = json!("Review the environment.");
    let ask = |id, executable, arguments, message| {
        json!({"id":id,"decision":"ask",
        "conditions":{"domain":"argv","executable":executable,"arguments":arguments},
        "guidance":{"message":message}})
    };
    let independent = ask(
        "a-review",
        "acme",
        json!({"kind":"exact","values":["inspect"]}),
        "Review the operation.",
    );
    let wrapper = ask(
        "env-review",
        "env",
        json!({"kind":"any"}),
        "Review the launcher.",
    );
    let outer_wrapper = ask(
        "timeout-review",
        "gtimeout",
        json!({"kind":"any"}),
        "Review the outer launcher.",
    );
    let evaluator = engine(&[selected, independent, wrapper, outer_wrapper], None);
    let result = evaluate(
        &evaluator,
        "env HOME=reviewed-home TMPDIR=unused-value acme inspect",
        cwd,
    );
    assert_eq!(result["decision"], "ask", "{result}");
    let guidance = &result["explanation"]["guidance"];
    let message = guidance[0]["message"].as_str().unwrap();
    assert!(
        message.contains("`TMPDIR`") && message.contains("Review the environment"),
        "{guidance}"
    );
    assert_eq!(
        guidance[0]["rule_ref"]["rule_id"], "command-environment",
        "{guidance}"
    );
    assert_eq!(guidance[0]["request"]["executable"], "acme", "{guidance}");
    let guidance = guidance.to_string();
    assert!(
        guidance.contains("Review the operation") && guidance.contains("Review the launcher"),
        "{guidance}"
    );
    assert!(
        !guidance.contains("reviewed-home") && !guidance.contains("unused-value"),
        "{guidance}"
    );

    let result = evaluate(
        &evaluator,
        "gtimeout 5 env HOME=reviewed-home TMPDIR=unused-value acme inspect",
        cwd,
    );
    assert_eq!(result["decision"], "ask", "{result}");
    let guidance = result["explanation"]["guidance"].to_string();
    assert!(
        guidance.contains("Review the outer launcher."),
        "{guidance}"
    );
    assert!(guidance.contains("`TMPDIR`"), "{guidance}");
    assert!(
        !guidance.contains("reviewed-home") && !guidance.contains("unused-value"),
        "{guidance}"
    );
}

#[test]
fn command_environment_guidance_survives_shell_review_and_redaction() {
    let cwd = assert_fs::TempDir::new().unwrap();
    let cwd = cwd.path().to_str().unwrap();
    let mut selected = rule("python3", &["script.py"]);
    selected["requirements"]["command_environment"]["HOME"] = json!({"exact":"reviewed-home"});
    let evaluator = engine(&[selected], None);
    for launcher in ["", "env "] {
        let source = format!(
            "{launcher}ACME_TOKEN=unused-secret HOME=reviewed-home BASH_ENV=unused-hook python3 script.py"
        );
        let result = evaluate(&evaluator, &source, cwd);
        assert_eq!(result["decision"], "ask", "{result}");
        let guidance = &result["explanation"]["guidance"];
        let message = guidance[0]["message"].as_str().unwrap();
        assert!(
            message.contains("`ACME_TOKEN`") && message.contains("`BASH_ENV` ("),
            "{guidance}"
        );
        let guidance = guidance.to_string();
        for value in ["HOME", "unused-secret", "reviewed-home", "unused-hook"] {
            assert!(!guidance.contains(value), "{guidance}");
        }
    }
}

#[test]
fn command_environment_covers_exact_assignments_for_both_shell_forms() {
    let evaluator = engine(&[rule("acme", &["inspect"])], None);
    for dialect in [Dialect::Bash, Dialect::Posix] {
        for launcher in ["", "env ", "/usr/bin/env "] {
            for (source, expected) in [
                ("ACME_MODE='test mode' acme inspect", "allow"),
                ("ACME_EMPTY= ACME_MODE='test mode' acme inspect", "allow"),
                ("ACME_MODE=other acme inspect", "ask"),
                ("ACME_MODE=other ACME_MODE='test mode' acme inspect", "ask"),
                ("ACME_MODE='test mode' ACME_EXTRA=yes acme inspect", "ask"),
                ("RUSTC_WRAPPER=other acme inspect", "ask"),
                ("ACME_MODE=\"$UNKNOWN\" acme inspect", "ask"),
                ("ACME_MODE=$(acme inspect) acme inspect", "ask"),
                ("ACME_MODE='test mode' acme \"$UNKNOWN\"", "ask"),
                ("ACME_MODE='test mode' \"$UNKNOWN\" inspect", "ask"),
                ("ACME_MODE='test mode' acme inspect >out", "ask"),
            ] {
                let source = format!("{launcher}{source}");
                let result = analyze(&source, dialect, "/acme", "/acme", &evaluator).unwrap();
                assert_eq!(result["decision"], expected, "{source}: {result}");
                if expected == "allow" {
                    let operations = result["operations"].as_array().unwrap();
                    assert!(
                        operations.iter().any(|operation| {
                            operation["request"]["executable"] == "acme"
                                && operation["evaluation"]["evaluation"]["matches"][0]["rule_id"]
                                    == "command-environment"
                        }),
                        "{result}"
                    );
                }
            }
        }
    }
    for source in [
        "env -i ACME_MODE='test mode' acme inspect",
        "env -u HOME ACME_MODE='test mode' acme inspect",
        "env --unset=HOME -i ACME_MODE='test mode' acme inspect",
        "env acme inspect",
        "env -i acme inspect",
        "ACME_MODE='test mode' env ACME_MODE='test mode' acme inspect",
        // env reads NAME=value operands after `--` too.
        "env -- ACME_MODE='test mode' acme inspect",
        "env -i -- ACME_MODE='test mode' acme inspect",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap()["decision"],
            "allow",
            "{source}"
        );
    }
    for source in [
        "env -S \"ACME_MODE='test mode' acme inspect\"",
        "env -- LD_PRELOAD=/tmp/hook.so acme inspect",
        "env -- -u HOME acme inspect",
        "env ACME_MODE='test mode' 'unsupported-name=other' acme inspect",
        "env ACME_MODE='test mode' -u HOME acme inspect",
        "ACME_MODE='test mode'",
        "ACME_MODE='test mode' nice acme inspect",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap()["decision"],
            "ask",
            "{source}"
        );
    }
    assert_eq!(
        analyze("acme inspect", Dialect::Bash, "/acme", "/acme", &evaluator).unwrap()["decision"],
        "allow"
    );
}

#[cfg(unix)]
#[test]
fn command_environment_checks_physical_read_roots_in_both_forms() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().join("project");
    let approved = fixture.path().join("approved");
    let outside = fixture.path().join("outside");
    for path in [&root, &approved, &outside] {
        std::fs::create_dir_all(path.join("data")).unwrap();
    }
    std::os::unix::fs::symlink(outside.join("data"), approved.join("escape")).unwrap();
    std::os::unix::fs::symlink(approved.join("data"), root.join("linked")).unwrap();
    let evaluator = engine(&[rule("acme", &["inspect"])], Some(&approved));
    let cwd = root.to_str().unwrap();
    for launcher in ["", "env "] {
        for (value, expected) in [
            ("data".to_owned(), "allow"),
            (approved.join("data").display().to_string(), "allow"),
            ("linked".to_owned(), "allow"),
            (outside.join("data").display().to_string(), "ask"),
            (approved.join("escape").display().to_string(), "ask"),
            (approved.join("escape/../data").display().to_string(), "ask"),
            (String::new(), "ask"),
        ] {
            let source = format!("{launcher}ACME_REGISTRY='{value}' acme inspect");
            let result = analyze(&source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
            assert_eq!(result["decision"], expected, "{source}: {result}");
        }
        // A temporary HOME, a code variable, is allowed within an approved root.
        let home = approved.join("data").display().to_string();
        let other = outside.join("data").display().to_string();
        for (source, expected) in [
            (format!("{launcher}HOME={home} acme inspect"), "allow"),
            (format!("{launcher}HOME={other} acme inspect"), "ask"),
            (
                format!("{launcher}HOME={home} XDG_CONFIG_HOME={home} acme inspect"),
                "ask",
            ),
        ] {
            let result = analyze(&source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
            assert_eq!(result["decision"], expected, "{source}: {result}");
        }
    }
}

#[test]
fn command_environment_checks_do_not_use_filesystem_evidence_after_a_prefixed_command() {
    let root = assert_fs::TempDir::new().unwrap();
    std::fs::create_dir(root.path().join("fixtures")).unwrap();
    let mut setup = rule("acme", &["setup"]);
    setup["id"] = json!("setup-fixture");
    let evaluator = engine(&[setup, rule("acme", &["inspect"])], None);
    let cwd = root.path().to_str().unwrap();
    for launcher in ["", "env "] {
        let source = format!(
            "ACME_MODE='test mode' acme setup && {launcher}ACME_REGISTRY=fixtures acme inspect"
        );
        let result = analyze(&source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
        assert_eq!(result["decision"], "ask", "{source}: {result}");
        assert!(
            result["operations"].as_array().unwrap().iter().any(|op| {
                op["request"]["executable"] == "acme"
                    && op["request"]["arguments"] == json!(["inspect"])
                    && op["evaluation"]["evaluation"]["requirement_checks"][0]["code"]
                        == "evidence_unavailable"
            }),
            "{source}: {result}"
        );
    }
    let result = evaluate(&evaluator, "HOME= acme inspect", cwd);
    assert_eq!(result["decision"], "ask", "{result}");
    assert_eq!(
        result["explanation"]["requirement_checks"][0]["code"],
        "evidence_unavailable"
    );
    let message = result["explanation"]["guidance"][0]["message"]
        .as_str()
        .unwrap();
    assert!(
        message.contains("sets `HOME` (changes which configuration"),
        "{message}"
    );
}

#[test]
fn command_environment_preserves_applied_restrictions_and_independent_review() {
    for decision in ["allow", "ask", "deny"] {
        let mut declaration = rule("acme", &["inspect"]);
        declaration["conditions"]["arguments"]["kind"] = json!("prefix");
        let overriding = json!({"id":"override","decision":decision,
            "conditions":{"domain":"argv","executable":"acme",
                "arguments":{"kind":"exact","values":["inspect"]}}});
        let evaluator = engine(&[declaration, overriding], None);
        for launcher in ["", "env "] {
            // ACME_MODE changes nothing that runs, so the applied rule decides.
            let source = format!("{launcher}ACME_MODE='test mode' acme inspect");
            let result = analyze(&source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
            assert_eq!(result["decision"], decision, "{result}");
            // A code variable keeps its own review under any applied rule.
            let source = format!("{launcher}LD_PRELOAD=/tmp/hook.so acme inspect");
            let result = analyze(&source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
            assert_eq!(
                result["decision"],
                if decision == "deny" { "deny" } else { "ask" },
                "{result}"
            );
        }
    }
    for decision in ["ask", "deny"] {
        let wrapper = json!({"id":"wrapper","decision":decision,"conditions":{
            "domain":"argv","executable":"env","arguments":{"kind":"any"}}});
        let evaluator = engine(&[rule("acme", &["inspect"]), wrapper], None);
        let result = analyze(
            "env ACME_MODE='test mode' acme inspect",
            Dialect::Bash,
            "/acme",
            "/acme",
            &evaluator,
        )
        .unwrap();
        assert_eq!(result["decision"], decision, "{result}");
    }
    let mut declaration = rule("acme", &["inspect"]);
    declaration["requirements"]["environment"] = json!({"fields":{"ACME_MODE":"test mode"}});
    let mut shell = rule("sh", &["-c", "acme inspect"]);
    shell["id"] = json!("shell-interpreter");
    let evaluator = engine(&[declaration, shell], None);
    let inherited = BTreeMap::from([("ACME_MODE".into(), "test mode".into())]);
    for source in [
        "ACME_MODE='test mode' acme inspect",
        "env ACME_MODE='test mode' acme inspect",
        "ACME_MODE='test mode' sh -c 'acme inspect'",
        "env ACME_MODE='test mode' sh -c 'acme inspect'",
    ] {
        let result = analyze_controlled(
            source,
            Dialect::Bash,
            "/acme",
            Some(&inherited),
            "/acme",
            &evaluator,
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(result["decision"], "ask", "{source}: {result}");
    }
    let result = analyze_controlled(
        "acme inspect",
        Dialect::Bash,
        "/acme",
        Some(&inherited),
        "/acme",
        &evaluator,
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(result["decision"], "allow", "{result}");
}

/// Baseline's reviewed catch-all, a Cargo test rule and an Acme refusal, with
/// an optional tool pack declaring Acme's code variables.
fn packs(tool: bool) -> Evaluator {
    let catch_all = json!({"id":"unclassified-argv","conditions":{"domain":"argv",
        "executable":{"not":{"one_of":["rm","/bin/rm"]}},"arguments":{"kind":"any"}},
        "decision":"deny","fallback":true,
        "reason":"No installed baseline rule established the effects of this command form."});
    let rules = [
        catch_all,
        json!({"id":"cargo-nextest","decision":"allow","conditions":{"domain":"argv",
            "executable":"cargo","arguments":{"kind":"prefix","values":["nextest","run"]}}}),
        json!({"id":"hub-setup","decision":"allow","conditions":{"domain":"argv",
            "executable":"hub","arguments":{"kind":"prefix","values":["--project"]}}}),
        json!({"id":"acme-write","decision":"deny","conditions":{"domain":"argv",
            "executable":"acme","arguments":{"kind":"exact","values":["write"]}}}),
    ];
    let baseline = crate::policy::baseline::tests::source("canonic/baseline", "0.21.5", &rules);
    let mut texts = vec![baseline];
    let mut selections = vec![json!({"id":"canonic/baseline","version":"0.21.5",
        "path":"baseline.yml","registry_identity":"main"})];
    if tool {
        texts.push(
            json!({"schema_version":2,"kind":"pack","id":"acme/tool","version":"1.0.0",
            "description":"Acme","license":"MIT","maintainers":["Acme"],
            "engines":{"shield":env!("CARGO_PKG_VERSION")},
            "capabilities":["code-variables-v1","structured-rules-v1"],"rules":[],
            "code_variables":[
                {"name":"ACME_HOOK","reason":"Acme runs this program before each step."},
                {"name":"ACME_TARGET_*_RUNNER"},
                {"name":"RUSTC_WRAPPER","reason":"Cargo runs this program in place of rustc."}
            ]})
            .to_string(),
        );
        selections.push(json!({"id":"acme/tool","version":"1.0.0","path":"tool.yml"}));
    }
    let config = json!({"schema_version":1,"packs":selections});
    let snapshot = Candidate::from_yaml(&config.to_string())
        .unwrap()
        .capture(&texts, None)
        .unwrap();
    Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap()
}

const NEXTEST: &str = "cargo nextest run --locked --lib 'checkout::'";

#[test]
fn a_literal_exit_yields_the_catch_all_refusal() {
    let evaluator = packs(false);
    for (source, expected) in [
        (format!("{NEXTEST} || exit 1"), "allow"),
        (format!("if {NEXTEST}; then exit; else exit 1; fi"), "allow"),
        ("exit soon".into(), "deny"),
        ("acme unknown || exit 1".into(), "deny"),
    ] {
        let result = analyze(&source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
        assert_eq!(result["decision"], expected, "{source}: {result}");
    }
}

#[test]
fn literal_environment_is_decided_on_the_launched_command() {
    let evaluator = packs(false);
    let decide = |source: &str| {
        analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap()["decision"].clone()
    };
    for (command, expected) in [
        (NEXTEST, "allow"),
        ("hub --project /tmp/acme setup --dry-run --json", "allow"),
        ("acme write", "deny"),
        ("acme unknown", "deny"),
    ] {
        assert_eq!(decide(command), expected, "{command}");
        for prefix in [
            "TMPDIR=/tmp ",
            "TMPDIR=/tmp ACME_TEST_DIR=/tmp/acme ",
            "env TMPDIR=/tmp ",
            "/usr/bin/env TMPDIR=/tmp ",
            "env -u _HUB_SESSION_OWNER TMPDIR=/tmp ",
            "env --unset=_HUB_SESSION_OWNER --unset _HUB_OTHER ",
            "env -i TMPDIR=/tmp ",
            "env --ignore-environment -- ",
            "env -- TMPDIR=/tmp ",
            "env -i -- TMPDIR=/tmp ",
            "env HUB_TEST_USER_DIR=/tmp/acme-user ",
            "env ",
            "TMPDIR=/tmp env -u HOME ",
        ] {
            let source = format!("{prefix}{command}");
            let result = analyze(&source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
            assert_eq!(result["decision"], expected, "{source}: {result}");
            if expected == "allow" {
                assert_ne!(result["coverage"], "partial", "{source}: {result}");
            }
        }
    }
    let result = analyze(
        &format!("env TMPDIR=/tmp {NEXTEST}"),
        Dialect::Bash,
        "/acme",
        "/acme",
        &evaluator,
    )
    .unwrap();
    let operations = result["operations"].as_array().unwrap();
    assert!(
        operations
            .iter()
            .any(|op| op["coverage"] == "literal-command-environment" && op["decision"] == "allow"),
        "{result}"
    );
    assert!(
        operations
            .iter()
            .any(|op| op["request"]["executable"] == "env"
                && op["evaluation"]["evaluation"]["reason"] == "literal-command-environment"),
        "{result}"
    );
    // The assignment evidence holds only NAME=value words, not env's options,
    // so reports and native path checks never read an option as a value.
    let source = format!("env -u HOME --unset=.shield -- TMPDIR=/tmp {NEXTEST}");
    let result = analyze(&source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
    let recorded: Vec<_> = result["operations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|op| op["coverage"] == "literal-command-environment")
        .flat_map(|op| op["assignments"].as_array().unwrap().clone())
        .map(|word| word["literal"].clone())
        .collect();
    assert_eq!(recorded, [json!("TMPDIR=/tmp")], "{result}");
    // Forms env does not only set, unset or reset keep their review.
    for (source, expected) in [
        (format!("env -S 'TMPDIR=/tmp {NEXTEST}'"), "deny"),
        (
            format!("env --split-string='TMPDIR=/tmp {NEXTEST}'"),
            "deny",
        ),
        (format!("env -C /tmp {NEXTEST}"), "ask"),
        (format!("env --chdir=/tmp {NEXTEST}"), "ask"),
        (format!("TMPDIR=\"$UNKNOWN\" {NEXTEST}"), "ask"),
        (format!("env TMPDIR=\"$UNKNOWN\" {NEXTEST}"), "deny"),
        (format!("env TMPDIR=/tmp -u HOME {NEXTEST}"), "deny"),
        (format!("env 'not-a-name=1' {NEXTEST}"), "deny"),
    ] {
        let result = analyze(&source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
        assert_eq!(result["decision"], expected, "{source}: {result}");
    }
}

#[test]
fn unquoted_wildcards_in_assignment_values_decide_like_quoted_ones() {
    let evaluator = packs(false);
    for dialect in [Dialect::Posix, Dialect::Bash] {
        for (source, expected) in [
            (
                format!("ACME_URL=postgresql://127.0.0.1:5432/main?schema=public {NEXTEST}"),
                "allow",
            ),
            (
                format!("ACME_GLOB=src/*.rs ACME_SET=[ab] {NEXTEST}"),
                "allow",
            ),
            ("ACME_URL=http://acme?x=1 acme write".into(), "deny"),
            // The value stays literal, but the variable still names code.
            (format!("LD_PRELOAD=/tmp/acme?.so {NEXTEST}"), "ask"),
            // Values the shell does expand keep their review.
            (format!("ACME_URL=http://acme?x=$UNKNOWN {NEXTEST}"), "ask"),
            // The substituted command keeps its own decision too.
            (format!("ACME_URL=http://acme?x=$(id) {NEXTEST}"), "deny"),
            (format!("ACME_DIR=~/acme? {NEXTEST}"), "ask"),
        ] {
            let result = analyze(&source, dialect, "/acme", "/acme", &evaluator).unwrap();
            assert_eq!(result["decision"], expected, "{source}: {result}");
        }
    }
    let source = format!("ACME_URL=http://acme?x=[1] {NEXTEST} ACME_LATER=a?b");
    let result = analyze(&source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
    let words = result["structure"]["words"].as_array().unwrap();
    assert_eq!(words[0]["literal"], "ACME_URL=http://acme?x=[1]");
    // After the command name, the same text is an argument the shell globs.
    assert!(words.last().unwrap()["literal"].is_null(), "{result}");
}

#[cfg(unix)]
#[test]
fn shells_match_no_files_against_assignment_values() {
    let folder = assert_fs::TempDir::new().unwrap();
    std::fs::write(folder.path().join("a1"), "acme").unwrap();
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", "X=a? /usr/bin/printenv X; Y=a[1]; printf '%s' \"$Y\""])
        .current_dir(folder.path())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "a?\na[1]");
}

#[test]
fn code_variables_ask_and_name_the_variable() {
    for tool in [false, true] {
        let evaluator = packs(tool);
        for (variable, source) in [
            ("PATH", "shield"),
            ("path", "shield"),
            ("DYLD_INSERT_LIBRARIES", "shield"),
            ("LD_PRELOAD", "shield"),
            ("LD_LIBRARY_PATH", "shield"),
            ("BASH_ENV", "shield"),
            ("ENV", "shield"),
            ("ZDOTDIR", "shield"),
            ("HOME", "shield"),
            ("XDG_CONFIG_HOME", "shield"),
            ("XDG_CONFIG_DIRS", "shield"),
            ("SSH_ASKPASS", "shield"),
            ("SUDO_ASKPASS", "shield"),
            ("RUSTC_WRAPPER", "acme/tool"),
            ("ACME_HOOK", "acme/tool"),
            ("ACME_TARGET_X86_64_RUNNER", "acme/tool"),
        ] {
            for launcher in ["", "env ", "env -u HOME "] {
                let command = format!("{launcher}{variable}=/tmp/acme {NEXTEST}");
                let result =
                    analyze(&command, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
                if source == "acme/tool" && !tool {
                    assert_eq!(result["decision"], "allow", "{command}: {result}");
                    continue;
                }
                assert_eq!(result["decision"], "ask", "{command}: {result}");
                let named = named_code_variable(&command, &result);
                assert_eq!(named["name"], variable, "{command}");
                assert_eq!(named["source"], source, "{command}");
            }
        }
        // A code variable does not soften a refusal of the command it launches.
        for source in [
            "PATH=/tmp acme write",
            "env LD_PRELOAD=/tmp/x.so acme write",
        ] {
            let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
            assert_eq!(result["decision"], "deny", "{source}: {result}");
        }
    }
}

/// The first variable an Ask names, from the assignments' `code-environment`
/// operation.
fn named_code_variable(command: &str, result: &Value) -> Value {
    let code = result["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["coverage"] == "code-environment")
        .unwrap_or_else(|| panic!("{command}: {result}"));
    assert_eq!(code["decision"], "ask", "{command}");
    code["code_variables"][0].clone()
}

#[test]
fn a_temporary_config_home_asks_for_any_command() {
    let git = json!({"id":"git-status","decision":"allow","conditions":{"domain":"argv",
        "executable":"git","arguments":{"kind":"exact","values":["status"]}}});
    let evaluator = engine(&[git], None);
    for (command, variable) in [
        ("HOME=/tmp/acme git status", "HOME"),
        (
            "env XDG_CONFIG_HOME=/tmp/acme git status",
            "XDG_CONFIG_HOME",
        ),
    ] {
        let result = analyze(command, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
        assert_eq!(result["decision"], "ask", "{command}: {result}");
        assert_eq!(named_code_variable(command, &result)["name"], variable);
    }
}

#[test]
fn code_variable_guidance_names_the_variable_and_its_pack() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let evaluator = packs(true);
    let evaluate = |source: &str| evaluate(&evaluator, source, cwd);
    for (source, expected) in [
        (
            format!("env DYLD_INSERT_LIBRARIES=/tmp/x.dylib {NEXTEST}"),
            "`DYLD_INSERT_LIBRARIES` (makes the dynamic loader load other code)",
        ),
        (
            format!("PATH=/tmp/bin {NEXTEST}"),
            "`PATH` (changes which programs a command finds)",
        ),
        (
            format!("env RUSTC_WRAPPER=/tmp/wrap {NEXTEST}"),
            "`RUSTC_WRAPPER` (Cargo runs this program in place of rustc, declared by the acme/tool pack)",
        ),
    ] {
        let value = evaluate(&source);
        assert_eq!(value["decision"], "ask", "{source}: {value}");
        let message = value["explanation"]["guidance"][0]["message"]
            .as_str()
            .unwrap_or_else(|| panic!("{source}: {value}"));
        assert!(message.contains(expected), "{source}: {message}");
    }
    let value = evaluate(&format!("env TMPDIR=/tmp {NEXTEST}"));
    assert_eq!(value["decision"], "allow", "{value}");
}
