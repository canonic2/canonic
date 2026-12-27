//! Opt-in recreation of one member in a group whose bind source a command creates.

use super::*;

const MONITORED: &str = r#"services:
  database:
    image: busybox:1.37.0
    command: [sh, -c, 'echo ready > /state/index.html; exec httpd -f -p 8080 -h /state']
    ports: ["127.0.0.1:${DB_PORT}:8080"]
    volumes: ["state:/state"]
    healthcheck:
      test: [CMD, wget, -q, -O, /dev/null, http://127.0.0.1:8080/]
      interval: 1s
      timeout: 1s
      retries: 10
  migrate:
    image: busybox:1.37.0
    command: [sh, -c, 'echo migrated >> /state/migrations']
    volumes: ["state:/state"]
    depends_on: {database: {condition: service_healthy}}
  app:
    image: busybox:1.37.0
    command: [sleep, "3600"]
    init: true
    healthcheck: {test: [CMD, "true"], interval: 1s}
    depends_on: {migrate: {condition: service_completed_successfully}}
  exporter:
    image: busybox:1.37.0
    hostname: exporter.internal
    command: [sleep, "3600"]
    init: true
    environment: {DATABASE_URL: first}
    healthcheck: {test: [CMD, "true"], interval: 1s}
    volumes:
      - {type: bind, source: ./prepared, target: /rules, read_only: true, bind: {create_host_path: false}}
    depends_on: {database: {condition: service_healthy}}
volumes:
  state: {}
"#;

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_member_recreation_applies_settings_without_touching_the_group() {
    let mut configuration = recipe();
    let services = configuration["services"].as_object_mut().unwrap();
    services.remove("client");
    services["infrastructure"]["depends_on"] = json!({"prepare":"completed"});
    configuration["commands"] = json!({
        "deps":{"command":["/bin/mkdir","-p","prepared"]},
        "prepare":{"command":["/usr/bin/touch","prepared/rules"],"depends_on":{"deps":"completed"}},
    });
    let runtime = ComposeRuntime::with_inputs(configuration, MONITORED);
    let started = runtime.settled();
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    let containers = || {
        let status = runtime.receipt_status();
        let compose = &status["runtime"]["services"]["infrastructure"]["report"]["compose"];
        compose["containers"]
            .as_object()
            .unwrap()
            .values()
            .map(|container| {
                let service = &container["labels"]["com.docker.compose.service"];
                let id = container["id"].as_str().unwrap().to_owned();
                (service.as_str().unwrap().to_owned(), id)
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = containers();
    assert_eq!(before.len(), 4, "{before:?}");

    let source = runtime.manager.checkout.join("compose.yaml");
    let changed = MONITORED.replace("DATABASE_URL: first", "DATABASE_URL: second");
    fs::write(&source, &changed).unwrap();
    let execution = started["execution"]["id"].as_str().unwrap();
    let member = |verb: &str, arguments: &[&str]| {
        let mut call = vec!["process", verb, "-w", "acme", "--execution", execution];
        call.extend(["--target", "infrastructure", "--service", "exporter"]);
        call.extend(arguments);
        runtime.call(&call)
    };
    member("recreate", &["--wait-ready", "--timeout-ms", "60000"]);

    let mut after = containers();
    assert_ne!(after["exporter"], before["exporter"]);
    after.insert("exporter".into(), before["exporter"].clone());
    assert_eq!(after, before);
    let check =
        "test \"$DATABASE_URL $(hostname)\" = 'second exporter.internal' && test -f /rules/rules";
    member("exec", &["--", "/bin/sh", "-c", check]);
    assert!(runtime.body("migrations").ends_with("\r\nmigrated\n"));

    // The group now matches the project, so running it again reuses it.
    let again = runtime.settled();
    assert_eq!(again["operation"]["phase"], "succeeded", "{again}");
    assert_eq!(
        node_id(&again, "infrastructure"),
        node_id(&started, "infrastructure")
    );

    // A dependency change needs the whole group, so nothing stops.
    let dependency = "service_healthy}}\nvolumes:";
    assert!(changed.contains(dependency));
    fs::write(
        &source,
        changed.replace(dependency, "service_started}}\nvolumes:"),
    )
    .unwrap();
    let current = containers();
    let refused = command(&runtime.manager.root)
        .args([
            "process",
            "recreate",
            "-w",
            "acme",
            "--execution",
            execution,
        ])
        .args(["--target", "infrastructure", "--service", "exporter"])
        .output()
        .unwrap();
    let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(
        refused["error"]["code"], "compose_recreate_scope",
        "{refused}"
    );
    assert_eq!(containers(), current);

    assert_eq!(runtime.stop()["state"], "stopped");
}
