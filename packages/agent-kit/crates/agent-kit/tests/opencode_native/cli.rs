use super::*;
use canonic_agent_kit::{
    opencode::{
        api::session::transcript::Transcript,
        cli::{
            Account, Arguments, Call, Connection, Conversation, Format, Inspection, Period,
            Records, Route, Run, RunOptions, Session as Command, Statistics, Tool,
        },
    },
    sessions::InputMode,
};

struct Profile<'a> {
    program: &'a Path,
    root: &'a Path,
    project: &'a Path,
    home: &'a Path,
    config: String,
    token: String,
}

impl Profile<'_> {
    async fn private_configuration(&self) {
        use canonic_agent_kit::opencode::cli::{Mcp, Transfer};
        let local = Connection::Standalone;
        let account = |id: &str, active: bool| {
            serde_json::json!({
                "id": id, "label": id, "integrationID": "offline", "active":active,
                "value":{"type":"key","key":"synthetic-example"}
            })
        };
        let input =
            serde_json::to_vec(&[account("cred_a", true), account("cred_b", false)]).unwrap();
        let import = || Transfer::ImportStdin.arguments(local).unwrap();
        let export = || {
            Transfer::ExportIntegration("offline")
                .arguments(local)
                .unwrap()
        };
        self.invoke("import accounts", import(), &input).await;
        let selection = Account::Switch {
            provider: "offline",
            account: "cred_b",
        };
        self.invoke(
            "switch account",
            selection.arguments_with(local).unwrap(),
            &[],
        )
        .await;
        self.invoke("repeat import", import(), &input).await;
        let snapshot = self.json("selected accounts", export()).await;
        let entries = snapshot.as_array().expect("account list");
        assert_eq!(entries.len(), 2);
        assert!(entries.contains(&account("cred_a", false)));
        assert!(entries.contains(&account("cred_b", true)));
        let logout = Account::Logout {
            provider: "offline",
            account: "cred_a",
        };
        self.invoke("remove account", logout.arguments_with(local).unwrap(), &[])
            .await;
        let remaining = self.json("remaining account", export()).await;
        assert!(remaining == serde_json::json!([account("cred_b", true)]));

        // Save inert configuration last. No process or connection can
        // be started from it by a subsequent server launch.
        let remote = Mcp::Http {
            id: "preview",
            url: "https://preview.invalid/mcp",
            global: false,
        };
        self.invoke(
            "remote metadata",
            remote.register(&[("X-Mode", "sample")]).unwrap(),
            &[],
        )
        .await;
        let command = ["example-tool".into(), "--global".into()];
        let child = Mcp::Stdio {
            id: "sample",
            command: &command,
            global: false,
        };
        self.invoke(
            "local metadata",
            child.register(&[("MODE", "sample")]).unwrap(),
            &[],
        )
        .await;
        let bytes = fs::read(self.project.join("opencode.json")).unwrap();
        let config: Value = serde_json::from_slice(&bytes).expect("registered MCP config");
        let servers = &config["mcp"]["servers"];
        assert!(servers["preview"]["headers"]["X-Mode"] == "sample");
        assert!(servers["sample"]["environment"]["MODE"] == "sample");
        assert!(servers["sample"]["command"] == serde_json::json!(["example-tool", "--global"]));
    }

    async fn invoke(&self, label: &str, args: Arguments, input: &[u8]) -> Vec<u8> {
        let mut child = confined(
            self.root,
            self.project,
            self.program,
            self.home,
            Network::CliLoopback,
        );
        child
            .env("OPENCODE_CONFIG_CONTENT", &self.config)
            .env("FIXTURE_PROVIDER_TOKEN", &self.token);
        let reply = args
            .capture_with_tail(child, input.to_vec(), prompt::limits(), 16_384)
            .await
            .expect("bounded CLI operation");
        if !reply.status.success() {
            let tail = String::from_utf8_lossy(&reply.stderr).to_ascii_lowercase();
            let reason = [
                "unknown option",
                "unknown argument",
                "unrecognized",
                "usage:",
                "requires",
                "invalid",
                "not found",
                "no session",
                "permission denied",
                "eperm",
                "econnrefused",
                "model",
                "provider",
                "timed out",
            ]
            .into_iter()
            .find(|marker| tail.contains(marker))
            .unwrap_or("unclassified");
            panic!("CLI {label} failed ({reason})");
        }
        assert!(reply.input_written, "CLI {label} input");
        reply.stdout
    }

    async fn run(
        &self,
        conversation: Conversation<'_>,
        prompt: Option<&str>,
        stdin: &[u8],
        expected: &str,
    ) {
        let args = Run {
            connection: Connection::Standalone,
            conversation,
            model: Some("offline/sample"),
            agent: Some("build"),
            format: Format::Json,
            prompt,
            ..Run::default()
        }
        .arguments_with(RunOptions {
            title: matches!(conversation, Conversation::New).then_some("Private fixture"),
            thinking: true,
            ..RunOptions::default()
        })
        .unwrap();
        let bytes = self.invoke("run", args, stdin).await;
        let mut decoder = Records::new(1_048_576, 16_777_216);
        let mut found = false;
        let mut accept = |event: Value| {
            assert!(event.is_object(), "CLI record");
            found |= event.to_string().contains(expected);
        };
        for piece in bytes.chunks(97) {
            decoder.push(piece, &mut accept).expect("CLI event");
        }
        decoder.finish(accept).unwrap();
        assert!(found, "missing model reply");
    }

    async fn session(&self, label: &str, command: Command<'_>) -> Vec<u8> {
        let args = command.arguments_with(Connection::Standalone).unwrap();
        self.invoke(label, args, &[]).await
    }

    async fn list(&self) -> Vec<Value> {
        let output = self
            .session(
                "list",
                Command::List {
                    max_count: Some(1),
                    format: Format::Json,
                },
            )
            .await;
        let rows: Vec<Value> = serde_json::from_slice(&output).expect("CLI session list");
        assert!(rows.len() <= 1);
        rows
    }

    async fn export(&self, id: &str, sanitize: bool) -> Transcript {
        let output = self
            .session("export", Command::Export { id, sanitize })
            .await;
        let data = serde_json::from_slice(&output).expect("CLI session export");
        let transcript = Transcript::new(data).expect("CLI transfer format");
        assert!(transcript.data()["info"]["id"] == id, "session identity");
        transcript
    }

    async fn json(&self, label: &str, args: Arguments) -> Value {
        let bytes = self.invoke(label, args, &[]).await;
        assert!(
            !bytes
                .windows(self.token.len())
                .any(|part| part == self.token.as_bytes()),
            "CLI {label} disclosed a credential"
        );
        serde_json::from_slice(&bytes).expect("CLI JSON")
    }

    async fn inspect(&self, id: &str) {
        let local = Connection::Standalone;
        let args = Tool::Models.arguments_with(local).unwrap();
        let models = self.invoke("models", args, &[]).await;
        assert!(
            String::from_utf8_lossy(&models)
                .lines()
                .any(|m| m == "offline/sample")
        );
        let args = Account::List(Format::Json).arguments_with(local).unwrap();
        let accounts = self.json("accounts", args).await;
        assert!(
            accounts
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["id"] == "offline")
        );
        let agents = self
            .json("agents", Inspection::Agents.arguments(local).unwrap())
            .await;
        assert!(
            agents
                .as_array()
                .unwrap()
                .iter()
                .any(|agent| agent["id"] == "build")
        );
        let args = Statistics {
            period: Period::All,
            format: Format::Json,
            ..Statistics::default()
        }
        .arguments(local)
        .unwrap();
        let stats = self.json("stats", args).await;
        assert_eq!(stats["sessions"].as_u64(), Some(1));
        assert_eq!(stats["tools"]["mode"].as_str(), Some("detail"));
        let params = [("sessionID", id)];
        let path = format!("/api/session/{id}");
        let api = |route| {
            Call {
                route,
                headers: &[("Accept", "application/json")],
                data: None,
            }
            .arguments(local)
            .unwrap()
        };
        let operation = api(Route::Operation {
            id: "session.get",
            parameters: &params,
        });
        let raw = api(Route::Raw {
            method: "GET",
            path: &path,
        });
        // Both CLI forms write the HTTP envelope directly to stdout.
        let named = self.json("operation", operation).await;
        let session = &named["data"];
        assert!(session["id"] == id, "named session identity");
        assert!(session["title"] == "Private fixture", "named session title");
        let response = self.json("raw", raw).await;
        let actual = &response["data"];
        assert!(actual["id"] == session["id"] && actual["title"] == session["title"]);
    }

    async fn round_trip(&self) {
        self.run(
            Conversation::New,
            Some("--cli-fixture"),
            b"",
            "first answer",
        )
        .await;
        let rows = self.list().await;
        let id = rows
            .first()
            .and_then(|row| row["id"].as_str())
            .expect("saved CLI session");
        self.run(
            Conversation::Resume(id),
            None,
            b"cli-followup",
            "continued answer",
        )
        .await;
        let full = self.export(id, false).await;
        let clean = self.export(id, true).await;
        self.inspect(id).await;
        for text in [
            "--cli-fixture",
            "cli-followup",
            "first answer",
            "continued answer",
        ] {
            assert!(full.data().to_string().contains(text), "raw history");
            assert!(
                !clean.data().to_string().contains(text),
                "sanitized history"
            );
        }
        let file = self.root.join("approved transfer.json");
        fs::write(&file, serde_json::to_vec(full.data()).unwrap()).unwrap();
        self.session("delete", Command::Delete(id)).await;
        assert!(self.list().await.is_empty());
        let target = self.root.join("imported");
        fs::create_dir(&target).unwrap();
        self.session(
            "import",
            Command::Import {
                source: file.as_os_str(),
                directory: Some(&target),
            },
        )
        .await;
        let loaded = self.export(id, false).await;
        assert!(loaded.data()["info"]["location"]["directory"] == serde_json::json!(target));
        assert!(
            loaded.data()["messages"] == full.data()["messages"],
            "restored transcript"
        );
        self.session("remove import", Command::Delete(id)).await;
        assert!(self.list().await.is_empty());
    }
}

#[test]
#[ignore = "requires an isolated CLI with private loopback and an offline model"]
fn isolated_cli_resumes_exports_and_restores_a_private_session() {
    let binary = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").unwrap());
    assert!(binary.is_absolute());
    let program = binary.canonicalize().unwrap();
    let home = dirs::home_dir().unwrap().canonicalize().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(!program.starts_with(&home) && !root.starts_with(&home));
    let project = root.join("cli-project");
    fs::create_dir(&project).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (peer, config, token) = prompt::model(&root, &project, &home).await;
            let cli = Profile {
                program: &program,
                root: &root,
                project: &project,
                home: &home,
                config,
                token,
            };
            cli.round_trip().await;
            cli.private_configuration().await;
            peer.exchange(vec![], InputMode::Once, prompt::limits())
                .unwrap()
                .finish()
                .await
                .unwrap();
        });
}
