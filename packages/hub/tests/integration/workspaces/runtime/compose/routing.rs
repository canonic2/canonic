//! Opt-in gateway routes to container upstreams and a project-owned Traefik group.

use super::super::routing::{Routed, request};
use super::*;

/// Cleans both workspaces' exact Compose resources, even after a failed assertion.
struct ComposeRouted(Routed);

impl Drop for ComposeRouted {
    fn drop(&mut self) {
        // Each cleanup runs on a joined scoped thread, so a failed assertion in
        // one workspace's cleanup cannot abort the test before the other's runs.
        std::thread::scope(|scope| {
            for workspace in ["acme", "beta"] {
                let runtime = &self.0.runtime;
                let _ = scope
                    .spawn(move || cleanup_runtime(runtime, workspace))
                    .join();
            }
        });
    }
}

const STORE: &str = r#"services:
  store:
    image: busybox:1.37.0
    environment:
      WORKSPACE: "${HUB_WORKSPACE_ID}"
    command: [sh, -c, "mkdir -p /www && printf 'container:%s' \"$$WORKSPACE\" > /www/index.html && exec httpd -f -p 8080 -h /www"]
    ports: ["127.0.0.1:${STORE_PORT}:8080"]
    healthcheck:
      test: [CMD, wget, -q, -O, /dev/null, "http://127.0.0.1:8080/"]
      interval: 1s
      timeout: 1s
      retries: 20
"#;

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_container_upstreams_route_per_workspace_and_withdraw_on_stop() {
    let recipe = json!({"version":2,"services":{"store":{
        "kind":"compose","docker_context":"desktop-linux","files":["compose.yaml"],
        "ports":{"STORE_PORT":{"protocol":"tcp"}},
        "ready":{"compose":"healthy","timeout_ms":60000},
        "route":{"port":"STORE_PORT"}
    }}});
    let routed = ComposeRouted(Routed::with(&recipe, &[("compose.yaml", STORE)]));
    let routed = &routed.0;
    routed.start_target("acme", "store");
    routed.start_target("beta", "store");
    let gateway = routed.gateway;
    for workspace in ["acme", "beta"] {
        let id = routed.runtime.call(&["workspace", "show", "-w", workspace])["id"].clone();
        let host = routed.host(workspace, "store");
        let response = request(gateway, &host, "/");
        assert_eq!(
            response.text(),
            format!("container:{}", id.as_str().unwrap())
        );
        assert_eq!(
            routed.urls(workspace)["routes"]["store"]["state"],
            "published"
        );
    }
    let attempt = fresh_id();
    let candidate = Path::new(env!("CARGO_BIN_EXE_hub"));
    let reply = super::super::handover::prepare(&routed.runtime, candidate, &attempt);
    assert!(reply["code"].is_null(), "{reply}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let progress = super::super::handover::progress(&routed.runtime).unwrap();
        if progress["phase"] == "deferred" {
            assert_eq!(progress["id"], attempt);
            assert_eq!(progress["error"]["code"], "handover_deferred");
            assert!(
                progress["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("published Compose route"),
                "{progress}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "handover did not defer: {progress}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    for workspace in ["acme", "beta"] {
        let urls = routed.urls(workspace);
        let route = &urls["routes"]["store"];
        assert_eq!(route["state"], "published", "{urls}");
        assert_eq!(
            request(gateway, route["host"].as_str().unwrap(), "/").status,
            200
        );
    }
    let host = routed.host("acme", "store");
    let stopped = routed.stop("acme");
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    assert_eq!(request(gateway, &host, "/").status, 404);
    let beta = routed.host("beta", "store");
    assert!(
        request(gateway, &beta, "/")
            .text()
            .starts_with("container:")
    );
    routed.stop("beta");
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_published_member_pause_suspends_only_its_route_and_survives_resume_and_stop() {
    let recipe =
        serde_saphyr::from_str(include_str!("../../../../fixtures/proxy/hub.yml")).unwrap();
    let routed = ComposeRouted(Routed::with(
        &recipe,
        &[
            (
                "compose.yaml",
                include_str!("../../../../fixtures/proxy/compose.yaml"),
            ),
            (
                "receiver.mjs",
                include_str!("../../../../fixtures/proxy/receiver.mjs"),
            ),
            (
                "verify.mjs",
                include_str!("../../../../fixtures/proxy/verify.mjs"),
            ),
        ],
    ));
    let routed = &routed.0;
    let started = routed.start_target("acme", "receivers");
    let execution = started["execution"]["id"].as_str().unwrap();
    let urls = routed.urls("acme");
    let callback = &urls["routes"]["receivers-callback"];
    let webhook = &urls["routes"]["receivers-webhook"];
    assert_eq!(callback["state"], "published", "{urls}");
    assert_eq!(webhook["state"], "published", "{urls}");
    let callback_url = callback["direct_url"].as_str().unwrap();
    let webhook_url = webhook["direct_url"].as_str().unwrap();
    assert_ne!(callback_url, webhook_url);

    let result = Command::new(node())
        .current_dir(&routed.runtime.manager.checkout)
        .arg("verify.mjs")
        .arg(format!("{callback_url}callback"))
        .arg(format!("{webhook_url}webhook"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr),
    );

    let callback_host = callback["host"].as_str().unwrap();
    let webhook_host = webhook["host"].as_str().unwrap();
    let control = |verb, options: &[&str]| {
        let mut args = vec![
            "process",
            verb,
            "--execution",
            execution,
            "--target",
            "receivers",
            "--service",
            "callback",
        ];
        args.extend_from_slice(options);
        let result = routed.runtime.call(&args);
        assert_eq!(result["exit_status"], 0, "{result}");
    };
    let assert_routes = |callback_state, callback_status| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let urls = routed.urls("acme");
            assert_eq!(
                urls["routes"]["receivers-webhook"]["state"], "published",
                "{urls}"
            );
            if urls["routes"]["receivers-callback"]["state"] == callback_state {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "callback route did not become {callback_state}: {urls}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            request(routed.gateway, callback_host, "/health").status,
            callback_status
        );
        assert_eq!(request(routed.gateway, webhook_host, "/health").status, 204);
    };
    control("pause", &[]);
    assert_routes("suspended", 503);
    control("resume", &["--wait-ready"]);
    assert_routes("published", 204);

    control("pause", &[]);
    assert_routes("suspended", 503);
    let stopped = routed.stop("acme");
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    for host in [callback_host, webhook_host] {
        assert_eq!(request(routed.gateway, host, "/health").status, 404);
    }
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_project_owned_traefik_routes_its_network_and_loopback_host_services_unwidened() {
    let api = "require('http').createServer((q,s)=>s.end('api:'+process.env.HUB_WORKSPACE_ID+':'+q.url)).listen(Number(process.env.API_PORT),'127.0.0.1')";
    let recipe = json!({"version":2,"services":{
        "api":{"kind":"process","command":[node(),"-e",api],
            "ports":{"API_PORT":{"protocol":"tcp"}},
            "ready":{"http":{"url":"http://127.0.0.1:${hub.ports.API_PORT}/"}},
            "route":{"port":"API_PORT"}},
        "edge":{"kind":"compose","docker_context":"desktop-linux","files":["compose.yaml"],
            "depends_on":{"api":"ready"},
            "ports":{"EDGE_PORT":{"protocol":"tcp"}},
            "ready":{"compose":"healthy","timeout_ms":120_000},
            "route":{"port":"EDGE_PORT"}}
    }});
    let routed = ComposeRouted(Routed::with(
        &recipe,
        &[(
            "compose.yaml",
            include_str!("../../../../fixtures/routing/traefik.yaml"),
        )],
    ));
    let routed = &routed.0;
    for checkout in [
        routed.runtime.manager.checkout.clone(),
        routed
            .runtime
            .manager
            .root
            .parent()
            .unwrap()
            .join("beta checkout"),
    ] {
        fs::create_dir(checkout.join("traefik")).unwrap();
        fs::write(
            checkout.join("traefik/dynamic.yaml"),
            include_str!("../../../../fixtures/routing/traefik-dynamic.yaml"),
        )
        .unwrap();
    }
    routed.start_target("acme", "edge");
    routed.start_target("beta", "edge");
    let gateway = routed.gateway;
    for workspace in ["acme", "beta"] {
        let status = routed.runtime.call(&["workspace", "show", "-w", workspace]);
        let id = status["id"].as_str().unwrap();
        let host = routed.host(workspace, "edge");
        // Browser → Hub gateway → this workspace's Traefik → its own Compose network.
        assert_eq!(
            request(gateway, &host, "/store/").text(),
            format!("store:{id}")
        );
        // The native API listens only on host loopback. Docker Desktop's host alias
        // reaches it without widening that binding; Hub also routes it directly.
        assert_eq!(
            request(gateway, &host, "/api/check").text(),
            format!("api:{id}:/api/check")
        );
        assert_eq!(
            request(gateway, &routed.host(workspace, "api"), "/api/check").text(),
            format!("api:{id}:/api/check")
        );
        let edge = status["runtime"]["ports"]["EDGE_PORT"]["port"]
            .as_u64()
            .unwrap();
        let direct = request(u16::try_from(edge).unwrap(), "127.0.0.1", "/store/");
        assert_eq!(direct.text(), format!("store:{id}"));
    }
    let host = routed.host("acme", "edge");
    routed.stop("acme");
    assert_eq!(request(gateway, &host, "/store/").status, 404);
    let beta = routed.host("beta", "edge");
    assert!(
        request(gateway, &beta, "/store/")
            .text()
            .starts_with("store:")
    );
    routed.stop("beta");
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine"]
fn compose_doctor_probes_only_selected_contexts_without_effects() {
    let checkout = TempDir::new().unwrap();
    fs::write(
        checkout.path().join("hub.yml"),
        serde_json::to_vec(&json!({"version":2,"services":{"store":{
            "kind":"compose","docker_context":"desktop-linux","files":["compose.yaml"],
            "ports":{"STORE_PORT":{"protocol":"tcp"}},"ready":{"compose":"healthy"}}}}))
        .unwrap(),
    )
    .unwrap();
    fs::write(checkout.path().join("compose.yaml"), STORE).unwrap();
    let user = TempDir::new().unwrap();
    let state = checkout.path().join(".hub/local/state");
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
        .env("HUB_TEST_USER_DIR", user.path())
        .arg("--project")
        .arg(checkout.path())
        .args(["--json", "doctor"])
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let docker = &report["data"]["docker"];
    assert_eq!(docker["required"], true, "{report}");
    assert_eq!(docker["contexts"][0]["context"], "desktop-linux");
    assert_eq!(docker["contexts"][0]["compose_available"], true);
    assert_eq!(docker["contexts"][0]["linux_containers"], true);
    assert_eq!(docker["ok"], true);
    // Doctor neither initializes project state nor starts a manager.
    assert_eq!(report["data"]["project"]["initialized"], false);
    assert!(!state.exists());
    assert!(!user.path().join("projects").exists());
    fs::write(
        checkout.path().join("hub.yml"),
        serde_json::to_vec(&json!({"version":2,"services":{"store":{
            "kind":"compose","docker_context":"hub-missing-context","files":["compose.yaml"],
            "ports":{"STORE_PORT":{"protocol":"tcp"}},"ready":{"compose":"healthy"}}}}))
        .unwrap(),
    )
    .unwrap();
    let missing: Value = serde_json::from_slice(
        &Command::new(env!("CARGO_BIN_EXE_hub"))
            .env("HUB_TEST_USER_DIR", user.path())
            .arg("--project")
            .arg(checkout.path())
            .args(["--json", "doctor"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(missing["data"]["docker"]["ok"], false);
    assert_eq!(missing["data"]["docker"]["contexts"][0]["ok"], false);
}
