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
            "ACME_EMPTY":{"exact":""}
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
        "env -S \"ACME_MODE='test mode' acme inspect\"",
        "env -- ACME_MODE='test mode' acme inspect",
        "env ACME_MODE='test mode' 'unsupported-name=other' acme inspect",
        "env acme inspect",
        "ACME_MODE='test mode'",
        "ACME_MODE='test mode' env ACME_MODE='test mode' acme inspect",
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
            let source = format!("{launcher}ACME_MODE='test mode' acme inspect");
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
