//! Representative native Rust/PHP stacks in two Git workspaces from different commits.

use super::*;

const STACKS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/stacks");

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Acme",
            "-c",
            "user.email=dev@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn copy(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            fs::create_dir(&target).unwrap();
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Two managed Git workspaces over the fixture stack: `a` at the first commit
/// (release v1) and `b` at the second (release v2), plus a gateway.
struct Stack {
    manager: Manager,
    a: PathBuf,
    b: PathBuf,
    gateway: u16,
    target: String,
}

impl Stack {
    fn new(recipe: &str) -> Self {
        let manager = Manager::new();
        let project = manager.project.clone();
        copy(Path::new(STACKS), &project);
        fs::copy(
            project.join("recipes").join(format!("{recipe}.yaml")),
            project.join("hub.yml"),
        )
        .unwrap();
        fs::write(project.join("sentinel"), "source").unwrap();
        git(&project, &["init", "-b", "main"]);
        git(&project, &["add", "."]);
        git(&project, &["commit", "-m", "release v1"]);
        let first = git(&project, &["rev-parse", "HEAD"]);
        fs::write(project.join("web/release"), "v2\n").unwrap();
        git(&project, &["commit", "-am", "release v2"]);
        // An uncommitted source edit must reach neither workspace.
        fs::write(project.join("web/release"), "uncommitted\n").unwrap();
        let parent = project.parent().unwrap();
        let (a, b) = (parent.join("a"), parent.join("b"));
        for (name, path, from) in [("a", &a, Some(first.as_str())), ("b", &b, None)] {
            let mut args = vec![
                "--project",
                project.to_str().unwrap(),
                "workspace",
                "create",
                name,
                "--path",
                path.to_str().unwrap(),
                "--branch",
                name,
            ];
            args.extend(["--from", from.unwrap_or("HEAD")]);
            let created = call(&manager.root, &args);
            let id = created["data"]["operation"]["id"]
                .as_str()
                .unwrap()
                .to_owned();
            settle(&manager, &id);
        }
        let gateway = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        call(
            &manager.root,
            &[
                "process",
                "gateway",
                "enable",
                "--port",
                &gateway.to_string(),
            ],
        );
        Self {
            manager,
            a,
            b,
            gateway,
            target: if recipe == "supervisor" {
                "stack"
            } else {
                "web"
            }
            .into(),
        }
    }
    fn status(&self, name: &str) -> Value {
        call(&self.manager.root, &["workspace", "show", "-w", name])["data"].clone()
    }
    fn generation(&self, name: &str, target: &str) -> String {
        self.status(name)["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["target"] == target && node["phase"] != "stopped")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn plan(&self, name: &str, target: &str) -> Value {
        let generation = self.generation(name, target);
        committed_state(&self.manager.root)["node_plans"][&generation].clone()
    }
    fn execution(&self, name: &str) -> String {
        self.status(name)["executions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["phase"] == "running")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn port(&self, name: &str, port: &str) -> u64 {
        self.status(name)["runtime"]["ports"][port]["port"]
            .as_u64()
            .unwrap()
    }
    fn get(&self, name: &str) -> String {
        get(self.port(name, "WEB_PORT"), None)
    }
    fn routed(&self, name: &str) -> String {
        let status = self.status(name);
        let routes = status["runtime"]["routes"].as_object().unwrap();
        let host = routes.values().next().unwrap()["host"]
            .as_str()
            .unwrap()
            .to_owned();
        get(u64::from(self.gateway), Some(&host))
    }
    /// Starts every named workspace at once and waits for each to be running.
    fn start(&self, names: &[&str]) {
        let clients: Vec<_> = names
            .iter()
            .map(|name| {
                command(&self.manager.root)
                    .args([
                        "process",
                        "run",
                        &self.target,
                        "--workspace",
                        name,
                        "--detach",
                    ])
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for client in clients {
            let output = client.wait_with_output().unwrap();
            assert!(output.status.success(), "{output:?}");
            let id = serde_json::from_slice::<Value>(&output.stdout).unwrap()["data"]["operation"]
                ["id"]
                .as_str()
                .unwrap()
                .to_owned();
            let done = settle(&self.manager, &id);
            assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        }
    }
    fn stop(&self, name: &str) {
        call(&self.manager.root, &["process", "stop", "-w", name]);
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.status(name)["state"] != "stopped" {
            assert!(Instant::now() < deadline, "{name} did not stop");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn settle(manager: &Manager, id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_mins(2);
    loop {
        let value = call(&manager.root, &["operation", "show", id])["data"].clone();
        if !matches!(
            value["operation"]["phase"].as_str(),
            Some("accepted" | "effect_pending")
        ) {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "operation did not settle: {value}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// One HTTP/1.0 GET of `/`, optionally through the gateway with a route host.
fn get(port: u64, host: Option<&str>) -> String {
    use std::io::Read;
    let mut stream = std::net::TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET / HTTP/1.0\r\nHost: {}\r\n\r\n",
        host.map_or_else(|| format!("127.0.0.1:{port}"), |h| format!("{h}:{port}"))
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1."), "{response}");
    response
        .split_once("\r\n\r\n")
        .map_or_default(|(_, body)| body.to_owned())
}

/// The CLI without `--json`, so exec and command stream the command's own output.
fn plain(manager: &Manager) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hub"));
    command
        .envs(scope_env(&manager.root))
        .current_dir(project_of(&manager.root));
    command
}

fn closed(port: u64) -> bool {
    std::net::TcpStream::connect(format!("127.0.0.1:{port}")).is_err()
}

#[test]
#[ignore = "requires installed PHP and a Rust compiler on PATH"]
fn rust_and_php_workspaces_from_different_commits_stay_independent() {
    let mut stack = Stack::new("native");
    stack.start(&["a", "b"]);
    let (a, b) = (stack.status("a"), stack.status("b"));
    let (ia, ib) = (a["id"].as_str().unwrap(), b["id"].as_str().unwrap());
    assert_eq!(stack.get("a"), format!("php v1 {ia} | rust {ia} 1 | none"));
    assert_eq!(stack.get("b"), format!("php v2 {ib} | rust {ib} 1 | none"));
    assert_eq!(
        stack.routed("a"),
        format!("php v1 {ia} | rust {ia} 2 | none")
    );
    assert_eq!(
        stack.routed("b"),
        format!("php v2 {ib} | rust {ib} 2 | none")
    );
    for port in ["API_PORT", "WEB_PORT"] {
        assert_ne!(stack.port("a", port), stack.port("b", port));
    }
    // Commands use the workspace's exact live environment.
    let printed = plain(&stack.manager)
        .args([
            "process",
            "exec",
            "--workspace",
            "a",
            "--execution",
            &stack.execution("a"),
            "--",
            "/usr/bin/printenv",
            "API_PORT",
        ])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&printed.stdout).trim(),
        stack.port("a", "API_PORT").to_string()
    );
    // An edit in A is visible only in A; B and the source checkout keep theirs.
    fs::write(stack.a.join("web/release"), "edited\n").unwrap();
    assert!(stack.get("a").starts_with("php edited "));
    assert!(stack.get("b").starts_with("php v2 "));
    assert_eq!(
        fs::read_to_string(stack.manager.project.join("web/release")).unwrap(),
        "uncommitted\n"
    );
    // Stop and restart A: B keeps serving and A's data persists.
    let generation = stack.generation("a", &stack.target);
    stack.stop("a");
    assert!(stack.get("b").ends_with(&format!("rust {ib} 4 | none")));
    stack.start(&["a"]);
    assert_ne!(stack.generation("a", &stack.target), generation);
    assert!(stack.get("a").ends_with(&format!("rust {ia} 4 | none")));
    // Reset A's data: only A's counter restarts.
    stack.stop("a");
    let plan = call(&stack.manager.root, &["workspace", "data-reset", "-w", "a"])["data"].clone();
    let reset = call(
        &stack.manager.root,
        &[
            "workspace",
            "data-reset",
            "-w",
            "a",
            "--confirm",
            plan["digest"].as_str().unwrap(),
        ],
    );
    assert_eq!(reset["data"]["operation"]["phase"], "succeeded", "{reset}");
    stack.start(&["a"]);
    assert!(stack.get("a").ends_with(&format!("rust {ia} 1 | none")));
    let visits = plain(&stack.manager)
        .args(["process", "run", "visits", "--workspace", "b"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&visits.stdout), "4");
    // A's edited checkout refuses deletion; retiring it keeps every file.
    stack.stop("a");
    let refused = command(&stack.manager.root)
        .args([
            "workspace",
            "remove",
            "-w",
            "a",
            "--keep",
            "branches",
            "--keep",
            "data",
        ])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&refused.stdout).unwrap()["error"]["code"],
        "checkout_dirty"
    );
    call(&stack.manager.root, &keep_all("a"));
    assert_eq!(
        fs::read_to_string(stack.a.join("web/release")).unwrap(),
        "edited\n"
    );
    assert!(stack.get("b").starts_with("php v2 "));
    stack.stop("b");
    assert!(stack.b.join("web/index.php").exists());
    assert_eq!(
        fs::read_to_string(stack.manager.project.join("sentinel")).unwrap(),
        "source"
    );
    stack.manager.stop();
}

#[test]
#[ignore = "requires installed PHP and a Rust compiler on PATH"]
fn an_umbrella_supervisor_runs_the_same_stack_and_stops_its_children() {
    let mut stack = Stack::new("supervisor");
    stack.start(&["a", "b"]);
    let (ia, ib) = (
        stack.status("a")["id"].as_str().unwrap().to_owned(),
        stack.status("b")["id"].as_str().unwrap().to_owned(),
    );
    assert_eq!(stack.get("a"), format!("php v1 {ia} | rust {ia} 1 | none"));
    assert_eq!(
        stack.routed("b"),
        format!("php v2 {ib} | rust {ib} 1 | none")
    );
    let ports: Vec<_> = ["a", "b"]
        .iter()
        .flat_map(|name| [stack.port(name, "API_PORT"), stack.port(name, "WEB_PORT")])
        .collect();
    stack.stop("a");
    // The supervisor's API and PHP children ended with it; B is untouched.
    assert!(closed(ports[0]) && closed(ports[1]));
    assert!(stack.get("b").ends_with(&format!("rust {ib} 2 | none")));
    stack.stop("b");
    assert!(ports.iter().all(|port| closed(*port)));
    stack.manager.stop();
}

/// Stops the hybrid fixture's workspaces and resets their owned data, including
/// named volumes, even when an assertion failed part-way.
struct Owned<'a>(&'a Stack);

impl Owned<'_> {
    fn reset(&self, workspace: &str) -> Value {
        let plan = call(
            &self.0.manager.root,
            &["workspace", "data-reset", "-w", workspace],
        )["data"]
            .clone();
        call(
            &self.0.manager.root,
            &[
                "workspace",
                "data-reset",
                "-w",
                workspace,
                "--confirm",
                plan["digest"].as_str().unwrap(),
            ],
        )["data"]
            .clone()
    }
}

impl Drop for Owned<'_> {
    fn drop(&mut self) {
        let listed = call(&self.0.manager.root, &["workspace", "list"])["data"].clone();
        let ids: Vec<String> = ["workspaces", "tombstones"]
            .iter()
            .flat_map(|key| listed[*key].as_array().cloned().unwrap_or_default())
            .filter_map(|s| s["id"].as_str().map(str::to_owned))
            .collect();
        for id in &ids {
            if matches!(
                self.0.status(id)["state"].as_str(),
                Some("running" | "degraded" | "starting")
            ) {
                self.0.stop(id);
            }
            let _ = command(&self.0.manager.root)
                .args(["workspace", "data-reset", "-w", id])
                .output()
                .map(|plan| serde_json::from_slice::<Value>(&plan.stdout))
                .map(|plan| {
                    if let Ok(plan) = plan
                        && let Some(digest) = plan["data"]["digest"].as_str()
                    {
                        let _ = command(&self.0.manager.root)
                            .args(["workspace", "data-reset", "-w", id, "--confirm", digest])
                            .output();
                    }
                });
        }
    }
}

fn volume_exists(endpoint: &str, name: &str) -> bool {
    Command::new("docker")
        .args(["--host", endpoint, "volume", "inspect", name])
        .env_remove("DOCKER_CONTEXT")
        .output()
        .unwrap()
        .status
        .success()
}

#[test]
#[ignore = "requires the desktop-linux Docker engine, installed PHP and a Rust compiler"]
fn hybrid_workspaces_keep_compose_data_through_restart_until_reset() {
    let mut stack = Stack::new("hybrid");
    {
        let owned = Owned(&stack);
        stack.start(&["a", "b"]);
        let first = |name: &str| stack.generation(name, "cache");
        let (ga, gb) = (first("a"), first("b"));
        let (ia, ib) = (
            stack.status("a")["id"].as_str().unwrap().to_owned(),
            stack.status("b")["id"].as_str().unwrap().to_owned(),
        );
        assert_eq!(
            stack.get("a"),
            format!("php v1 {ia} | rust {ia} 1 | cache {ga}")
        );
        assert_eq!(
            stack.routed("b"),
            format!("php v2 {ib} | rust {ib} 1 | cache {gb}")
        );
        let receipts = |name: &str| {
            stack.status(name)["runtime"]["services"]["cache"]["report"]["compose"].clone()
        };
        let (ra, rb) = (receipts("a"), receipts("b"));
        assert_ne!(ra["containers"], rb["containers"]);
        assert_ne!(ra["volumes"], rb["volumes"]);
        let plan = stack.plan("a", "cache");
        let endpoint = plan["services"]["cache"]["compose"]["endpoint"]
            .as_str()
            .unwrap()
            .to_owned();
        let volume = |receipt: &Value| {
            receipt["volumes"]
                .as_object()
                .unwrap()
                .keys()
                .next()
                .unwrap()
                .clone()
        };
        let (va, vb) = (volume(&ra), volume(&rb));
        // Restart keeps the volume: the cache still reports A's first generation.
        stack.stop("a");
        assert!(stack.get("b").ends_with(&format!("cache {gb}")));
        stack.start(&["a"]);
        assert_ne!(stack.generation("a", "cache"), ga);
        assert!(
            stack
                .get("a")
                .ends_with(&format!("rust {ia} 2 | cache {ga}"))
        );
        // Reset replaces A's volume and counter; B keeps both.
        stack.stop("a");
        let reset = owned.reset("a");
        assert_eq!(reset["operation"]["phase"], "succeeded", "{reset}");
        assert!(!volume_exists(&endpoint, &va));
        stack.start(&["a"]);
        let ga2 = first("a");
        assert_eq!(
            stack.get("a"),
            format!("php v1 {ia} | rust {ia} 1 | cache {ga2}")
        );
        assert!(
            stack
                .get("b")
                .ends_with(&format!("rust {ib} 3 | cache {gb}"))
        );
        // Removal retires A; resetting both workspaces removes every fixture volume.
        let va2 = volume(&receipts("a"));
        stack.stop("a");
        stack.stop("b");
        call(&stack.manager.root, &keep_all("a"));
        assert_eq!(owned.reset(&ia)["operation"]["phase"], "succeeded");
        assert_eq!(owned.reset("b")["operation"]["phase"], "succeeded");
        for name in [&va, &va2, &vb] {
            assert!(!volume_exists(&endpoint, name));
        }
        assert_eq!(
            fs::read_to_string(stack.manager.project.join("sentinel")).unwrap(),
            "source"
        );
    }
    stack.manager.stop();
}
