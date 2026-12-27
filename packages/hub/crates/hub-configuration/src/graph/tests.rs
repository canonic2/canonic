use super::*;
use serde_json::{Value, json};

fn recipe() -> Value {
    json!({"version":2,"services":{
        "database":{"kind":"process","command":["db"],"ports":{"DB_PORT":{"protocol":"tcp"}},"ready":{"tcp":{"port":"DB_PORT"}}},
        "api":{"kind":"process","command":["api"],"depends_on":{"database":"ready"},"ready":{"exec":{"command":["probe"]}}},
        "web":{"kind":"process","command":["web"],"depends_on":{"setup":"completed"}},
        "unused":{"kind":"compose","files":["missing.yaml"]}
    },"commands":{
        "setup":{"command":["setup","${hub.ports.DB_PORT}"],"depends_on":{"database":"ready"}},
        "test":{"command":["test"],"depends_on":{"setup":"completed","api":"ready"}},
        "lint":{"command":["lint"],"depends_on":{"setup":"completed"}}
    }})
}

fn graph(value: Value) -> Result<Graph, Error> {
    Graph::validate(&serde_json::from_value(value).unwrap())
}

fn roots(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).into()).collect()
}

#[test]
fn explicit_roots_select_only_their_deduplicated_dependency_closure() {
    let selected = graph(recipe())
        .unwrap()
        .select(&roots(&["test", "lint"]), false)
        .unwrap();
    assert_eq!(selected.order, ["database", "api", "setup", "lint", "test"]);
    assert_eq!(
        selected.service_references,
        BTreeSet::from(["api".into(), "database".into()])
    );
    assert!(!selected.nodes.contains_key("unused"));
    assert_eq!(
        selected
            .order
            .iter()
            .filter(|name| *name == "setup")
            .count(),
        1
    );
}

#[test]
fn lifetime_references_cross_completed_edges_but_endpoint_visibility_does_not() {
    let selected = graph(recipe())
        .unwrap()
        .select(&roots(&["web"]), false)
        .unwrap();
    assert!(selected.service_references.contains("database"));
    assert!(selected.visible_ports["web"].is_empty());
    assert_eq!(
        selected.visible_ports["setup"],
        BTreeSet::from(["DB_PORT".into()])
    );
}

#[test]
fn preceding_commands_follow_every_edge_and_leave_out_the_target_and_services() {
    let mut value = recipe();
    value["services"]["unused"]["depends_on"] = json!({"api":"ready","lint":"completed"});
    value["commands"]["seed"] = json!({"command":["seed"]});
    value["services"]["api"]["depends_on"]["seed"] = json!("completed");
    let graph = graph(value).unwrap();
    let commands = |target: &str| graph.preceding_commands(target).collect::<Vec<_>>();
    assert_eq!(
        commands("unused").into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from(["seed", "setup", "lint"])
    );
    let order = commands("unused");
    let position = |name| order.iter().position(|command| *command == name);
    assert!(position("setup") < position("lint"));
    assert_eq!(commands("lint"), ["setup"]);
    assert_eq!(commands("database"), [""; 0]);
    assert_eq!(commands("absent"), [""; 0]);
}

#[test]
fn ready_edges_expose_transitive_ports_and_never_unselected_ports() {
    let selected = graph(recipe())
        .unwrap()
        .select(&roots(&["test"]), false)
        .unwrap();
    assert_eq!(
        selected.visible_ports["test"],
        BTreeSet::from(["DB_PORT".into()])
    );
    let mut invalid = recipe();
    invalid["services"]["web"]["command"] = json!(["web", "${hub.ports.DB_PORT}"]);
    let error = graph(invalid).err().unwrap();
    assert_eq!(error.field, "/services/web/command/1");
}

#[test]
fn detached_roots_must_all_be_services_and_selection_is_never_implicit() {
    let graph = graph(recipe()).unwrap();
    for (targets, detach) in [
        (roots(&[]), false),
        (roots(&["missing"]), false),
        (roots(&["web", "web"]), false),
        (roots(&["web", "test"]), true),
    ] {
        assert!(graph.select(&targets, detach).is_err());
    }
    assert!(graph.select(&roots(&["web"]), true).is_ok());
}

#[test]
fn missing_port_dependency_names_the_token_and_owning_service() {
    let mut value = recipe();
    value["commands"]["lint"]["command"] = json!(["lint", "${hub.ports.DB_PORT}"]);
    let error = graph(value).err().unwrap();
    assert!(error.message.contains("${hub.ports.DB_PORT}"), "{error:?}");
    assert!(
        error
            .message
            .contains("ready dependency from lint to database"),
        "{error:?}"
    );
    assert_eq!(error.field, "/commands/lint/command/1");
}

#[test]
fn whole_graph_validation_rejects_unused_broken_edges_and_cross_kind_cycles() {
    for condition in [
        json!({"missing":"ready"}),
        json!({"setup":"ready"}),
        json!({"api":"completed"}),
        json!({"web":"ready"}),
    ] {
        let mut value = recipe();
        value["commands"]["lint"]["depends_on"] = condition;
        assert!(graph(value).is_err());
    }
    let mut cycle = recipe();
    cycle["services"]["database"]["depends_on"] = json!({"test":"completed"});
    assert!(graph(cycle).err().unwrap().message.contains("cycle"));
}

#[test]
fn service_and_command_names_share_one_namespace_and_legacy_lifecycle_is_refused() {
    let mut duplicate = recipe();
    duplicate["commands"]["web"] = json!({"command":["other"]});
    assert_eq!(graph(duplicate).err().unwrap().field, "/commands/web");
    let mut job = recipe();
    job["services"]["web"]["lifecycle"] = json!("job");
    assert!(graph(job).is_err());
    let mut implicit = recipe();
    implicit["commands"]["lint"]["requires"] = json!(["api"]);
    assert!(graph(implicit).is_err());
}

#[test]
fn serialized_selection_contains_no_launch_arguments_or_environment_values() {
    let mut value = recipe();
    value["commands"]["test"]["env"] = json!({"SECRET":"private-test-value"});
    let selected = graph(value)
        .unwrap()
        .select(&roots(&["test"]), false)
        .unwrap();
    let text = serde_json::to_string(&selected).unwrap();
    assert!(!text.contains("private-test-value"));
    assert!(!text.contains("${hub.ports."));
}

#[test]
fn version_two_configuration_merges_explicit_edges_and_rejects_legacy_fields() {
    let base = recipe().to_string();
    let local = json!({"version":2,"commands":{"lint":{"depends_on":{"api":"ready"}}}}).to_string();
    let config = crate::Configuration::parse(&base, Some(&local), &BTreeMap::new()).unwrap();
    assert_eq!(config.recipe.commands["lint"].depends_on.len(), 2);
    for (section, name, field, value) in [
        ("commands", "lint", "requires", json!([])),
        ("services", "web", "lifecycle", json!("long_running")),
        ("services", "web", "timeout_ms", json!(1000)),
    ] {
        let mut invalid = recipe();
        invalid[section][name][field] = value;
        let error = crate::Configuration::parse(&invalid.to_string(), None, &BTreeMap::new())
            .err()
            .unwrap();
        assert_eq!(error.field, format!("/{section}/{name}/{field}"));
    }
}
