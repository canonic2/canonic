//! Behavioral tests for `agent_review: true` (`agent-review-v1`) rules and shell analysis.
use super::*;
use crate::{
    configuration::{Candidate, Evaluator},
    policy::{self, Scope},
};

fn custom_evaluator(rule: Value) -> Evaluator {
    let document = policy::rules::document(&[rule]).unwrap();
    let candidate = Candidate::from_yaml("schema_version: 2\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&document.to_string()))
        .unwrap();
    Evaluator::new(vec![(Scope::Project, candidate)]).unwrap()
}

fn pack_evaluator(pack: &Value, settings: Value, overrides: Value) -> Evaluator {
    let mut selection = json!({
        "id": pack["id"],
        "version": pack["version"],
        "path": "packs/fixture.yml",
    });
    if !settings.is_null() {
        selection["settings"] = settings;
    }
    if !overrides.is_null() {
        selection["overrides"] = overrides;
    }
    let config = json!({
        "schema_version": 2,
        "packs": [selection],
    });
    let pack_text = pack.to_string();
    let candidate = Candidate::from_yaml(&config.to_string())
        .unwrap()
        .capture(&[pack_text], None)
        .unwrap();
    Evaluator::new(vec![(Scope::Project, candidate)]).unwrap()
}

fn analyze_cmd(source: &str, cwd: &str, evaluator: &Evaluator) -> Value {
    analyze_versioned_with_working_files(
        source,
        Dialect::Bash,
        None,
        cwd,
        None,
        cwd,
        evaluator,
        &|| Ok(()),
        None,
    )
    .unwrap()
}

#[test]
fn agent_review_rule_validation_and_capability_admission() {
    let valid = json!({
        "id": "node-script-review",
        "decision": "allow",
        "agent_review": true,
        "conditions": {
            "domain": "argv",
            "executable": {"one_of": ["node", "python3", "bash"]},
            "cwd": {"within": {"root": "project"}},
            "arguments": {"kind": "any"}
        }
    });
    let document = policy::rules::document(std::slice::from_ref(&valid)).unwrap();
    let caps = document["capabilities"].as_array().unwrap();
    assert!(
        caps.iter().any(|c| c == "agent-review-v1"),
        "expected agent-review-v1 capability: {document}"
    );
    // Missing capability refuses.
    let mut without_cap = document.clone();
    without_cap["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|c| c != "agent-review-v1");
    assert!(
        Candidate::from_yaml("schema_version: 2\npacks: []\nrules: rules.yml\n")
            .unwrap()
            .capture(&[], Some(&without_cap.to_string()))
            .is_err()
    );

    // Invalid forms must all refuse.
    let mut invalid_cases = vec![
        ("false value", {
            let mut r = valid.clone();
            r["agent_review"] = json!(false);
            r
        }),
        ("combined with trust_execution", {
            let mut r = valid.clone();
            r["trust_execution"] = json!(true);
            r
        }),
        ("combined with codex prefixes", {
            let mut r = valid.clone();
            r["agents"] = json!({"codex": {"prefixes": [["node"]]}});
            r
        }),
        ("non-allow decision", {
            let mut r = valid.clone();
            r["decision"] = json!("ask");
            r
        }),
        ("non-literal executable", {
            let mut r = valid.clone();
            r["conditions"]["executable"] = json!({"glob": "python*"});
            r
        }),
        ("missing project/write cwd", {
            let mut r = valid.clone();
            r["conditions"].as_object_mut().unwrap().remove("cwd");
            r
        }),
        (
            "non-argv domain",
            json!({
                "id": "web-review",
                "decision": "allow",
                "agent_review": true,
                "conditions": {
                    "domain": "web",
                    "action": "fetch",
                    "url": {"hosts": ["example.com"]}
                }
            }),
        ),
    ];
    for (label, rule) in invalid_cases.drain(..) {
        assert!(
            policy::rules::document(&[rule]).is_err(),
            "expected refusal for {label}"
        );
    }
}

#[test]
fn shell_analysis_marks_agent_review_for_script_files_and_inline_code_without_allowing() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let cwd = cwd.to_str().unwrap();
    let evaluator = custom_evaluator(json!({
        "id": "script-review",
        "decision": "allow",
        "agent_review": true,
        "conditions": {
            "domain": "argv",
            "executable": {"one_of": ["node", "python3", "bash"]},
            "cwd": {"within": {"root": "project"}},
            "arguments": {"kind": "any"}
        }
    }));

    for source in [
        "node script.js --flag",
        "node -e 'console.log(1)'",
        "python3 script.py",
        "python3 -c 'print(1)'",
        "bash script.sh",
        "bash -c 'echo hello'",
    ] {
        let report = analyze_cmd(source, cwd, &evaluator);
        assert_eq!(report["decision"], "ask", "{source}: {report}");
        let op = report["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|op| op["source_unit"] == 0 && op["agent_review"] == true)
            .unwrap_or_else(|| panic!("expected agent_review operation for {source}: {report}"));
        assert_eq!(op["decision"], "ask", "{source}: {report}");
        assert!(
            op["evaluation"]["evaluation"]["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["applied"] == true && m["agent_review"] == true),
            "{source}: {report}"
        );
    }
}

fn script_exec_pack() -> Value {
    json!({
        "schema_version": 2,
        "kind": "pack",
        "id": "acme/node",
        "version": "1.0.0",
        "description": "Fixture node pack",
        "license": "MIT",
        "maintainers": ["Acme"],
        "engines": {"shield": ">=0.1.0"},
        "capabilities": [
            "structured-rules-v1",
            "argument-rules-v1",
            "argument-paths-v1",
            "argument-path-file-kind-v1",
            "glob-v1",
            "location-v1",
            "settings-v1",
            "trust-execution-v1",
            "agent-review-v1"
        ],
        "settings": {
            "script_exec": {
                "type": "choice",
                "description": "How project scripts run",
                "values": ["ask", "agent_review", "allow"]
            }
        },
        "rules": [
            {
                "id": "node-exec-ask",
                "when": [{"setting": "script_exec", "equals": "ask"}],
                "decision": "ask",
                "conditions": {
                    "domain": "argv",
                    "executable": "node",
                    "cwd": {"within": {"root": "project"}},
                    "arguments": {"kind": "any"}
                }
            },
            {
                "id": "node-exec-review",
                "when": [{"setting": "script_exec", "equals": "agent_review"}],
                "decision": "allow",
                "agent_review": true,
                "conditions": {
                    "domain": "argv",
                    "executable": "node",
                    "cwd": {"within": {"root": "project"}},
                    "arguments": {"kind": "any"}
                }
            },
            {
                "id": "node-exec-trusted",
                "when": [{"setting": "script_exec", "equals": "allow"}],
                "decision": "allow",
                "trust_execution": true,
                "conditions": {
                    "domain": "argv",
                    "executable": "node",
                    "cwd": {"within": {"root": "project"}},
                    "arguments": {"kind": "options", "prefix": [], "flags": [], "values": [], "operands": {"min": 1, "match": {"glob": "*.js"}}},
                    "argument_paths": {
                        "grammar": {"kind": "options", "prefix": [], "flags": [], "values": [], "operands": {"min": 1, "match": {"glob": "*.js"}}},
                        "operands": {"path": {"within": {"root": "project"}}, "kind": "file"}
                    }
                }
            }
        ]
    })
}

#[test]
fn pack_setting_switches_between_trusted_exec_and_agent_review_and_overrides_cannot_forge_it() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd_path = root.path().canonicalize().unwrap();
    let script = cwd_path.join("run.js");
    std::fs::write(&script, "console.log('hi')\n").unwrap();
    let cwd = cwd_path.to_str().unwrap();
    let pack = script_exec_pack();

    // `allow` setting -> direct trusted execution Allow.
    let trusted = pack_evaluator(&pack, json!({"script_exec": "allow"}), Value::Null);
    let report = analyze_cmd("node run.js", cwd, &trusted);
    assert_eq!(report["decision"], "allow", "{report}");
    assert!(
        report["operations"][0]["agent_review"].is_null(),
        "{report}"
    );

    // `agent_review` setting -> pure analysis returns Ask with agent_review: true.
    let review = pack_evaluator(&pack, json!({"script_exec": "agent_review"}), Value::Null);
    let report = analyze_cmd("node run.js", cwd, &review);
    assert_eq!(report["decision"], "ask", "{report}");
    assert_eq!(report["operations"][0]["agent_review"], true, "{report}");

    // Overriding an `agent_review` rule to `ask` clears agent_review.
    let downgraded = pack_evaluator(
        &pack,
        json!({"script_exec": "agent_review"}),
        json!({"node-exec-review": "ask"}),
    );
    let report = analyze_cmd("node run.js", cwd, &downgraded);
    assert_eq!(report["decision"], "ask", "{report}");
    assert!(
        report["operations"][0]["agent_review"].is_null(),
        "{report}"
    );

    // Overriding an `ask` rule to `allow` never forges `agent_review`.
    let forged = pack_evaluator(
        &pack,
        json!({"script_exec": "ask"}),
        json!({"node-exec-ask": "allow"}),
    );
    let report = analyze_cmd("node run.js", cwd, &forged);
    assert_eq!(report["decision"], "ask", "{report}");
    assert!(
        report["operations"][0]["agent_review"].is_null(),
        "{report}"
    );
}
