//! `trust_execution` on a rule whose grammar ends where a launched program starts.

use super::*;
use crate::{configuration::Candidate, policy::Scope};
use std::collections::BTreeSet;

/// A Docker-shaped exec rule whose `--context` must name a trusted setting value.
fn exec_rule(trust: bool) -> Value {
    let mut rule = json!({"id":"exec-trusted-context","decision":"allow",
        "conditions":{"domain":"argv","executable":"docker","cwd":{"within":{"root":"write"}},
            "arguments":{"kind":"options","prefix":["exec"],
                "flags":["-i","--interactive","-t","--tty","--privileged"],
                "values":["-u","--user","-w","--workdir"],
                "operands":true,"parse":"stop_at_operand","forbid":["--privileged"],
                "leading":{"flags":[],"values":[{"name":"--context",
                    "match":{"setting":"trusted_contexts"},"repeat":"forbid"}]},
                "require_all":["--context"]}}});
    if trust {
        rule["trust_execution"] = json!(true);
    }
    rule
}

/// The rule with its setting replaced by a fixed context, as a custom rule.
fn fixed_context(mut rule: Value) -> Value {
    rule["conditions"]["arguments"]["leading"]["values"][0]["match"] = json!({"exact":"acme"});
    rule
}

fn snapshot(
    id: &str,
    rules: &[Value],
    extra_capabilities: &[&str],
    overrides: &Value,
    custom: Option<Value>,
) -> Result<Evaluator, crate::policy::Error> {
    // Rules use the same features as custom rules, apart from the setting.
    let shapes: Vec<Value> = rules.iter().cloned().map(fixed_context).collect();
    let mut capabilities: BTreeSet<String> = serde_json::from_value(
        crate::policy::rules::document(&shapes).unwrap()["capabilities"].clone(),
    )
    .unwrap();
    capabilities.extend(
        ["settings-v1", "regex-v1"]
            .iter()
            .chain(extra_capabilities)
            .map(|name| (*name).to_owned()),
    );
    let document = json!({"schema_version":2,"kind":"pack","id":id,"version":"1.0.0",
        "description":"Launch programs in containers","license":"MIT","maintainers":["Acme"],
        "engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":capabilities,
        "settings":{"trusted_contexts":{"type":"list","description":"Trusted contexts.",
            "items":{"type":"string","match":{"regex":"^[a-z]+$"},"max_length":32},"max_items":4}},
        "rules":rules})
    .to_string();
    let mut config = json!({"schema_version":1,"packs":[{"id":id,"version":"1.0.0",
        "path":"launcher.yml","overrides":overrides,
        "settings":{"trusted_contexts":["acme"]}}]});
    let custom = custom.map(|rule| {
        config["rules"] = json!("rules.yml");
        crate::policy::rules::document(&[rule]).unwrap().to_string()
    });
    let snapshot =
        Candidate::from_yaml(&config.to_string())?.capture(&[document], custom.as_deref())?;
    Evaluator::new(vec![(Scope::Project, snapshot)])
}

fn launcher(trust: bool, overrides: &Value, custom: Option<Value>) -> Evaluator {
    snapshot("acme/launcher", &[exec_rule(trust)], &[], overrides, custom).unwrap()
}

fn decide(engine: &Evaluator, source: &str) -> Value {
    let project = assert_fs::TempDir::new().unwrap();
    let cwd = project.path().to_str().unwrap();
    analyze(source, Dialect::Bash, cwd, cwd, engine).unwrap()["decision"].clone()
}

#[test]
fn trusted_exec_rule_covers_the_launched_program_and_its_descendants() {
    let trusted = launcher(true, &json!({}), None);
    for source in [
        "docker --context acme exec app make test",
        "docker --context acme exec -it -u root app make test",
        // Launchers inside the trusted program do not ask as indirect execution.
        "docker --context acme exec app sh -c 'make test && acme-tool run'",
        "docker --context acme exec app sudo make install",
    ] {
        assert_eq!(decide(&trusted, source), "allow", "{source}");
    }
    for source in [
        // The rule does not match: another context, a forbidden option or no context.
        "docker --context other exec app make test",
        "docker --context acme exec --privileged app make test",
        "docker exec app make test",
        // Host-side shell operations keep their own decision.
        "docker --context acme exec app make test > /tmp/acme-output",
    ] {
        assert_ne!(decide(&trusted, source), "allow", "{source}");
    }
}

#[test]
fn launched_programs_ask_without_trust_execution() {
    let ordinary = launcher(false, &json!({}), None);
    for source in [
        "docker --context acme exec app make test",
        "docker --context acme exec app sh -c 'make test'",
    ] {
        assert_eq!(decide(&ordinary, source), "ask", "{source}");
    }
}

#[test]
fn explicit_decisions_inside_a_trusted_launched_program_remain() {
    let custom = json!({"id":"no-deploy","decision":"deny","conditions":{"domain":"argv",
        "executable":"make","arguments":{"kind":"prefix","values":["deploy"]}}});
    let trusted = launcher(true, &json!({}), Some(custom));
    for source in [
        "docker --context acme exec app make deploy",
        "docker --context acme exec app sh -c 'make test; make deploy'",
    ] {
        assert_eq!(decide(&trusted, source), "deny", "{source}");
    }
    assert_eq!(
        decide(&trusted, "docker --context acme exec app make test"),
        "allow"
    );
}

#[test]
fn an_override_that_allows_an_exec_rule_grants_no_trust() {
    let mut reviewed = exec_rule(false);
    reviewed["decision"] = json!("ask");
    let overridden = snapshot(
        "acme/launcher",
        &[reviewed],
        &[],
        &json!({"exec-trusted-context":"allow"}),
        None,
    )
    .unwrap();
    assert_eq!(
        decide(&overridden, "docker --context acme exec app make test"),
        "ask"
    );
    // The override does allow the launcher itself when the program is covered.
    let custom = json!({"id":"make-test","decision":"allow","conditions":{"domain":"argv",
        "executable":"make","arguments":{"kind":"exact","values":["test"]}}});
    let covered = snapshot(
        "acme/launcher",
        &[{
            let mut rule = exec_rule(false);
            rule["decision"] = json!("ask");
            rule
        }],
        &[],
        &json!({"exec-trusted-context":"allow"}),
        Some(custom),
    )
    .unwrap();
    assert_eq!(
        decide(&covered, "docker --context acme exec app make test"),
        "allow"
    );
}

#[test]
fn launched_program_trust_does_not_depend_on_the_pack_identity() {
    for id in ["acme/launcher", "canonic/docker", "example/containers"] {
        let engine = snapshot(id, &[exec_rule(true)], &[], &json!({}), None).unwrap();
        assert_eq!(
            decide(&engine, "docker --context acme exec app make test"),
            "allow",
            "{id}"
        );
    }
}

#[test]
fn launched_program_admission_keeps_the_grammar_bounded() {
    let admitted = |rule: Value| crate::policy::rules::document(&[rule]).is_ok();
    let custom = fixed_context;
    assert!(admitted(custom(exec_rule(true))));
    // The grammar must still name the operation before the launched program.
    let mut unnamed = custom(exec_rule(true));
    unnamed["conditions"]["arguments"]["prefix"] = json!([]);
    assert!(!admitted(unnamed));
    // Operands that run to the end are not a launched-program boundary.
    let mut unbounded = custom(exec_rule(true));
    unbounded["conditions"]["arguments"]
        .as_object_mut()
        .unwrap()
        .remove("parse");
    assert!(!admitted(unbounded));
    // Any unknown option could select other code.
    let mut permissive = custom(exec_rule(true));
    permissive["conditions"]["arguments"]["unknown_options"] = json!("skip");
    assert!(!admitted(permissive));
    // A launcher still needs an approved working folder.
    let mut anywhere = custom(exec_rule(true));
    anywhere["conditions"]
        .as_object_mut()
        .unwrap()
        .remove("cwd");
    assert!(!admitted(anywhere));
}

#[test]
fn removed_docker_and_supabase_contracts_are_refused() {
    for capability in ["docker-context-exec-trust-v1", "supabase-test-db-v1"] {
        assert!(
            snapshot(
                "acme/launcher",
                &[exec_rule(true)],
                &[capability],
                &json!({}),
                None
            )
            .is_err(),
            "{capability}"
        );
    }
    let rule = json!({"id":"test-db","decision":"allow",
        "conditions":{"domain":"argv","executable":"supabase",
            "arguments":{"kind":"exact","values":["test","db"]}},
        "requirements":{"supabase_test_db":"acme"},"on_unmet":{"decision":"ask"}});
    assert!(crate::policy::rules::document(&[rule]).is_err());
}
