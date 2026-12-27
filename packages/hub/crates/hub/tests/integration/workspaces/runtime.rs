//! Real native process graphs, private logs and lifecycle owner interruption.
#![cfg(test)]

use super::*;

mod agent_relay;
mod commands;
mod compose;
mod handover;
mod inspection;
mod mcp;
mod native;
mod ports;
mod routing;
mod sandbox;
mod secrets;
mod shells;
mod stacks;
mod targets;

struct Runtime {
    manager: Manager,
    roots: Vec<String>,
    owners: std::sync::Mutex<Vec<UnixStream>>,
    requests: std::sync::atomic::AtomicUsize,
}

impl Runtime {
    fn new(recipe: Value) -> Self {
        Self::with_manager(Manager::new(), recipe)
    }
    fn with_manager(manager: Manager, recipe: Value) -> Self {
        let Value::Object(recipe) = recipe else {
            panic!("fixture recipe must be an object")
        };
        fs::write(
            manager.checkout.join("hub.yml"),
            serde_json::to_vec(&recipe).unwrap(),
        )
        .unwrap();
        manager.attach();
        let roots = recipe
            .get("services")
            .and_then(Value::as_object)
            .map_or_default(|services| services.keys().cloned().collect());
        Self {
            manager,
            roots,
            owners: std::sync::Mutex::default(),
            requests: std::sync::atomic::AtomicUsize::new(10000),
        }
    }
    /// Historical native fixtures written as configuration version 1, which
    /// Hub converts to version 2 in memory whenever it reads the file.
    fn migrated(configuration: Value) -> Self {
        Self::new(configuration)
    }
    fn call(&self, args: &[&str]) -> Value {
        call(&self.manager.root, args)["data"].clone()
    }
    fn begin(&self) -> Value {
        self.admit(
            "acme",
            &self.roots,
            false,
            &std::collections::BTreeMap::new(),
        )
    }
    fn admit(
        &self,
        workspace: &str,
        targets: &[String],
        detach: bool,
        overrides: &std::collections::BTreeMap<String, String>,
    ) -> Value {
        // The fixture authors all roots through an explicit target request;
        // this is not a product default or a workspace-wide launch endpoint.
        let input = raw(
            &self.manager.root,
            &json!({"command":"target_inputs","workspace":workspace,"targets":targets}),
        );
        assert!(input["code"].is_null(), "{input}");
        let environment: std::collections::BTreeMap<_, _> = input["data"]["keys"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|key| {
                let key = key.as_str().unwrap();
                overrides
                    .get(key)
                    .cloned()
                    .or_else(|| std::env::var(key).ok())
                    .map(|value| (key.to_owned(), value))
            })
            .collect();
        let request = format!(
            "{:032x}",
            self.requests
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        );
        let action = json!({"command":"run_targets","workspace":workspace,"targets":targets,"request_id":request,"detach":detach,"environment":environment});
        if detach {
            let reply = raw(&self.manager.root, &action);
            assert!(reply["code"].is_null(), "{reply}");
            return reply["data"].clone();
        }
        let (reply, owner) = raw_owner(&self.manager.root, &action);
        assert!(reply["code"].is_null(), "{reply}");
        self.owners.lock().unwrap().push(owner);
        reply["data"].clone()
    }
    fn start(&self) -> Value {
        self.settled(self.begin())
    }
    fn settled(&self, mut result: Value) -> Value {
        let deadline = Instant::now() + Duration::from_secs(18);
        while matches!(
            result["operation"]["phase"].as_str(),
            Some("accepted" | "effect_pending")
        ) {
            assert!(
                Instant::now() < deadline,
                "startup did not settle: {result}; observed workspace: {}",
                self.status()
            );
            std::thread::sleep(Duration::from_millis(30));
            result = self.call(&[
                "operation",
                "show",
                result["operation"]["id"].as_str().unwrap(),
            ]);
        }
        if result["operation"]["phase"] == "failed" {
            use std::io::Write as _;
            // A full captured stderr pipe must not turn a startup result into a test panic.
            let _ = writeln!(
                std::io::stderr(),
                "Failed startup workspace: {}",
                self.status()
            );
        }
        result
    }
    /// Inspect an exact saved node receipt selected by a public execution result.
    fn saved_node(&self, execution: &Value, target: &str) -> Value {
        let generation = node_id(execution, target);
        let mut run = committed_state(&self.manager.root)["runs"][generation].clone();
        assert_eq!(run["id"], generation);
        // The durable path is project-relative; fixture I/O needs its resolved
        // location, just as the runtime's registry view does.
        run["plan_path"] = json!(
            project_of(&self.manager.root)
                .canonicalize()
                .unwrap()
                .join(run["plan_path"].as_str().unwrap())
        );
        run
    }
    fn status(&self) -> Value {
        self.call(&["workspace", "show", "-w", "acme"])
    }
    fn wait(&self, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(18);
        loop {
            let value = self.status();
            if predicate(&value) {
                return value;
            }
            assert!(
                Instant::now() < deadline,
                "runtime did not reach expected state: {value}"
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    fn stop(&self) -> Value {
        self.call(&["process", "stop", "-w", "acme"]);
        self.wait(|s| s["state"] == "stopped" || s["state"] == "recovery_required")
    }
}

fn node_id<'a>(execution: &'a Value, target: &str) -> &'a str {
    execution["execution"]["roots"][target]
        .as_str()
        .or_else(|| {
            execution["instances"]
                .as_array()?
                .iter()
                .find(|node| node["target"] == target)?["id"]
                .as_str()
        })
        .expect("execution must name the exact selected node")
}

fn node() -> String {
    String::from_utf8(
        Command::new("node")
            .args(["-p", "process.execPath"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .into()
}

fn port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let workspaces = self.call(&["workspace", "list", "--details"]);
        for workspace in workspaces["workspaces"].as_array().unwrap() {
            let selector = workspace["id"].as_str().unwrap();
            if workspace.get("executions").is_some() {
                if workspace["state"] == "stopped" {
                    continue;
                }
                let _ = command(&self.manager.root)
                    .args(["process", "stop", "-w", selector])
                    .output();
                // The owner settles what the stop leaves; wait for it boundedly.
                let deadline = Instant::now() + Duration::from_secs(12);
                let mut current = self.call(&["workspace", "show", "-w", selector]);
                while Instant::now() < deadline
                    && current["instances"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|instance| instance["phase"] != "stopped")
                {
                    std::thread::sleep(Duration::from_millis(50));
                    current = self.call(&["workspace", "show", "-w", selector]);
                }
                if let Some(services) = current["runtime"]["services"].as_object() {
                    for observation in services.values() {
                        for native in observation["report"]["members"]
                            .as_array()
                            .into_iter()
                            .flatten()
                        {
                            cleanup_native(native);
                        }
                        cleanup_native(&observation["report"]["application"]);
                        for native in observation["report"]["escaped_members"]
                            .as_array()
                            .into_iter()
                            .flatten()
                        {
                            cleanup_native(native);
                        }
                    }
                }
                continue;
            }
            let status = self.call(&["workspace", "show", "-w", selector]);
            if status["generation_id"].is_string() {
                if matches!(
                    status["state"].as_str(),
                    Some("starting" | "running" | "degraded" | "stopping")
                ) {
                    let _ = command(&self.manager.root)
                        .args(["process", "stop", "-w", selector])
                        .output();
                }
                let deadline = Instant::now() + Duration::from_secs(12);
                while Instant::now() < deadline {
                    let status = self.call(&["workspace", "show", "-w", selector]);
                    if matches!(
                        status["state"].as_str(),
                        Some("stopped" | "recovery_required")
                    ) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                // A failed assertion must still clean only these fixture's recorded births.
                let current = self.call(&["workspace", "show", "-w", selector]);
                if let Some(services) = current["runtime"]["services"].as_object() {
                    for service in services.values() {
                        if let Some(report) = service["report"].as_object() {
                            let mut natives = report
                                .get("members")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            if let Some(app) = report.get("application") {
                                natives.push(app.clone());
                            }
                            for native in natives {
                                cleanup_native(&native);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn cleanup_native(saved: &Value) {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    if let Some(pid) = saved["pid"].as_u64().and_then(|p| i32::try_from(p).ok())
        && let Ok(info) = libproc::proc_pid::pidinfo::<libproc::bsd_info::BSDInfo>(pid, 0)
        && Some(info.pbi_start_tvsec) == saved["birth_seconds"].as_u64()
        && Some(info.pbi_start_tvusec) == saved["birth_micros"].as_u64()
    {
        let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
    }
}
