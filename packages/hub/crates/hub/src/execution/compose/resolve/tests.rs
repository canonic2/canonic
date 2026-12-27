//! Strict effect validation, path containment and frozen interpolation contracts.
#![cfg(test)]

use super::*;
use assert_fs::TempDir;

mod offline;

fn fixture(root: &Path) -> (Plan, Command, Service) {
    let plan = Plan {
        adaptations: BTreeSet::new(),
        member_health: BTreeSet::new(),
        source: None,
        snapshots: None,
        snapshot_digests: BTreeMap::new(),
        engine: "fixture-engine".into(),
        require_health: true,
        selected_health: BTreeSet::new(),
        startup_timeout_ms: None,
        endpoint: "unix:///fixture.sock".into(),
        context: "fixture".into(),
        directory: root.into(),
        project: "hub_fixture".into(),
        owner: "fixture-owner".into(),
        generation: "fixture-generation".into(),
        inputs: Vec::new(),
        deferred: BTreeSet::new(),
        replacing: BTreeSet::new(),
        volumes: BTreeMap::new(),
        model: json!({"name":"hub_fixture","services":{"db":{"image":"busybox:1.37.0","healthcheck":{"test":["CMD","true"]}}},"networks":{"default":{"name":"hub_fixture_default","ipam":{}}},"volumes":{}}),
    };
    let command = Command {
        executable: crate::execution::process::plan::executable_receipt(Path::new("/bin/sh"))
            .unwrap(),
        arguments: Vec::new(),
        cwd: crate::workspaces::storage::binding(root).unwrap(),
        environment: BTreeMap::new(),
        program: None,
        sandbox: None,
    };
    let service = serde_json::from_value(
        json!({"kind":"compose","files":["compose.yaml"],"ready":{"compose":"healthy"}}),
    )
    .unwrap();
    (plan, command, service)
}

#[test]
fn unsafe_container_effects_refuse_with_field_context() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (base, command, service) = fixture(root.path());
    for (field, value) in [
        ("privileged", json!(true)),
        ("network_mode", json!("host")),
        ("pid", json!("host")),
        ("ipc", json!("host")),
        ("devices", json!(["/dev/null"])),
        ("cap_add", json!(["SYS_ADMIN"])),
        ("cap_drop", json!([null])),
        ("read_only", json!("true")),
        ("security_opt", json!(["seccomp=unconfined"])),
        (
            "security_opt",
            json!(["no-new-privileges", "no-new-privileges=false"]),
        ),
        ("post_start", json!([])),
        ("volumes_from", json!(["foreign"])),
        ("env_file", json!([".env"])),
        ("scale", json!(2)),
        ("provider", json!({"type":"cloud"})),
    ] {
        let mut plan = base.clone();
        plan.model["services"]["db"][field] = value;
        let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
        assert_eq!(error.code, "compose_unsupported");
        assert!(error.message.contains(field));
    }
    for effect in [
        json!({"pull_policy":"daily"}),
        json!({"networks":{"default":{"ipv4_address":"10.1.1.2"}}}),
    ] {
        let mut plan = base.clone();
        plan.model["services"]["db"]
            .as_object_mut()
            .unwrap()
            .extend(effect.as_object().unwrap().clone());
        assert!(validate(&mut plan, &command, &service, &BTreeMap::new()).is_err());
    }
}

#[test]
fn container_hardening_survives_compose_validation() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (base, command, mut service) = fixture(root.path());
    let drops = json!(["ALL"]);
    for option in [
        "no-new-privileges",
        "no-new-privileges=true",
        "no-new-privileges:true",
    ] {
        let mut plan = base.clone();
        let spec = &mut plan.model["services"]["db"];
        spec["cap_drop"] = drops.clone();
        spec["security_opt"] = json!([option]);
        validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
        assert_eq!(plan.model["services"]["db"]["cap_drop"], drops);
        assert_eq!(
            plan.model["services"]["db"]["security_opt"],
            json!([option])
        );
    }
    let mut plan = base;
    service.compose_allow.push(ComposeEffect::Privileged);
    plan.model["services"]["db"]["privileged"] = json!(true);
    plan.model["services"]["db"]["cap_drop"] = drops;
    let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
    assert_eq!(error.code, "compose_unsupported");
    assert!(
        error
            .message
            .contains("privileged containers ignore capability drops")
    );
}

#[test]
fn literal_hostnames_are_frozen_and_other_forms_say_what_is_accepted() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (base, command, service) = fixture(root.path());
    let longest = "a".repeat(63);
    for name in ["db", "DB-1.acme.example", longest.as_str()] {
        let mut plan = base.clone();
        plan.model["services"]["db"]["hostname"] = json!(name);
        validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
        assert_eq!(plan.model["services"]["db"]["hostname"], name);
    }
    for value in [
        json!(""),
        json!("db."),
        json!("-db"),
        json!("db-"),
        json!("db_1"),
        json!("$${NAME}"),
        json!("{{.Node.Hostname}}"),
        json!("a".repeat(64)),
        json!(["db"]),
        Value::Null,
    ] {
        let mut plan = base.clone();
        plan.model["services"]["db"]["hostname"] = value.clone();
        let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
        assert_eq!(error.code, "compose_unsupported", "{value}");
        assert!(error.message.contains("services/db/hostname"));
        assert!(error.message.contains("literal hostname"));
    }
}

#[test]
fn shared_memory_accepts_resolved_bytes_and_refuses_conflicting_settings() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (base, command, service) = fixture(root.path());
    for size in [json!("268435456"), json!(268_435_456), json!(0)] {
        let mut plan = base.clone();
        plan.model["services"]["db"]["shm_size"] = size.clone();
        validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
        assert_eq!(plan.model["services"]["db"]["shm_size"], size);
    }
    for size in [
        json!(-1),
        json!("-1"),
        json!(1.5),
        json!(u64::MAX),
        json!(null),
    ] {
        let mut plan = base.clone();
        plan.model["services"]["db"]["shm_size"] = size;
        let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
        assert_eq!(error.code, "compose_unsupported");
        assert!(error.message.contains("services/db/shm_size"));
    }
    let mut plan = base;
    let mut service = service;
    service.compose_allow.push(ComposeEffect::HostIpc);
    plan.model["services"]["db"]["ipc"] = json!("host");
    plan.model["services"]["db"]["shm_size"] = json!("268435456");
    let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
    assert!(
        error
            .message
            .contains("host IPC uses the host's shared memory size")
    );
    plan.model["services"]["db"]["ipc"] = json!("private");
    plan.model["services"]["db"]["volumes"] = json!([{"type": "volume", "target": "/dev/shm"}]);
    let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
    assert!(
        error
            .message
            .contains("a configured volume covers /dev/shm")
    );
    plan.model["services"]["db"]
        .as_object_mut()
        .unwrap()
        .remove("volumes");
    plan.model["services"]["db"]["tmpfs"] = json!(["/dev:mode=755"]);
    let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
    assert!(error.message.contains("a configured tmpfs covers /dev/shm"));
}

#[test]
fn tmpfs_mounts_are_frozen_without_creating_named_volumes() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut plan, command, service) = fixture(root.path());
    let short = json!(["/tmp", "/run:mode=755,uid=1000,gid=1000"]);
    let long = json!([{"type":"tmpfs","target":"/scratch","read_only":true,"tmpfs":{"size":"1048576","mode":448}}]);
    let spec = &mut plan.model["services"]["db"];
    spec["read_only"] = json!(true);
    spec["tmpfs"] = short.clone();
    spec["volumes"] = long.clone();
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
    let spec = &plan.model["services"]["db"];
    assert_eq!(spec["read_only"], true);
    assert_eq!(spec["tmpfs"], short);
    assert_eq!(spec["volumes"], long);
    assert_eq!(plan.model["volumes"], json!({}));
    assert!(plan.adaptations.is_empty());
}

#[test]
fn tmpfs_rejects_invalid_destinations_options_and_duplicate_mounts() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (base, command, service) = fixture(root.path());
    for (effect, field) in [
        (json!({"tmpfs":["relative"]}), "tmpfs"),
        (json!({"tmpfs":["/"]}), "tmpfs"),
        (json!({"tmpfs":["/scratch/../tmp"]}), "tmpfs"),
        (json!({"tmpfs":["/tmp:rbind"]}), "tmpfs"),
        (json!({"tmpfs":["/tmp:mode="]}), "tmpfs"),
        (json!({"tmpfs":["/tmp", "/tmp:mode=755"]}), "tmpfs"),
        (
            json!({"tmpfs":["/tmp"],"volumes":[{"type":"tmpfs","target":"/tmp"}]}),
            "volumes/tmpfs",
        ),
        (
            json!({"tmpfs":["/tmp"],"volumes":[{"type":"volume","target":"/tmp"}]}),
            "tmpfs",
        ),
        (
            json!({"volumes":[{"type":"tmpfs","target":"/tmp","tmpfs":{"size":-1}}]}),
            "volumes/tmpfs/size",
        ),
        (
            json!({"volumes":[{"type":"tmpfs","target":"/tmp","tmpfs":{"mode":"abc"}}]}),
            "volumes/tmpfs/mode",
        ),
    ] {
        let mut plan = base.clone();
        plan.model["services"]["db"]
            .as_object_mut()
            .unwrap()
            .extend(effect.as_object().unwrap().clone());
        let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
        assert_eq!(error.code, "compose_unsupported");
        assert!(
            error.message.contains(&format!("services/db/{field}")),
            "{}",
            error.message
        );
    }
}

#[test]
fn lenient_and_relaxed_report_each_overridable_effect_and_keep_hard_refusals() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut plan, command, mut service) = fixture(root.path());
    plan.model["services"]["db"]["cap_add"] = json!(["NET_ADMIN"]);
    plan.model["services"]["db"]["pid"] = json!("host");
    let error = validate(&mut plan.clone(), &command, &service, &BTreeMap::new()).unwrap_err();
    assert!(
        error
            .message
            .ends_with("To allow this: compose_allow: [cap_add]")
    );
    let mut warnings = BTreeSet::new();
    validate_model(
        &mut plan.clone(),
        &command,
        &service,
        &[],
        &BTreeMap::new(),
        Some(&mut warnings),
    )
    .unwrap();
    assert_eq!(warnings.len(), 2);
    assert!(
        warnings
            .iter()
            .any(|warning| warning.ends_with("compose_allow: [host_pid]"))
    );
    service.isolation = Some(Isolation::Relaxed);
    validate(&mut plan.clone(), &command, &service, &BTreeMap::new()).unwrap();
    plan.model["services"]["db"]["volumes_from"] = json!(["foreign"]);
    let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
    assert!(error.message.contains("No override"));
}

#[test]
fn automatic_publications_keep_explicit_mappings_and_reserve_replica_ranges() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut plan, command, _) = fixture(root.path());
    let mut service: Service = serde_json::from_value(json!({
        "kind":"compose","files":["compose.yaml"],"compose_allow":["replicas"],
        "ports":{"auto":true,"DATABASE_PORT":{"container_port":{"service":"db","port":5432}}}
    }))
    .unwrap();
    plan.model["services"]["db"]["scale"] = json!(2);
    plan.model["services"]["db"]["ports"] = json!([
        {"target":5432,"published":"5432","protocol":"tcp"},
        {"target":8080,"published":"8080","protocol":"tcp"},
    ]);
    let lease = |name: &str, port| PortLease {
        name: name.into(),
        service: "stack".into(),
        address: "127.0.0.1".into(),
        port,
        fixed: false,
        token: name.into(),
        root_id: "root".into(),
        workspace_id: "workspace".into(),
        generation_id: "generation".into(),
        directory: storage::binding(root.path()).unwrap(),
    };
    let mut ports = BTreeMap::from([("DATABASE_PORT".into(), lease("DATABASE_PORT", 40000))]);
    let automatic = automatic_publications(&plan.model, &service, &ports).unwrap();
    assert_eq!(automatic.keys().collect::<Vec<_>>(), ["DB_8080_PORT"]);
    service.ports.named_mut().extend(automatic);
    ports.insert("DB_8080_PORT".into(), lease("DB_8080_PORT", 40100));
    let extra = replica_publications(&plan.model, &service, &ports).unwrap();
    assert_eq!(extra["DATABASE_PORT_2"].fixed, Some(40001));
    assert_eq!(extra["DB_8080_PORT_2"].fixed, Some(40101));
    ports.extend(extra.into_iter().map(|(name, declaration)| {
        let lease = lease(&name, declaration.fixed.unwrap());
        (name, lease)
    }));
    validate(&mut plan, &command, &service, &ports).unwrap();
    assert_eq!(
        plan.model["services"]["db"]["ports"][0]["published"],
        "40000-40001"
    );
    assert_eq!(
        plan.model["services"]["db"]["ports"][1]["published"],
        "40100-40101"
    );
    assert_eq!(
        plan.model["services"]["db"]["ports"][1]["host_ip"],
        "127.0.0.1"
    );
}

#[test]
fn resource_names_external_driver_options_and_ipam_cannot_bypass_namespaces() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (base, command, service) = fixture(root.path());
    for kind in ["networks", "volumes"] {
        for effect in [
            json!({"name":"fixed"}),
            json!({"external":true}),
            json!({"driver":"plugin"}),
            json!({"driver_opts":{"device":"/host/data","type":"none","o":"bind"}}),
            json!({"labels":{"io.canonic.hub.owner":"foreign"}}),
        ] {
            let mut plan = base.clone();
            plan.model[kind]["default"] = json!({"name":"hub_fixture_default"});
            plan.model[kind]["default"]
                .as_object_mut()
                .unwrap()
                .extend(effect.as_object().unwrap().clone());
            assert!(
                validate(&mut plan, &command, &service, &BTreeMap::new()).is_err(),
                "{kind}: {effect}"
            );
        }
    }
    for effect in [
        json!({"ipam":{"driver":"plugin"}}),
        json!({"ipam":{"config":[{"subnet":"10.0.0.0/24"}]}}),
        json!({"enable_ipv6":true}),
        json!({"attachable":true}),
        json!({"enable_ipv4":false}),
    ] {
        let mut plan = base.clone();
        plan.model["networks"]["default"]
            .as_object_mut()
            .unwrap()
            .extend(effect.as_object().unwrap().clone());
        assert!(validate(&mut plan, &command, &service, &BTreeMap::new()).is_err());
    }
}

#[test]
fn raw_inputs_refuse_hidden_external_inputs_before_compose_resolution() {
    for raw in [
        json!({"models":{}}),
        json!({"volumes":{"db":{"name":"fixed"}}}),
        json!({"networks":{"db":{"name":"fixed"}}}),
    ] {
        assert_eq!(raw_inputs(&raw).unwrap_err().code, "compose_unsupported");
    }
    assert!(raw_inputs(&json!({"services":{"db":{"image":"busybox"}}})).is_ok());
    assert!(
        raw_inputs(&json!({
            "include":["../shared/compose.yaml"],
            "secrets":{"token":{"file":"../token"}},
            "configs":{"settings":{"file":"settings.json"}},
            "services":{"db":{"env_file":["../.env"],"extends":{"file":"base.yaml","service":"db"}}}
        }))
        .is_ok()
    );
}

#[test]
fn health_checks_are_opt_in_and_one_shot_dependencies_need_no_health_check() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut base, command, service) = fixture(root.path());
    base.model["services"]["db"]
        .as_object_mut()
        .unwrap()
        .remove("healthcheck");
    let mut plan = base.clone();
    plan.require_health = false;
    plan.model["services"]["db"]["healthcheck"] = json!({"disable":true});
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
    plan = base.clone();
    // Image-provided checks are inspected during provisioning.
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
    plan = base;
    plan.model["services"]["db"]["healthcheck"] = json!({"test":["CMD","true"]});
    plan.model["services"]["db"]["depends_on"] = json!({"migrate":{"condition":"service_completed_successfully","required":true,"restart":false}});
    plan.model["services"]["migrate"] = json!({"image":"busybox:1.37.0","command":["true"]});
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
    assert_eq!(
        completed_services(&plan.model),
        BTreeSet::from(["migrate".into()])
    );
}

#[test]
fn resource_snapshots_preserve_absent_optional_compose_sections() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut plan, command, service) = fixture(root.path());
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
    let model = plan.model.clone();
    let cache = storage::binding(root.path()).unwrap();
    super::super::inputs::snapshot(&mut plan, &cache, root.path()).unwrap();
    assert_eq!(plan.model, model);
    assert!(plan.model.get("configs").is_none());
    assert!(plan.model.get("secrets").is_none());
}

#[test]
fn file_resources_are_snapshotted_without_claiming_their_sources() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let outside = TempDir::new_in("/private/tmp").unwrap();
    let source = outside.join("token");
    std::fs::write(&source, "private-token\n").unwrap();
    let (mut plan, command, service) = fixture(root.path());
    plan.model["secrets"] = json!({"token":{"file":source}});
    plan.model["configs"] = json!({"settings":{"content":"mode=dev"}});
    plan.model["services"]["db"]["secrets"] =
        json!([{"source":"token","target":"token","mode":256}]);
    plan.model["services"]["db"]["configs"] =
        json!([{"source":"settings","target":"/etc/settings"}]);
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
    let cache = storage::binding(root.path()).unwrap();
    super::super::inputs::snapshot(&mut plan, &cache, root.path()).unwrap();
    let frozen = PathBuf::from(plan.model["secrets"]["token"]["file"].as_str().unwrap());
    assert!(frozen.starts_with(root.path()));
    assert_eq!(std::fs::read_to_string(&frozen).unwrap(), "private-token\n");
    std::fs::write(&source, "changed").unwrap();
    assert_eq!(std::fs::read_to_string(&frozen).unwrap(), "private-token\n");
    assert_eq!(plan.model["configs"]["settings"]["content"], "mode=dev");
    plan.verify_inputs().unwrap();
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "changed");

    plan.model["secrets"]["token"] = json!({"external":true});
    assert_eq!(
        super::super::inputs::snapshot(&mut plan, &cache, root.path())
            .unwrap_err()
            .code,
        "compose_unsupported"
    );
    plan.model["services"]["db"]["secrets"] = json!([{"source":"missing"}]);
    assert_eq!(
        validate(&mut plan, &command, &service, &BTreeMap::new())
            .unwrap_err()
            .code,
        "compose_input"
    );
}

#[test]
fn service_healthy_dependencies_require_checks_without_group_health_readiness() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut base, command, service) = fixture(root.path());
    base.require_health = false;
    base.model["services"]["api"] =
        json!({"image":"busybox:1.37.0","depends_on":{"db":{"condition":"service_healthy"}}});
    assert_eq!(
        healthy_services(&base, &base.model, &BTreeSet::new()),
        BTreeSet::from(["db".into()])
    );
    for disabled in [json!({"disable":true}), json!({"test":["NONE"]})] {
        let mut plan = base.clone();
        plan.model["services"]["db"]["healthcheck"] = disabled;
        let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
        assert_eq!(error.code, "compose_healthcheck");
        assert!(error.message.contains("services/db/healthcheck"));
    }
    base.model["services"]["db"]
        .as_object_mut()
        .unwrap()
        .remove("healthcheck");
    // Absence is not proof of incompatibility: the image may provide the check.
    validate(&mut base, &command, &service, &BTreeMap::new()).unwrap();
}

#[test]
fn selected_readiness_only_requires_health_on_active_long_running_members() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut plan, command, service) = fixture(root.path());
    plan.require_health = false;
    plan.model["services"]["db"]["healthcheck"] = json!({"disable":true});
    plan.model["services"]["api"] = json!({
        "image":"busybox:1.37.0",
        "depends_on":{"migrate":{"condition":"service_completed_successfully"}}
    });
    plan.model["services"]["migrate"] = json!({"image":"busybox:1.37.0"});
    plan.model["services"]["inactive"] = json!({"image":"busybox:1.37.0","profiles":["extra"]});
    for (member, error) in [
        ("db", "compose_healthcheck"),
        ("migrate", "compose_health"),
        ("inactive", "compose_health"),
        ("missing", "compose_health"),
    ] {
        let mut invalid = plan.clone();
        invalid.selected_health.insert(member.into());
        let refusal = validate(&mut invalid, &command, &service, &BTreeMap::new()).unwrap_err();
        assert_eq!(refusal.code, error);
        assert!(refusal.message.contains(member));
    }
    plan.selected_health.insert("api".into());
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
}

#[test]
fn private_resource_snapshots_refuse_bind_access_and_retire_after_cleanup() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let source = root.join("token");
    std::fs::write(&source, "secret").unwrap();
    let cache = root.join("cache");
    storage::directory(&cache).unwrap();
    let owner = storage::binding(root.path()).unwrap();
    let (base, mut command, service) = fixture(root.path());
    command
        .environment
        .insert("HUB_CACHE_DIR".into(), cache.to_string_lossy().into());
    let mut fingerprints = Vec::new();
    for name in ["private-first", "private-second"] {
        let directory = root.join(name);
        storage::directory(&directory).unwrap();
        let mut plan = base.clone();
        plan.model["secrets"] = json!({"token":{"file":source}});
        plan.model["services"]["db"]["secrets"] = json!(["token"]);
        super::super::inputs::snapshot(&mut plan, &owner, &directory).unwrap();
        plan.snapshots = Some(storage::binding(&directory).unwrap());
        let mut fingerprint = serde_json::to_value(&plan).unwrap();
        plan.fingerprint(&mut fingerprint);
        fingerprints.push(fingerprint);
        for mount in [root.path(), directory.as_path()] {
            let mut mounted = plan.clone();
            mounted.model["services"]["db"]["volumes"] =
                json!([{"type":"bind","source":mount,"target":"/private"}]);
            assert!(validate(&mut mounted, &command, &service, &BTreeMap::new()).is_err());
            let mut other = command.clone();
            other.environment.insert(
                "HUB_CACHE_DIR".into(),
                root.join("workspaces/other/cache").to_string_lossy().into(),
            );
            assert!(validate(&mut mounted, &other, &service, &BTreeMap::new()).is_err());
        }
        super::super::inputs::cleanup(&plan).unwrap();
        super::super::inputs::cleanup(&plan).unwrap();
        assert!(!directory.exists());
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "secret");
    }
    assert_eq!(
        fingerprints[0], fingerprints[1],
        "private storage identity must not defeat service reuse"
    );
}

#[test]
fn health_profiles_and_literal_dollars_have_explicit_semantics() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (base, command, service) = fixture(root.path());
    for health in [json!({"disable":true}), json!({"test":["NONE"]})] {
        let mut plan = base.clone();
        plan.model["services"]["db"]["healthcheck"] = health;
        assert_eq!(
            validate(&mut plan, &command, &service, &BTreeMap::new())
                .unwrap_err()
                .code,
            "compose_healthcheck"
        );
    }
    let mut plan = base;
    plan.model["services"]["inactive"] = json!({"profiles":["optional"],"privileged":true});
    plan.model["services"]["db"]["environment"] =
        json!({"LITERAL":"$value ${literal}","UNCHANGED":"ready"});
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
    assert!(plan.model["services"].get("inactive").is_none());
    assert_eq!(plan.model["services"]["db"]["labels"][OWNER], plan.owner);
    assert_eq!(
        plan.model["services"]["db"]["environment"]["LITERAL"],
        "$value ${literal}"
    );
    assert_eq!(
        plan.model["services"]["db"]["environment"]["UNCHANGED"],
        "ready"
    );
}

#[test]
fn native_input_pins_refuse_symlink_escape_and_replaced_entries() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new_in("/private/tmp").unwrap();
    let outside = TempDir::new_in("/private/tmp").unwrap();
    let (mut plan, command, service) = fixture(root.path());
    let file = root.join("input");
    std::fs::write(&file, "original").unwrap();
    pin(&mut plan, &file, root.path()).unwrap();
    plan.verify_inputs().unwrap();
    let previous = root.join("previous");
    std::fs::rename(&file, &previous).unwrap();
    std::fs::write(&file, "replacement").unwrap();
    assert_eq!(
        plan.verify_inputs().unwrap_err().code,
        "compose_input_changed"
    );
    symlink(outside.path(), root.join("escape")).unwrap();
    assert_eq!(
        pin(&mut plan, &root.join("escape"), root.path())
            .unwrap_err()
            .code,
        "compose_path"
    );
    plan.inputs.clear();
    plan.model["services"]["db"]["volumes"] =
        json!([{"type":"bind","source":outside.path(),"target":"/data","read_only":true}]);
    assert!(validate(&mut plan, &command, &service, &BTreeMap::new()).is_err());
}

#[test]
fn missing_bind_reports_the_source_and_service() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut plan, command, service) = fixture(root.path());
    let source = root.path().join("prepared/dependencies");
    plan.model["services"]["db"]["volumes"] = json!([{
        "type":"bind", "source":source, "target":"/fixture", "bind":{"create_host_path":false}
    }]);
    let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
    assert_eq!(error.code, "compose_input_missing");
    assert_eq!(error.context["path"], json!(source));
    assert_eq!(error.context["field"], "services/db/volumes/bind/source");
    assert!(error.message.contains("Prepare this path in the workspace"));
}

#[test]
fn a_missing_bind_waits_for_the_commands_that_complete_before_the_group() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new_in("/private/tmp").unwrap();
    let outside = TempDir::new_in("/private/tmp").unwrap();
    let (base, command, mut service) = fixture(root.path());
    let commands = ["prepare".to_owned(), "deps".to_owned()];
    let bind = |source: &Path| {
        let mut plan = base.clone();
        let mount = json!({"type":"bind","source":source,"target":"/app/deps","read_only":true});
        plan.model["services"]["db"]["volumes"] = json!([mount]);
        plan.model["services"]["web"] = json!({"image":"busybox:1.37.0","volumes":[mount]});
        plan
    };
    let source = root.join("prepared/deps");
    let mut plan = bind(&source);
    let mut warnings = BTreeSet::new();
    validate_model(
        &mut plan,
        &command,
        &service,
        &commands,
        &BTreeMap::new(),
        Some(&mut warnings),
    )
    .unwrap();
    assert_eq!(plan.inputs.len(), 0);
    assert_eq!(plan.deferred.len(), 1, "both members share one source");
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains(source.to_str().unwrap())
                && warning.contains("prepare, deps"))
    );
    // Planning can finish without the source; startup cannot.
    plan.verify_inputs().unwrap();
    let error = plan.verify_startup_inputs().unwrap_err();
    assert_eq!(error.code, "compose_input_missing");
    assert!(error.message.contains("prepare, deps"), "{error}");
    std::fs::create_dir(root.join("prepared")).unwrap();
    symlink(outside.path(), &source).unwrap();
    assert_eq!(
        plan.verify_startup_inputs().unwrap_err().code,
        "compose_path"
    );
    std::fs::remove_file(&source).unwrap();
    std::fs::create_dir(&source).unwrap();
    plan.verify_startup_inputs().unwrap();

    // No command can make these acceptable, so planning still refuses them.
    symlink(outside.path(), root.join("link")).unwrap();
    service.allow_external_binds = vec![outside.path().to_string_lossy().into()];
    for (source, code) in [
        (root.join("link/deps"), "compose_path"),
        (outside.join("deps"), "compose_input_missing"),
    ] {
        let error = validate_model(
            &mut bind(&source),
            &command,
            &service,
            &commands,
            &BTreeMap::new(),
            None,
        )
        .unwrap_err();
        assert_eq!(error.code, code, "{error}");
        assert_eq!(error.context["path"], json!(source));
    }
}

#[test]
fn a_refused_bind_names_its_source_target_and_reason() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new_in("/private/tmp").unwrap();
    let outside = TempDir::new_in("/private/tmp").unwrap();
    let unlisted = TempDir::new_in("/private/tmp").unwrap();
    let missing = root.join("missing");
    let (base, mut command, mut service) = fixture(root.path());
    let state = root.join("state");
    command.environment.insert(
        "HUB_CACHE_DIR".into(),
        state.join("workspaces/id/cache").to_string_lossy().into(),
    );
    service.allow_external_binds = vec![outside.path().to_string_lossy().into()];
    let link = root.join("link");
    symlink(outside.path(), &link).unwrap();
    let unsupported = "compose_unsupported";
    for (source, read_only, code, reason) in [
        (root.path(), false, unsupported, "Hub's private state"),
        (state.as_path(), false, unsupported, "Hub's private state"),
        (outside.path(), false, unsupported, "must be read-only"),
        (unlisted.path(), false, unsupported, "mount it read-only"),
        (unlisted.path(), true, unsupported, "outside the checkout"),
        (missing.as_path(), false, "compose_input_missing", "missing"),
        (link.as_path(), false, "compose_path", "redirects"),
    ] {
        let mut plan = base.clone();
        plan.model["services"]["db"]["volumes"] = json!([
            {"type":"tmpfs","target":"/scratch"},
            {"type":"bind","source":source,"target":"/app/data","read_only":read_only}
        ]);
        let error = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
        assert_eq!(error.code, code, "{error}");
        for part in [source.to_str().unwrap(), "/app/data", reason] {
            assert!(error.message.contains(part), "{error}");
        }
        assert_eq!(error.context["field"], "services/db/volumes/bind/source");
        assert_eq!(error.context["path"], json!(source));
        assert_eq!(error.context["mount_target"], "/app/data");
    }
}

#[test]
fn local_builds_and_owned_bind_inputs_are_pinned() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut plan, command, service) = fixture(root.path());
    plan.project = "acme__-_fixture".into();
    plan.model["name"] = json!(plan.project);
    plan.model["networks"]["default"]["name"] = json!(format!("{}_default", plan.project));
    std::fs::write(root.join("Dockerfile"), "FROM busybox:1.37.0\n").unwrap();
    std::fs::write(root.join(".dockerignore"), "ignored\n").unwrap();
    plan.model["services"]["db"]["build"] =
        json!({"context":root.path(),"dockerfile":"Dockerfile"});
    assert_eq!(
        validate(&mut plan, &command, &service, &BTreeMap::new())
            .unwrap_err()
            .code,
        "compose_unsupported"
    );
    plan.model["services"]["db"]["image"] = json!(format!("{}-db", plan.project));
    plan.model["services"]["db"]["volumes"] = json!([{"type":"bind","source":root.join("Dockerfile"),"target":"/fixture","read_only":true,"bind":{"create_host_path":false}}]);
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
    assert_eq!(
        plan.model["services"]["db"]["image"],
        "hub_fixture-owner-db"
    );
    assert_eq!(plan.inputs.len(), 4);
    plan.verify_inputs().unwrap();
}

#[test]
fn admission_freezes_declared_files_and_enforces_source_bounds_without_docker() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (_, mut command, mut service) = fixture(root.path());
    service.docker_context = Some("fixture".into());
    command
        .environment
        .insert("HUB_CACHE_DIR".into(), root.path().to_string_lossy().into());
    let path = root.join("compose.yaml");
    let original = "services:\n  db:\n    image: busybox:1.37.0\n";
    std::fs::write(&path, original).unwrap();
    let identity = ("root", "workspace", "generation", "group");
    let plan = freeze(&command, &service, identity, None).unwrap();
    assert!(plan.require_health);
    service.ready = None;
    let unchecked = freeze(
        &command,
        &service,
        ("root", "workspace", "unchecked", "group"),
        None,
    )
    .unwrap();
    assert!(!unchecked.require_health);
    assert_eq!(unchecked.project, plan.project);
    std::fs::write(&path, "invalid: [").unwrap();
    assert_eq!(plan.source.as_ref().unwrap().files, [original]);
    plan.verify_inputs().unwrap();
    std::fs::write(&path, vec![b'x'; 1024 * 1024 + 1]).unwrap();
    assert_eq!(
        freeze(&command, &service, identity, None).unwrap_err().code,
        "compose_input_limit"
    );
    std::fs::write(&path, "invalid: [").unwrap();
    assert_eq!(
        freeze(&command, &service, identity, None).unwrap_err().code,
        "compose_input"
    );
    std::fs::write(&path, original).unwrap();
    let mut large = b"services: {}\n#".to_vec();
    large.resize(1024 * 1024, b'x');
    std::fs::write(&path, large).unwrap();
    service.files = Some(vec!["compose.yaml".into(); 5]);
    assert_eq!(
        freeze(&command, &service, identity, None).unwrap_err().code,
        "compose_input_limit"
    );
    service.files = Some(vec!["compose.yaml".into()]);
    std::fs::write(&path, original).unwrap();
    command.environment.clear();
    assert_eq!(
        freeze(&command, &service, identity, None).unwrap_err().code,
        "compose_storage"
    );
    service.docker_context = None;
    assert_eq!(
        freeze(&command, &service, identity, None).unwrap_err().code,
        "compose_context"
    );
}

#[test]
fn compose_project_prefix_preserves_owner_and_target_isolation() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (_, mut command, mut service) = fixture(root.path());
    service.docker_context = Some("fixture".into());
    command
        .environment
        .insert("HUB_CACHE_DIR".into(), root.path().to_string_lossy().into());
    std::fs::write(root.join("compose.yaml"), "services: {}\n").unwrap();
    let identity = ("root", "workspace", "generation", "group");
    let settings = Compose {
        project_prefix: "acme".into(),
    };
    let default = freeze(&command, &service, identity, None).unwrap();
    let branded = freeze(&command, &service, identity, Some(&settings)).unwrap();
    assert_eq!(default.project, format!("hub_{}", &default.owner[..32]));
    assert_eq!(branded.project, format!("acme_{}", &default.owner[..32]));
    assert_eq!(branded.owner, default.owner);
    assert_eq!(branded.generation, default.generation);
    for other in [
        ("other-root", "workspace", "generation", "group"),
        ("root", "other-workspace", "generation", "group"),
        ("root", "workspace", "generation", "other-group"),
    ] {
        let other = freeze(&command, &service, other, Some(&settings)).unwrap();
        assert_ne!(branded.project, other.project);
    }
}

#[test]
fn admission_preserves_ordered_compose_resets_for_the_resolver() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (_, mut command, mut service) = fixture(root.path());
    service.docker_context = Some("fixture".into());
    service.files = Some(vec!["compose.yaml".into(), "local.yaml".into()]);
    command
        .environment
        .insert("HUB_CACHE_DIR".into(), root.path().to_string_lossy().into());
    let upstream = "services:\n  db:\n    image: postgres:17\n    container_name: supabase-db\n    restart: unless-stopped\n";
    let local = "services:\n  db:\n    container_name: !reset null\n    restart: !reset null\n";
    std::fs::write(root.join("compose.yaml"), upstream).unwrap();
    std::fs::write(root.join("local.yaml"), local).unwrap();
    let plan = freeze(
        &command,
        &service,
        ("root", "workspace", "generation", "group"),
        None,
    )
    .unwrap();
    assert_eq!(plan.source.unwrap().files, [upstream, local]);
}

#[test]
fn doctor_reports_compose_availability_without_a_version_allowlist() {
    use std::os::unix::fs::PermissionsExt;
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (_, mut command, _) = fixture(root.path());
    let executable = root.join("tool");
    std::fs::write(
        &executable,
        r#"#!/bin/sh
if [ "$1" = context ]; then printf '%s' '[{"Endpoints":{"docker":{"Host":"unix:///fixture.sock"}}}]';
elif [ "$3 $4" = 'compose version' ]; then cat "$FIXTURE/version";
elif [ "$3" = info ]; then printf '"linux"';
else exit 98; fi
"#,
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    command.executable = crate::execution::process::plan::executable_receipt(&executable).unwrap();
    command.environment = BTreeMap::from([
        ("FIXTURE".into(), root.path().to_string_lossy().into()),
        ("PATH".into(), "/usr/bin:/bin".into()),
    ]);
    for version in ["5.5.0", "5.5.1", "v5.6.1", "6.0.0", "custom-build"] {
        std::fs::write(root.join("version"), version).unwrap();
        let report = probe(&command, "fixture");
        assert_eq!(report["compose_version"], version.trim_start_matches('v'));
        assert_eq!(report["compose_available"], true, "{version}: {report}");
        assert!(report.get("compose_supported").is_none());
        assert_eq!(report["ok"], true, "{version}: {report}");
    }
    std::fs::write(root.join("version"), "\n").unwrap();
    assert_eq!(probe(&command, "fixture")["ok"], false);
    std::fs::remove_file(root.join("version")).unwrap();
    let report = probe(&command, "fixture");
    assert_eq!(report["compose_version"], Value::Null);
    assert_eq!(report["compose_available"], false);
    assert_eq!(report["ok"], false);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "The same staged Docker fixture exercises ordered failures at each admission boundary"
)]
fn invalid_engine_and_resolver_outputs_never_become_launch_authority() {
    use std::os::unix::fs::PermissionsExt;
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (_, mut command, mut service) = fixture(root.path());
    let executable = root.join("tool");
    std::fs::write(
        &executable,
        r#"#!/bin/sh
if [ "$1" = context ]; then cat "$FIXTURE/context";
elif [ "$3 $4" = 'compose version' ]; then exit 97;
elif [ "$3" = info ]; then cat "$FIXTURE/info";
elif echo "$*" | /usr/bin/grep -q dollar-probe; then
  if [ -f "$FIXTURE/bad-literals" ]; then echo '{"services":{"probe":{"environment":{"HUB_LITERAL":"wrong"}}}}';
  elif [ -f "$FIXTURE/bad-replay" ] && echo "$*" | /usr/bin/grep -q dollar-probe.json; then echo '{"services":{"probe":{"environment":{"HUB_LITERAL":"changed"}}}}';
  else echo '{"services":{"probe":{"environment":{"HUB_LITERAL":"hub$$literal $${HUB_DOLLAR_PROBE_UNSET}"}}}}'; fi
else cat "$FIXTURE/model"; fi
"#,
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    command.executable = crate::execution::process::plan::executable_receipt(&executable).unwrap();
    command.environment = BTreeMap::from([
        ("FIXTURE".into(), root.path().to_string_lossy().into()),
        ("HUB_CACHE_DIR".into(), root.path().to_string_lossy().into()),
        ("PATH".into(), "/usr/bin:/bin".into()),
    ]);
    service.docker_context = Some("fixture".into());
    std::fs::write(root.join("compose.yaml"), "services: {}\n").unwrap();
    let context = r#"[{"Endpoints":{"docker":{"Host":"unix:///fixture.sock"}}}]"#;
    let info = r#"{"ID":"engine","OSType":"linux"}"#;
    for (index, (file, value, code)) in [
        ("context", "invalid-json", "compose_context"),
        ("info", "invalid-json", "compose_engine_unavailable"),
        ("info", r#"{"OSType":"windows"}"#, "compose_engine"),
        ("info", r#"{"OSType":"linux"}"#, "compose_engine"),
        ("model", "invalid-json", "compose_output"),
        ("model", "{}", "compose_model"),
        ("model", r#"{"services":{}}"#, "compose_capacity"),
    ]
    .into_iter()
    .enumerate()
    {
        std::fs::write(root.join("context"), context).unwrap();
        std::fs::write(root.join("info"), info).unwrap();
        std::fs::write(root.join("model"), "{}").unwrap();
        std::fs::write(root.join(file), value).unwrap();
        let generation = format!("generation-{index}");
        let mut plan = freeze(
            &command,
            &service,
            ("root", "workspace", &generation, "group"),
            None,
        )
        .unwrap();
        assert_eq!(
            resolve(
                &mut plan,
                &command,
                &mut BTreeMap::new(),
                &|| false,
                &mut |_| unreachable!(),
                Diagnostics::default()
            )
            .unwrap_err()
            .code,
            code
        );
    }
    std::fs::write(root.join("info"), info).unwrap();
    // Admission uses the resolved model, even when version discovery fails.
    let mut plan = freeze(
        &command,
        &service,
        ("root", "workspace", "valid", "group"),
        None,
    )
    .unwrap();
    let mut model = fixture(root.path()).0.model;
    model["name"] = json!(plan.project);
    model["networks"]["default"]["name"] = json!(format!("{}_default", plan.project));
    std::fs::write(root.join("model"), serde_json::to_vec(&model).unwrap()).unwrap();
    resolve(
        &mut plan,
        &command,
        &mut BTreeMap::new(),
        &|| false,
        &mut |_| unreachable!(),
        Diagnostics::default(),
    )
    .unwrap();
    assert!(
        !plan
            .snapshots
            .as_ref()
            .unwrap()
            .path
            .starts_with(root.path())
    );
    let snapshot = plan.snapshots.as_ref().unwrap().path.clone();
    assert!(std::fs::read_dir(&snapshot).unwrap().all(|entry| {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        !name.starts_with("literal-probe-") && !name.starts_with("dollar-probe")
    }));
    super::super::inputs::cleanup(&plan).unwrap();
    assert!(!snapshot.exists());
    for failure in ["bad-literals", "bad-replay"] {
        std::fs::write(root.join(failure), "").unwrap();
        let mut plan = freeze(
            &command,
            &service,
            ("root", "workspace", "occupied", "group"),
            None,
        )
        .unwrap();
        assert_eq!(
            resolve(
                &mut plan,
                &command,
                &mut BTreeMap::new(),
                &|| false,
                &mut |_| unreachable!(),
                Diagnostics::default()
            )
            .unwrap_err()
            .code,
            "compose_literals"
        );
        std::fs::remove_file(root.join(failure)).unwrap();
    }
}

#[test]
fn malformed_mounts_labels_and_unbound_ports_refuse_before_creation() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (base, command, service) = fixture(root.path());
    for effect in [
        json!({"image":null}),
        json!({"labels":[]}),
        json!({"labels":{"com.docker.compose.project":"foreign"}}),
        json!({"volumes":[{"type":"tmpfs","source":"ignored","target":"/data"}]}),
        json!({"ports":[{"host_ip":"127.0.0.1","published":"49152","target":8080,"protocol":"tcp"}]}),
    ] {
        let mut plan = base.clone();
        plan.model["services"]["db"]
            .as_object_mut()
            .unwrap()
            .extend(effect.as_object().unwrap().clone());
        assert_eq!(
            validate(&mut plan, &command, &service, &BTreeMap::new())
                .unwrap_err()
                .code,
            "compose_unsupported"
        );
    }
    let mut plan = base;
    let mut service = service;
    service.ports.named_mut().insert(
        "DB_PORT".into(),
        crate::features::configuration::model::Port {
            listener: None,
            protocol: crate::features::configuration::model::Protocol::Tcp,
            fixed: None,
            container_port: None,
            bind: None,
        },
    );
    assert_eq!(
        validate(&mut plan, &command, &service, &BTreeMap::new())
            .unwrap_err()
            .code,
        "compose_ports"
    );
}

#[test]
fn adapts_upstream_names_restart_and_short_binds() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut plan, command, service) = fixture(root.path());
    let source = root.join("settings");
    std::fs::write(&source, "fixture").unwrap();
    let db = &mut plan.model["services"]["db"];
    db["container_name"] = json!("upstream-db");
    db["restart"] = json!("unless-stopped");
    db["networks"] = json!({"default":null});
    db["volumes"] = json!([{"type":"bind","source":source,"target":"/settings","read_only":true,"bind":{"create_host_path":true}}]);
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
    let db = &plan.model["services"]["db"];
    assert!(db.get("container_name").is_none());
    assert_eq!(db["restart"], "no");
    assert_eq!(db["networks"]["default"]["aliases"], json!(["upstream-db"]));
    assert_eq!(db["volumes"][0]["bind"]["create_host_path"], false);
    assert_eq!(db["volumes"][0]["read_only"], true);
    assert_eq!(plan.adaptations.len(), 3);
}

#[test]
fn rewrites_ranged_publications_to_mapped_leases_and_limits_wildcard_opt_in() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut plan, command, _) = fixture(root.path());
    let mut service: Service = serde_json::from_value(json!({
        "kind":"compose","files":["compose.yaml"],
        "ports":{"DB_PORT":{"protocol":"tcp","container_port":{"service":"db","port":5432}}}
    }))
    .unwrap();
    plan.model["services"]["db"]["ports"] =
        json!([{"target":5432,"published":"5432-5442","protocol":"tcp"}]);
    let ports = BTreeMap::from([(
        "DB_PORT".into(),
        PortLease {
            name: "DB_PORT".into(),
            service: "database".into(),
            address: "127.0.0.1".into(),
            port: 49152,
            fixed: false,
            token: "lease".into(),
            root_id: "root".into(),
            workspace_id: "workspace".into(),
            generation_id: "generation".into(),
            directory: storage::binding(root.path()).unwrap(),
        },
    )]);
    let mut wildcard = plan.clone();
    validate(&mut plan, &command, &service, &ports).unwrap();
    assert_eq!(
        plan.model["services"]["db"]["ports"][0],
        json!({
            "target":5432,"published":"49152","protocol":"tcp","host_ip":"127.0.0.1"
        })
    );
    service.ports.named_mut().get_mut("DB_PORT").unwrap().bind =
        Some(crate::features::configuration::model::PortBind::Any);
    validate(&mut wildcard, &command, &service, &ports).unwrap();
    assert_eq!(
        wildcard.model["services"]["db"]["ports"][0]["host_ip"],
        "0.0.0.0"
    );
    assert!(
        wildcard
            .adaptations
            .iter()
            .any(|message| message.contains("all IPv4 interfaces"))
    );
}

#[test]
fn declared_anonymous_volumes_become_named_and_external_resources_remain_untagged() {
    let root = TempDir::new_in("/private/tmp").unwrap();
    let (mut plan, command, mut service) = fixture(root.path());
    plan.model["services"]["db"]["volumes"] = json!([
        {"type":"volume","target":"/data"},
        {"type":"volume","source":"fixtures","target":"/fixtures","read_only":true}
    ]);
    plan.model["volumes"]["fixtures"] = json!({"name":"shared-fixtures","external":true});
    let refusal = validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap_err();
    assert!(refusal.message.contains("compose_external.volumes"));
    service.compose_external = Some(crate::features::configuration::model::ComposeExternal {
        volumes: vec!["shared-fixtures".into()],
        networks: Vec::new(),
    });
    validate(&mut plan, &command, &service, &BTreeMap::new()).unwrap();
    let generated = plan.model["services"]["db"]["volumes"][0]["source"]
        .as_str()
        .unwrap();
    assert_eq!(
        plan.model["volumes"][generated]["name"],
        format!("hub_fixture_{generated}")
    );
    assert_eq!(
        plan.model["volumes"][generated]["labels"][OWNER],
        plan.owner
    );
    assert!(plan.model["volumes"]["fixtures"].get("labels").is_none());
}
