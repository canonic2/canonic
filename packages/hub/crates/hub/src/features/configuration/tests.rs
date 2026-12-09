//! Behavioral coverage of effective recipes, rejection rules and schema consumers.

use super::*;
use proptest::prelude::*;
use serde_json::json;
use std::collections::BTreeSet;

fn base() -> Value {
    json!({"version":2,"env":{"MODE":"base","REMOVE":"value"},"services":{
        "api":{"kind":"process","command":["node","server.mjs"],"ports":{"API_PORT":{"protocol":"tcp"}},"ready":{"tcp":{"port":"API_PORT"}}},
        "web":{"kind":"process","command":["vite","--port","${hub.ports.WEB_PORT}"],"ports":{"WEB_PORT":{"protocol":"tcp"}},"ready":{"http":{"url":"http://127.0.0.1:${hub.ports.WEB_PORT}/"}},"depends_on":{"api":"ready"},"route":{"port":"WEB_PORT"}}
    },"commands":{"test":{"command":["pnpm","test"],"depends_on":{"api":"ready"}}}})
}

#[test]
fn shared_fixture_has_independent_developer_and_ci_overrides() {
    let base = include_str!("../../../tests/fixtures/configuration/base.yaml");
    let developer = Configuration::parse(
        base,
        Some(include_str!(
            "../../../tests/fixtures/configuration/developer.yaml"
        )),
        &BTreeMap::new(),
    )
    .unwrap();
    let ci = Configuration::parse(
        base,
        Some(include_str!(
            "../../../tests/fixtures/configuration/ci.yaml"
        )),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(developer.recipe.env["APP_MODE"], "developer");
    assert_eq!(ci.recipe.env["APP_MODE"], "ci");
    assert_eq!(developer.recipe.commands["test"].command, ["pnpm", "test"]);
    assert_eq!(
        ci.recipe.commands["test"].command,
        ["pnpm", "test", "--run"]
    );
    assert_eq!(developer.recipe.services.len(), 3);
    assert_eq!(developer.recipe.commands.len(), 2);
    assert!(
        developer.recipe.services["web"]
            .command
            .as_ref()
            .unwrap()
            .contains(&"--debug".into())
    );
    assert!(
        !ci.recipe.services["web"]
            .command
            .as_ref()
            .unwrap()
            .contains(&"--debug".into())
    );
}

fn parse(value: &Value) -> Result<Configuration, Error> {
    Configuration::parse(&value.to_string(), None, &BTreeMap::new())
}

#[test]
fn shorthand_lowers_to_the_explicit_graph_and_preserves_overrides() {
    let base = r"version: 2
services:
  db:
    command: [db]
    ports: {DB_PORT: {}}
  web:
    command: [web]
    depends_on: [db, build]
    ports: {WEB_PORT: {}}
commands:
  build: {command: [build]}
";
    let overlay = "version: 2\nservices:\n  web:\n    ready: false\n    depends_on: [build]\n";
    let config = Configuration::parse(base, Some(overlay), &BTreeMap::new()).unwrap();
    assert_eq!(config.recipe.services["db"].kind, model::Kind::Process);
    assert_eq!(
        config.recipe.services["db"].ports["DB_PORT"].protocol,
        model::Protocol::Tcp
    );
    assert_eq!(
        config.recipe.services["db"]
            .ready
            .as_ref()
            .unwrap()
            .tcp
            .as_ref()
            .unwrap()
            .port,
        "DB_PORT"
    );
    assert!(config.recipe.services["web"].ready.is_none());
    assert_eq!(
        config.recipe.services["web"].depends_on,
        BTreeMap::from([("build".into(), model::Condition::Completed)])
    );
    let shared = Configuration::parse(base, None, &BTreeMap::new()).unwrap();
    assert_eq!(
        shared.recipe.services["web"].depends_on["db"],
        model::Condition::Ready
    );
    assert_eq!(
        shared.provenance["/services/web/depends_on/build"],
        "hub.yml"
    );
    let schema = schema(false);
    assert!(
        jsonschema::validator_for(&schema)
            .unwrap()
            .is_valid(&parse_yaml(base, "hub.yml", false).unwrap())
    );
}

#[test]
fn explicit_single_ports_keep_their_existing_readiness_policy() {
    let config = Configuration::parse(
        r#"version: 2
services:
  worker:
    kind: process
    command: [/bin/sleep, "30"]
    ports: {METRICS_PORT: {protocol: tcp}}
  database:
    kind: compose
    docker_context: fixture
    files: [compose.yml]
    ports: {DB_PORT: {protocol: tcp}}
"#,
        None,
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(config.recipe.services["worker"].ready.is_none());
    assert!(config.recipe.services["database"].ready.is_none());
}

#[test]
fn named_checkout_hooks_use_the_declared_argv_with_their_own_options() {
    let mut input = json!({"version":2,
        "commands":{"install":{"command":["install-tool","setup"],"timeout_ms":300_000}},
        "hooks":{"after_checkout":[{"id":"install","action":"command","command":"install","timeout_ms":40000}]}
    });
    let config = parse(&input).unwrap();
    let hook = &config.recipe.hooks.after_checkout[0];
    let command = crate::execution::hooks::Command::from_hook(&config.recipe, hook, None).unwrap();
    assert_eq!(
        serde_json::to_value(command).unwrap(),
        json!({
            "id":"install","command":["install-tool","setup"],"timeout_ms":40000
        })
    );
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
fn an_environment_key_can_match_a_declared_port() {
    let mut recipe = base();
    recipe["commands"]["test"]["env"] = json!({"API_PORT": "${hub.ports.API_PORT}"});
    assert!(parse(&recipe).is_ok());
    recipe["commands"]["test"]["env"] = json!({"DATABASE_PORT": "${hub.ports.API_PORT}"});
    assert!(parse(&recipe).is_ok());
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
fn local_removal_preserves_provenance_of_keys_with_the_same_prefix() {
    let mut value = base();
    value["env"]["REMOVE_EXTRA"] = json!("keep");
    let local = json!({"version":2,"env":{"REMOVE":null}});
    let config = Configuration::parse(
        &value.to_string(),
        Some(&local.to_string()),
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(!config.provenance.contains_key("/env/REMOVE"));
    assert_eq!(config.provenance["/env/REMOVE_EXTRA"], "hub.yml");
    assert_eq!(config.recipe.env["REMOVE_EXTRA"], "keep");
}

#[test]
fn compose_maintenance_targets_have_started_dependencies_and_bounded_steps() {
    let mut value = json!({"version":2,"services":{"stack":{"kind":"compose","docker_context":"local","files":["compose.yaml"]}},"commands":{"rebuild":{"compose":{"target":"stack","service":"api","steps":[{"exec":["yarn","build"]},{"restart":{"wait_ready":true}}]}}}});
    let config = parse(&value).unwrap();
    let selection = config
        .recipe
        .graph()
        .unwrap()
        .select(&["rebuild".into()], false)
        .unwrap();
    assert_eq!(
        selection.nodes["rebuild"].depends_on["stack"],
        model::Condition::Started
    );
    assert_eq!(
        config.recipe.commands["rebuild"]
            .compose
            .as_ref()
            .unwrap()
            .steps
            .len(),
        2
    );
    let inspection = config.inspection();
    assert!(!inspection.to_string().contains("yarn"));
    assert_eq!(
        inspection["configuration"]["commands"]["rebuild"]["compose"]["steps"][0]["exec"][0],
        "<redacted>"
    );
    for invalid in [
        json!([]),
        json!([{"exec":[]}]),
        json!([{"restart":{"unknown":true}}]),
        // The command cannot reference an undeclared port.
        json!([{"exec":["curl","http://localhost:${hub.ports.API_PORT}"]}]),
    ] {
        let mut variant = value.clone();
        variant["commands"]["rebuild"]["compose"]["steps"] = invalid;
        assert!(parse(&variant).is_err(), "{variant}");
    }
    let mut literal = value.clone();
    literal["commands"]["rebuild"]["compose"]["steps"] =
        json!([{"exec":["sh","-c","echo $HOME ${PATH} ${hub.checkout} $${hub.checkout}"]}]);
    parse(&literal).unwrap();
    // Ad hoc argv after `--` is literal, including token-looking text.
    let ad_hoc = model::ComposeCommand {
        target: "stack".into(),
        service: "api".into(),
        steps: vec![model::ComposeStep::Exec(vec![
            "sh".into(),
            "-c".into(),
            "echo ${hub.x}".into(),
        ])],
    };
    super::validate_compose_command(&ad_hoc, "/compose", None).unwrap();
    assert!(super::validate_compose_command(&ad_hoc, "/compose", Some(&BTreeSet::new())).is_err());
    value["commands"]["rebuild"]["command"] = json!(["true"]);
    assert!(parse(&value).is_err());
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
fn local_readiness_switch_replaces_the_probe_and_preserves_timeout_and_provenance() {
    let mut value = base();
    value["services"]["web"]["ready"]["timeout_ms"] = json!(60000);
    let local = json!({"version":2,"services":{"web":{"ready":{"tcp":{"port":"WEB_PORT"}}}}});
    let config = Configuration::parse(
        &value.to_string(),
        Some(&local.to_string()),
        &BTreeMap::new(),
    )
    .unwrap();
    let ready = config.recipe.services["web"].ready.as_ref().unwrap();
    assert!(ready.http.is_none());
    assert!(ready.tcp.is_some());
    assert_eq!(ready.timeout_ms, Some(60000));
    assert!(
        !config
            .provenance
            .keys()
            .any(|key| key.starts_with("/services/web/ready/http"))
    );
    assert_eq!(
        config.provenance["/services/web/ready/tcp/port"],
        "hub.local.yml"
    );
    let local = json!({"version":2,"services":{"web":{"ready":{"timeout_ms":120_000}}}});
    let config = Configuration::parse(
        &value.to_string(),
        Some(&local.to_string()),
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(
        config.recipe.services["web"]
            .ready
            .as_ref()
            .unwrap()
            .http
            .is_some()
    );
}

#[test]
fn named_commands_use_workspace_tokens_and_reject_ambiguous_recipe_keys() {
    let value =
        json!({"version":2,"commands":{"inspect":{"command":["echo","${hub.workspace_id}"]}}});
    let config = parse(&value).unwrap();
    assert_eq!(
        config.recipe.commands["inspect"].command[1],
        "${hub.workspace_id}"
    );
    assert!(parse(&json!({"version":2,"workspaces":{}})).is_err());
    assert!(
        parse(
            &json!({"version":2,"commands":{"inspect":{"command":["echo","${hub.session_id}"]}}})
        )
        .is_err()
    );
}

#[test]
fn overlays_replace_arrays_merge_maps_and_remove_only_local_env_entries() {
    let local = json!({"version":2,"env":{"MODE":"local","REMOVE":null},"services":{"web":{"command":["custom","one argument with spaces",""],"env":{"EXTRA":"yes"}}}});
    let config = Configuration::parse(
        &base().to_string(),
        Some(&local.to_string()),
        &BTreeMap::from([("MODE".into(), "invocation".into())]),
    )
    .unwrap();
    assert_eq!(config.recipe.env["MODE"], "invocation");
    assert!(!config.recipe.env.contains_key("REMOVE"));
    assert_eq!(
        config.recipe.services["web"].command.as_ref().unwrap(),
        &["custom", "one argument with spaces", ""]
    );
    assert!(config.recipe.services["api"].ready.is_some());
    assert_eq!(config.provenance["/env/MODE"], "invocation");
    assert_eq!(
        config.provenance["/services/web/command/0"],
        "hub.local.yml"
    );
    assert_eq!(config.provenance["/services/api/command/0"], "hub.yml");
    assert_eq!(config.provenance["/checkout/provider"], "default");
    assert_eq!(config.provenance["/services/api/cwd"], "default");
    assert_eq!(config.recipe.services["api"].cwd.as_deref(), Some("."));
    assert_eq!(config.inputs.len(), 2);
    assert_eq!(config.inputs[0].sha256.len(), 64);
    assert_ne!(config.inputs[0].sha256, config.inputs[1].sha256);
}

#[test]
fn local_additions_and_new_services_are_validated_after_merge() {
    let local = json!({"version":2,"services":{"worker":{"command":["worker"]}}});
    let config = Configuration::parse(
        &base().to_string(),
        Some(&local.to_string()),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(
        config.provenance["/services/worker/command/0"],
        "hub.local.yml"
    );
    for local in [
        json!({"version":1}),
        json!({"env":{}}),
        json!({"version":2,"services":{"api":{"kind":"compose"}}}),
        json!({"version":2,"services":{"worker":{"env":{"MODE":"local"}}}}),
        json!({"version":2,"unknown":true}),
        json!({"version":2,"services":{"api":null}}),
    ] {
        let error = Configuration::parse(
            &base().to_string(),
            Some(&local.to_string()),
            &BTreeMap::new(),
        )
        .err()
        .unwrap();
        assert_eq!(error.source_file, "hub.local.yml", "{local}: {error}");
    }
}

#[test]
fn local_removal_is_idempotent_for_absent_environment_maps() {
    let config = Configuration::parse("version: 2", Some("version: 2\nenv:\n  ABSENT: null\nservices:\n  worker:\n    kind: process\n    command: [worker]\n    env:\n      ABSENT: null\n"), &BTreeMap::new()).unwrap();
    assert!(config.recipe.env.is_empty());
    assert!(config.recipe.services["worker"].env.is_empty());
}

#[test]
fn a_service_named_env_does_not_turn_other_fields_into_env_removals() {
    let base = "version: 2\nservices:\n  env:\n    kind: process\n    command: [worker]\n    cwd: frontend\n";
    assert!(
        Configuration::parse(
            base,
            Some("version: 2\nservices:\n  env:\n    cwd: null\n"),
            &BTreeMap::new()
        )
        .is_err()
    );
}

#[test]
fn invalid_yaml_and_shapes_refuse_without_source_values() {
    for text in [
        "",
        "[]",
        "version: 2\nversion: 2",
        "version: 2\nenv: &a {}",
        "version: 2\nenv: *missing",
        "version: 2\nenv: !include /secret",
        "version: 2\n---\nversion: 2",
        "version: 2\nenv: null",
        "version: 2\nenv: {SECRET: [sensitive-value]}",
        "version: 2\ncommands: {a: {command: [ok, null]}}",
        "version: 2\nunknown: sensitive-value",
        "version: 2\ncheckout: {provider: sensitive-value}",
        "version: 2\ncheckout: {provider: 'invalid, expected sensitive-value'}",
        "version: 2\ninherit_env: 'invalid, expected sensitive-value'",
        "version: 3",
    ] {
        let error = Configuration::parse(text, None, &BTreeMap::new())
            .err()
            .unwrap();
        assert!(!error.to_string().contains("sensitive-value"));
        assert_eq!(error.source_file, "hub.yml");
    }
    let huge = " ".repeat(MAX_BYTES + 1);
    assert!(Configuration::parse(&huge, None, &BTreeMap::new()).is_err());
}

#[test]
fn a_top_level_env_token_error_points_at_the_top_level_value_and_its_file() {
    // api cannot see web's port, so the local top-level value fails for api.
    let error = Configuration::parse(
        &base().to_string(),
        Some("version: 2\nenv:\n  URL: http://127.0.0.1:${hub.ports.WEB_PORT}/\n"),
        &BTreeMap::new(),
    )
    .err()
    .unwrap();
    assert_eq!(error.source_file, "hub.local.yml", "{error}");
    assert_eq!(error.field, "/env/URL");
    assert!(error.message.contains("for api"), "{error}");
}

#[test]
fn invalid_local_array_elements_report_exact_provenance() {
    let error = Configuration::parse(
        &base().to_string(),
        Some("version: 2\nservices:\n  api:\n    command: [node, 123]\n"),
        &BTreeMap::new(),
    )
    .err()
    .unwrap();
    assert_eq!(error.source_file, "hub.local.yml");
    assert_eq!(error.field, "/services/api/command/1");
    assert_eq!(
        tokens::expand("${scoped}:普通:$HOME", &BTreeSet::new(), None).unwrap(),
        "${scoped}:普通:$HOME"
    );
}

#[test]
fn workspace_tokens_expand_and_unknown_tokens_are_refused() {
    let ports = BTreeSet::new();
    let values = BTreeMap::from([("hub.workspace_id".into(), "acme-id".into())]);
    assert_eq!(
        tokens::expand("${hub.workspace_id}", &ports, Some(&values)).unwrap(),
        "acme-id"
    );
    assert!(tokens::expand("${hub.task_id}", &ports, None).is_err());
    assert!(tokens::expand("${hub.task_id}", &ports, Some(&values)).is_err());
    assert!(tokens::expand("${hub.workspace_id}", &ports, Some(&BTreeMap::new())).is_err());
}

#[test]
fn token_expansion_is_single_pass_exact_and_runtime_context_is_explicit() {
    let ports = BTreeSet::from(["PORT".into()]);
    let values = BTreeMap::from([
        (
            "hub.checkout".into(),
            "/tmp/Acme space/${hub.workspace_id}".into(),
        ),
        ("hub.ports.PORT".into(), "41000".into()),
    ]);
    assert_eq!(
        tokens::expand(
            "x:${hub.checkout}:$${hub.workspace_id}:$HOME:${hub.ports.PORT}",
            &ports,
            Some(&values)
        )
        .unwrap(),
        "x:/tmp/Acme space/${hub.workspace_id}:${hub.workspace_id}:$HOME:41000"
    );
    assert!(tokens::expand("${hub.workspace_id}", &ports, Some(&values)).is_err());
    for text in [
        "${hub.bad}",
        "${hub.ports.MISSING}",
        "${hub.checkout",
        "${hub}",
        "nul\0value",
    ] {
        assert!(tokens::expand(text, &ports, None).is_err(), "{text}");
    }
    assert!(tokens::expand(&"x".repeat(MAX_BYTES + 1), &ports, None).is_err());
}

#[test]
fn inspection_redacts_values_arguments_and_health_urls() {
    let mut value = base();
    value["env"]["SECRET"] = json!("sensitive-value");
    value["services"]["web"]["command"] = json!(["sensitive-value"]);
    value["services"]["web"]["ready"]["http"]["url"] =
        json!("http://localhost/?token=sensitive-value");
    let plan = parse(&value).unwrap().inspection();
    assert!(!plan.to_string().contains("sensitive-value"));
    assert_eq!(plan["configuration"]["env"]["SECRET"], "<redacted>");
    assert_eq!(plan["runtime_resolved"], false);
}

#[test]
fn inspection_treats_service_and_named_command_names_as_identifiers() {
    let value = json!({"version":2,"services":{
        "command":{"kind":"process","command":["sensitive-value"],
            "env":{"KEY":"sensitive-value"},
            "ready":{"exec":{"command":["sensitive-value"]}}},
        "env":{"kind":"process","command":["sensitive-value"]},
        "url":{"kind":"process","command":["sensitive-value"]}
    },"commands":{"workspace-command":{"command":["sensitive-value"],
        "env":{"KEY":"sensitive-value"}}}});
    let plan = parse(&value).unwrap().inspection();
    assert!(!plan.to_string().contains("sensitive-value"));
    for name in ["command", "env", "url"] {
        assert_eq!(plan["configuration"]["services"][name]["kind"], "process");
        assert_eq!(
            plan["configuration"]["services"][name]["command"][0],
            "<redacted>"
        );
    }
    assert_eq!(
        plan["configuration"]["commands"]["workspace-command"]["command"][0],
        "<redacted>"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "One table lists every refused recipe shape with its exact pointer"
)]
fn invalid_relationships_paths_and_commands_refuse() {
    let cases = [
        ("/services/api/command", json!([])),
        ("/services/api/command", json!([""])),
        ("/services/api/command", json!(["node", "bad\0arg"])),
        ("/services/api/cwd", json!("../escape")),
        ("/services/api/cwd", json!("/tmp")),
        ("/services/api/cwd", json!("C:\\temp")),
        ("/services/api/cwd", json!("${hub.checkout}")),
        ("/services/api/files", json!(["compose.yaml"])),
        ("/services/api/profiles", json!([])),
        ("/services/api/timeout_ms", json!(10)),
        ("/services/api/ready", json!({})),
        (
            "/services/api/ready",
            json!({"tcp":{"port":"API_PORT"},"exec":{"command":["true"]}}),
        ),
        ("/services/api/ready/tcp/port", json!("WEB_PORT")),
        ("/services/api/ready", json!({"compose":"healthy"})),
        (
            "/services/api/ready",
            json!({"http":{"url":"https://example.com/"}}),
        ),
        // HTTPS refuses on its scheme alone, even for a local host.
        (
            "/services/api/ready",
            json!({"http":{"url":"https://127.0.0.1/"}}),
        ),
        (
            "/services/api/ready",
            json!({"http":{"url":"http://user@localhost/"}}),
        ),
        ("/services/api/ready/timeout_ms", json!(86_400_001)),
        (
            "/services/api/ports",
            json!({"WEB_PORT":{"protocol":"tcp"}}),
        ),
        ("/services/api/ports", json!({"bad":{"protocol":"tcp"}})),
        ("/services/api/ports", json!({"HOME":{"protocol":"tcp"}})),
        (
            "/services/api/ports",
            json!({"XDG_CONFIG_HOME":{"protocol":"tcp"}}),
        ),
        (
            "/services/api/ports",
            json!({"XDG_STATE_HOME":{"protocol":"tcp"}}),
        ),
        ("/services/api/ports", json!({"TERM":{"protocol":"tcp"}})),
        (
            "/services/api/ports",
            json!({"COLORTERM":{"protocol":"tcp"}}),
        ),
        (
            "/services/api/ports",
            json!({"TERM_PROGRAM":{"protocol":"tcp"}}),
        ),
        (
            "/services/api/ports",
            json!({"TERM_PROGRAM_VERSION":{"protocol":"tcp"}}),
        ),
        (
            "/services/api/ports",
            json!({"NO_COLOR":{"protocol":"tcp"}}),
        ),
        (
            "/services/api/ports",
            json!({"FORCE_COLOR":{"protocol":"tcp"}}),
        ),
        (
            "/services/api/ports",
            json!({"CLICOLOR":{"protocol":"tcp"}}),
        ),
        (
            "/services/api/ports",
            json!({"CLICOLOR_FORCE":{"protocol":"tcp"}}),
        ),
        (
            "/services/api/ports",
            json!({"HUB_PORT":{"protocol":"tcp"}}),
        ),
        ("/services/api/ports/API_PORT/fixed", json!(0)),
        ("/services/api/ports/API_PORT/fixed", json!(65536)),
        (
            "/services/api/ports",
            json!({"API_PORT":{"protocol":"tcp","fixed":41001},"OTHER_PORT":{"protocol":"tcp","fixed":41001}}),
        ),
        ("/services/api/depends_on", json!({"missing":"ready"})),
        ("/services/api/depends_on", json!({"web":"completed"})),
        ("/services/api/depends_on", json!({"web":"ready"})),
        ("/services/web/route/port", json!("API_PORT")),
        ("/services/api/env", json!({"HUB_WORKSPACE_ID":"bad"})),
        ("/services/api/env", json!({"HOME":"${hub.missing}"})),
        ("/services/api/inherit_env", json!(["TOKEN", "TOKEN"])),
        ("/services/api/inherit_env", json!(["DOCKER_HOST"])),
        ("/commands/test/requires", json!(["api", "api"])),
        ("/commands/test/timeout_ms", json!(0)),
    ];
    for (pointer, replacement) in cases {
        let mut recipe = base();
        let parts: Vec<_> = pointer.split('/').skip(1).collect();
        let (last, parents) = parts.split_last().unwrap();
        let mut parent = &mut recipe;
        for key in parents {
            if parent.get(*key).is_none() {
                parent[*key] = json!({});
            }
            parent = &mut parent[*key];
        }
        parent[*last] = replacement;
        assert!(parse(&recipe).is_err(), "accepted {pointer}: {recipe}");
    }
}

#[test]
fn routed_service_ids_must_fit_one_dns_label() {
    let routed = |name: &str| {
        json!({"version":2,"services":{name:{"kind":"process","command":["edge"],
            "ports":{"EDGE_PORT":{"protocol":"tcp"}},"ready":{"tcp":{"port":"EDGE_PORT"}},
            "route":{"port":"EDGE_PORT"}}}})
    };
    assert!(parse(&routed(&format!("e{}", "x".repeat(62)))).is_ok());
    for name in [format!("e{}", "x".repeat(63)), "edge-".into()] {
        assert!(parse(&routed(&name)).is_err(), "accepted {name}");
        let mut unrouted = routed(&name);
        unrouted["services"][&name]
            .as_object_mut()
            .unwrap()
            .remove("route");
        assert!(parse(&unrouted).is_ok(), "{name} without a route");
    }
}

#[test]
fn compose_jobs_and_all_readiness_variants_are_supported() {
    let value = json!({"version":2,"services":{
        "db":{"kind":"compose","docker_context":"desktop-linux","files":["infra/compose.yaml"],"profiles":["dev"],"startup_timeout_ms":360_000,"ready":{"compose":"healthy"}},
        "api":{"kind":"process","command":["api"],"depends_on":{"setup":"completed","db":"ready"},"ready":{"exec":{"command":["check"]}}}
    },"commands":{"setup":{"command":["setup"],"timeout_ms":1000}}});
    assert_eq!(
        parse(&value).unwrap().recipe.services["db"].startup_timeout_ms,
        Some(360_000)
    );
    for replacement in [
        json!({"kind":"compose"}),
        json!({"kind":"compose","files":[]}),
        json!({"kind":"compose","files":["../escape"]}),
        json!({"kind":"compose","files":["ok"],"command":["bad"]}),
        json!({"kind":"compose","files":["ok"],"profiles":["invalid profile"]}),
        json!({"kind":"compose","files":["ok"],"docker_context":"invalid/context"}),
        json!({"kind":"compose","files":["ok"],"docker_context":""}),
        json!({"kind":"compose","files":["ok"],"startup_timeout_ms":0}),
        json!({"kind":"compose","files":["ok"],"startup_timeout_ms":86_400_001}),
        json!({"kind":"process","command":["job"],"docker_context":"desktop-linux"}),
        json!({"kind":"process","command":["job"],"startup_timeout_ms":360_000}),
        json!({"kind":"process","command":["job"],"lifecycle":"job","ready":{"exec":{"command":["true"]}}}),
    ] {
        let mut invalid = value.clone();
        invalid["services"]["db"] = replacement;
        assert!(parse(&invalid).is_err(), "{invalid}");
    }
    let invalid = json!({"version":2,"services":{"worker":{"kind":"process","command":["worker"]}},"commands":{"test":{"command":["test"],"depends_on":{"worker":"ready"}}}});
    assert!(parse(&invalid).is_err());
}

#[test]
fn delegated_runtime_options_validate_scope_and_bounds() {
    let mut value = json!({
        "version": 2,
        "services": {
            "database": {
                "kind":"process", "command":["start"], "docker_context":"desktop-linux",
                "process_groups":"follow",
                "ports":{"DB":{"protocol":"tcp","listener":{"docker":{"label":"example.project=${hub.workspace_id}"}}}},
                "route":{"port":"DB"},
                "ready":{"tcp":{"port":"DB"}}
            },
            "stack": {
                "kind":"compose", "files":["compose.yml"],
                "ready":{"compose":{"healthy":["gateway","auth"]}}
            }
        },
        "commands":{"check":{"compose":{"target":"stack","service":"rest","steps":[{"exec_direct":["postgrest","--ready"]}]}}},
        "hooks":{
            "before_launch":[{"action":"command","id":"start","target":"database","command":["start"],"timeout_ms":900_000}],
            "after_stop":[{"action":"command","id":"stop","target":"database","command":["stop"],"timeout_ms":900_000}]
        }
    });
    assert!(parse(&value).is_ok());
    let shared = schema(false);
    assert!(jsonschema::validator_for(&shared).unwrap().is_valid(&value));
    value["hooks"]["before_launch"][0]["timeout_ms"] = json!(900_001);
    assert!(parse(&value).is_err());
    value["hooks"]["before_launch"][0]["timeout_ms"] = json!(900_000);
    value["services"]["stack"]["ready"]["compose"]["healthy"] = json!(["auth", "auth"]);
    assert!(parse(&value).is_err());
    value["services"]["stack"]["ready"]["compose"]["healthy"] = json!(["auth"]);
    value["services"]["database"]
        .as_object_mut()
        .unwrap()
        .remove("docker_context");
    assert!(parse(&value).is_err());
}

#[test]
fn semantic_bounds_and_identifier_limits_are_enforced() {
    for name in ["", "1bad", "UPPER", "bad/name", &"a".repeat(65)] {
        assert!(
            parse(&json!({"version":2,"services":{name:{"kind":"process","command":["ok"]}}}))
                .is_err()
        );
        assert!(parse(&json!({"version":2,"commands":{name:{"command":["ok"]}}})).is_err());
    }
    let services: serde_json::Map<_, _> = (0..129)
        .map(|i| {
            (
                format!("service-{i}"),
                json!({"kind":"process","command":["ok"]}),
            )
        })
        .collect();
    assert!(parse(&json!({"version":2,"services":services})).is_err());
    let ports: serde_json::Map<_, _> = (0..257)
        .map(|i| (format!("PORT_{i}"), json!({"protocol":"tcp"})))
        .collect();
    assert!(parse(&json!({"version":2,"services":{"app":{"kind":"process","command":["ok"],"ports":ports}}})).is_err());
    for command in [
        vec!["arg".to_owned(); 1025],
        vec!["x".repeat(32769)],
        vec!["x".repeat(32768); 5],
    ] {
        assert!(parse(&json!({"version":2,"commands":{"test":{"command":command}}})).is_err());
    }
    assert!(parse(&json!({"version":2,"env":{"LARGE":"x".repeat(128*1024)}})).is_err());
    let overrides = BTreeMap::from([("LARGE".into(), "x".repeat(MAX_BYTES))]);
    assert!(Configuration::parse("version: 2", None, &overrides).is_err());
    let combined = json!({"version":2,"env":{"GLOBAL":"x".repeat(90000)},"commands":{"test":{"command":["test"],"env":{"LOCAL":"y".repeat(90000)}}}});
    assert!(parse(&combined).is_err());
    assert!(
        parse(&json!({"version":2,"env":{"lowercase_name":"valid","_PRIVATE":"valid"}})).is_ok()
    );
}

#[test]
fn port_declarations_keep_field_specific_diagnostics() {
    for ports in [
        json!({"DB_PORT": {"contaner_port": {"service": "db", "port": 5432}}}),
        json!({"auto": true, "DB_PORT": {"contaner_port": {"service": "db", "port": 5432}}}),
    ] {
        let mut value = base();
        value["services"]["api"]["ports"] = ports;
        let diagnostic = parse(&value).err().unwrap().to_string();
        assert!(
            diagnostic.contains("/services/api/ports/DB_PORT"),
            "{diagnostic}"
        );
        assert!(
            diagnostic.contains("unknown field `contaner_port`"),
            "{diagnostic}"
        );
    }

    let mut value = base();
    value["services"]["api"]["ports"] = json!({"auto": "synthetic-private-value"});
    let diagnostic = parse(&value).err().unwrap().to_string();
    assert!(
        diagnostic.contains("/services/api/ports/auto"),
        "{diagnostic}"
    );
    assert!(diagnostic.contains("expected a boolean"), "{diagnostic}");
    assert!(
        !diagnostic.contains("synthetic-private-value"),
        "{diagnostic}"
    );
}

#[test]
fn editor_schema_consumers_accept_recipes_and_partial_local_overrides() {
    for (local, shipped) in [
        (false, include_str!("../../../../../config/hub.schema.json")),
        (
            true,
            include_str!("../../../../../config/hub.local.schema.json"),
        ),
    ] {
        let schema = schema(local);
        assert_eq!(serde_json::from_str::<Value>(shipped).unwrap(), schema);
        let validator = jsonschema::validator_for(&schema).unwrap();
        let accepted = if local {
            json!({"version":2,"env":{"REMOVE":null},"services":{"web":{"command":["custom"]},"db":{"startup_timeout_ms":360_000}},"hooks":{"after_checkout":[]}})
        } else {
            base()
        };
        assert!(
            validator.is_valid(&accepted),
            "{:?}",
            validator.iter_errors(&accepted).collect::<Vec<_>>()
        );
        for reporting in [
            json!({"measure_by_default":false}),
            json!({"retention":{"max_age_days":u32::MAX}}),
        ] {
            let value = json!({"version":2,"reporting":reporting});
            assert!(validator.is_valid(&value), "{local}: {value}");
            assert!(Configuration::parse(&value.to_string(), None, &BTreeMap::new()).is_ok());
        }
        for invalid in [
            json!({"version":3}),
            json!({"version":2,"unknown":true}),
            json!({"version":2,"reporting":null}),
            json!({"version":2,"reporting":{"retention":null}}),
            json!({"version":2,"reporting":{"retention":{"max_age_days":0}}}),
            json!({"version":2,"reporting":{"retention":{"max_age_days":u64::from(u32::MAX)+1}}}),
            json!({"version":2,"hooks":{"on_checkout":[]}}),
            json!({"version":2,"hooks":{"after_checkout":[{"id":"app-env","action":"secrets_sync","file":"APP_ENV"}]}}),
            json!({"version":2,"commands":{"test":{"command":[]}}}),
            json!({"version":2,"services":{"app":{"kind":"process","command":["run"],"ports":{"PORT":{"protocol":"tcp","fixed":0}}}}}),
            json!({"version":2,"services":{"app":{"kind":"process","command":["run"],"ports":{"PORT":{"protocol":"tcp","fixed":65536}}}}}),
            json!({"version":2,"services":{"db":{"kind":"compose","files":["compose.yaml"],"startup_timeout_ms":0}}}),
            json!({"version":2,"services":{"db":{"kind":"compose","files":["compose.yaml"],"startup_timeout_ms":86_400_001}}}),
            // Value-typed alternatives still apply to a partial local layer.
            json!({"version":2,"services":{"app":{"kind":"process","command":["run"],"depends_on":{"db":"bogus"}}}}),
            json!({"version":2,"commands":{"fix":{"compose":{"target":"db","service":"db","steps":[42]}}}}),
        ] {
            assert!(!validator.is_valid(&invalid), "{local}: {invalid}");
        }
    }
    let validator = jsonschema::validator_for(&schema(false)).unwrap();
    assert!(
        validator.is_valid(&json!({"version":2,"hooks":{"after_checkout":[
            {"id":"app-env","action":"secrets_sync","target":"app","file":"APP_ENV"}
        ]}}))
    );
    for invalid in [
        json!({"version":2,"services":{"app":{"kind":"process"}}}),
        json!({"version":2,"services":{"app":{"kind":"compose","command":["x"]}}}),
        json!({"version":2,"services":{"app":{"kind":"compose","files":["compose.yaml"],"sandbox":{"mode":"write_guard"}}}}),
        json!({"version":2,"services":{"app":{"kind":"process","command":["x"],"docker_context":"desktop-linux"}}}),
        json!({"version":2,"services":{"app":{"kind":"process","command":["x"],"startup_timeout_ms":360_000}}}),
        json!({"version":2,"services":{"app":{"kind":"compose","files":["compose.yaml"],"docker_context":"invalid/context"}}}),
        json!({"version":2,"env":{"X":null}}),
        json!({"version":2,"checkout":{"location":"hub"}}),
        json!({"version":2,"checkout":{"provider":"git","location":"hub"}}),
    ] {
        assert!(!validator.is_valid(&invalid));
    }
    assert!(!validator.is_valid(&json!({"version":2,"checkout":{"provider":"hub"}})));
    let local = jsonschema::validator_for(&schema(true)).unwrap();
    assert!(
        validator.is_valid(&json!({"version":2,"checkout":{"provider":"gate","location":"gate"}}))
    );
    assert!(
        !validator.is_valid(&json!({"version":2,"checkout":{"provider":"git","location":"gate"}}))
    );
    assert!(local.is_valid(&json!({"version":2,"checkout":{"location":"gate"}})));
    assert!(!local.is_valid(&json!({"version":2,"checkout":{"location":"hub"}})));
    assert!(!local.is_valid(&json!({"version":2,"checkout":{"location":"nested"}})));
    assert!(validator.is_valid(&json!({"version":2,"checkout":{"base":{"remote":"origin","branch":"main"},"copy_source":"main"}})));
    assert!(local.is_valid(&json!({"version":2,"checkout":{"base":{"branch":"integration"}}})));
    assert!(!validator.is_valid(&json!({"version":2,"checkout":{"base":{"remote":null}}})));
}

#[test]
fn compose_project_prefix_validates_in_recipes_and_editor_schemas() {
    let shared_schema = schema(false);
    let validator = jsonschema::validator_for(&shared_schema).unwrap();
    for prefix in [
        "acme",
        "0_acme-store",
        "",
        "Acme",
        "-acme",
        "_acme",
        "a.b",
        "a b",
        "aé",
    ] {
        let config = json!({"version":2,"compose":{"project_prefix":prefix}});
        let expected = matches!(prefix, "acme" | "0_acme-store");
        assert_eq!(validator.is_valid(&config), expected, "{prefix:?}");
        let result = parse(&config);
        if expected {
            let config = result.unwrap();
            assert_eq!(
                config.recipe.compose.as_ref().unwrap().project_prefix,
                prefix
            );
        } else {
            let error = result.err().unwrap().to_string();
            assert!(error.contains("/compose/project_prefix"), "{error}");
        }
    }
    let local = Configuration::parse(
        "version: 2\ncompose: {project_prefix: acme}\n",
        Some("version: 2\ncompose: {project_prefix: acme-local}\n"),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(
        local.recipe.compose.as_ref().unwrap().project_prefix,
        "acme-local"
    );
    let local_schema = schema(true);
    let local_validator = jsonschema::validator_for(&local_schema).unwrap();
    for (length, expected) in [(64, true), (65, false)] {
        let config = json!({"version":2,"compose":{"project_prefix":"a".repeat(length)}});
        assert_eq!(validator.is_valid(&config), expected, "{length}");
        assert_eq!(local_validator.is_valid(&config), expected, "{length}");
        assert_eq!(parse(&config).is_ok(), expected, "{length}");
    }
}

#[test]
fn shared_configuration_cannot_approve_command_hooks() {
    let error = Configuration::parse(
        "version: 2\nhooks: {allow_commands: true}\n",
        None,
        &BTreeMap::new(),
    )
    .err()
    .unwrap();
    assert_eq!(error.field, "/hooks/allow_commands");
}

#[test]
fn checkout_hook_references_require_unique_development_files() {
    let mut recipe = json!({
        "version": 2,
        "commands": {"app": {"command": ["run"]}, "worker": {"command": ["run"]}},
        "secrets": {
            "app": {"files": {"APP_ENV": {"path": ".env.local", "dotenv": {"TOKEN": "dotenv"}}}},
            "worker": {"files": {"OTHER": {"path": ".env.local", "dotenv": {"TOKEN": "dotenv"}}}}
        },
        "hooks": {"after_checkout": [
            {"id": "app-env", "action": "secrets_sync", "target": "app", "file": "APP_ENV"}
        ]}
    });
    assert!(parse(&recipe).is_ok());
    let mut other_hook = recipe["hooks"]["after_checkout"][0].clone();
    other_hook["target"] = json!("worker");
    other_hook["file"] = json!("OTHER");
    recipe["hooks"]["after_checkout"]
        .as_array_mut()
        .unwrap()
        .push(other_hook);
    assert_eq!(
        parse(&recipe).err().unwrap().field,
        "/hooks/after_checkout/1/id"
    );
    recipe["hooks"]["after_checkout"][1]["id"] = json!("other-env");
    assert_eq!(
        parse(&recipe).err().unwrap().field,
        "/hooks/after_checkout/1/file"
    );

    recipe["hooks"]["after_checkout"]
        .as_array_mut()
        .unwrap()
        .pop();
    recipe["secrets"]["app"]["environment"] = json!("acceptance");
    recipe["secrets"]["app"]["files"]["APP_ENV"]["dotenv"]["TOKEN"] = json!("grant:sandbox-token");
    assert_eq!(
        parse(&recipe).err().unwrap().field,
        "/hooks/after_checkout/0/file"
    );
}

#[test]
fn checkout_copy_merges_local_entries_by_key_and_validates_patterns() {
    let shared = "version: 2\ncheckout:\n  copy:\n    node_modules: true\n    apps/*/node_modules: true\n    vendor: true\n";
    let config = Configuration::parse(
        shared,
        Some("version: 2\ncheckout:\n  copy:\n    .env: true\n    vendor: false\n"),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(
        config.recipe.checkout.copy_patterns(),
        [".env", "apps/*/node_modules", "node_modules"]
    );
    assert_eq!(config.provenance["/checkout/copy/.env"], "hub.local.yml");
    assert_eq!(config.provenance["/checkout/copy/vendor"], "hub.local.yml");
    assert_eq!(
        config.provenance["/checkout/copy/apps~1*~1node_modules"],
        "hub.yml"
    );
    let plain = Configuration::parse("version: 2\n", None, &BTreeMap::new()).unwrap();
    assert_eq!(plain.recipe.checkout.copy_patterns(), Vec::<String>::new());
    let local = Configuration::parse(
        shared,
        Some("version: 2\ncheckout:\n  copy:\n    ../secrets: true\n"),
        &BTreeMap::new(),
    )
    .err()
    .unwrap();
    assert_eq!(local.source_file, "hub.local.yml");
    assert_eq!(local.field, "/checkout/copy/..~1secrets");
    for (text, field) in [
        (
            "version: 2\ncheckout: {copy: {/abs: true}}\n",
            "/checkout/copy/~1abs",
        ),
        (
            "version: 2\ncheckout: {copy: {\"**/x\": true}}\n",
            "/checkout/copy/**~1x",
        ),
        (
            "version: 2\ncheckout: {copy: {.git: true}}\n",
            "/checkout/copy/.git",
        ),
    ] {
        let error = Configuration::parse(text, None, &BTreeMap::new())
            .err()
            .unwrap();
        assert_eq!(error.field, field, "{text}");
    }
    let null = Configuration::parse(
        shared,
        Some("version: 2\ncheckout:\n  copy:\n    vendor: null\n"),
        &BTreeMap::new(),
    );
    assert!(null.is_err());
}

#[test]
fn checkout_base_defaults_merge_without_network_or_git() {
    let config = Configuration::parse(
        "version: 2\ncheckout:\n  base: {remote: upstream, branch: develop}\n  bases: {a: {branch: release}}\n",
        Some("version: 2\ncheckout:\n  base: {branch: integration}\n  copy_source: main\n"),
        &BTreeMap::new(),
    );
    let config = config.unwrap();
    assert_eq!(
        config.recipe.checkout.base.remote.as_deref(),
        Some("upstream")
    );
    assert_eq!(
        config.recipe.checkout.base.branch.as_deref(),
        Some("integration")
    );
    assert_eq!(
        config.recipe.checkout.bases["a"].branch.as_deref(),
        Some("release")
    );
    assert_eq!(config.recipe.checkout.copy_source.as_deref(), Some("main"));
}

proptest! {
    #[test]
    fn overlay_precedence_preserves_arbitrary_argument_boundaries(value in "[a-zA-Z0-9 _=]{0,64}", number in 0..1000_u16) {
        let base = json!({"version":2,"env":{"VALUE":"base"},"commands":{"test":{"command":["run",value.clone()]}}});
        let local = json!({"version":2,"env":{"VALUE":number.to_string()}});
        let config = Configuration::parse(&base.to_string(),Some(&local.to_string()),&BTreeMap::new()).unwrap();
        prop_assert_eq!(&config.recipe.commands["test"].command[1], &value);
        prop_assert_eq!(&config.recipe.env["VALUE"], &number.to_string());
    }
}

#[test]
fn overlay_cannot_repair_an_invalid_base_recipe() {
    let base = "version: 2\ncommands:\n  test: {command: []}\n";
    let local = "version: 2\ncommands:\n  test: {command: ['true']}\n";
    assert!(Configuration::parse(base, None, &BTreeMap::new()).is_err());
    assert!(Configuration::parse(base, Some(local), &BTreeMap::new()).is_err());
    assert!(Configuration::parse(local, None, &BTreeMap::new()).is_ok());
}

#[test]
fn immutable_recipe_reuses_its_graph_without_serializing_derived_state() {
    let before = super::graph::VALIDATIONS.with(std::cell::Cell::get);
    let config = Configuration::parse("version: 2\ncommands:\n  first: {command: ['true']}\n  second: {command: ['true'], depends_on: {first: completed}}\n", None, &BTreeMap::new()).unwrap();
    let validated = super::graph::VALIDATIONS.with(std::cell::Cell::get);
    assert_eq!(validated, before + 1);
    for _ in 0..4 {
        let selected = config.recipe.select(&["second".into()], false).unwrap();
        assert_eq!(selected.order, ["first", "second"]);
    }
    assert_eq!(
        super::graph::VALIDATIONS.with(std::cell::Cell::get),
        validated
    );
    let plain = config.recipe.clone();
    assert_eq!(
        serde_json::to_value(&config.recipe).unwrap(),
        serde_json::to_value(&plain).unwrap()
    );
    assert_eq!(config.recipe.into_recipe(), plain);
}
