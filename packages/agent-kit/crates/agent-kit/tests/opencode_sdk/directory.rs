use super::*;
use canonic_agent_kit::opencode::sdk::directory::{Directory, Reply};
use serde_json::Value;

#[cfg(feature = "relay")]
#[path = "checkout.rs"]
mod checkout;
#[cfg(feature = "relay")]
#[path = "discovery.rs"]
pub(super) mod discovery;
#[cfg(feature = "relay")]
#[path = "terminals.rs"]
mod terminals;
#[cfg(feature = "relay")]
pub(super) use terminals::handoff;

pub(super) fn language_servers() -> Value {
    json!({"off":{"disabled":true},"sample":{
        "command":["unused-example-lsp","--stdio"], "extensions":[".acme"],
        "env":{"LANG":"C"}, "initialization":{"lint":{"onSave":true}}
    }})
}

struct Project<'a> {
    host: &'a mut Host,
    scope: Directory,
}

impl Project<'_> {
    async fn request(&mut self, method: &str, input: Input<'_>, reply: Reply) -> Output {
        let ticket = self
            .scope
            .start(self.host, method, input, &Headers::new(), reply)
            .await
            .expect("start location call");
        match result(self.host, &ticket).await {
            Poll::Complete(out) => out,
            _ => panic!("incomplete SDK operation {method}"),
        }
    }

    async fn data(&mut self, method: &str, input: &Value) -> Value {
        let Output::Json(data) = self.request(method, Input::Json(input), Reply::Data).await else {
            panic!("expected location data")
        };
        data
    }

    async fn bytes(&mut self, method: &str, input: &Value) -> Vec<u8> {
        let Output::Bytes(bytes) = self.request(method, Input::Json(input), Reply::Bytes).await
        else {
            panic!("expected binary output")
        };
        bytes
    }

    async fn empty(&mut self, method: &str, input: &Value) {
        self.request(method, Input::Json(input), Reply::Empty).await;
    }

    async fn reserve(&mut self, location: &Value) -> (Value, Value) {
        use super::inventory::read;
        let flags = self.data("experimental.flag.get", &json!({})).await;
        assert!(flags["side_threads"] == true);
        let id = &self.scope.project()["id"];
        let update = json!({"projectID":id,"name":"local"});
        let renamed = read(self.host, "project.update", &update).await;
        assert!(renamed["id"] == *id && renamed["name"] == "local");
        let Output::Json(shells) =
            offline_request(self.host, "config.shells", Input::Omitted).await
        else {
            panic!("shell inventory")
        };
        assert!(
            shells
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["path"] == "/bin/sh")
        );
        // The 2.7 resolver reopens saved scratch locations. Seed a
        // disposable legacy directory in the isolated data root.
        let root = Path::new(location["directory"].as_str().unwrap())
            .parent()
            .unwrap();
        let folder =
            root.join("XDG_DATA_HOME/opencode/scratch/12345678-1234-4321-8765-123456789abc");
        std::fs::create_dir_all(&folder).unwrap();
        let scratch = json!({"directory":folder});
        let key = json!({"location":scratch});
        let temporary = read(self.host, "location.get", &key).await;
        assert!(
            temporary["project"]["id"]
                .as_str()
                .unwrap()
                .starts_with("scratch-")
        );
        (scratch, temporary)
    }

    async fn reload(&mut self, location: &Value) {
        use super::inventory::read;
        use canonic_agent_kit::opencode::config::{Release, flags::Flags};
        let (scratch, temporary) = self.reserve(location).await;
        let hidden = temporary["project"]["id"].clone();
        let id = &self.scope.project()["id"];
        let pending = self.host.directories();
        self.host.invalidate_directories();
        let patch = json!({"experimental":{"mcp_apps":true}});
        assert!(
            offline_call(self.host, "experimental.config.update", &patch).await
                == Output::Undefined
        );
        assert!(
            offline_request(self.host, "location.reload", Input::Omitted).await
                == Output::Undefined
        );
        assert!(
            pending
                .bind(scratch["directory"].as_str().unwrap(), temporary)
                .is_err()
        );
        let ticket = self
            .scope
            .start(
                self.host,
                "experimental.flag.get",
                Input::Omitted,
                &Headers::new(),
                Reply::Data,
            )
            .await;
        assert!(ticket.is_err());
        let current = self.host.directories();
        let info = read(self.host, "location.get", &json!({"location":location})).await;
        let renewed = current
            .bind(location["directory"].as_str().unwrap(), info)
            .unwrap();
        assert!(renewed.project()["id"] == *id);
        let projects = read(self.host, "project.list", &json!({"archived":true})).await;
        let entries = projects.as_array().unwrap();
        assert!(
            entries
                .iter()
                .any(|v| v["id"] == *id && v["name"] == "local")
        );
        assert!(entries.iter().all(|v| v["id"] != hidden));
        let key = json!({"location":scratch});
        let reopened = read(self.host, "location.get", &key).await;
        assert!(
            reopened["project"]["id"] == hidden && reopened["directory"] == scratch["directory"]
        );
        let config = read(self.host, "config.get", &json!({"location":location})).await;
        let servers = language_servers();
        assert!(
            config
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["info"]["lsp"] == servers)
        );
        assert!(
            config
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["info"]["experimental"]["mcp_apps"] == true
                    && e["info"]["experimental"]["sidebar_multi_select"] == true)
        );
        self.scope = renewed;
        let flags = self.data("experimental.flag.get", &json!({})).await;
        // Only mcp_apps is shadowed by the higher-priority document.
        let settings = Flags::from_entries_for(Release::V2_7_0, &config).unwrap();
        let resolved = settings.resolve("stable", "");
        for name in ["mcp_apps", "side_threads", "sidebar_multi_select"] {
            assert!(flags[name] == resolved[name].enabled);
        }
        assert!(
            flags["mcp_apps"] == false
                && flags["side_threads"] == true
                && flags["sidebar_multi_select"] == true
        );
    }

    async fn files(&mut self, directory: &Path) {
        let path = "docs/sample bytes.bin";
        let key = json!({"path":path});
        let bytes = &[0, 255, 32, 10, 140, 128];
        let upload = Input::Bytes {
            object: &key,
            field: "payload",
            data: bytes,
        };
        let Output::Json(receipt) = self
            .request("experimental.fs.write", upload, Reply::Data)
            .await
        else {
            panic!("write receipt")
        };
        let target = directory.join(path);
        assert_eq!(receipt["path"], json!(target));
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        self.empty("experimental.fs.watch", &key).await;
        assert_eq!(self.bytes("fs.read", &key).await, bytes);
        let dir = self.data("fs.list", &json!({"path":"docs"})).await;
        assert_eq!(dir[0]["path"], path);
        let query = json!({"query":"sample","type":"file","limit":3});
        tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                let matches = self.data("fs.find", &query).await;
                if matches
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["path"] == path && v["type"] == "file")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("project index");
        assert!(!directory.join(".git").exists());
        let all = self.data("fs.find", &json!({"query":""})).await;
        let entries = all
            .as_array()
            .expect("empty query lists the indexed entries");
        assert!(
            entries
                .iter()
                .any(|entry| entry["path"] == path && entry["type"] == "file")
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry["path"] == "docs/" && entry["type"] == "directory")
        );
        std::fs::write(&target, b"changed").unwrap();
        assert_eq!(self.bytes("fs.read", &key).await, b"changed");
        self.empty("experimental.fs.unwatch", &key).await;
    }

    async fn artifacts(&mut self) {
        let list = self
            .data("experimental.artifacts.providers", &json!({}))
            .await;
        assert!(
            list.as_array().unwrap().iter().any(|v| v["id"] == "local"
                && v["audiences"].as_array().unwrap().contains(&json!("local")))
        );
        let create = json!({"provider":"local","visibility":"local","title":"Fixture",
            "entry":"index.html","files":{"index.html":"first"}});
        let info = self.data("experimental.artifacts.create", &create).await;
        let id = info["id"].as_str().unwrap();
        assert_eq!(info["provider"], "local");
        let key = json!({"artifactID":id});
        let filter = json!({"provider":"local"});
        let rows = self.data("experimental.artifacts.list", &filter).await;
        assert_eq!(rows[0]["id"], id);
        let before = self.data("experimental.artifacts.get", &key).await;
        assert_eq!(before["files"]["index.html"], "first");
        let change = json!({"artifactID":id,"entry":"index.html","files":{"index.html":"revised"}});
        let after = self.data("experimental.artifacts.update", &change).await;
        assert_eq!(after["id"], id);
        let view = json!({"artifactID":id,"path":"index.html"});
        assert_eq!(
            self.bytes("experimental.artifacts.view", &view).await,
            b"revised"
        );
        self.empty("experimental.artifacts.delete", &key).await;
        assert_eq!(
            self.data("experimental.artifacts.list", &filter).await,
            json!([])
        );
    }

    async fn run_command(&mut self, directory: &Path, command: &str) -> Value {
        let plan = json!({"command":command,"cwd":directory});
        let shell = self.data("shell.create", &plan).await;
        let id = shell["id"].as_str().unwrap();
        let key = json!({"id":id});
        let finished = tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                let info = self.data("shell.get", &key).await;
                if info["status"] != "running" {
                    break info;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("command exit");
        assert_eq!(finished["status"], "exited");
        assert_eq!(finished["exit"], 0);
        assert_eq!(finished["cwd"], json!(directory));
        key
    }

    async fn shell(&mut self, directory: &Path) {
        let key = self.run_command(directory, "/bin/echo example").await;
        let id = key["id"].as_str().unwrap();
        let first = self.data("shell.output", &json!({"id":id,"limit":3})).await;
        assert_eq!(first["output"], "exa");
        assert_eq!(first["cursor"], 3);
        let more = self
            .data("shell.output", &json!({"id":id,"cursor":first["cursor"]}))
            .await;
        assert_eq!(more["output"], "mple\n");
        assert_eq!(more["cursor"], more["size"]);
        self.empty("shell.remove", &key).await;
        let idle = self.data("shell.list", &json!({})).await;
        assert!(
            !idle
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["id"] == id && s["status"] == "running")
        );
    }
}

pub(super) async fn compare(host: &mut Host, directory: &Path, scenario: &Scenario) {
    let key = json!({"location":{"directory":directory}});
    let Output::Json(info) = offline_call(host, "location.get", &key).await else {
        panic!("resolve test location")
    };
    let scope = Directory::bind(host, directory.to_str().unwrap(), info).unwrap();
    let mut project = Project { host, scope };
    match scenario {
        Scenario::Files => project.files(directory).await,
        Scenario::Projects => project.reload(&key["location"]).await,
        #[cfg(feature = "relay")]
        Scenario::Checkout => project.checkout(directory).await,
        #[cfg(feature = "relay")]
        Scenario::Discovery => project.discovery(directory).await,
        #[cfg(feature = "relay")]
        Scenario::Terminal => project.terminal(directory).await,
        #[cfg(feature = "relay")]
        Scenario::Persistent => project.persistent(directory).await,
        Scenario::Artifacts => project.artifacts().await,
        Scenario::Shell => project.shell(directory).await,
        Scenario::Assets => {
            // The local-file plugin can publish after location discovery.
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let catalog = project.data("skill.list", &json!({})).await;
                    if catalog
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|s| s["id"] == "example-notes")
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("project skill publication");
            let manifest = json!({"skillID":"example-notes","path":"SKILL.md"});
            let text = project.bytes("experimental.skill.file", &manifest).await;
            assert!(
                String::from_utf8(text)
                    .unwrap()
                    .contains("Example skill text.")
            );
            // Local references live in the project. Only virtual skills
            // expose additional files through the skill resource map.
            let reference = json!({"path":".opencode/skills/example-notes/references/note.txt"});
            assert_eq!(
                project.bytes("fs.read", &reference).await,
                b"private example"
            );
            super::inventory::activate(project.host, &key["location"]).await;
        }
        _ => unreachable!(),
    }
}
