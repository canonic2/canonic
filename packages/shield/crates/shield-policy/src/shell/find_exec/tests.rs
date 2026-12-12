use super::*;
use crate::{
    configuration::{Candidate, Evaluator},
    policy::{
        Scope,
        resolution::normalized::{Context, Input},
    },
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs};

const BATCH: &str = "find src -type f -exec wc -l {} +";

fn policy(child: &[Value]) -> Evaluator {
    let mut rules = vec![json!({"id":"find", "decision":"allow", "conditions":{
        "domain":"argv", "executable":"find", "arguments":{"kind":"any"}
    }})];
    rules.extend_from_slice(child);
    let rules = crate::policy::rules::document(&rules)
        .expect("valid find and child rules")
        .to_string();
    let candidate = Candidate::from_yaml("schema_version: 1\nrules: rules.json\npacks: []\n")
        .expect("valid project config")
        .capture(&[], Some(&rules))
        .expect("capture the project rules");
    Evaluator::new(vec![(Scope::Project, candidate)]).expect("compile the project policy")
}

fn evaluate(evaluator: &Evaluator, root: &Path, source: &str) -> Value {
    evaluate_with_environment(evaluator, root, source, None)
}

fn evaluate_with_environment(
    evaluator: &Evaluator,
    root: &Path,
    source: &str,
    environment: Option<BTreeMap<String, String>>,
) -> Value {
    evaluate_input(
        evaluator,
        root,
        &Input::Shell {
            dialect: "bash".into(),
            dialect_version: None,
            source: source.into(),
            original_input: json!({}),
        },
        environment,
    )
}

fn evaluate_input(
    evaluator: &Evaluator,
    root: &Path,
    input: &Input,
    environment: Option<BTreeMap<String, String>>,
) -> Value {
    let cwd = root.to_str().expect("UTF-8 fixture path");
    evaluator
        .evaluate_normalized(
            input,
            &Context {
                cwd: cwd.into(),
                environment,
                working_files: None,
            },
            cwd,
            None,
            &crate::evidence::now(),
            &|| Ok(()),
        )
        .expect("evaluate the fixture request")
}

#[test]
fn find_exec_applies_child_policy_and_preserves_launcher_scope() {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path().canonicalize().unwrap();
    let src = root.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.rs"), "a\n").unwrap();
    fs::write(src.join("-b.rs"), "b\n").unwrap();
    std::os::unix::fs::symlink(&root, src.join("parent")).unwrap();
    for decision in ["allow", "ask", "deny"] {
        let policy = policy(&[json!({"id":"wc", "decision":decision, "conditions":{
            "domain":"argv", "executable":"wc", "arguments":{"kind":"any"}
        }})]);
        let report = evaluate(&policy, &root, BATCH);
        assert_eq!(report["decision"], decision, "{report:#}");
        let operations = report["analysis_coverage"]["operations"]
            .as_array()
            .unwrap();
        let child = operations
            .iter()
            .find(|operation| operation["evaluation_model"] == "find-exec-child")
            .unwrap();
        assert_eq!(
            child["request"]["arguments"],
            json!(["-l", "src/-b.rs", "src/a.rs"])
        );
    }

    let broad = json!({"id":"wc", "decision":"allow", "conditions":{
        "domain":"argv", "executable":"wc", "arguments":{"kind":"any"}
    }});
    let exact = json!({"id":"one-file", "decision":"deny", "conditions":{
        "domain":"argv", "executable":"wc", "arguments":{"kind":"exact", "values":["-l","src/a.rs"]}
    }});
    let narrow_policy = policy(&[broad.clone(), exact]);
    assert_eq!(evaluate(&narrow_policy, &root, BATCH)["decision"], "deny");
    let broad_policy = policy(&[broad]);
    fs::create_dir(root.join("hidden-only")).unwrap();
    fs::write(root.join("hidden-only/.DS_Store"), "fixture").unwrap();
    for source in [
        "find -L src -type f -exec wc -l {} +",
        "find src -type f -execdir wc -l {} +",
        "find src -type f -exec cat {} +",
        "find src -type f -exec \"$READER\" -l {} +",
        "find \"$DIRECTORY\" -type f -exec wc -l {} +",
        "find src -type f -exec wc -l {} + > output",
        "find src -type f -exec wc -l {} + | wc -l",
        "find missing -type f -exec wc -l {} +",
        "find src/ -type f -exec wc -l {} +",
        "find hidden-only -type f -exec wc -l {} +",
    ] {
        let report = evaluate(&broad_policy, &root, source);
        assert_eq!(report["decision"], "deny", "{source}: {report:#}");
        assert!(
            report["explanation"]["guidance"]
                .to_string()
                .contains("explicit file paths"),
            "{source}: {report:#}"
        );
    }
    assert_eq!(
        evaluate(&broad_policy, &root, "find src -name '-exec'")["decision"],
        "allow"
    );
    for source in [
        "find src -name \"$PATTERN\"",
        "find src -name '-exec' -path \"$PATTERN\"",
    ] {
        let report = evaluate(&broad_policy, &root, source);
        assert_eq!(report["decision"], "ask", "{source}: {report:#}");
        assert!(
            !report["explanation"]["guidance"]
                .to_string()
                .contains("child invocation")
        );
    }
    let report = evaluate(&policy(&[]), &root, BATCH);
    assert_project_wc_read(&report);
}

fn assert_project_wc_read(report: &Value) {
    assert_eq!(report["decision"], "allow", "{report:#}");
    let wc = report["analysis_coverage"]["operations"]
        .as_array()
        .expect("modeled shell operations")
        .iter()
        .find(|operation| operation["request"]["executable"] == "wc")
        .expect("checked wc invocation");
    let evaluation = &wc["evaluation"]["evaluation"];
    assert_eq!(evaluation["reason"], "project-scope-grant", "{wc:#}");
    assert_eq!(evaluation["matches"], json!([]), "{wc:#}");
}

#[test]
fn find_exec_checks_read_target_rules_without_requiring_write_targets() {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path().canonicalize().unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "a\n").unwrap();
    fs::write(root.join("src/b.rs"), "b\n").unwrap();
    let wc = json!({"id":"allow-wc","decision":"allow","conditions":{
        "domain":"argv","executable":"wc","arguments":{"kind":"any"}}});
    for (action, expected) in [("write", "allow"), ("remove", "allow"), ("read", "deny")] {
        let policy = policy(&[
            wc.clone(),
            json!({"id":"review-target","decision":"ask","conditions":{
                "domain":"argv","executable":"wc","arguments":{"kind":"any"},
                "targets":{"action":action,"any":{"reaches":{"root":"project","path":"src/a.rs"}}}
            }}),
        ]);
        let report = evaluate(&policy, &root, BATCH);
        assert_eq!(report["decision"], expected, "{action}: {report:#}");
    }
}

#[test]
fn shell_derived_reads_do_not_inherit_exact_argv_allow() {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path().canonicalize().unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "a\n").unwrap();
    let input = Input::Argv {
        executable: "wc".into(),
        arguments: vec!["-l".into(), "src/a.rs".into()],
        original_input: json!({}),
    };
    let evaluator = policy(&[
        json!({"id":"allow-exact-wc","decision":"allow","conditions":{
            "domain":"exact_request","input":input,"executable":null,
            "context":{"cwd":root,"environment":null}}}),
    ]);
    let direct = evaluate_input(&evaluator, &root, &input, None);
    assert_eq!(direct["decision"], "allow", "{direct:#}");
    assert!(
        direct["explanation"]["matches"]
            .to_string()
            .contains("allow-exact-wc"),
        "{direct:#}"
    );
    for source in ["wc -l src/*", BATCH] {
        let report = evaluate(&evaluator, &root, source);
        assert_project_wc_read(&report);
        assert!(
            !report["explanation"]["matches"]
                .to_string()
                .contains("allow-exact-wc")
        );
    }
}

#[test]
fn find_exec_passes_reported_environment_to_walk_and_child_rules() {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path().canonicalize().unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "a\n").unwrap();
    let wc = json!({"id":"allow-wc","decision":"allow","conditions":{
        "domain":"argv","executable":"wc","arguments":{"kind":"any"}}});
    for (executable, arguments, model) in [
        (
            "find",
            json!(["src", "-type", "f", "-print"]),
            "find-exec-walk",
        ),
        ("wc", json!(["-l", "src/a.rs"]), "find-exec-child"),
    ] {
        let evaluator = policy(&[
            wc.clone(),
            json!({"id":"review-reported-env","decision":"ask",
                "conditions":{"domain":"argv","executable":executable,"arguments":{"kind":"exact","values":arguments},
                    "environment":{"fields":{"ACME_REVIEW":{"exact":"yes"}}}}}),
        ]);
        assert_eq!(evaluate(&evaluator, &root, BATCH)["decision"], "allow");
        let report = evaluate_with_environment(
            &evaluator,
            &root,
            BATCH,
            Some(BTreeMap::from([("ACME_REVIEW".into(), "yes".into())])),
        );
        assert_eq!(report["decision"], "ask", "{report:#}");
        let operations = report["analysis_coverage"]["operations"]
            .as_array()
            .unwrap();
        let operation = operations
            .iter()
            .find(|row| row["evaluation_model"] == model)
            .unwrap();
        assert_eq!(operation["decision"], "ask", "{operation:#}");
    }
}

#[test]
fn reader_glob_and_find_child_use_reported_environment_like_explicit_argv() {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path().canonicalize().unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "a\n").unwrap();
    let input = Input::Argv {
        executable: "wc".into(),
        arguments: vec!["-l".into(), "src/a.rs".into()],
        original_input: json!({}),
    };
    let environment = BTreeMap::from([("ACME_REVIEW".into(), "yes".into())]);
    for decision in ["ask", "deny"] {
        let evaluator = policy(&[
            json!({"id":"allow-wc","decision":"allow","conditions":{
                "domain":"argv","executable":"wc","arguments":{"kind":"any"}}}),
            json!({"id":"review-reported-env","decision":decision,"conditions":{
                "domain":"argv","executable":"wc","arguments":{"kind":"exact","values":["-l","src/a.rs"]},
                "environment":{"fields":{"ACME_REVIEW":{"exact":"yes"}}}}}),
        ]);
        let direct = evaluate_input(&evaluator, &root, &input, Some(environment.clone()));
        assert_eq!(direct["decision"], decision, "{direct:#}");
        for source in ["wc -l src/*", BATCH] {
            assert_eq!(evaluate(&evaluator, &root, source)["decision"], "allow");
            let report =
                evaluate_with_environment(&evaluator, &root, source, Some(environment.clone()));
            assert_eq!(report["decision"], decision, "{source}: {report:#}");
        }
    }
}

#[test]
#[ignore = "requires the reviewed artifacts in SHIELD_FIND_TEST_REGISTRY"]
fn reviewed_baselines_check_find_exec_through_their_wc_rule() {
    let registry = std::path::PathBuf::from(std::env::var_os("SHIELD_FIND_TEST_REGISTRY").unwrap());
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path().canonicalize().unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "a\n").unwrap();
    fs::write(root.join("src/b.rs"), "b\n").unwrap();
    for version in [
        "0.20.0", "0.21.0", "0.21.1", "0.21.2", "0.21.3", "0.21.4", "0.21.5",
    ] {
        let pack =
            fs::read_to_string(registry.join(format!("packs/canonic/baseline/{version}/pack.yml")))
                .unwrap();
        let config = format!(
            "schema_version: 1\npacks:\n  - id: canonic/baseline\n    version: {version}\n    profile: recommended\n    path: baseline.yml\n    registry_identity: example\n"
        );
        let candidate = Candidate::from_yaml(&config)
            .unwrap()
            .capture(&[pack], None)
            .unwrap();
        let policy = Evaluator::new(vec![(Scope::Project, candidate)]).unwrap();
        let report = evaluate(&policy, &root, BATCH);
        assert_eq!(report["decision"], "allow", "{version}: {report:#}");
        let explanation = report["explanation"]["matches"].to_string();
        assert!(explanation.contains("read-wc") && explanation.contains("checked-find-exec"));
    }
}
