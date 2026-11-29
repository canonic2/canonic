//! Optional installed-Compose model checks; no engine or container lifecycle calls.

use super::*;

const COMPOSE_INPUT: &str = r"include:
  - path: included/compose.yaml
services:
  api:
    extends: {file: base.yaml, service: api}
    shm_size: 256mb
    read_only: true
    tmpfs:
      - /tmp:mode=1777,size=64m
    volumes:
      - type: tmpfs
        target: /scratch
        tmpfs: {size: 1m, mode: 0o700}
    env_file: [app.env]
    depends_on:
      migrate: {condition: service_completed_successfully}
    secrets: [token]
    configs: [settings]
secrets:
  token: {file: token.txt}
configs:
  settings: {file: settings.txt}
";

#[test]
#[ignore = "requires installed Docker Compose; config resolution only, no engine"]
fn installed_compose_resolves_auxiliary_inputs_and_replays_resource_snapshots() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let cache = root.join("cache");
    std::fs::create_dir(&cache).unwrap();
    std::fs::create_dir(root.join("included")).unwrap();
    for (path, content) in [
        ("cache/0.yaml", COMPOSE_INPUT),
        (
            "base.yaml",
            "services:\n  api:\n    image: busybox:1.37.0\n    command: [sleep, '3600']\n",
        ),
        (
            "included/compose.yaml",
            "services:\n  migrate:\n    image: busybox:1.37.0\n    command: ['true']\n    environment:\n      INCLUDED_VALUE: ${INCLUDED_VALUE}\n",
        ),
        ("included/.env", "INCLUDED_VALUE=from-include\n"),
        ("app.env", "APP_MODE=fixture\n"),
        ("token.txt", "literal $value ${literal}\n"),
        ("settings.txt", "mode=fixture\n"),
    ] {
        std::fs::write(root.join(path), content).unwrap();
    }
    let (mut plan, mut command, mut service) = fixture(root.path());
    command.environment = crate::execution::process::plan::BASELINE
        .iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| ((*key).into(), value)))
        .collect();
    let docker = std::env::split_paths(command.environment.get("PATH").unwrap())
        .map(|path| path.join("docker"))
        .find(|path| path.is_file())
        .unwrap();
    command.executable = crate::execution::process::plan::executable_receipt(&docker).unwrap();
    plan.endpoint.clear();
    super::super::super::literals::verify(&plan, &command, &cache, &|| false).unwrap();
    let config = |file: &Path| {
        let mut process = std::process::Command::new("docker");
        super::super::super::process::environment(&mut process, &command);
        let output = process
            .args([
                "compose",
                "--project-name",
                "hub_fixture",
                "--project-directory",
            ])
            .arg(root.path())
            .args(["--env-file", "/dev/null", "-f"])
            .arg(file)
            .args(["config", "--format", "json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    plan.model = config(&cache.join("0.yaml"));
    service.ready = None;
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
    assert_container_settings(&plan.model["services"]["api"]);
    assert_eq!(
        plan.model["services"]["api"]["environment"]["APP_MODE"],
        "fixture"
    );
    assert_eq!(
        plan.model["services"]["migrate"]["environment"]["INCLUDED_VALUE"],
        "from-include"
    );
    assert!(plan.model.get("include").is_none());
    assert!(plan.model["services"]["api"].get("env_file").is_none());
    assert!(plan.model["services"]["api"].get("extends").is_none());
    super::super::super::inputs::snapshot(&mut plan, &storage::binding(&cache).unwrap(), &cache)
        .unwrap();
    let frozen = cache.join("frozen.json");
    std::fs::write(&frozen, serde_json::to_vec(&plan.model).unwrap()).unwrap();
    for path in [
        "base.yaml",
        "included/compose.yaml",
        "included/.env",
        "app.env",
        "token.txt",
        "settings.txt",
    ] {
        std::fs::remove_file(root.join(path)).unwrap();
    }
    let replayed = config(&frozen);
    assert_eq!(replayed["services"], plan.model["services"]);
    assert_eq!(
        std::fs::read_to_string(replayed["secrets"]["token"]["file"].as_str().unwrap()).unwrap(),
        "literal $value ${literal}\n"
    );
    assert_eq!(
        std::fs::read_to_string(replayed["configs"]["settings"]["file"].as_str().unwrap()).unwrap(),
        "mode=fixture\n"
    );
    plan.verify_inputs().unwrap();
}

fn assert_container_settings(api: &Value) {
    assert_eq!(resolved_bytes(&api["shm_size"]), Some(268_435_456));
    assert_eq!(api["read_only"], true);
    assert_eq!(api["tmpfs"], json!(["/tmp:mode=1777,size=64m"]));
    let scratch = &api["volumes"][0];
    assert_eq!(scratch["type"], "tmpfs");
    assert_eq!(scratch["target"], "/scratch");
    assert_eq!(resolved_bytes(&scratch["tmpfs"]["size"]), Some(1_048_576));
    assert_eq!(scratch["tmpfs"]["mode"], 0o700);
}
