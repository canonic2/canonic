//! A new clone, before any local setup files have been committed.
use super::*;

/// Check the executable on PATH independently of the development target and
/// any running MCP connection. Only preview, since release builds ignore
/// `HUB_TEST_USER_DIR`. Never start a manager or publish agent settings.
#[test]
#[ignore = "requires an installed Hub CLI"]
fn installed_cli_and_new_mcp_session_preview_the_same_project() {
    let installed = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .filter(|path| path.is_absolute())
        .map(|path| path.join("hub"))
        .find(|path| path.is_file())
        .expect("install Hub on PATH");
    assert_ne!(
        installed.canonicalize().unwrap(),
        Path::new(env!("CARGO_BIN_EXE_hub")).canonicalize().unwrap()
    );
    let temp = TempDir::new_in(short_parent()).unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("app");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&project).unwrap();
    let hub = || {
        let mut command =
            isolated_command(installed.to_str().unwrap(), &home, "/usr/bin:/bin".as_ref());
        command.current_dir(&project).arg("--project").arg(&project);
        command
    };
    let version = hub().arg("--version").output().unwrap();
    assert!(version.status.success());
    let version = String::from_utf8(version.stdout).unwrap();
    let cli = hub()
        .args(["setup", "--agent", "codex", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(cli.status.success(), "{cli:?}");
    let preview = serde_json::from_slice::<Value>(&cli.stdout).unwrap();
    let mut client = Client::launch_command(&temp.path().join("unused"), &project, hub());
    let connected = client.initialize("2025-11-25", json!({}));
    let server = &connected["result"]["serverInfo"]["version"];
    assert_eq!(
        version.split_whitespace().last(),
        server.as_str(),
        "{version}"
    );
    let result = client.call("setup_preview", json!({"agents":["codex"]}));
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(
        result["data"]["root"],
        json!(project.canonicalize().unwrap())
    );
    assert_eq!(preview["data"]["agents"], result["data"]["agents"]);
    assert_eq!(preview["data"]["changed"], result["data"]["changed"]);
    eprintln!(
        "{} {server} instructions={}B preview={}B",
        installed.display(),
        connected["result"]["instructions"].as_str().unwrap().len(),
        result.to_string().len()
    );
    assert!(client.close().success());
    assert!(fs::read_dir(project).unwrap().next().is_none());
}

#[test]
fn git_creation_from_a_subdirectory_needs_no_init_or_agent_setup() {
    let project = Project {
        manager: Manager::create(true),
        path: "/usr/bin:/bin".into(),
    };
    let repo = project.home().join("repo");
    let child = repo.join("src");
    fs::create_dir_all(&child).unwrap();
    git::initialize_using(&repo, || project.command("/usr/bin/git"));
    let result = project
        .command(env!("CARGO_BIN_EXE_hub"))
        .current_dir(&child)
        .args([
            "--json",
            "workspace",
            "create",
            "topic",
            "--from",
            "HEAD",
            "--no-fetch",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let checkout = repo.with_file_name("repo-topic");
    assert!(checkout.join("tracked").is_file(), "{result:?}");
    assert!(checkout.join(".hub/local/workspace.json").is_file());
    assert!(!repo.join("hub.yml").exists());
    assert!(!repo.join(".hub/config.yml").exists());
    let stopped = project
        .command(env!("CARGO_BIN_EXE_hub"))
        .current_dir(repo)
        .args(["manager", "stop"])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{stopped:?}");
}

#[test]
fn fresh_setup_repeat_repair_and_two_checkouts_use_one_selection() {
    let mut project = Project {
        manager: Manager::create(true),
        path: "/usr/bin:/bin".into(),
    };
    let host = format!(
        concat!(
            "#!/bin/sh\n",
            "test -t 0 && test -f .mcp.json || exit 91\n",
            "for arg do test \"$arg\" != 'Read tracked' || cat tracked >> result; done\n",
            "printf '\\033[2K Choose a format\\r\\n Enter to select\\r\\n'\n",
            "while [ ! -f fixture-choice ]; do /bin/sleep 0.02; done\n",
            "HUB_TEST_USER_DIR='{user}' '{hub}' agent report done 'Read tracked' || exit 92\n",
            "while IFS= read -r line; do :; done\n",
        ),
        user = user_dir(&project.manager.root).display(),
        hub = env!("CARGO_BIN_EXE_hub"),
    );
    project.install_host_fixtures([&host, "#!/bin/sh\nexit 1\n"]);
    fs::create_dir_all(project.home().join(".claude")).unwrap();
    fs::write(project.home().join(".claude/.claude.json"), "{}").unwrap();
    let main = &project.manager.project;
    fs::write(main.join(".gitignore"), ".hub/local/\n").unwrap();
    project.initialize();
    let setup = |args: &[&str]| {
        let output = project
            .command(env!("CARGO_BIN_EXE_hub"))
            .current_dir(main)
            .args(["--json", "setup"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["data"].clone()
    };
    let result = setup(&[
        "--agent", "claude", "--agent", "codex", "--agent", "agy", "--yes",
    ]);
    assert_eq!(result["applied"], true, "{result}");
    let files = [".mcp.json", ".codex/config.toml", ".agents/mcp_config.json"];
    let snapshot = || {
        files.map(|file| {
            let path = main.join(file);
            (
                fs::read(&path).unwrap(),
                fs::metadata(path).unwrap().modified().unwrap(),
            )
        })
    };
    let before = snapshot();
    let started = Instant::now();
    assert_eq!(setup(&[])["changed"], false);
    eprintln!(
        "repeat {:?}, {} native files unchanged",
        started.elapsed(),
        files.len()
    );
    assert_eq!(snapshot(), before);
    let mut client = project.mcp(main);
    for tool in ["setup_preview", "setup"] {
        let response = client.call(tool, json!({}));
        assert_eq!(response["data"], json!({"state":"unchanged"}), "{response}");
    }
    assert!(client.close().success());
    for name in ["first", "second"] {
        let began = Instant::now();
        let checkout = project.create(name, "configured");
        for file in files {
            let data = fs::read_to_string(checkout.join(file)).unwrap();
            assert!(data.contains("hub"), "{file}: {data}");
        }
        if cfg!(target_os = "macos") {
            run_in_checkout(&project, &checkout, began);
        }
        if name == "first" {
            for file in files {
                fs::remove_file(main.join(file)).unwrap();
            }
            let repaired = setup(&["--yes"]);
            assert_eq!(repaired["changed"], true, "{repaired}");
            assert_eq!(
                snapshot().map(|(bytes, _)| bytes),
                before.clone().map(|(bytes, _)| bytes)
            );
            assert_eq!(setup(&[])["changed"], false);
        }
    }
}

fn run_in_checkout(project: &Project, checkout: &Path, began: Instant) {
    let mut client = project.mcp(checkout);
    let task = client.call("task_show", json!({"section":"summary"}));
    assert_eq!(task["ok"], true, "{task}");
    let request = json!({"kind":"claude","prompt":"Read tracked","request_id":fresh_id()});
    let started = client.call("agent_start", request.clone());
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    let execution = &started["data"]["execution"];
    assert_eq!(
        client.call("agent_start", request)["data"]["execution"],
        *execution
    );
    let attention = client.call(
        "agent_wait",
        json!({
            "execution":execution,"states":["attention"],"timeout_ms":5000
        }),
    );
    assert_eq!(
        attention["data"]["milestone"]["kind"], "question",
        "{attention}"
    );
    assert_eq!(
        fs::read_to_string(checkout.join("result")).unwrap(),
        "committed\n"
    );
    eprintln!(
        "create through fixture work and question {:?}",
        began.elapsed()
    );
    // Release only this simulated ordinary question. No terminal input is sent.
    fs::write(checkout.join("fixture-choice"), "plain").unwrap();
    let done = client.call("agent_wait", json!({
        "execution":execution,"since":attention["data"]["cursor"],"states":["done"],"timeout_ms":5000
    }));
    assert_eq!(done["data"]["milestone"]["identity"], "verified", "{done}");
    assert_eq!(done["data"]["milestone"]["text"], "Read tracked", "{done}");
    assert!(client.close().success());
}
