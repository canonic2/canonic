//! Exact resource identities, endpoint effects and secret-safe receipt projection.
#![cfg(test)]

use super::*;
use serde_json::json;

fn receipt() -> Receipt {
    let object = Object {
        id: "exact-id".into(),
        name: "scoped-name".into(),
        created: "creation-identity".into(),
        volume_driver: None,
        labels: BTreeMap::from([(OWNER.into(), "owner".into())]),
    };
    Receipt {
        statuses: BTreeMap::new(),
        healthy_services: BTreeSet::new(),
        pending: BTreeMap::new(),
        creation_settled: true,
        sealed: true,
        engine: "engine".into(),
        containers: BTreeMap::from([(object.id.clone(), object.clone())]),
        networks: BTreeMap::from([(object.id.clone(), object.clone())]),
        volumes: BTreeMap::from([(object.id.clone(), object)]),
    }
}

#[test]
#[cfg(target_os = "macos")]
fn paused_containers_keep_safe_status_and_suspend_member_health_without_failure() {
    let fixture = Tool::new();
    let mut value = fixture.value("container");
    value[0]["State"]["Paused"] = json!(true);
    value[0]["State"]["Status"] = json!("paused");
    value[0]["RestartCount"] = json!(3);
    value[0]["State"]["StartedAt"] = json!("2026-11-18T12:00:00Z");
    value[0]["State"]["Health"]["Log"] = json!([{"Output":"private health output"}]);
    fixture.write("container", &value);
    let (receipt, healthy) = inspect(&fixture.plan, &fixture.command).unwrap();
    assert!(!healthy);
    assert!(receipt.paused());
    assert!(!receipt.healthy_services.contains("db"));
    assert_eq!(receipt.pending["db"], "paused");
    assert_eq!(receipt.statuses["db"].restart_count, 3);
    assert!(
        !serde_json::to_string(&receipt)
            .unwrap()
            .contains("private health output")
    );
}

#[test]
#[cfg(target_os = "macos")]
fn paused_published_port_keeps_ownership_for_monitoring_and_cleanup() {
    let mut fixture = Tool::new();
    fixture.plan.model["services"]["db"]["ports"] =
        json!([{"target":8025,"published":"49152","host_ip":"127.0.0.1","protocol":"tcp"}]);
    let mut value = fixture.value("container");
    let bindings = json!({"8025/tcp":[{"HostIp":"127.0.0.1","HostPort":"49152"}]});
    value[0]["HostConfig"]["PortBindings"] = bindings.clone();
    value[0]["NetworkSettings"]["Ports"] = bindings;
    fixture.write("container", &value);
    let (mut saved, healthy) = inspect(&fixture.plan, &fixture.command).unwrap();
    assert!(healthy);
    saved.creation_settled = true;
    saved.sealed = true;

    value[0]["State"]["Paused"] = json!(true);
    value[0]["NetworkSettings"]["Ports"] = json!({});
    fixture.write("container", &value);
    let (paused, healthy) = inspect(&fixture.plan, &fixture.command).unwrap();
    consistent(&saved, &paused).unwrap();
    assert!(!healthy);
    assert_eq!(paused.pending["db"], "paused");
    assert!(paused.statuses["db"].paused);
    assert!(!paused.healthy_services.contains("db"));

    value[0]["State"]["Paused"] = json!(false);
    value[0]["NetworkSettings"]["Ports"] = value[0]["HostConfig"]["PortBindings"].clone();
    fixture.write("container", &value);
    let (resumed, healthy) = inspect(&fixture.plan, &fixture.command).unwrap();
    consistent(&saved, &resumed).unwrap();
    assert!(healthy);
    assert!(resumed.healthy_services.contains("db"));

    // Recovery can clean up using the last healthy receipt, even if the
    // paused inspection was never saved.
    value[0]["State"]["Paused"] = json!(true);
    value[0]["NetworkSettings"]["Ports"] = json!({});
    fixture.write("container", &value);
    std::fs::write(fixture.root.join("succeed"), "").unwrap();
    cleanup(
        &fixture.plan,
        &fixture.command,
        &mut saved,
        &|_| Ok(()),
        true,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("effects")).unwrap(),
        "container unpause\ncontainer stop\ncontainer rm\nnetwork rm\n"
    );
}

#[test]
fn sealed_receipts_refuse_replacements_but_accept_verified_absence() {
    let saved = receipt();
    consistent(&saved, &saved).unwrap();
    for kind in ["container", "network", "volume"] {
        let mut live = saved.clone();
        let objects = match kind {
            "container" => &mut live.containers,
            "network" => &mut live.networks,
            _ => &mut live.volumes,
        };
        objects.get_mut("exact-id").unwrap().created = "replacement".into();
        let mut replacement = live.clone();
        assert_eq!(
            consistent(&saved, &live).unwrap_err().code,
            "compose_receipt_mismatch"
        );
        let objects = match kind {
            "container" => &mut replacement.containers,
            "network" => &mut replacement.networks,
            _ => &mut replacement.volumes,
        };
        let object = objects.remove("exact-id").unwrap();
        objects.insert("new-id".into(), object);
        assert!(consistent(&saved, &replacement).is_err());
    }
    let absent = Receipt {
        engine: "engine".into(),
        ..Receipt::default()
    };
    consistent(&saved, &absent).unwrap();
    consistent(&absent, &saved).unwrap();
}

#[test]
fn only_reserved_ownership_labels_enter_public_receipts() {
    for kind in ["container", "network", "volume"] {
        let labels = json!({"io.canonic.hub.owner":"owner", "com.docker.compose.project":"project", "private-label":"secret"});
        let value = json!({"Id":"immutable-id","Name":"/fixture","Created":"creation","CreatedAt":"volume-creation","Config":{"Labels":labels},"Labels":labels});
        let object = object(&value, kind).unwrap();
        assert_eq!(object.labels.len(), 2);
        assert!(!serde_json::to_string(&object).unwrap().contains("secret"));
    }
    assert_eq!(
        object(&json!({}), "container").unwrap_err().code,
        "compose_output"
    );
    for incomplete in [
        json!({"Id":"id"}),
        json!({"Id":"id","Name":"/name"}),
        json!({"Id":"id","Name":"/name","Created":"created","Config":{"Labels":[]}}),
    ] {
        assert_eq!(
            object(&incomplete, "container").unwrap_err().code,
            "compose_output"
        );
    }
}

#[test]
fn endpoints_must_exactly_match_loopback_intents() {
    let expected =
        json!([{"target":8080,"published":"49152","host_ip":"127.0.0.1","protocol":"tcp"}]);
    let mut container = json!({"State":{"Running":true},"NetworkSettings":{"Ports":{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":"49152"}],"9000/tcp":null}}});
    verify_ports("api", &expected, &container).unwrap();
    container["NetworkSettings"]["Ports"]["8080/tcp"][0]["HostIp"] = json!("::1");
    assert_eq!(
        verify_ports("api", &expected, &container).unwrap_err().code,
        "compose_port_mismatch"
    );
    container["NetworkSettings"]["Ports"]["8080/tcp"][0]["HostIp"] = json!("0.0.0.0");
    assert_eq!(
        verify_ports("api", &expected, &container).unwrap_err().code,
        "compose_port_mismatch"
    );
    container["NetworkSettings"]["Ports"]["8080/tcp"][0]["HostIp"] = json!("127.0.0.1");
    container["NetworkSettings"]["Ports"]["8080/tcp"][0]["HostPort"] = json!("49153");
    assert!(verify_ports("api", &expected, &container).is_err());
}

#[test]
fn paused_ports_require_the_frozen_bindings_and_running_ports_require_active_bindings() {
    let expected = json!([{"target":8025,"published":"49152","host_ip":"127.0.0.1"}]);
    let mut container = json!({
        "State":{"Running":true,"Paused":true},
        "HostConfig":{"PortBindings":{"8025/tcp":[{"HostIp":"127.0.0.1","HostPort":"49152"}]}},
        "NetworkSettings":{"Ports":{"8025/tcp":null,"9000/tcp":[]}}
    });
    assert_eq!(
        verify_ports("mailpit", &expected, &container).unwrap(),
        BTreeSet::from([49152])
    );

    container["State"]["Paused"] = json!(false);
    let error = verify_ports("mailpit", &expected, &container).unwrap_err();
    assert_eq!(error.code, "compose_port_mismatch");
    assert!(error.message.contains("NetworkSettings.Ports"));

    container["State"]["Paused"] = json!(true);
    container["HostConfig"]["PortBindings"]["8025/tcp"][0]["HostPort"] = json!("49153");
    let error = verify_ports("mailpit", &expected, &container).unwrap_err();
    assert_eq!(error.code, "compose_port_mismatch");
    for detail in ["mailpit", "HostConfig.PortBindings", "49152", "49153"] {
        assert!(error.message.contains(detail), "{error}");
    }

    // If Docker supplies active bindings, a changed active endpoint still
    // refuses even when the configured binding matches.
    container["HostConfig"]["PortBindings"]["8025/tcp"][0]["HostPort"] = json!("49152");
    container["NetworkSettings"]["Ports"] =
        json!({"8025/tcp":[{"HostIp":"0.0.0.0","HostPort":"49152"}]});
    let error = verify_ports("mailpit", &expected, &container).unwrap_err();
    assert_eq!(error.code, "compose_port_mismatch");
    assert!(error.message.contains("NetworkSettings.Ports"));

    container["NetworkSettings"]["Ports"] = json!({});
    container["HostConfig"]["PortBindings"] = json!({});
    assert!(verify_ports("mailpit", &expected, &container).is_err());
    container["HostConfig"]["PublishAllPorts"] = json!(true);
    assert!(verify_ports("mailpit", &Value::Null, &container).is_err());
}

#[test]
fn ipv6_wildcard_cannot_satisfy_an_ipv4_compose_publication() {
    let expected =
        json!([{"target":8080,"published":"49152","host_ip":"0.0.0.0","protocol":"tcp"}]);
    let mut container = json!({"State":{"Running":true},"NetworkSettings":{"Ports":{"8080/tcp":[{"HostIp":"::","HostPort":"49152"}]}}});
    assert_eq!(
        verify_ports("api", &expected, &container).unwrap_err().code,
        "compose_port_mismatch"
    );
    container["NetworkSettings"]["Ports"]["8080/tcp"]
        .as_array_mut()
        .unwrap()
        .push(json!({"HostIp":"0.0.0.0","HostPort":"49152"}));
    verify_ports("api", &expected, &container).unwrap();
}

#[test]
fn a_replica_uses_one_port_from_its_reserved_range() {
    let expected = json!([{"target":8080,"published":"49152-49154","host_ip":"127.0.0.1"}]);
    let mut container = json!({"State":{"Running":true},"NetworkSettings":{"Ports":{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":"49153"}]}}});
    assert_eq!(
        verify_ports("db/2", &expected, &container).unwrap(),
        BTreeSet::from([49153])
    );
    container["NetworkSettings"]["Ports"]["8080/tcp"][0]["HostPort"] = json!("49155");
    assert!(verify_ports("db/2", &expected, &container).is_err());

    container["State"]["Paused"] = json!(true);
    container["NetworkSettings"]["Ports"] = json!({});
    container["HostConfig"]["PortBindings"] =
        json!({"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":"49152-49154"}]});
    // Replicas share the configured range. No particular allocation can be
    // inferred while Docker withholds their active bindings.
    assert!(
        verify_ports("db/2", &expected, &container)
            .unwrap()
            .is_empty()
    );
    container["HostConfig"]["PortBindings"]["8080/tcp"][0]["HostPort"] = json!("49152-49155");
    assert!(verify_ports("db/2", &expected, &container).is_err());
}

#[test]
fn distinct_legacy_publications_can_share_a_container_target() {
    let expected = json!([
        {"target":8080,"published":"49152","host_ip":"127.0.0.1"},
        {"target":8080,"published":"49153","host_ip":"127.0.0.1"},
    ]);
    let mut container = json!({"State":{"Running":true},"NetworkSettings":{"Ports":{"8080/tcp":[
        {"HostIp":"127.0.0.1","HostPort":"49152"},{"HostIp":"127.0.0.1","HostPort":"49153"}
    ]}}});
    assert_eq!(
        verify_ports("api", &expected, &container).unwrap(),
        BTreeSet::from([49152, 49153])
    );
    container["NetworkSettings"]["Ports"]["8080/tcp"][1]["HostPort"] = json!("49152");
    assert!(verify_ports("api", &expected, &container).is_err());
}

#[test]
fn lost_response_requires_receipts_for_every_creation_intent() {
    let plan = Plan {
        member_health: BTreeSet::new(),
        source: None,
        snapshots: None,
        snapshot_digests: BTreeMap::new(),
        engine: "engine".into(),
        require_health: true,
        selected_health: BTreeSet::new(),
        adaptations: BTreeSet::new(),
        startup_timeout_ms: None,
        endpoint: "unix:///fixture.sock".into(),
        context: "fixture".into(),
        directory: "/fixture".into(),
        project: "hub_fixture".into(),
        owner: "owner".into(),
        generation: "generation".into(),
        inputs: Vec::new(),
        deferred: BTreeSet::new(),
        replacing: BTreeSet::new(),
        volumes: BTreeMap::new(),
        model: json!({"services":{"db":{},"cache":{}},"networks":{"default":{"name":"hub_fixture_default"}},"volumes":{"data":{"name":"hub_fixture_data"}}}),
    };
    let object = |id: &str, name: &str| Object {
        id: id.into(),
        name: name.into(),
        created: "creation".into(),
        volume_driver: None,
        labels: BTreeMap::new(),
    };
    let mut receipt = Receipt {
        engine: "engine".into(),
        ..Receipt::default()
    };
    assert!(!covers(&plan, &receipt));
    receipt
        .containers
        .insert("db-id".into(), object("db-id", "hub_fixture-db-1"));
    receipt.networks.insert(
        "network-id".into(),
        object("network-id", "hub_fixture_default"),
    );
    receipt.volumes.insert(
        "hub_fixture_data".into(),
        object("hub_fixture_data", "hub_fixture_data"),
    );
    assert!(!covers(&plan, &receipt));
    receipt
        .containers
        .insert("cache-id".into(), object("cache-id", "hub_fixture-cache-1"));
    assert!(covers(&plan, &receipt));
    let mut replacement = receipt.clone();
    replacement.containers.remove("db-id");
    replacement.containers.insert(
        "replacement".into(),
        object("replacement", "hub_fixture-db-1"),
    );
    assert_eq!(
        consistent(&receipt, &replacement).unwrap_err().code,
        "compose_receipt_mismatch"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn running_services_and_completed_jobs_follow_the_requested_readiness() {
    let mut fixture = Tool::new();
    let mut containers: Value =
        serde_json::from_slice(&std::fs::read(fixture.root.join("container")).unwrap()).unwrap();
    containers[0]["State"] = json!({"Running":true,"Status":"running"});
    fixture.write("container", &containers);
    let (pending, ready) = inspect(&fixture.plan, &fixture.command).unwrap();
    assert!(!ready);
    assert_eq!(pending.pending["db"], "health=none");
    fixture.plan.require_health = false;
    assert!(inspect(&fixture.plan, &fixture.command).unwrap().1);
    containers[0]["State"] = json!({"Running":false,"Status":"exited","ExitCode":0});
    fixture.write("container", &containers);
    assert!(!inspect(&fixture.plan, &fixture.command).unwrap().1);

    fixture.plan.model["services"]["api"] = json!({
        "networks":{"default":null},
        "depends_on":{"db":{"condition":"service_completed_successfully"}}
    });
    let mut api = containers[0].clone();
    api["Id"] = json!("api-id");
    api["Name"] = json!("/hub_fixture-api-1");
    api["Config"]["Labels"]["com.docker.compose.service"] = json!("api");
    api["State"] = json!({"Running":true,"Status":"running","Health":{"Status":"healthy"}});
    containers.as_array_mut().unwrap().push(api);
    std::fs::write(
        fixture.root.join("containers"),
        "{\"ID\":\"container-id\"}\n{\"ID\":\"api-id\"}\n",
    )
    .unwrap();
    fixture.plan.model["services"]["api"]["depends_on"] = json!({});
    fixture.plan.selected_health.insert("api".into());
    containers[0]["State"] =
        json!({"Running":true,"Status":"running","Health":{"Status":"unhealthy"}});
    fixture.write("container", &containers);
    assert!(inspect(&fixture.plan, &fixture.command).unwrap().1);
    containers[1]["State"]["Health"]["Status"] = json!("unhealthy");
    fixture.write("container", &containers);
    let (receipt, ready) = inspect(&fixture.plan, &fixture.command).unwrap();
    assert!(!ready);
    assert_eq!(
        receipt.pending,
        BTreeMap::from([("api".into(), "health=unhealthy".into())])
    );
    fixture.plan.selected_health.clear();
    fixture.plan.model["services"]["api"]["depends_on"] =
        json!({"db":{"condition":"service_completed_successfully"}});
    containers[0]["State"] = json!({"Running":false,"Status":"exited","ExitCode":0});
    containers[1]["State"]["Health"]["Status"] = json!("healthy");
    fixture.plan.require_health = true;
    fixture.write("container", &containers);
    let (receipt, ready) = inspect(&fixture.plan, &fixture.command).unwrap();
    assert!(ready);
    assert!(
        receipt.pending.is_empty(),
        "successful job needs no healthcheck"
    );
    containers[0]["State"] = json!({"Running":true,"Status":"running"});
    fixture.write("container", &containers);
    assert!(!inspect(&fixture.plan, &fixture.command).unwrap().1);
    containers[0]["State"] = json!({"Running":false,"Status":"exited","ExitCode":1});
    fixture.write("container", &containers);
    let (mut receipt, ready) = inspect(&fixture.plan, &fixture.command).unwrap();
    assert!(!ready);
    assert!(receipt.pending["db"].contains("exit_code=1"));
    // Failed migrations still have normal receipts and remain cleanable.
    fixture.write("container-container-id", &json!([containers[0]]));
    fixture.write("container-api-id", &json!([containers[1]]));
    std::fs::write(fixture.root.join("succeed"), "").unwrap();
    cleanup(
        &fixture.plan,
        &fixture.command,
        &mut receipt,
        &|_| Ok(()),
        false,
    )
    .unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn cleanup_diagnostics_keep_application_output_and_refuse_replaced_containers() {
    let mut fixture = Tool::new();
    let (directory, _, _) = fixture.snapshot_recovery();
    let (receipt, _) = inspect(&fixture.plan, &fixture.command).unwrap();
    let report = |receipt| -> crate::execution::process::model::Report {
        serde_json::from_value(json!({
            "generation_id":"generation","service":"infra",
            "guard":{"pid":0,"birth_seconds":0,"birth_micros":0},
            "phase":"stopping","application":null,"members":[],"exit_code":null,
            "signal":null,"healthy":false,"cleaned":false,"issues":[],"compose":receipt
        }))
        .unwrap()
    };
    super::super::storage::atomic(&directory.join("stdout.log"), b"lifecycle output\n").unwrap();
    std::fs::write(fixture.root.join("log-failure"), "").unwrap();
    // Even a failed Docker logs command leaves its partial private output.
    let error = super::super::diagnostics::capture(
        &fixture.plan,
        &fixture.command,
        &report(receipt.clone()),
        &directory,
    )
    .unwrap_err();
    assert_eq!(error.code, "compose_diagnostics");
    let stdout = std::fs::read_to_string(directory.join("stdout.log")).unwrap();
    assert!(stdout.starts_with("lifecycle output\n"));
    assert!(stdout.contains("container hub_fixture-db-1:"));
    assert!(stdout.contains("application output"));
    assert!(
        std::fs::read_to_string(directory.join("stderr.log"))
            .unwrap()
            .contains("application error")
    );
    let before = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
    let mut replacement = fixture.value("container");
    replacement[0]["Created"] = json!("replacement");
    fixture.write("container", &replacement);
    let error = super::super::diagnostics::capture(
        &fixture.plan,
        &fixture.command,
        &report(receipt),
        &directory,
    )
    .unwrap_err();
    assert!(error.message.contains("compose_receipt_mismatch"));
    let after = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
    assert!(!after[before.len()..].contains("container logs"));
    assert_eq!(
        std::fs::read_to_string(directory.join("stdout.log")).unwrap(),
        stdout
    );
    assert!(!fixture.root.join("effects").exists());
    let before = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
    let mut empty = report(Receipt::default());
    for absent in [false, true] {
        if absent {
            empty.compose = None;
        }
        super::super::diagnostics::capture(&fixture.plan, &fixture.command, &empty, &directory)
            .unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("calls")).unwrap(),
        before
    );
}

#[cfg(target_os = "macos")]
#[test]
fn diagnostic_inspection_batches_receipted_containers_and_formats_plain_states() {
    let mut fixture = Tool::new();
    fixture.scale(8);
    let (receipt, _) = inspect(&fixture.plan, &fixture.command).unwrap();
    let before = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
    let objects: Vec<_> = receipt.containers.values().collect();
    let states = diagnostic_containers(
        &fixture.plan,
        &fixture.command,
        &objects,
        std::time::Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(states.len(), 8);
    let after = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
    assert_eq!(&after[before.len()..], "container inspect\n");
    assert_eq!(
        state_summary(&json!({"Status":"exited","ExitCode":1})),
        "state=exited, exit_code=1, health=none"
    );
    assert_eq!(
        state_summary(&json!({"Status":"running","ExitCode":0,"Health":{"Status":"unhealthy"}})),
        "state=running, exit_code=0, health=unhealthy"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn compose_inspection_verifies_requested_shared_memory() {
    let mut fixture = Tool::new();
    let mut containers = fixture.value("container");
    containers[0]["HostConfig"] = json!({"ShmSize": 67_108_864, "IpcMode": "private"});
    containers[0]["Mounts"] = json!([]);
    fixture.write("container", &containers);
    assert!(inspect(&fixture.plan, &fixture.command).unwrap().1);

    fixture.plan.model["services"]["db"]["shm_size"] = json!("268435456");
    let error = inspect(&fixture.plan, &fixture.command).unwrap_err();
    assert_eq!(error.code, "compose_shm_mismatch");
    assert!(error.message.contains("db expected 268435456 bytes"));
    assert!(error.message.contains("ShmSize is 67108864"));

    containers[0]["HostConfig"]["ShmSize"] = json!(268_435_456);
    containers[0]["HostConfig"]["Tmpfs"] = json!({"/tmp":""});
    fixture.write("container", &containers);
    assert!(inspect(&fixture.plan, &fixture.command).unwrap().1);

    for (pointer, value) in [
        ("/HostConfig/ShmSize", Value::Null),
        ("/HostConfig/IpcMode", json!("host")),
        ("/HostConfig/Tmpfs", json!({"/dev/shm":""})),
        ("/Mounts", json!([{"Destination": "/dev/shm"}])),
    ] {
        let mut mismatch = containers.clone();
        *mismatch[0].pointer_mut(pointer).unwrap() = value;
        fixture.write("container", &mismatch);
        let error = inspect(&fixture.plan, &fixture.command).unwrap_err();
        assert_eq!(error.code, "compose_shm_mismatch");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn compose_inspection_verifies_container_hardening() {
    let mut fixture = Tool::new();
    let spec = &mut fixture.plan.model["services"]["db"];
    spec["cap_drop"] = json!(["NET_RAW", "MKNOD"]);
    spec["security_opt"] = json!(["no-new-privileges:true"]);
    spec["read_only"] = json!(true);
    let mut containers = fixture.value("container");
    containers[0]["HostConfig"] = json!({
        "Privileged": false,
        "ReadonlyRootfs": true,
        "CapDrop": ["CAP_MKNOD", "cap_net_raw"],
        "SecurityOpt": ["label=disable", "no-new-privileges=true"]
    });
    fixture.write("container", &containers);
    assert!(inspect(&fixture.plan, &fixture.command).unwrap().1);

    for (key, value, setting) in [
        ("ReadonlyRootfs", json!(false), "read_only"),
        ("CapDrop", Value::Null, "cap_drop"),
        ("CapDrop", json!(["MKNOD"]), "cap_drop"),
        ("CapAdd", json!(["CAP_NET_RAW"]), "cap_drop"),
        ("Privileged", json!(true), "cap_drop"),
        ("SecurityOpt", Value::Null, "no-new-privileges"),
        (
            "SecurityOpt",
            json!(["no-new-privileges", "no-new-privileges=false"]),
            "no-new-privileges",
        ),
    ] {
        let mut mismatch = containers.clone();
        mismatch[0]["HostConfig"][key] = value;
        fixture.write("container", &mismatch);
        let error = inspect(&fixture.plan, &fixture.command).unwrap_err();
        assert_eq!(error.code, "compose_hardening_mismatch");
        assert!(error.message.contains(setting), "{}", error.message);
        assert!(
            inspect_inner(
                &fixture.plan,
                &fixture.command,
                Budget::OBSERVATION,
                Inspection::Ownership,
            )
            .is_ok()
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn compose_inspection_verifies_the_hostname_and_leaves_ownership_recoverable() {
    let mut fixture = Tool::new();
    let mut containers = fixture.value("container");
    containers[0]["Config"]["Hostname"] = json!("4c01db0b339c");
    fixture.write("container", &containers);
    assert!(inspect(&fixture.plan, &fixture.command).unwrap().1);

    fixture.plan.model["services"]["db"]["hostname"] = json!("db.acme.example");
    let error = inspect(&fixture.plan, &fixture.command).unwrap_err();
    assert_eq!(error.code, "compose_hostname_mismatch");
    assert!(error.message.contains("db.acme.example"));
    assert!(error.message.contains("4c01db0b339c"));
    assert!(
        inspect_inner(
            &fixture.plan,
            &fixture.command,
            Budget::OBSERVATION,
            Inspection::Ownership,
        )
        .is_ok()
    );

    containers[0]["Config"]["Hostname"] = json!("db.acme.example");
    fixture.write("container", &containers);
    assert!(inspect(&fixture.plan, &fixture.command).unwrap().1);
}

#[cfg(target_os = "macos")]
#[test]
fn compose_inspection_verifies_tmpfs_mounts_and_leaves_ownership_recoverable() {
    let mut fixture = Tool::new();
    let spec = &mut fixture.plan.model["services"]["db"];
    spec["tmpfs"] = json!(["/tmp:mode=1777,size=64m", "/run"]);
    spec["volumes"] = json!([
        {"type":"tmpfs","target":"/scratch","read_only":true,"tmpfs":{"size":"1048576","mode":448}},
        {"type":"tmpfs","target":"/work"}
    ]);
    let mut containers = fixture.value("container");
    containers[0]["HostConfig"] = json!({
        "Tmpfs":{"/tmp":"mode=1777,size=64m","/run":""},
        "Mounts":[
            {"Type":"tmpfs","Target":"/scratch","ReadOnly":true,"TmpfsOptions":{"SizeBytes":1_048_576,"Mode":448}},
            {"Type":"tmpfs","Target":"/work"}
        ]
    });
    containers[0]["Mounts"] = json!([
        {"Type":"tmpfs","Destination":"/scratch","RW":false},
        {"Type":"tmpfs","Destination":"/work","RW":true}
    ]);
    fixture.write("container", &containers);
    assert!(inspect(&fixture.plan, &fixture.command).unwrap().1);

    for (pointer, value, target) in [
        (
            "/HostConfig/Tmpfs",
            json!({"/tmp":"mode=1777,size=64m"}),
            "/run",
        ),
        ("/HostConfig/Tmpfs/~1tmp", json!("mode=1777"), "/tmp"),
        (
            "/HostConfig/Mounts/0/TmpfsOptions/SizeBytes",
            json!(524_288),
            "/scratch",
        ),
        (
            "/HostConfig/Mounts/0/TmpfsOptions/Mode",
            json!(511),
            "/scratch",
        ),
        ("/Mounts/0/RW", json!(true), "/scratch"),
        ("/Mounts/0/Type", json!("bind"), "/scratch"),
        ("/Mounts/1/Destination", json!("/tmp"), "/work"),
        (
            "/Mounts/1",
            json!({"Type":"bind","Destination":"/tmp","RW":true}),
            "/tmp",
        ),
    ] {
        let mut mismatch = containers.clone();
        *mismatch[0].pointer_mut(pointer).unwrap() = value;
        fixture.write("container", &mismatch);
        let error = inspect(&fixture.plan, &fixture.command).unwrap_err();
        assert_eq!(error.code, "compose_tmpfs_mismatch");
        assert!(error.message.contains(target), "{}", error.message);
        assert!(
            inspect_inner(
                &fixture.plan,
                &fixture.command,
                Budget::OBSERVATION,
                Inspection::Ownership
            )
            .is_ok()
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_cleans_owned_resources_on_tmpfs_mismatch() {
    let mut fixture = Tool::new();
    fixture.prepare_startup();
    fixture.plan.model["services"]["db"]["tmpfs"] = json!(["/tmp"]);
    fixture.write("succeed", &Value::Null);
    let (_stop, requests) = std::sync::mpsc::channel();
    let report = fixture.run_guard(&requests);
    assert!(report.cleaned, "{:?}", report.issues);
    assert_ne!(report.healthy, Some(true));
    assert_eq!(report.issues[0], "compose_tmpfs_mismatch");
    assert!(
        report
            .compose
            .unwrap()
            .volumes
            .contains_key("hub_fixture_data")
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("effects")).unwrap(),
        "container stop\ncontainer rm\nnetwork rm\n"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_cleans_owned_resources_when_shared_memory_does_not_match() {
    let mut fixture = Tool::new();
    fixture.prepare_startup();
    fixture.plan.model["services"]["db"]["shm_size"] = json!("268435456");
    let mut containers = fixture.value("container");
    containers[0]["HostConfig"] = json!({"ShmSize": 67_108_864, "IpcMode": "private"});
    fixture.write("container", &containers);
    fixture.write("succeed", &Value::Null);
    let (_stop, requests) = std::sync::mpsc::channel();
    let report = fixture.run_guard(&requests);

    assert!(report.cleaned, "{:?}", report.issues);
    assert_ne!(report.healthy, Some(true));
    assert_eq!(report.issues[0], "compose_shm_mismatch");
    assert!(
        report
            .compose
            .unwrap()
            .volumes
            .contains_key("hub_fixture_data")
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("effects")).unwrap(),
        "container stop\ncontainer rm\nnetwork rm\n"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn compose_startup_observes_owned_resources_after_an_engine_probe_times_out() {
    let fixture = Tool::new();
    std::fs::write(fixture.root.join("slow-engine-once"), "").unwrap();
    let budget = Budget {
        call: Duration::from_millis(500),
        ..Budget::startup(&|| false)
    };
    let (receipt, healthy) = inspect_inner(
        &fixture.plan,
        &fixture.command,
        budget,
        Inspection::Readiness,
    )
    .unwrap();
    assert!(healthy);
    assert_eq!(receipt.engine, "engine");
    assert!(receipt.containers.contains_key("container-id"));
    assert!(receipt.volumes.contains_key("hub_fixture_data"));
    let calls = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
    assert!(calls.starts_with("info --format\ninfo --format\ncontainer ls\n"));
}

#[cfg(target_os = "macos")]
#[test]
fn compose_startup_reports_both_failed_probes_before_reading_resources() {
    let fixture = Tool::new();
    std::fs::write(fixture.root.join("slow-engine-once"), "").unwrap();
    std::fs::write(fixture.root.join("engine-fails"), "").unwrap();
    let budget = Budget {
        call: Duration::from_millis(500),
        ..Budget::startup(&|| false)
    };
    let error = inspect_inner(
        &fixture.plan,
        &fixture.command,
        budget,
        Inspection::Readiness,
    )
    .unwrap_err();
    assert_eq!(error.code, "compose_engine_unavailable");
    assert!(error.message.contains("`docker info`"));
    assert!(error.message.contains("first: compose_timeout"));
    assert!(error.message.contains("deadline_ms=500"));
    assert!(error.message.contains("retry: compose_failed"));
    assert!(error.message.contains("exit_code=Some(7)"));
    assert!(!error.message.contains("private fixture output"));
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("calls")).unwrap(),
        "info --format\ninfo --format\n"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn compose_startup_refuses_a_replacement_engine_on_retry() {
    let fixture = Tool::new();
    std::fs::write(fixture.root.join("slow-engine-once"), "").unwrap();
    fixture.write("engine", &json!({"ID":"replacement"}));
    let budget = Budget {
        call: Duration::from_millis(500),
        ..Budget::startup(&|| false)
    };
    let error = inspect_inner(
        &fixture.plan,
        &fixture.command,
        budget,
        Inspection::Readiness,
    )
    .unwrap_err();
    assert_eq!(error.code, "compose_engine_changed");
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("calls")).unwrap(),
        "info --format\ninfo --format\n"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_keeps_up_and_engine_errors_when_the_daemon_changes() {
    let mut fixture = Tool::new();
    fixture.prepare_startup();
    fixture.write("change-engine-after-up", &Value::Null);
    fixture.write("up-fails", &Value::Null);
    let (_stop, requests) = std::sync::mpsc::channel();
    let report = fixture.run_guard(&requests);

    assert_eq!(report.phase, "recovery_required");
    assert!(!report.cleaned);
    assert_eq!(report.issues[0], "compose_failed");
    assert!(report.issues[1].contains("Docker compose up failed"));
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("opaque-test-value")
    );
    assert_eq!(report.issues[2], "compose_engine_changed");
    assert!(report.issues[3].starts_with("compose_engine_changed: Compose startup: `docker info`"));
    let receipt = report.compose.unwrap();
    assert!(!receipt.creation_settled);
    assert!(!receipt.sealed);
    assert!(!fixture.root.join("effects").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_retains_daemon_change_after_a_post_up_probe_times_out() {
    let mut fixture = Tool::new();
    fixture.prepare_startup();
    fixture.write("change-engine-after-up", &Value::Null);
    fixture.write("slow-post-up-engine", &Value::Null);
    let (_stop, requests) = std::sync::mpsc::channel();
    let report = fixture.run_guard(&requests);

    assert_eq!(report.phase, "recovery_required");
    assert_eq!(report.issues[0], "compose_engine_changed");
    assert!(report.issues[1].contains("Compose startup: `docker info`"));
    let receipt = report.compose.unwrap();
    assert!(receipt.creation_settled);
    assert!(!receipt.sealed);
    assert!(receipt.containers.is_empty());
    let calls = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
    assert!(
        calls.ends_with("compose --project-name\ninfo --format\ninfo --format\ninfo --format\n")
    );
    assert!(!fixture.root.join("effects").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_reports_a_stalled_readiness_probe_until_stopped() {
    let mut fixture = Tool::new();
    fixture.prepare_startup();
    fixture.write("slow-monitor-engine", &Value::Null);
    fixture.write("succeed", &Value::Null);
    let (directory, _, _) = fixture.snapshot_recovery();
    let report_path = directory.join("report.json");
    let probe_started = fixture.root.join("slow-engine-started");
    let (stop, requests) = std::sync::mpsc::channel();
    let report = std::thread::scope(|scope| {
        scope.spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !probe_started.exists() {
                assert!(Instant::now() < deadline, "monitoring probe never started");
                std::thread::sleep(Duration::from_millis(10));
            }
            let report: super::super::Report =
                super::super::storage::decode(&std::fs::read(report_path).unwrap()).unwrap();
            stop.send("STOP".into()).unwrap();
            assert_eq!(report.phase, super::super::STARTUP_ENGINE_PROBE_PHASE);
            assert_eq!(report.issues, Vec::<String>::new());
        });
        fixture.run_guard_in(&directory, &requests)
    });

    assert_eq!(report.phase, "cleaned", "{:?}", report.issues);
    assert!(report.cleaned);
    assert_eq!(report.issues, Vec::<String>::new());
    let calls = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
    assert!(calls.contains(
        "volume inspect\ninfo --format\ninfo --format\ncontainer inspect\ncontainer logs\n"
    ));
}

/// Waits for the guard's saved report to satisfy `ready`, failing after ten seconds.
#[cfg(target_os = "macos")]
fn await_report(
    path: &Path,
    ready: impl Fn(&super::super::Report) -> bool,
) -> super::super::Report {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last = None;
    loop {
        if let Ok(bytes) = std::fs::read(path) {
            let report: super::super::Report = super::super::storage::decode(&bytes).unwrap();
            if ready(&report) {
                return report;
            }
            last = Some(report);
        }
        assert!(
            Instant::now() < deadline,
            "guard report never matched: {last:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(target_os = "macos")]
impl Tool {
    /// Runs a ready group's guard while `drive` acts on its saved reports from
    /// another thread with the guard's stop channel. When the guard is still
    /// running ten seconds after `drive` returns or panics, a watchdog stops it,
    /// so a regression fails its assertions instead of hanging. Returns the
    /// final report and whether the watchdog stopped the guard.
    fn run_ready_guard(
        &mut self,
        drive: impl FnOnce(&Path, &std::sync::mpsc::Sender<String>) + Send,
    ) -> (super::super::Report, bool) {
        use std::sync::atomic::{AtomicBool, Ordering};
        self.prepare_startup();
        self.write("succeed", &Value::Null);
        let (directory, _, _) = self.snapshot_recovery();
        let report_path = directory.join("report.json");
        let (stop, requests) = std::sync::mpsc::channel();
        let finished = AtomicBool::new(false);
        let this = &*self;
        std::thread::scope(|scope| {
            let watchdog = scope.spawn(|| {
                let driven = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    await_report(&report_path, |report| report.healthy == Some(true));
                    drive(&report_path, &stop);
                }));
                let deadline = Instant::now() + Duration::from_secs(10);
                while !finished.load(Ordering::SeqCst) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let fired = !finished.load(Ordering::SeqCst);
                if fired {
                    stop.send("STOP".into()).unwrap();
                }
                (driven, fired)
            });
            let report = this.run_guard_in(&directory, &requests);
            finished.store(true, Ordering::SeqCst);
            let (driven, fired) = watchdog.join().unwrap();
            if let Err(panic) = driven {
                std::panic::resume_unwind(panic);
            }
            (report, fired)
        })
    }
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_keeps_a_ready_group_through_a_monitoring_engine_failure() {
    let mut fixture = Tool::new();
    let failure = fixture.root.join("engine-fails-once");
    let (report, watchdog) = fixture.run_ready_guard(|report_path, stop| {
        let ready = await_report(report_path, |report| report.healthy == Some(true));
        assert!(ready.compose.unwrap().healthy_services.contains("db"));
        std::fs::write(&failure, "").unwrap();
        // The failed steady observation leaves the group running and
        // unhealthy, without a recorded issue the manager treats as fatal,
        // and withdraws member readiness so member routes suspend.
        let degraded = await_report(report_path, |report| report.healthy == Some(false));
        assert!(!failure.exists());
        assert_eq!(degraded.phase, "running");
        assert_eq!(degraded.issues, Vec::<String>::new());
        let receipt = degraded.compose.unwrap();
        assert!(receipt.containers.contains_key("container-id"));
        assert!(receipt.healthy_services.is_empty());
        // The next observation restores health and member readiness.
        let recovered = await_report(report_path, |report| report.healthy == Some(true));
        assert_eq!(recovered.phase, "running");
        assert_eq!(recovered.issues, Vec::<String>::new());
        assert!(recovered.compose.unwrap().healthy_services.contains("db"));
        stop.send("STOP".into()).unwrap();
    });

    assert!(!watchdog);
    assert_eq!(report.phase, "cleaned", "{:?}", report.issues);
    assert!(report.cleaned);
    assert_eq!(report.issues, Vec::<String>::new());
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("effects")).unwrap(),
        "container stop\ncontainer rm\nnetwork rm\n"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_follows_a_recreated_member_through_cleanup() {
    use super::super::{Members, OBSERVE_REQUEST, storage};
    let mut fixture = Tool::new();
    let root = fixture.root.path().to_path_buf();
    let mut replacement = fixture.value("container");
    let old = object(&replacement[0], "container").unwrap();
    replacement[0]["Id"] = json!("new-id");
    let new = object(&replacement[0], "container").unwrap();
    let (report, watchdog) = fixture.run_ready_guard(|report_path, stop| {
        let directory = report_path.parent().unwrap();
        let publish = |members: &Members| {
            members.save(directory).unwrap();
            std::fs::write(directory.join(OBSERVE_REQUEST), "").unwrap();
        };
        let model: Value =
            storage::decode(&std::fs::read(directory.join("compose.json")).unwrap()).unwrap();
        let mut members = Members::load(directory).unwrap();
        members.begin(
            "db",
            &model["services"]["db"],
            &[],
            [old.clone()].into_iter(),
            None,
        );
        // Inspections of a container that is being removed can fail repeatedly.
        publish(&members);
        let vanished = root.join("vanished");
        std::fs::write(&vanished, "").unwrap();
        let inspections = || {
            let calls = std::fs::read_to_string(root.join("calls")).unwrap();
            calls.matches("container inspect").count()
        };
        let before = inspections();
        let deadline = Instant::now() + Duration::from_secs(10);
        while inspections() < before + 4 {
            assert!(Instant::now() < deadline, "the guard stopped observing");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_file(&vanished).unwrap();
        let waiting = await_report(report_path, |report| report.healthy == Some(false));
        assert_eq!(waiting.phase, "running", "{:?}", waiting.issues);
        let receipt = waiting.compose.unwrap();
        assert_eq!(receipt.pending["db"], "container not recreated");
        assert!(receipt.containers.contains_key("container-id"));

        // Docker kept the old container, so the group is as it was before.
        publish(&Members::default());
        let kept = await_report(report_path, |report| report.healthy == Some(true));
        assert_eq!(kept.issues, Vec::<String>::new());

        std::fs::write(root.join("container"), replacement.to_string()).unwrap();
        std::fs::write(root.join("containers"), r#"{"ID":"new-id"}"#).unwrap();
        publish(&members);
        await_report(report_path, |report| report.healthy == Some(false));

        members.confirm("db", &new);
        publish(&members);
        let followed = await_report(report_path, |report| report.healthy == Some(true));
        let containers = followed.compose.unwrap().containers;
        assert_eq!(containers.into_keys().collect::<Vec<_>>(), ["new-id"]);
        stop.send("STOP".into()).unwrap();
    });

    assert!(!watchdog);
    assert_eq!(report.phase, "cleaned", "{:?}", report.issues);
    let stopped = std::fs::read_to_string(root.join("last-stop")).unwrap();
    assert!(stopped.ends_with("container stop new-id\n"), "{stopped}");
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_ends_the_group_when_monitoring_observes_a_changed_engine() {
    let mut fixture = Tool::new();
    let engine = fixture.root.join("engine");
    let (report, watchdog) = fixture.run_ready_guard(|_, _| {
        std::fs::write(&engine, r#"{"ID":"replacement-engine"}"#).unwrap();
    });

    // The guard ends on its own. Cleanup refuses to touch resources on an
    // engine other than the recorded one.
    assert!(!watchdog, "{:?}", report.issues);
    assert_eq!(report.phase, "recovery_required", "{:?}", report.issues);
    assert!(!report.cleaned);
    assert_eq!(report.healthy, Some(false));
    assert_eq!(report.issues[0], "compose_engine_changed");
    assert!(
        report.issues[1].starts_with("compose_engine_changed: Compose monitoring: "),
        "{:?}",
        report.issues
    );
    assert!(!fixture.root.join("effects").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_ends_the_group_when_monitoring_finds_a_replaced_docker_executable() {
    use std::os::unix::fs::PermissionsExt;
    let mut fixture = Tool::new();
    let tool = fixture.root.join("tool");
    let replacement = fixture.root.join("tool.replacement");
    let (report, watchdog) = fixture.run_ready_guard(|_, _| {
        // Replace the pinned executable the way an installer does: same
        // path and bytes, new file identity.
        std::fs::write(&replacement, TOOL_SCRIPT).unwrap();
        std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::rename(&replacement, &tool).unwrap();
    });

    // A local refusal is not an unresponsive engine: the first steady
    // observation ends the group under its own code, without the grace run.
    assert!(!watchdog, "{:?}", report.issues);
    assert_eq!(report.issues[0], "compose_executable_changed");
    assert!(
        report.issues[1].starts_with("compose_executable_changed: Compose monitoring: "),
        "{:?}",
        report.issues
    );
    assert_eq!(report.phase, "recovery_required", "{:?}", report.issues);
    assert!(!fixture.root.join("effects").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_seals_inventory_during_cleanup_after_startup_probe_failure() {
    let mut fixture = Tool::new();
    fixture.prepare_startup();
    fixture.plan.model["services"]["cache"] = json!({"image":"fixture-image"});
    fixture.write("engine-fails-after-up", &Value::Null);
    fixture.write("succeed", &Value::Null);
    let (_stop, requests) = std::sync::mpsc::channel();
    let report = fixture.run_guard(&requests);

    assert_eq!(report.phase, "cleaned", "{:?}", report.issues);
    assert!(report.cleaned);
    assert_eq!(report.issues[0], "compose_engine_unavailable");
    assert!(report.issues[1].contains("after two attempts"));
    let receipt = report.compose.unwrap();
    assert!(receipt.creation_settled);
    assert!(receipt.sealed);
    assert!(receipt.containers.contains_key("container-id"));
    assert!(receipt.volumes.contains_key("hub_fixture_data"));
    assert!(!covers(&fixture.plan, &receipt));
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("effects")).unwrap(),
        "container stop\ncontainer rm\nnetwork rm\n"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_records_post_up_inventory_failure_before_cleanup() {
    let mut fixture = Tool::new();
    fixture.prepare_startup();
    fixture.write("inventory-fails-after-up", &Value::Null);
    fixture.write("succeed", &Value::Null);
    let (_stop, requests) = std::sync::mpsc::channel();
    let report = fixture.run_guard(&requests);

    assert_eq!(report.phase, "cleaned", "{:?}", report.issues);
    assert!(report.cleaned);
    assert_eq!(report.issues[0], "compose_failed");
    assert!(report.issues[1].starts_with("compose_failed: Compose startup: Docker container ls"));
    assert!(report.compose.unwrap().sealed);
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_cancellation_during_preflight_records_a_clean_stop() {
    let mut fixture = Tool::new();
    let pending = fixture.root.join("slow-engine-once");
    std::fs::write(&pending, "").unwrap();
    let (stop, requests) = std::sync::mpsc::channel();
    let report = std::thread::scope(|scope| {
        scope.spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while pending.exists() {
                assert!(Instant::now() < deadline, "preflight probe never started");
                std::thread::sleep(Duration::from_millis(10));
            }
            stop.send("STOP".into()).unwrap();
        });
        fixture.run_guard(&requests)
    });

    assert_eq!(report.phase, "cleaned");
    assert!(report.cleaned);
    assert!(report.compose.is_none());
    assert_eq!(report.issues, Vec::<String>::new());
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("calls")).unwrap(),
        "info --format\n"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn compose_guard_preflight_failure_records_the_startup_phase() {
    let mut fixture = Tool::new();
    fixture.write("engine-fails", &Value::Null);
    let (_stop, requests) = std::sync::mpsc::channel();
    let report = fixture.run_guard(&requests);

    assert_eq!(report.phase, "failed");
    assert!(report.cleaned);
    assert!(report.compose.is_none());
    assert_eq!(report.issues[0], "compose_engine_unavailable");
    assert!(
        report.issues[1].starts_with("compose_engine_unavailable: Compose startup: `docker info`")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn capture_engine_verification_honors_its_remaining_budget() {
    let fixture = Tool::new();
    std::fs::write(fixture.root.join("slow-engine"), "").unwrap();
    let error = fixture
        .plan
        .engine_with_timeout(&fixture.command, std::time::Duration::from_millis(50))
        .unwrap_err();
    assert_eq!(error.code, "compose_engine_unavailable");
    assert!(error.message.contains("deadline_ms=50"));
}

#[cfg(target_os = "macos")]
struct Tool {
    root: assert_fs::TempDir,
    plan: Plan,
    command: Command,
}

#[cfg(target_os = "macos")]
const TOOL_SCRIPT: &str = r#"#!/bin/sh
printf '%s\n' "$3 $4" >> "$FIXTURE/calls"
case "$*" in
  *volume=*) cat "$FIXTURE/users" 2>/dev/null; exit 0 ;;
esac
case "$3 $4" in
  'fixture ') cat "$FIXTURE/context" ;;
  'info --format')
    if [ -e "$FIXTURE/slow-engine-once" ]; then
      rm "$FIXTURE/slow-engine-once"
      : > "$FIXTURE/slow-engine-started"
      exec sleep 30
    fi
    if [ -e "$FIXTURE/engine-fails" ]; then
      printf 'DOCKER_TOKEN=private fixture output\n' >&2
      exit 7
    fi
    if [ -e "$FIXTURE/engine-fails-once" ]; then
      rm "$FIXTURE/engine-fails-once"
      exit 7
    fi
    if [ -e "$FIXTURE/created" ]; then
      if [ -e "$FIXTURE/engine-fails-after-up" ]; then
        mv "$FIXTURE/engine-fails-after-up" "$FIXTURE/engine-fails-once"
        exit 7
      fi
    fi
    [ ! -e "$FIXTURE/slow-engine" ] || sleep 30
    cat "$FIXTURE/engine" ;;
  'image inspect') printf '%s' '[{"Id":"fixture-image","Config":{"Healthcheck":{"Test":["CMD","true"]}}}]' ;;
  'compose --project-name')
    [ "${12}" = up ] || exit 9
    cat "$FIXTURE/created-containers" > "$FIXTURE/containers"
    cat "$FIXTURE/created-networks" > "$FIXTURE/networks"
    : > "$FIXTURE/created"
    if [ -e "$FIXTURE/change-engine-after-up" ]; then
      printf '%s' '{"ID":"replacement-engine"}' > "$FIXTURE/engine"
    fi
    if [ -e "$FIXTURE/slow-post-up-engine" ]; then
      : > "$FIXTURE/slow-engine-once"
    fi
    if [ -e "$FIXTURE/up-fails" ]; then
      printf 'opaque-test-value\n' >&2
      exit 7
    fi ;;
  'container ls')
    if [ -e "$FIXTURE/created" ] && [ -e "$FIXTURE/inventory-fails-after-up" ]; then
      rm "$FIXTURE/inventory-fails-after-up"
      exit 7
    fi
    cat "$FIXTURE/containers" ;;
  'network ls') cat "$FIXTURE/networks" ;;
  'volume ls')
    case "$6" in
      name=*) [ ! -f "$FIXTURE/named-volumes" ] || { cat "$FIXTURE/named-volumes"; exit; } ;;
    esac
    cat "$FIXTURE/volumes" ;;
  'container inspect')
    if [ -z "$6" ] && [ -f "$FIXTURE/container-$5" ]; then cat "$FIXTURE/container-$5";
    else cat "$FIXTURE/container"; fi
    [ ! -e "$FIXTURE/vanished" ] || exit 1 ;;
  'container logs')
    printf 'application output\n'
    printf 'application error\n' >&2
    [ ! -e "$FIXTURE/log-failure" ] || exit 7 ;;
  'network inspect')
    if [ -z "$6" ] && [ -f "$FIXTURE/network-$5" ]; then cat "$FIXTURE/network-$5";
    else cat "$FIXTURE/network"; fi ;;
  'volume inspect')
    if [ -e "$FIXTURE/created" ] && [ -e "$FIXTURE/slow-monitor-engine" ]; then
      mv "$FIXTURE/slow-monitor-engine" "$FIXTURE/slow-engine-once"
    fi
    cat "$FIXTURE/volume" ;;
  'container unpause')
    printf '%s\n' "$3 $4" >> "$FIXTURE/effects"
    [ -e "$FIXTURE/succeed" ] || exit 7 ;;
  'container stop'|'container rm'|'network rm'|'volume rm')
    printf '%s\n' "$3 $4" >> "$FIXTURE/effects"
    printf '%s\n' "$*" > "$FIXTURE/last-$4"
    [ "$4" != stop ] || [ ! -e "$FIXTURE/slow-stop" ] || sleep 4
    [ -e "$FIXTURE/succeed" ] || exit 7
    [ -e "$FIXTURE/sticky" ] || : > "$FIXTURE/$3s" ;;
  *) exit 9 ;;
esac
"#;

#[cfg(target_os = "macos")]
impl Tool {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root = assert_fs::TempDir::new_in("/private/tmp").unwrap();
        let executable = root.join("tool");
        std::fs::write(&executable, TOOL_SCRIPT).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let labels = json!({(OWNER):"owner",(GENERATION):"generation","com.docker.compose.project":"hub_fixture","com.docker.compose.service":"db"});
        let fixture = Self {
            plan: Plan {
                member_health: BTreeSet::new(),
                source: None,
                snapshots: None,
                snapshot_digests: BTreeMap::new(),
                engine: "engine".into(),
                require_health: true,
                selected_health: BTreeSet::new(),
                adaptations: BTreeSet::new(),
                startup_timeout_ms: None,
                endpoint: "unix:///fixture.sock".into(),
                context: "fixture".into(),
                directory: root.path().into(),
                project: "hub_fixture".into(),
                owner: "owner".into(),
                generation: "generation".into(),
                inputs: Vec::new(),
                deferred: BTreeSet::new(),
                replacing: BTreeSet::new(),
                volumes: BTreeMap::new(),
                model: json!({"services":{"db":{"networks":{"default":null}}},"networks":{"default":{"name":"hub_fixture_default"}},"volumes":{"data":{"name":"hub_fixture_data"}}}),
            },
            command: Command {
                executable: crate::execution::process::plan::executable_receipt(&executable)
                    .unwrap(),
                arguments: Vec::new(),
                cwd: crate::workspaces::storage::binding(root.path()).unwrap(),
                environment: BTreeMap::from([
                    ("FIXTURE".into(), root.path().to_string_lossy().into()),
                    ("PATH".into(), "/usr/bin:/bin".into()),
                ]),
                program: None,
                sandbox: None,
            },
            root,
        };
        fixture.write("engine", &json!({"ID":"engine"}));
        fixture.write(
            "context",
            &json!([{"Endpoints":{"docker":{"Host":"unix:///fixture.sock"}}}]),
        );
        for (file, row) in [
            ("containers", json!({"ID":"container-id"})),
            ("networks", json!({"ID":"network-id"})),
            ("volumes", json!({"Name":"hub_fixture_data"})),
        ] {
            fixture.write(file, &row);
        }
        fixture.write("container", &json!([{"Id":"container-id","Name":"/hub_fixture-db-1","Created":"created","Config":{"Labels":labels},"State":{"Running":true,"Health":{"Status":"healthy"}},"NetworkSettings":{"Networks":{"hub_fixture_default":{}},"Ports":{}}}]));
        fixture.write("network", &json!([{"Id":"network-id","Name":"hub_fixture_default","Created":"created","Labels":labels,"Driver":"bridge","Options":{},"Containers":{}}]));
        fixture.write("volume", &json!([{"Name":"hub_fixture_data","CreatedAt":"created","Labels":labels,"Driver":"local","Options":{}}]));
        fixture
    }
    fn write(&self, file: &str, value: &Value) {
        std::fs::write(self.root.join(file), serde_json::to_vec(value).unwrap()).unwrap();
    }
    fn value(&self, file: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.root.join(file)).unwrap()).unwrap()
    }

    fn prepare_startup(&mut self) {
        self.plan.model["services"]["db"]["image"] = json!("fixture-image");
        let volume = object(&self.value("volume")[0], "volume").unwrap();
        self.plan.volumes.insert(volume.id.clone(), volume);
        for (name, created) in [
            ("containers", "created-containers"),
            ("networks", "created-networks"),
        ] {
            std::fs::rename(self.root.join(name), self.root.join(created)).unwrap();
            std::fs::write(self.root.join(name), "").unwrap();
        }
    }

    fn run_guard(&mut self, requests: &std::sync::mpsc::Receiver<String>) -> super::super::Report {
        let (directory, _, _) = self.snapshot_recovery();
        self.run_guard_in(&directory, requests)
    }

    fn run_guard_in(
        &self,
        directory: &Path,
        requests: &std::sync::mpsc::Receiver<String>,
    ) -> super::super::Report {
        use crate::execution::process::{model, native};
        use crate::workspaces::storage;
        let plan: model::Plan = storage::decode(
            &storage::read(&directory.parent().unwrap().join("plan.json")).unwrap(),
        )
        .unwrap();
        let guard = native::identity(std::process::id()).unwrap().unwrap();
        let mut report: model::Report = serde_json::from_value(json!({
            "generation_id":self.plan.generation,"service":"infra","guard":guard,
            "phase":"authorized","application":null,"members":[],"exit_code":null,
            "signal":null,"healthy":null,"cleaned":false,"issues":[]
        }))
        .unwrap();
        super::super::run(
            &plan.services["infra"],
            None,
            directory,
            &mut report,
            requests,
            &std::sync::atomic::AtomicBool::new(false),
            None,
        )
        .unwrap();
        let saved: model::Report =
            storage::decode(&storage::read(&directory.join("report.json")).unwrap()).unwrap();
        assert_eq!(saved, report);
        saved
    }

    fn snapshot_recovery(
        &mut self,
    ) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        use crate::execution::process::model::GenerationReceipt;
        use crate::execution::process::plan;
        use crate::workspaces::storage;
        let store = storage::Store::open(&self.root.join("state")).unwrap();
        let data = store.root.join("workspaces/workspace");
        let generation = data.join("generations").join(&self.plan.generation);
        for directory in [
            data.clone(),
            data.join("config"),
            data.join("data"),
            data.join("cache"),
            data.join("generations"),
            generation.clone(),
            generation.join(".tmp"),
            generation.join("infra"),
        ] {
            storage::directory(&directory).unwrap();
        }
        let snapshots = data.join("private-inputs");
        storage::directory(&snapshots).unwrap();
        let source = self.root.join("source-token");
        std::fs::write(&source, "fixture secret").unwrap();
        self.plan.model["secrets"] = json!({"token":{"file":source}});
        self.plan.model["services"]["db"]["secrets"] = json!(["token"]);
        super::super::inputs::snapshot(
            &mut self.plan,
            &storage::binding(&data).unwrap(),
            &snapshots,
        )
        .unwrap();
        self.plan.snapshots = Some(storage::binding(&snapshots).unwrap());
        let frozen: crate::execution::process::model::Plan = serde_json::from_value(json!({
            "version":3,"root_id":store.root_id,"workspace_id":"workspace","generation_id":self.plan.generation,"checkout":self.command.cwd,
            "services":{"infra":{"compose":self.plan,"command":self.command,"job":false,"dependencies":{},"probe":{"kind":"compose"},"deadline_ms":1000}}
        })).unwrap();
        let receipt = GenerationReceipt {
            root_id: store.root_id.clone(),
            workspace_id: "workspace".into(),
            generation_id: self.plan.generation.clone(),
            plan_digest: crate::execution::process::digest(&frozen).unwrap(),
            root: storage::binding(&store.root).unwrap(),
            data: storage::binding(&data).unwrap(),
            directory: storage::binding(&generation).unwrap(),
            services: BTreeMap::from([(
                "infra".into(),
                storage::binding(&generation.join("infra")).unwrap(),
            )]),
            paths: {
                let mut paths = plan::owned_paths(&data).unwrap();
                paths.insert(
                    "tmp".into(),
                    storage::binding(&generation.join(".tmp")).unwrap(),
                );
                paths
            },
        };
        storage::atomic(
            &generation.join("plan.json"),
            &storage::encode(&frozen).unwrap(),
        )
        .unwrap();
        storage::atomic(
            &generation.join("owner.json"),
            &storage::encode(&receipt).unwrap(),
        )
        .unwrap();
        (generation.join("infra"), source, snapshots)
    }
    /// Replaces the single-object group with `size` healthy services, networks
    /// and volumes, all owned by this generation.
    fn scale(&mut self, size: usize) {
        let mut services = serde_json::Map::new();
        let mut networks = serde_json::Map::new();
        let mut volumes = serde_json::Map::new();
        let (mut containers, mut network_values, mut volume_values) =
            (Vec::new(), Vec::new(), Vec::new());
        for index in 0..size {
            let service = format!("s{index}");
            let labels = json!({(OWNER):"owner",(GENERATION):"generation","com.docker.compose.project":"hub_fixture","com.docker.compose.service":service});
            services.insert(service.clone(), json!({"networks":{"default":null}}));
            containers.push(json!({"Id":format!("c{index}"),"Name":format!("/hub_fixture-{service}-1"),"Created":"created","Config":{"Labels":labels},"State":{"Running":true,"Health":{"Status":"healthy"}},"NetworkSettings":{"Networks":{"hub_fixture_default":{}},"Ports":{}}}));
            let (key, network) = if index == 0 {
                ("default".to_owned(), "hub_fixture_default".to_owned())
            } else {
                (format!("n{index}"), format!("hub_fixture_n{index}"))
            };
            networks.insert(key, json!({"name":network}));
            network_values.push(json!({"Id":format!("net{index}"),"Name":network,"Created":"created","Labels":labels,"Driver":"bridge","Options":{},"Containers":{}}));
            let volume = format!("hub_fixture_v{index}");
            volumes.insert(format!("v{index}"), json!({"name":volume}));
            volume_values.push(json!({"Name":volume,"CreatedAt":"created","Labels":labels,"Driver":"local","Options":{}}));
        }
        self.plan.model = json!({"services":services,"networks":networks,"volumes":volumes});
        // Listings carry each inspected object's identity, one JSON row per line.
        let listing = |file: &str, values: &[Value], from: &str, to: &str| {
            let rows: Vec<_> = values
                .iter()
                .map(|value| json!({ (to): value[from] }).to_string())
                .collect();
            std::fs::write(self.root.join(file), rows.join("\n") + "\n").unwrap();
        };
        listing("containers", &containers, "Id", "ID");
        listing("networks", &network_values, "Id", "ID");
        listing("volumes", &volume_values, "Name", "Name");
        self.write("container", &Value::Array(containers));
        self.write("network", &Value::Array(network_values));
        self.write("volume", &Value::Array(volume_values));
    }
    /// Takes the Docker calls recorded since the last call, as `kind verb` lines.
    fn calls(&self) -> Vec<String> {
        let path = self.root.join("calls");
        let calls = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        calls.lines().map(str::to_owned).collect()
    }
}

#[cfg(target_os = "macos")]
#[test]
fn one_observation_spawns_one_docker_call_per_object_kind_at_any_group_size() {
    let expected = [
        "info --format",
        "container ls",
        "container inspect",
        "network ls",
        "network inspect",
        "volume ls",
        "volume inspect",
    ];
    for size in [1, 3, 48] {
        let mut fixture = Tool::new();
        fixture.scale(size);
        let (receipt, healthy) = inspect(&fixture.plan, &fixture.command).unwrap();
        assert!(healthy, "{size}");
        assert_eq!(receipt.containers.len(), size);
        assert_eq!(receipt.networks.len(), size);
        assert_eq!(receipt.volumes.len(), size);
        assert_eq!(fixture.calls(), expected, "{size}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn batched_inspection_refuses_partial_or_substituted_results() {
    let mut fixture = Tool::new();
    fixture.scale(3);
    let complete = fixture.value("container");
    // An object removed between listing and inspection fails Docker's call.
    std::fs::write(fixture.root.join("vanished"), "").unwrap();
    assert_eq!(
        inspect(&fixture.plan, &fixture.command).unwrap_err().code,
        "compose_failed"
    );
    std::fs::remove_file(fixture.root.join("vanished")).unwrap();
    let mut omitted = complete.clone();
    omitted.as_array_mut().unwrap().pop();
    let mut repeated = complete.clone();
    repeated[2] = complete[1].clone();
    let mut substituted = complete.clone();
    substituted[2]["Id"] = json!("unlisted");
    let mut extra = complete.clone();
    extra.as_array_mut().unwrap().push(json!({"Id":"unlisted"}));
    for changed in [omitted, repeated, substituted, extra, json!({})] {
        fixture.write("container", &changed);
        assert_eq!(
            inspect(&fixture.plan, &fixture.command).unwrap_err().code,
            "compose_output",
            "{changed}"
        );
    }
    // Listing order does not depend on Docker's response order.
    let mut reversed = complete.clone();
    reversed.as_array_mut().unwrap().reverse();
    fixture.write("container", &reversed);
    let (receipt, healthy) = inspect(&fixture.plan, &fixture.command).unwrap();
    assert!(healthy);
    assert_eq!(receipt.containers.len(), 3);
    assert!(!fixture.root.join("effects").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn inspection_refuses_unplanned_live_effects_and_malformed_tool_responses() {
    let fixture = Tool::new();
    assert!(inspect(&fixture.plan, &fixture.command).unwrap().1);
    for (file, pointer, value, code) in [
        (
            "container",
            "/0/Config/Labels/io.canonic.hub.owner",
            json!("foreign"),
            "compose_foreign_resource",
        ),
        (
            "container",
            "/0/Config/Labels/com.docker.compose.service",
            Value::Null,
            "compose_output",
        ),
        (
            "container",
            "/0/Config/Labels/com.docker.compose.service",
            json!("unplanned"),
            "compose_foreign_resource",
        ),
        (
            "container",
            "/0/Name",
            json!("/replacement"),
            "compose_foreign_resource",
        ),
        (
            "container",
            "/0/NetworkSettings/Networks",
            json!({"foreign":{}}),
            "compose_foreign_membership",
        ),
        (
            "network",
            "/0/Options",
            json!({"device":"/host"}),
            "compose_foreign_resource",
        ),
        (
            "volume",
            "/0/Driver",
            json!("foreign"),
            "compose_foreign_resource",
        ),
        (
            "volume",
            "/0/Options",
            json!({"device":"/host"}),
            "compose_foreign_resource",
        ),
    ] {
        let original = fixture.value(file);
        let mut changed = original.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        fixture.write(file, &changed);
        assert_eq!(
            inspect(&fixture.plan, &fixture.command).unwrap_err().code,
            code,
            "{pointer}"
        );
        fixture.write(file, &original);
    }
    let original = fixture.value("container");
    let mut missing = original.clone();
    missing[0]["Config"]["Labels"]
        .as_object_mut()
        .unwrap()
        .remove("com.docker.compose.service");
    fixture.write("container", &missing);
    assert_eq!(
        inspect(&fixture.plan, &fixture.command).unwrap_err().code,
        "compose_foreign_resource"
    );
    fixture.write("container", &original);
    for (file, value) in [("containers", json!({})), ("container", json!([]))] {
        let original = fixture.value(file);
        fixture.write(file, &value);
        assert_eq!(
            inspect(&fixture.plan, &fixture.command).unwrap_err().code,
            "compose_output"
        );
        fixture.write(file, &original);
    }
    std::fs::write(fixture.root.join("containers"), "invalid-json").unwrap();
    assert_eq!(
        inspect(&fixture.plan, &fixture.command).unwrap_err().code,
        "compose_output"
    );
    assert!(!fixture.root.join("effects").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn cleanup_journals_before_effects_and_aggregates_independent_failures() {
    let fixture = Tool::new();
    let (mut saved, _) = inspect(&fixture.plan, &fixture.command).unwrap();
    saved.creation_settled = true;
    assert_eq!(
        cleanup(
            &fixture.plan,
            &fixture.command,
            &mut saved,
            &|_| Err(Error::new("journal_failed", "fixture")),
            false
        )
        .unwrap_err()
        .code,
        "journal_failed"
    );
    assert!(!fixture.root.join("effects").exists());
    let flushed = std::cell::Cell::new(false);
    let error = cleanup(
        &fixture.plan,
        &fixture.command,
        &mut saved,
        &|receipt| {
            assert!(receipt.creation_settled);
            assert_eq!(receipt.containers.len(), 1);
            assert_eq!(receipt.volumes.len(), 1);
            flushed.set(true);
            Ok(())
        },
        false,
    )
    .unwrap_err();
    assert!(flushed.get());
    assert_eq!(error.code, "compose_cleanup");
    // Each failure keeps Docker's own outcome, not only its code.
    for failure in ["Docker container stop failed", "Docker network rm failed"] {
        assert!(
            error
                .message
                .contains(&format!("compose_failed: {failure}")),
            "{}",
            error.message
        );
    }
    assert_eq!(error.message.matches("exit_code=Some(7)").count(), 2);
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("effects")).unwrap(),
        "container stop\nnetwork rm\n"
    );
    for file in ["containers", "networks", "volumes"] {
        std::fs::write(fixture.root.join(file), "").unwrap();
    }
    let mut unknown = Receipt {
        engine: "engine".into(),
        ..Receipt::default()
    };
    assert_eq!(
        cleanup(
            &fixture.plan,
            &fixture.command,
            &mut unknown,
            &|_| Ok(()),
            false
        )
        .unwrap_err()
        .code,
        "compose_creation_unknown"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn cleanup_verifies_the_engine_once_per_pass_at_any_group_size() {
    let mut fixture = Tool::new();
    fixture.scale(13);
    for (index, container) in fixture
        .value("container")
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        fixture.write(&format!("container-c{index}"), &json!([container]));
    }
    for (index, network) in fixture
        .value("network")
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        fixture.write(&format!("network-net{index}"), &json!([network]));
    }
    std::fs::write(fixture.root.join("succeed"), "").unwrap();
    let (mut saved, _) = inspect(&fixture.plan, &fixture.command).unwrap();
    fixture.calls();
    cleanup(
        &fixture.plan,
        &fixture.command,
        &mut saved,
        &|_| Ok(()),
        false,
    )
    .unwrap();
    let calls = fixture.calls();
    assert_eq!(
        calls.iter().filter(|call| *call == "info --format").count(),
        1,
        "{calls:?}"
    );
    let effects = std::fs::read_to_string(fixture.root.join("effects")).unwrap();
    for effect in ["container stop", "container rm", "network rm"] {
        assert_eq!(effects.lines().filter(|line| *line == effect).count(), 13);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn compose_recovery_retains_secret_copies_on_failure_and_deletes_them_after_verified_cleanup() {
    let mut fixture = Tool::new();
    let (directory, source, snapshots) = fixture.snapshot_recovery();
    let (mut receipt, _) = inspect(&fixture.plan, &fixture.command).unwrap();
    receipt.creation_settled = true;
    let mut report: crate::execution::process::model::Report = serde_json::from_value(json!({
        "generation_id":"generation","service":"infra","guard":{"pid":0,"birth_seconds":0,"birth_micros":0},
        "phase":"recovery_required","application":null,"members":[],"exit_code":null,"signal":null,"healthy":false,"cleaned":false,"issues":[],"compose":receipt
    })).unwrap();
    let result = super::super::recover(
        &fixture.plan,
        &fixture.command,
        &fixture.command.cwd.path,
        &mut report,
        &directory,
        false,
    );
    assert_eq!(result.unwrap_err().code, "compose_cleanup");
    assert!(!report.cleaned);
    assert_eq!(
        std::fs::read_to_string(snapshots.join("resource-1")).unwrap(),
        "fixture secret"
    );
    std::fs::write(fixture.root.join("succeed"), "").unwrap();
    // Driver recovery marks the native process family cleaned before handing
    // the still-receipted Docker resources to Compose recovery.
    report.cleaned = true;
    super::super::storage::atomic(&directory.join("stdout.log"), b"before recovery\n").unwrap();
    super::super::recover(
        &fixture.plan,
        &fixture.command,
        &fixture.command.cwd.path,
        &mut report,
        &directory,
        false,
    )
    .unwrap();
    assert!(report.cleaned);
    assert!(
        std::fs::read_to_string(directory.join("stdout.log"))
            .unwrap()
            .contains("application output")
    );
    assert!(!snapshots.exists());
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "fixture secret");
    assert_eq!(report.compose.as_ref().unwrap().volumes.len(), 1);
    super::super::recover(
        &fixture.plan,
        &fixture.command,
        &fixture.command.cwd.path,
        &mut report,
        &directory,
        false,
    )
    .unwrap();
    assert!(!snapshots.exists());
}

/// A new generation's plan that runs `compose` as its `infra` service.
#[cfg(target_os = "macos")]
fn workspace_plan(
    fixture: &Tool,
    compose: &super::super::Plan,
) -> crate::execution::process::model::Plan {
    serde_json::from_value(json!({
        "version":3,"root_id":"root","workspace_id":"workspace","generation_id":"new-generation","checkout":fixture.command.cwd,
        "services":{"infra":{"compose":compose,"command":fixture.command,"job":false,"dependencies":{},"probe":{"kind":"compose"},"deadline_ms":1000}}
    }))
    .unwrap()
}

#[cfg(target_os = "macos")]
#[test]
fn a_bind_source_that_a_dependency_command_created_is_not_a_changed_input() {
    let fixture = Tool::new();
    let source = fixture.root.join("prepared");
    std::fs::create_dir(&source).unwrap();
    let mut started = fixture.plan.clone();
    started.deferred.insert(super::super::DeferredBind {
        path: source.clone(),
        root: fixture.root.to_path_buf(),
        commands: vec!["prepare".into()],
    });
    let mut incoming = fixture.plan.clone();
    super::super::resolve::pin(&mut incoming, &source, fixture.root.path()).unwrap();
    let admitted = workspace_plan(&fixture, &started);
    let mut planned = workspace_plan(&fixture, &incoming);
    assert_ne!(json!(planned), json!(admitted));
    super::super::keep_admitted_results(&mut planned, &admitted);
    assert_eq!(json!(planned), json!(admitted));
}

#[cfg(target_os = "macos")]
#[test]
fn retained_data_requires_consistent_creation_and_engine_receipts() {
    let fixture = Tool::new();
    let (receipt, _) = inspect(&fixture.plan, &fixture.command).unwrap();
    let history = |receipt: Receipt| -> crate::execution::process::model::Run {
        serde_json::from_value(json!({
            "id":"old-generation","workspace_id":"workspace","operation_id":"operation","manager_id":"manager",
            "plan_path":"/unused","plan_digest":"digest","inputs_digest":"digest","environment_digest":"digest","environment_keys":[],
            "state":"stopped","stop_requested":false,"failure":null,"cleanup_errors":[],"storage":null,
            "services":{"infra":{"guard":null,"phase":"stopped","report":{
                "compose":receipt,"generation_id":"old-generation","service":"infra","guard":{"pid":0,"birth_seconds":0,"birth_micros":0},
                "phase":"cleaned","application":null,"members":[],"exit_code":null,"signal":null,"healthy":false,"cleaned":true,"issues":[]
            }}}
        })).unwrap()
    };
    let mut plan = workspace_plan(&fixture, &fixture.plan);
    let admitted = plan.clone();
    super::super::retain_volumes(&mut plan, [history(receipt.clone())].iter(), &[]).unwrap();
    assert_eq!(
        plan.services["infra"].compose.as_ref().unwrap().volumes,
        receipt.volumes
    );
    // Volumes a live generation created after admission are not changed inputs.
    let mut reused = plan.clone();
    super::super::keep_admitted_results(&mut reused, &admitted);
    assert_eq!(json!(reused), json!(admitted));
    let mut changed = receipt.clone();
    changed.engine = "replacement-engine".into();
    assert_eq!(
        super::super::retain_volumes(&mut plan, [history(changed)].iter(), &[])
            .unwrap_err()
            .code,
        "compose_engine_changed"
    );
    let mut changed = receipt.clone();
    changed.volumes.values_mut().next().unwrap().created = "replacement-volume".into();
    assert_eq!(
        super::super::retain_volumes(&mut plan, [history(changed.clone())].iter(), &[])
            .unwrap_err()
            .code,
        "compose_volume_changed"
    );
    // A reset volume's old receipt is skipped, so its replacement is retained instead.
    let released: Vec<_> = receipt
        .volumes
        .values()
        .map(|object| super::super::Released {
            engine: "engine".into(),
            object: object.clone(),
        })
        .collect();
    let mut fresh = plan.clone();
    fresh
        .services
        .get_mut("infra")
        .unwrap()
        .compose
        .as_mut()
        .unwrap()
        .volumes
        .clear();
    let mut renamed = fresh.clone();
    renamed
        .services
        .get_mut("infra")
        .unwrap()
        .compose
        .as_mut()
        .unwrap()
        .project = "acme_fixture".into();
    let error = super::super::retain_volumes(&mut renamed, [history(receipt.clone())].iter(), &[])
        .unwrap_err();
    assert_eq!(error.code, "compose_project_changed");
    assert_eq!(error.context["volume_names"], json!(["hub_fixture_data"]));
    assert!(error.message.contains("hub_fixture_data"));
    super::super::retain_volumes(&mut renamed, [history(receipt.clone())].iter(), &released)
        .unwrap();
    assert!(
        renamed.services["infra"]
            .compose
            .as_ref()
            .unwrap()
            .volumes
            .is_empty()
    );
    super::super::retain_volumes(
        &mut fresh,
        [history(receipt.clone()), history(changed.clone())].iter(),
        &released,
    )
    .unwrap();
    assert_eq!(
        fresh.services["infra"].compose.as_ref().unwrap().volumes,
        changed.volumes
    );
    let mut unresolved = fixture.plan;
    unresolved.engine.clear();
    assert_eq!(
        unresolved.engine(&fixture.command).unwrap_err().code,
        "compose_plan"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn final_reinspection_refuses_changed_objects_without_effects() {
    let fixture = Tool::new();
    let (receipt, _) = inspect(&fixture.plan, &fixture.command).unwrap();
    let mut container = receipt.containers.values().next().unwrap().clone();
    container.created = "stale-creation".into();
    assert_eq!(
        remove_container(
            &fixture.plan,
            &fixture.command,
            &container,
            &mut Budget::cleanup()
        )
        .unwrap_err()
        .code,
        "compose_receipt_mismatch"
    );
    let mut network = receipt.networks.values().next().unwrap().clone();
    network.created = "stale-creation".into();
    assert_eq!(
        remove_network(&fixture.plan, &fixture.command, &network, Budget::cleanup())
            .unwrap_err()
            .code,
        "compose_foreign_membership"
    );
    let row = serde_json::to_string(&json!({"ID":"id"})).unwrap() + "\n";
    std::fs::write(fixture.root.join("containers"), row.repeat(257)).unwrap();
    assert_eq!(
        inspect(&fixture.plan, &fixture.command).unwrap_err().code,
        "compose_capacity"
    );
    std::fs::write(fixture.root.join("containers"), [0xff]).unwrap();
    assert_eq!(
        inspect(&fixture.plan, &fixture.command).unwrap_err().code,
        "compose_output"
    );
    assert!(!fixture.root.join("effects").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn removal_waits_out_the_containers_own_stop_grace_period() {
    let fixture = Tool::new();
    let (receipt, _) = inspect(&fixture.plan, &fixture.command).unwrap();
    let object = receipt.containers.values().next().unwrap();
    let mut container = fixture.value("container");
    container[0]["Config"]["StopTimeout"] = json!(60);
    fixture.write("container", &container);
    for file in ["succeed", "slow-stop"] {
        std::fs::write(fixture.root.join(file), "").unwrap();
    }
    // The stop outlasts the limit on one Docker call.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut budget = Budget {
        deadline: Some(deadline),
        call: Duration::from_secs(3),
        ..Budget::OBSERVATION
    };
    remove_container(&fixture.plan, &fixture.command, object, &mut budget).unwrap();
    assert_eq!(budget.deadline, Some(deadline + Duration::from_secs(60)));
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("last-stop")).unwrap(),
        "--host unix:///fixture.sock container stop container-id\n"
    );
    for (configured, grace) in [
        (Value::Null, DEFAULT_GRACE),
        (json!(0), Duration::ZERO),
        (json!(90), Duration::from_secs(90)),
        (json!(-1), MAX_GRACE),
        (json!(86_400), MAX_GRACE),
    ] {
        let container = json!({"Config":{"StopTimeout":configured}});
        assert_eq!(stop_grace(&container), grace, "{container}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn explicit_settlement_requires_removal_and_an_empty_final_inventory() {
    let fixture = Tool::new();
    // The db container was never acknowledged: only the network exists.
    std::fs::write(fixture.root.join("containers"), "").unwrap();
    std::fs::write(fixture.root.join("succeed"), "").unwrap();
    std::fs::write(fixture.root.join("sticky"), "").unwrap();
    let unknown = || Receipt {
        engine: "engine".into(),
        ..Receipt::default()
    };
    let mut receipt = unknown();
    assert_eq!(
        cleanup(
            &fixture.plan,
            &fixture.command,
            &mut receipt,
            &|_| Ok(()),
            false
        )
        .unwrap_err()
        .code,
        "compose_creation_unknown"
    );
    // Objects that survive removal keep creation unknown even when settling.
    let mut receipt = unknown();
    assert_eq!(
        cleanup(
            &fixture.plan,
            &fixture.command,
            &mut receipt,
            &|_| Ok(()),
            true
        )
        .unwrap_err()
        .code,
        "compose_creation_unknown"
    );
    assert!(!receipt.creation_settled);
    std::fs::remove_file(fixture.root.join("sticky")).unwrap();
    let mut receipt = unknown();
    let settled = std::cell::Cell::new(false);
    cleanup(
        &fixture.plan,
        &fixture.command,
        &mut receipt,
        &|saved| {
            settled.set(saved.creation_settled && saved.sealed);
            Ok(())
        },
        true,
    )
    .unwrap();
    assert!(settled.get() && receipt.creation_settled);
    assert_eq!(receipt.networks.len(), 1);
    assert!(
        std::fs::read_to_string(fixture.root.join("effects"))
            .unwrap()
            .ends_with("network rm\n")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn retained_volume_reset_requires_the_exact_unused_identity() {
    let mut fixture = Tool::new();
    fixture.plan.project = "acme_fixture".into();
    let name = "acme_fixture_data";
    fixture.plan.model["volumes"]["data"]["name"] = json!(name);
    let mut inspection = fixture.value("volume");
    inspection[0]["Name"] = json!(name);
    inspection[0]["Labels"]["com.docker.compose.project"] = json!(fixture.plan.project);
    fixture.write("volume", &inspection);
    fixture.write("volumes", &json!({"Name":name}));
    let volume = object(&inspection[0], "volume").unwrap();
    let checkout = fixture.root.path();
    std::fs::write(fixture.root.join("users"), "{\"ID\":\"user\"}\n").unwrap();
    assert_eq!(
        observe_volume(&fixture.plan, &fixture.command, checkout, &volume)
            .unwrap_err()
            .code,
        "compose_volume_in_use"
    );
    std::fs::write(fixture.root.join("users"), "").unwrap();
    assert!(observe_volume(&fixture.plan, &fixture.command, checkout, &volume).unwrap());
    let mut replaced = volume.clone();
    replaced.created = "replacement".into();
    assert_eq!(
        remove_volume(&fixture.plan, &fixture.command, checkout, &replaced)
            .unwrap_err()
            .code,
        "compose_volume_changed"
    );
    // A substring match is another volume, so the exact name is absent.
    std::fs::write(
        fixture.root.join("volumes"),
        "{\"Name\":\"acme_fixture_data_other\"}\n",
    )
    .unwrap();
    assert!(!observe_volume(&fixture.plan, &fixture.command, checkout, &volume).unwrap());
    fixture.write("volumes", &json!({"Name":name}));
    assert_eq!(
        remove_volume(&fixture.plan, &fixture.command, checkout, &volume)
            .unwrap_err()
            .code,
        "compose_failed"
    );
    std::fs::write(fixture.root.join("succeed"), "").unwrap();
    assert!(remove_volume(&fixture.plan, &fixture.command, checkout, &volume).unwrap());
    assert!(!remove_volume(&fixture.plan, &fixture.command, checkout, &volume).unwrap());
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("effects")).unwrap(),
        "volume rm\nvolume rm\n"
    );
    fixture.write("engine", &json!({"ID":"replacement"}));
    assert_eq!(
        observe_volume(&fixture.plan, &fixture.command, checkout, &volume)
            .unwrap_err()
            .code,
        "compose_engine_changed"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_copy_cannot_start_services_that_another_copy_runs_and_is_told_where() {
    let tool = Tool::new();
    let mut labels = json!({(OWNER):"owner",(GENERATION):"generation","com.docker.compose.project":"hub_fixture","com.docker.compose.service":"db"});
    labels["com.docker.compose.project.working_dir"] = json!("/work/original/acme");
    tool.write("container", &json!([{"Id":"container-id","Name":"/hub_fixture-db-1","Created":"created","Config":{"Labels":labels},"State":{"Running":true},"NetworkSettings":{"Networks":{},"Ports":{}}}]));
    let error = preflight(&tool.plan, &tool.command, &|| false).unwrap_err();
    assert_eq!(error.code, "compose_in_use_elsewhere");
    assert_eq!(error.context["directory"], "/work/original/acme");
    labels["com.docker.compose.project.working_dir"] = json!(tool.plan.directory);
    tool.write("container", &json!([{"Id":"container-id","Name":"/hub_fixture-db-1","Created":"created","Config":{"Labels":labels},"State":{"Running":true,"Health":{"Status":"healthy"}},"NetworkSettings":{"Networks":{"hub_fixture_default":{}},"Ports":{}}}]));
    assert_eq!(
        preflight(&tool.plan, &tool.command, &|| false)
            .unwrap_err()
            .code,
        "compose_occupied"
    );
}

#[test]
fn volume_mismatch_says_which_receipts_are_missing_changed_or_unexpected() {
    let missing = json!({"logical_name":"db","docker_name":"db-data","required":true,
        "expected":"retained_receipt","observed":"absent","blocker":true});
    let retired = json!({"logical_name":"old","docker_name":"old-data","required":false,
        "expected":"retained_receipt","observed":"absent","blocker":false});
    let error = require_volumes([&missing, &retired].into_iter()).unwrap_err();
    assert_eq!(error.context["volumes"], json!([missing]));
    assert!(
        error
            .message
            .contains("expected retained_receipt, observed absent")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn preflight_allows_an_absent_historical_volume_until_the_model_uses_it_again() {
    let mut tool = Tool::new();
    for file in ["containers", "networks"] {
        std::fs::write(tool.root.join(file), "").unwrap();
    }
    let (live, _) = inspect(&tool.plan, &tool.command).unwrap();
    let mut retired = live.volumes["hub_fixture_data"].clone();
    retired.id = "hub_fixture_retired".into();
    retired.name = retired.id.clone();
    tool.plan.volumes = live.volumes;
    tool.plan
        .volumes
        .insert(retired.id.clone(), retired.clone());

    preflight(&tool.plan, &tool.command, &|| false).unwrap();
    let volumes = volume_assessment(&tool.plan, &tool.command, Budget::OBSERVATION).unwrap();
    assert_eq!(volumes[0]["classification"], "reused");
    assert_eq!(volumes[1]["classification"], "retired");
    assert_eq!(volumes[1]["observed"], "absent");
    assert_eq!(tool.plan.volumes[&retired.id], retired);

    // The project-filtered list still omits the replacement.
    tool.write("named-volumes", &json!({"Name":retired.name}));
    let error = preflight(&tool.plan, &tool.command, &|| false).unwrap_err();
    assert_eq!(error.code, "compose_volume_changed");
    let foreign = &error.context["volumes"][0];
    assert_eq!(foreign["classification"], "retired");
    assert_eq!(foreign["required"], false);
    assert_eq!(foreign["observed"], "foreign");
    std::fs::remove_file(tool.root.join("named-volumes")).unwrap();

    tool.plan.model["volumes"]["retired"] = json!({"name":retired.name});
    let error = preflight(&tool.plan, &tool.command, &|| false).unwrap_err();
    assert_eq!(error.code, "compose_volume_changed");
    let missing = &error.context["volumes"][0];
    assert_eq!(missing["docker_name"], "hub_fixture_retired");
    assert_eq!(missing["logical_name"], "retired");
    assert_eq!(missing["required"], true);
    assert_eq!(missing["observed"], "absent");
    assert!(!tool.root.join("effects").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn volume_assessment_obeys_admission_deadline_and_cancellation() {
    let tool = Tool::new();
    std::fs::write(tool.root.join("slow-engine"), "").unwrap();
    let deadline = Instant::now();
    let error = volume_assessment(
        &tool.plan,
        &tool.command,
        Budget::planning(deadline, &|| false),
    )
    .unwrap_err();
    assert_eq!(error.code, "compose_timeout", "{error}");

    let calls = tool.root.join("calls");
    assert!(!calls.exists());
    let deadline = Instant::now() + Duration::from_secs(5);
    let error = volume_assessment(
        &tool.plan,
        &tool.command,
        Budget::planning(deadline, &|| calls.exists()),
    )
    .unwrap_err();
    assert!(error.message.contains("compose_cancelled"), "{error}");
    assert_eq!(std::fs::read_to_string(calls).unwrap(), "info --format\n");
}

#[cfg(target_os = "macos")]
#[test]
fn retained_volume_cleanup_runs_after_its_checkout_is_deleted() {
    // Removal deletes the checkout, Docker's recorded working directory,
    // before it deletes the workspace's volumes.
    let mut tool = Tool::new();
    let (live, _) = inspect(&tool.plan, &tool.command).unwrap();
    let volume = &live.volumes["hub_fixture_data"];
    let checkout = tool.root.join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    tool.command.cwd = crate::workspaces::storage::binding(&checkout).unwrap();
    std::fs::remove_dir(&checkout).unwrap();
    assert!(observe_volume(&tool.plan, &tool.command, &checkout, volume).unwrap());
    std::fs::write(tool.root.join("succeed"), "").unwrap();
    assert!(remove_volume(&tool.plan, &tool.command, &checkout, volume).unwrap());
    assert_eq!(
        std::fs::read_to_string(tool.root.join("effects")).unwrap(),
        "volume rm\n"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn volume_inventory_revalidates_a_same_path_docker_cli_upgrade() {
    let mut tool = Tool::new();
    let (live, _) = inspect(&tool.plan, &tool.command).unwrap();
    let volume = &live.volumes["hub_fixture_data"];
    let checkout = tool.root.join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    tool.command.cwd = crate::workspaces::storage::binding(&checkout).unwrap();
    let replacement = tool.root.join("new-tool");
    std::fs::copy(&tool.command.executable.path, &replacement).unwrap();
    std::fs::rename(replacement, &tool.command.executable.path).unwrap();
    assert!(observe_volume(&tool.plan, &tool.command, &checkout, volume).unwrap());
    assert!(!tool.root.join("effects").exists());

    tool.write("engine", &json!({"ID":"other-engine"}));
    assert_eq!(
        remove_volume(&tool.plan, &tool.command, &checkout, volume)
            .unwrap_err()
            .code,
        "compose_engine_changed"
    );
    tool.write("engine", &json!({"ID":"engine"}));
    let mut replaced = tool.value("volume");
    replaced[0]["CreatedAt"] = json!("different-identity");
    tool.write("volume", &replaced);
    assert_eq!(
        remove_volume(&tool.plan, &tool.command, &checkout, volume)
            .unwrap_err()
            .code,
        "compose_volume_changed"
    );
    tool.write(
        "context",
        &json!([{"Endpoints":{"docker":{"Host":"unix:///different.sock"}}}]),
    );
    assert_eq!(
        observe_volume(&tool.plan, &tool.command, &checkout, volume)
            .unwrap_err()
            .code,
        "compose_engine_changed"
    );
    assert!(!tool.root.join("effects").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn volume_inventory_revalidates_docker_from_the_frozen_installation_lookup() {
    let mut tool = Tool::new();
    let (live, _) = inspect(&tool.plan, &tool.command).unwrap();
    let checkout = tool.root.join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    tool.command.cwd = crate::workspaces::storage::binding(&checkout).unwrap();
    tool.command.program = Some("docker".into());
    tool.command.environment.insert(
        "PATH".into(),
        format!("{}:/usr/bin:/bin", tool.root.path().display()),
    );
    std::fs::rename(&tool.command.executable.path, tool.root.join("docker")).unwrap();
    let volume = &live.volumes["hub_fixture_data"];
    assert!(observe_volume(&tool.plan, &tool.command, &checkout, volume).unwrap());
    assert!(!tool.root.join("effects").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn volume_repin_refuses_docker_in_a_sibling_of_the_service_directory() {
    let mut tool = Tool::new();
    let (live, _) = inspect(&tool.plan, &tool.command).unwrap();
    let checkout = tool.root.join("checkout");
    let infra = checkout.join("infra");
    let tools = checkout.join("tools");
    std::fs::create_dir_all(&infra).unwrap();
    std::fs::create_dir(&tools).unwrap();
    tool.command.cwd = crate::workspaces::storage::binding(&infra).unwrap();
    tool.command.program = Some("docker".into());
    tool.command
        .environment
        .insert("PATH".into(), "../tools".into());
    std::fs::rename(&tool.command.executable.path, tools.join("docker")).unwrap();

    let volume = &live.volumes["hub_fixture_data"];
    for check in [observe_volume, remove_volume] {
        assert_eq!(
            check(&tool.plan, &tool.command, &checkout, volume)
                .unwrap_err()
                .code,
            "compose_executable_changed"
        );
    }
    assert!(!tool.root.join("effects").exists());
}
