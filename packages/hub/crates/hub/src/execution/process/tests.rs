//! Launch-boundary refusals and native receipt safety independent of orchestration.

use super::*;
#[cfg(target_os = "macos")]
use crate::features::configuration::Configuration;
#[cfg(target_os = "macos")]
use crate::workspaces::model::id;
#[cfg(target_os = "macos")]
use crate::workspaces::storage;
#[cfg(target_os = "macos")]
use std::{collections::BTreeMap, fs};

#[cfg(target_os = "macos")]
fn build(
    root_id: String,
    workspace_id: String,
    generation_id: String,
    checkout: crate::workspaces::model::Binding,
    data: &std::path::Path,
    recipe: &crate::features::configuration::model::Recipe,
    environment: &BTreeMap<String, String>,
) -> crate::workspaces::model::Result<model::Plan> {
    plan::build(
        plan::Context {
            git_entries: Vec::new(),
            root_id,
            project_id: workspace_id.clone(),
            workspace_id,
            generation_id,
            checkout,
            data: data.into(),
        },
        recipe,
        environment,
        BTreeMap::new(),
    )
}

#[cfg(target_os = "macos")]
#[test]
fn executable_cwd_environment_tokens_and_future_resources_refuse_before_execution() {
    let temp = assert_fs::TempDir::new().unwrap();
    let checkout = storage::binding(temp.path()).unwrap();
    let parse = |service: serde_json::Value, env: serde_json::Value, inherit: serde_json::Value| {
        Configuration::parse(&serde_json::json!({"version":2,"env":env,"inherit_env":inherit,"services":{"acme":service}}).to_string(),None,&BTreeMap::new()).unwrap()
    };
    let service = serde_json::json!({"kind":"process","command":["/bin/sh","-c","touch forbidden"],"env":{"VALUE":"${hub.workspace_id}"}});
    let config = parse(
        service.clone(),
        serde_json::json!({}),
        serde_json::json!([]),
    );
    let plan = build(
        id().unwrap(),
        id().unwrap(),
        id().unwrap(),
        checkout.clone(),
        &temp.path().join("data"),
        &config.recipe,
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(!temp.path().join("forbidden").exists());
    assert_eq!(
        plan.services["acme"].command.environment["VALUE"],
        plan.workspace_id
    );
    assert_eq!(
        plan.services["acme"].command.environment["HUB_WORKSPACE_ID"],
        plan.workspace_id
    );
    assert!(
        !plan.services["acme"]
            .command
            .environment
            .contains_key("HUB_TASK_ID")
    );
    assert_eq!(
        plan.services["acme"].command.arguments,
        ["-c", "touch forbidden"]
    );
    for (field, value, code) in [
        (
            "command",
            serde_json::json!(["missing-acme-executable"]),
            "runtime_executable",
        ),
        (
            "command",
            serde_json::json!(["/no/such/executable"]),
            "runtime_executable",
        ),
        ("cwd", serde_json::json!("absent"), "io_error"),
        (
            "ports",
            serde_json::json!({"HTTP_PORT":{"protocol":"tcp"}}),
            "runtime_port_lease",
        ),
    ] {
        let mut current = service.clone();
        current[field] = value;
        let config = parse(current, serde_json::json!({}), serde_json::json!([]));
        assert_eq!(
            build(
                id().unwrap(),
                id().unwrap(),
                id().unwrap(),
                checkout.clone(),
                temp.path(),
                &config.recipe,
                &BTreeMap::new()
            )
            .unwrap_err()
            .code,
            code
        );
        assert!(!temp.path().join("forbidden").exists());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn missing_and_unrequested_environment_and_escaping_cwd_refuse() {
    let temp = assert_fs::TempDir::new().unwrap();
    let checkout = storage::binding(temp.path()).unwrap();
    let parse = |service: serde_json::Value, env: serde_json::Value, inherit: serde_json::Value| {
        Configuration::parse(&serde_json::json!({"version":2,"env":env,"inherit_env":inherit,"services":{"acme":service}}).to_string(),None,&BTreeMap::new()).unwrap()
    };
    let config = parse(
        serde_json::json!({"kind":"process","command":["/bin/sh"]}),
        serde_json::json!({}),
        serde_json::json!(["ACME_REQUIRED"]),
    );
    assert_eq!(
        build(
            id().unwrap(),
            id().unwrap(),
            id().unwrap(),
            checkout.clone(),
            temp.path(),
            &config.recipe,
            &BTreeMap::new()
        )
        .unwrap_err()
        .code,
        "runtime_environment"
    );
    let environment = BTreeMap::from([
        ("ACME_REQUIRED".into(), "explicit".into()),
        ("UNDECLARED_SECRET".into(), "never forwarded".into()),
    ]);
    assert_eq!(
        build(
            id().unwrap(),
            id().unwrap(),
            id().unwrap(),
            checkout.clone(),
            temp.path(),
            &config.recipe,
            &environment
        )
        .unwrap_err()
        .code,
        "runtime_environment"
    );
    fs::write(temp.path().join("not-executable"), "fixture").unwrap();
    assert!(plan::executable_receipt(&temp.path().join("not-executable")).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(temp.path().parent().unwrap(), temp.path().join("escape"))
            .unwrap();
        let config = parse(
            serde_json::json!({"kind":"process","cwd":"escape","command":["/bin/sh"]}),
            serde_json::json!({}),
            serde_json::json!([]),
        );
        assert_eq!(
            build(
                id().unwrap(),
                id().unwrap(),
                id().unwrap(),
                checkout,
                temp.path(),
                &config.recipe,
                &BTreeMap::new()
            )
            .unwrap_err()
            .code,
            "runtime_cwd"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn expanded_limits_and_client_environment_are_validated_without_effects() {
    let temp = assert_fs::TempDir::new().unwrap();
    let checkout = storage::binding(temp.path()).unwrap();
    let config=Configuration::parse(&serde_json::json!({"version":2,"inherit_env":["ACME_INHERITED"],"env":{"SAME":"top"},"services":{"acme":{"kind":"process","command":["sh","-c","exit 0"],"env":{"SAME":"service"}}}}).to_string(),None,&BTreeMap::new()).unwrap();
    let client = BTreeMap::from([
        ("PATH".into(), "/bin:/usr/bin".into()),
        ("ACME_INHERITED".into(), "literal $HOME".into()),
    ]);
    let resolved = build(
        id().unwrap(),
        id().unwrap(),
        id().unwrap(),
        checkout.clone(),
        temp.path(),
        &config.recipe,
        &client,
    )
    .unwrap();
    assert_eq!(
        resolved.services["acme"].command.environment["SAME"],
        "service"
    );
    assert_eq!(
        resolved.services["acme"].command.environment["ACME_INHERITED"],
        "literal $HOME"
    );
    let mut recipe = config.recipe.clone();
    for (argument, code) in [
        ("${hub.checkout}".repeat(1500), "runtime_arguments"),
        ("invalid\0argument".into(), "runtime_token"),
    ] {
        recipe.services.get_mut("acme").unwrap().command = Some(vec!["/bin/sh".into(), argument]);
        assert_eq!(
            build(
                id().unwrap(),
                id().unwrap(),
                id().unwrap(),
                checkout.clone(),
                temp.path(),
                &recipe,
                &client
            )
            .unwrap_err()
            .code,
            code
        );
    }
    recipe.services.get_mut("acme").unwrap().command = Some(vec!["/bin/sh".into()]);
    recipe
        .env
        .insert("EXPANDED".into(), "${hub.checkout}".repeat(6000));
    assert_eq!(
        build(
            id().unwrap(),
            id().unwrap(),
            id().unwrap(),
            checkout,
            temp.path(),
            &recipe,
            &client
        )
        .unwrap_err()
        .code,
        "runtime_environment"
    );
}

#[test]
fn loopback_probe_parsing_is_explicit_and_non_executable() {
    assert_eq!(
        probes::http_target("http://localhost:8080/health").unwrap(),
        (8080, "/health".into())
    );
    assert_eq!(
        probes::http_target("http://127.0.0.1").unwrap(),
        (80, "/".into())
    );
    for url in [
        "https://127.0.0.1/",
        "http://example.com/",
        "http://127.0.0.1:0/",
        "http://127.0.0.1:70000/",
        "http://user@127.0.0.1/",
        "http://127.0.0.1/x\r\nY",
    ] {
        assert!(probes::http_target(url).is_err());
    }
}

#[cfg(target_os = "macos")]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "One fixture compares service and command plans built from the same untouched graph"
)]
fn explicit_node_plan_resolves_only_its_target_and_keeps_borrowed_ports_out_of_cleanup() {
    let temp = assert_fs::TempDir::new().unwrap();
    let config = Configuration::parse(&serde_json::json!({"version":2,"services":{
        "api":{"kind":"process","command":["/usr/bin/true"],"ports":{"API_PORT":{"protocol":"tcp"}},"ready":{"tcp":{"port":"API_PORT"}}},
        "web":{"kind":"process","command":["/usr/bin/true","${hub.ports.API_PORT}"],"depends_on":{"api":"ready"}},
        "unused":{"kind":"compose","files":["absent.yaml"]}
    },"commands":{"test":{"command":["/usr/bin/true"],"depends_on":{"web":"completed"}}}}).to_string(), None, &BTreeMap::new());
    // A completed edge to a service is rejected even on an unselected target.
    assert!(config.is_err());
    let config = Configuration::parse(&serde_json::json!({"version":2,"services":{
        "api":{"kind":"process","command":["/usr/bin/true"],"ports":{"API_PORT":{"protocol":"tcp"}},"ready":{"tcp":{"port":"API_PORT"}}},
        "web":{"kind":"process","command":["/usr/bin/true","${hub.ports.API_PORT}"],"depends_on":{"api":"ready"}},
        "unused":{"kind":"compose","files":["absent.yaml"],"ports":"auto","ready":{"compose":"healthy"}}
    },"commands":{"test":{"command":["/usr/bin/true"],"depends_on":{"unused":"ready"}}}}).to_string(), None, &BTreeMap::new()).unwrap();
    let root_id = id().unwrap();
    let workspace_id = id().unwrap();
    let borrowed = model::PortLease {
        name: "API_PORT".into(),
        service: "api".into(),
        address: "127.0.0.1".into(),
        port: 32123,
        fixed: false,
        token: id().unwrap(),
        root_id: root_id.clone(),
        workspace_id: workspace_id.clone(),
        generation_id: id().unwrap(),
        directory: storage::binding(temp.path()).unwrap(),
    };
    let context = || plan::Context {
        git_entries: Vec::new(),
        root_id: root_id.clone(),
        project_id: workspace_id.clone(),
        workspace_id: workspace_id.clone(),
        generation_id: id().unwrap(),
        checkout: storage::binding(temp.path()).unwrap(),
        data: temp.path().join("data"),
    };
    let validations = crate::features::configuration::graph::VALIDATIONS.with(std::cell::Cell::get);
    let plan = plan::build_node(
        context(),
        &config.recipe,
        &BTreeMap::new(),
        BTreeMap::new(),
        &plan::NodeBindings {
            inspection_docker: None,
            resolved_port_env: BTreeMap::new(),
            hooks_approved: false,
            target: "web",
            execution: None,
            borrowed: BTreeMap::from([("API_PORT".into(), borrowed)]),
            borrowed_env: BTreeMap::new(),
        },
    )
    .unwrap();
    assert_eq!(
        plan.services.keys().collect::<Vec<_>>(),
        [&"web".to_owned()]
    );
    assert!(plan.ports.is_empty());
    assert!(plan.inputs.is_none());
    assert_eq!(
        plan.services["web"].command.environment["API_PORT"],
        "32123"
    );
    assert_eq!(plan.services["web"].command.arguments, ["32123"]);
    assert!(plan.services["web"].dependencies.is_empty());
    assert!(
        !plan.services["web"]
            .command
            .environment
            .contains_key("HUB_EXECUTION_ID")
    );
    let selected = config.recipe.select(&["test".into()], false).unwrap();
    let dynamic = model::PortLease {
        name: "DB_5432_PORT".into(),
        service: "unused".into(),
        address: "127.0.0.1".into(),
        port: 41000,
        fixed: false,
        token: id().unwrap(),
        root_id: root_id.clone(),
        workspace_id: workspace_id.clone(),
        generation_id: id().unwrap(),
        directory: storage::binding(temp.path()).unwrap(),
    };
    let replica = model::PortLease {
        name: "DB_5432_PORT_2".into(),
        port: 41001,
        fixed: true,
        token: id().unwrap(),
        ..dynamic.clone()
    };
    let resolved_port_env = crate::execution::coordination::executions::resolved_port_environment(
        &selected,
        "test",
        &BTreeMap::from([
            (dynamic.name.clone(), dynamic),
            (replica.name.clone(), replica),
        ]),
    );
    let command = plan::build_node(
        context(),
        &config.recipe,
        &BTreeMap::new(),
        BTreeMap::new(),
        &plan::NodeBindings {
            inspection_docker: None,
            resolved_port_env,
            hooks_approved: false,
            target: "test",
            execution: Some("execution"),
            borrowed: BTreeMap::new(),
            borrowed_env: BTreeMap::new(),
        },
    )
    .unwrap();
    assert!(command.services["test"].job);
    assert_eq!(
        command.services["test"].command.environment["DB_5432_PORT"],
        "41000"
    );
    assert_eq!(
        command.services["test"].command.environment["DB_5432_PORT_2"],
        "41001"
    );
    assert!(command.ports.is_empty());
    assert!(command.inputs.is_none());
    assert_eq!(
        command.services["test"].command.environment["HUB_EXECUTION_ID"],
        "execution"
    );
    assert_eq!(
        crate::features::configuration::graph::VALIDATIONS.with(std::cell::Cell::get),
        validations
    );
    let mut cancelled = command;
    assert_eq!(
        crate::execution::compose::resolve_generation(
            &mut cancelled,
            &|| true,
            false,
            |_| unreachable!()
        )
        .unwrap_err()
        .code,
        "runtime_cancelled"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn stale_birth_receipts_refuse_signals_and_fast_exits_are_observable() {
    let own = native::identity(std::process::id()).unwrap().unwrap();
    let mut stale = own.clone();
    stale.birth_micros = stale.birth_micros.wrapping_add(1);
    assert!(!native::matches(&stale).unwrap());
    assert_eq!(
        native::signal(&stale, true, false).unwrap_err().code,
        "process_identity"
    );
    assert!(native::running(&own).unwrap());
    assert_eq!(native::identity(0).unwrap(), None);
    for _ in 0..20 {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let _ = native::identity(child.id()).unwrap();
        child.wait().unwrap();
        assert_eq!(native::identity(child.id()).unwrap(), None);
    }
    let unused = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    assert!(
        probes::network(unused, None, &own)
            .unwrap_err()
            .message
            .contains("connect")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn compose_readiness_rejects_an_unowned_port_before_docker_effects() {
    use std::os::unix::fs::PermissionsExt;
    let temp = assert_fs::TempDir::new().unwrap();
    let docker = temp.path().join("docker");
    fs::write(&docker, "#!/bin/sh\nexit 99\n").unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    let config = Configuration::parse(&serde_json::json!({
        "version":2,
        "env":{"PATH":temp.path().to_str().unwrap()},
        "services":{"infra":{"kind":"compose","docker_context":"fixture","files":["compose.yaml"],
            "ready":{"http":{"url":"http://127.0.0.1:9/ready"}}}}
    }).to_string(), None, &BTreeMap::new()).unwrap();
    let error = build(
        id().unwrap(),
        id().unwrap(),
        id().unwrap(),
        storage::binding(temp.path()).unwrap(),
        &temp.path().join("data"),
        &config.recipe,
        &BTreeMap::new(),
    )
    .unwrap_err();
    assert_eq!(error.code, "runtime_probe");
    assert!(error.message.contains("allocated published ports"));
}

#[cfg(target_os = "macos")]
#[test]
fn resolved_tcp_and_http_probes_require_a_live_owned_listener() {
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    struct Owned {
        child: std::process::Child,
        identity: model::Native,
    }
    impl Drop for Owned {
        fn drop(&mut self) {
            if native::matches(&self.identity).unwrap_or(false) {
                let _ = native::signal(&self.identity, true, true);
            }
            let _ = self.child.wait();
        }
    }
    let temp = assert_fs::TempDir::new().unwrap();
    let output = temp.path().join("port");
    let script = r#"node -e 'const fs=require("fs");const s=require("http").createServer((q,r)=>{if(q.url==="/split"){r.socket.write("HTTP/1.0 2");setTimeout(()=>r.socket.end("00 OK\r\nContent-Length: 0\r\n\r\n"),20);return}r.statusCode=q.url==="/bad"?503:200;r.end("fixture")});s.listen(0,"127.0.0.1",()=>{fs.writeFileSync(process.argv[1]+".pending",String(s.address().port));fs.renameSync(process.argv[1]+".pending",process.argv[1])})' "$1" & wait"#;
    let child = Command::new("/bin/sh")
        .args(["-c", script, "acme", output.to_str().unwrap()])
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let identity = native::identity(child.id()).unwrap().unwrap();
    let owned = Owned { child, identity };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !output.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let port = fs::read_to_string(output).unwrap().parse().unwrap();
    // A bounded ownership inspection can be unobserved under host contention.
    // Startup keeps waiting within the same fixture readiness deadline; an
    // observed failure still fails immediately rather than being retried.
    let observed = |path| loop {
        let healthy = probes::network(port, path, &owned.identity).unwrap_or(Some(false));
        if healthy.is_some() {
            break healthy;
        }
        assert!(
            Instant::now() < deadline,
            "listener ownership was not observed"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(observed(None), Some(true));
    let member = native::group(owned.identity.pid)
        .unwrap()
        .into_iter()
        .find(|m| m.pid != owned.identity.pid)
        .unwrap();
    assert_eq!(
        native::signal(&member, false, true).unwrap_err().code,
        "process_identity"
    );
    for (path, expected) in [("/health", true), ("/split", true), ("/bad", false)] {
        assert_eq!(observed(Some(path)), Some(expected), "{path}");
    }
    assert!(
        probes::network(port, Some("/bad"), &owned.identity)
            .unwrap_err()
            .message
            .contains("HTTP status 503")
    );
    let mut stale = owned.identity.clone();
    stale.birth_micros = stale.birth_micros.wrapping_add(1);
    assert!(
        probes::network(port, None, &stale)
            .unwrap_err()
            .message
            .contains("ownership")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn uninspectable_setuid_members_are_skipped_not_fatal() {
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    // `top` is setuid root on macOS; package installers start programs like it.
    let mut child = Command::new("/bin/sh")
        .args(["-c", "/usr/bin/top -l 0 -s 1 >/dev/null & wait"])
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let anchor = native::identity(child.id()).unwrap().unwrap();
    // Wait until the shell has a child: `top`, which macOS will not describe.
    let deadline = Instant::now() + Duration::from_secs(5);
    let top = loop {
        let listed = Command::new("/usr/bin/pgrep")
            .args(["-g", &anchor.pid.to_string(), "top"])
            .output()
            .unwrap();
        if let Ok(pid) = String::from_utf8_lossy(&listed.stdout)
            .trim()
            .parse::<u32>()
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "top did not start");
        std::thread::sleep(Duration::from_millis(10));
    };
    let members = native::group(anchor.pid);
    let children = native::children(&anchor);
    let direct = native::identity(top);
    // The verified anchor's group signal still reaches the skipped member.
    native::signal(&anchor, false, true).unwrap();
    let _ = child.wait();
    assert_eq!(members.unwrap(), std::slice::from_ref(&anchor));
    assert_eq!(children.unwrap(), Vec::<model::Native>::new());
    assert!(direct.is_err(), "a directly named process stays strict");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Command::new("/bin/kill")
        .args(["-0", &top.to_string()])
        .status()
        .unwrap()
        .success()
    {
        assert!(Instant::now() < deadline, "the group signal missed top");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn empty_native_enumeration_does_not_inherit_previous_errno() {
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("0.1")
        .spawn()
        .unwrap();
    let receipt = native::identity(child.id()).unwrap().unwrap();
    child.wait().unwrap();
    nix::errno::Errno::ENOENT.set();
    assert_eq!(
        native::group(receipt.pid).unwrap(),
        Vec::<model::Native>::new()
    );
    nix::errno::Errno::ESRCH.set();
    assert_eq!(
        native::children(&receipt).unwrap(),
        Vec::<model::Native>::new()
    );
    assert!(native::identity(u32::MAX).is_err());
}
