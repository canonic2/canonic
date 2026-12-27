//! Cross-boundary configuration loading and runtime adapter coverage.
use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn parse(value: &Value) -> Result<Configuration, Error> {
    Configuration::parse(&value.to_string(), None, &BTreeMap::new())
}

#[test]
fn named_checkout_hooks_use_the_declared_argv_with_their_own_options() {
    let mut input = json!({"version":2,
        "commands":{"install":{"command":["install-tool","setup"],"timeout_ms":300_000}},
        "hooks":{"after_checkout":[{"id":"install","action":"command","command":"install","timeout_ms":40000}]}
    });
    let config = parse(&input).unwrap();
    let command = |config: &Configuration| {
        let command = crate::execution::hooks::Command::from_hook(
            &config.recipe,
            crate::features::configuration::hooks::Event::AfterCheckout,
            &config.recipe.hooks.after_checkout[0],
            None,
        );
        serde_json::to_value(command.unwrap()).unwrap()
    };
    assert_eq!(
        command(&config),
        json!({
            "id":"install","command":["install-tool","setup"],"timeout_ms":40000
        })
    );
    let hook = &mut input["hooks"]["after_checkout"][0];
    hook.as_object_mut().unwrap().remove("timeout_ms");
    let config = parse(&input).unwrap();
    assert_eq!(command(&config)["timeout_ms"], 300_000);
    input["hooks"]["after_checkout"][0]["command"] = json!("missing");
    let error = parse(&input).err().unwrap();
    assert_eq!(error.field, "/hooks/after_checkout/0/command");
    assert!(
        error
            .message
            .contains("no configured command named \"missing\"")
    );
}

#[test]
fn git_conflicts_name_the_selected_file_and_opening_line() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join(".config/hub.yml");
    let local = base.with_file_name("hub.local.yml");
    std::fs::create_dir(base.parent().unwrap()).unwrap();
    let valid = "version: 2\ncheckout:\n  provider: git\n";
    let conflicted = "version: 2\n<<<<<<< HEAD\nenv: {ACME: ours}\n=======\nenv: {ACME: theirs}\n>>>>>>> topic\n";
    let inspect = || load(root.path(), &BTreeMap::new());
    std::fs::write(&base, conflicted).unwrap();
    let error = inspect().err().unwrap();
    assert_eq!(error.source_file, ".config/hub.yml");
    assert_eq!(error.field, "line 2");
    assert_eq!(
        error.message,
        "Unresolved Git conflict markers. Resolve the conflict and retry."
    );

    std::fs::write(&base, valid).unwrap();
    std::fs::write(&local, conflicted).unwrap();
    let overlay_error = inspect().err().unwrap();
    assert_eq!(overlay_error.source_file, ".config/hub.local.yml");
    assert_eq!(overlay_error.field, "line 2");
    assert_eq!(overlay_error.message, error.message);
    assert_eq!(std::fs::read_to_string(&local).unwrap(), conflicted);
    std::fs::write(&local, "version: 2\nenv: {}\n").unwrap();
    assert!(inspect().is_ok());
}

#[test]
fn configured_and_ad_hoc_compose_commands_share_service_and_argv_limits() {
    use crate::execution::compose::{MemberRequest, MemberStep};
    let check = |service: String, argv: Vec<String>, valid: bool| {
        let value = json!({"version":2,"services":{"stack":{"kind":"compose","docker_context":"local","files":["compose.yaml"]}},
            "commands":{"run":{"compose":{"target":"stack","service":service,"steps":[{"exec":argv}]}}}});
        assert_eq!(parse(&value).is_ok(), valid, "configured: {service}");
        assert_eq!(
            MemberRequest {
                target: "stack".into(),
                service: Some(service),
                steps: vec![MemberStep::Exec(argv)],
            }
            .validate()
            .is_ok(),
            valid,
            "ad hoc"
        );
    };
    for (service, valid) in [
        ("api.v2_blue-1".into(), true),
        ("a".repeat(128), true),
        (String::new(), false),
        ("a".repeat(129), false),
        ("api/name".into(), false),
    ] {
        check(service, vec!["true".into()], valid);
    }
    for (argv, valid) in [
        (vec!["echo".into(), String::new()], true),
        (vec!["x".repeat(32 * 1024)], true),
        (vec!["x".into(); 1024], true),
        (vec!["x".repeat(32767); 4], true),
        (vec![], false),
        (vec![" \t".into()], false),
        (vec!["x".into(); 1025], false),
        (vec!["x".repeat(32 * 1024 + 1)], false),
        (vec!["x".repeat(32767); 5], false),
        (vec!["echo".into(), "a\0b".into()], false),
    ] {
        check("api".into(), argv, valid);
    }
}

#[test]
fn version_one_converts_when_read_and_keeps_its_files() {
    let temp = assert_fs::TempDir::new().unwrap();
    let base = "version: 1\nservices:\n  setup:\n    kind: process\n    lifecycle: job\n    command: [install]\n  api:\n    kind: process\n    command: [api]\n    depends_on: {setup: completed}\n    ready: {exec: {command: [check]}}\ncommands:\n  test:\n    command: [test]\n    requires: [api]\n";
    let local = "version: 1\nenv: {MODE: local}\n";
    std::fs::write(temp.path().join("hub.yml"), base).unwrap();
    std::fs::write(temp.path().join("hub.local.yml"), local).unwrap();
    let config = load(temp.path(), &BTreeMap::new()).unwrap();
    assert_eq!(config.recipe.version, 2);
    assert_eq!(config.recipe.services.len(), 1);
    assert_eq!(config.recipe.commands.len(), 2);
    assert_eq!(
        config.recipe.commands["test"].depends_on["api"],
        model::Condition::Ready
    );
    assert_eq!(
        config.recipe.services["api"].depends_on["setup"],
        model::Condition::Completed
    );
    assert_eq!(config.recipe.env["MODE"], "local");
    assert_eq!(config.provenance["/env/MODE"], "hub.local.yml");
    assert_eq!(config.provenance["/commands/setup/command"], "hub.yml");
    assert_eq!(config.inputs.len(), 2);
    // No converted default target exists.
    assert!(
        graph::Graph::validate(&config.recipe)
            .unwrap()
            .select(&[], false)
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(temp.path().join("hub.yml")).unwrap(),
        base
    );
    assert_eq!(
        std::fs::read_to_string(temp.path().join("hub.local.yml")).unwrap(),
        local
    );
}
