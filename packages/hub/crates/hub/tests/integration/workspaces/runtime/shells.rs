//! Real PTY shells: bound environment, resize, Ctrl+C, exit status, hang-up and stop.

use super::*;
use crate::owned_child::OwnedChild;
use crate::workspaces::mcp::Client;
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    sync::mpsc,
};

#[test]
fn agent_starts_in_a_shield_checkout_without_preset_authority() {
    let runtime = Runtime::new(json!({
        "version": 2,
        "env": {
            "SHIELD_LAUNCH_TOKEN": "recipe-fixture"
        }
    }));
    let checkout = &runtime.manager.checkout;
    let tools = runtime.manager.temp().join("tools");
    fs::create_dir(&tools).unwrap();
    fs::create_dir(checkout.join(".shield")).unwrap();
    fs::write(
        checkout.join(".shield/config.yml"),
        "schema_version: 1\npacks: []\nenforcement: enabled\n",
    )
    .unwrap();
    fs::write(
        tools.join("shield"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> shield-calls\nexit 90\n",
    )
    .unwrap();
    fs::write(
        tools.join("claude"),
        concat!(
            "#!/bin/sh\n",
            "test -z \"${SHIELD_LAUNCH_TOKEN+x}${HUB_SHIELD_LAUNCH_REF+x}\" || exit 91\n",
            "printf 'policy checkout: %s\\n' \"$PWD\"\n",
            "IFS= read -r line\n",
        ),
    )
    .unwrap();
    for name in ["shield", "claude"] {
        fs::set_permissions(tools.join(name), fs::Permissions::from_mode(0o700)).unwrap();
    }
    symlink(env!("CARGO_BIN_EXE_hub"), tools.join("hub")).unwrap();
    let path = format!("{}:/usr/bin:/bin", tools.display());
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        checkout,
        &[
            ("PATH", &path),
            ("SHIELD_LAUNCH_TOKEN", "caller-fixture"),
            ("HUB_SHIELD_LAUNCH_REF", "caller-fixture"),
        ],
    );

    let request = json!({"kind":"claude","request_id":fresh_id()});
    let launched = client.call("agent_start", request.clone());
    assert_eq!(
        launched["data"]["outcome"], "terminal_started",
        "{launched}"
    );
    let execution = launched["data"]["execution"].as_str().unwrap();
    await_agent_terminal_page(&mut client, execution, |page| {
        terminal_output_contains(page, &format!("policy checkout: {}", checkout.display()))
    });
    assert_eq!(client.call("agent_start", request), launched);

    for mode in ["deny-asks", "allow-asks", "allow-all"] {
        let request = client.call("agent_start", json!({"kind":"claude","shield_mode":mode}));
        assert_eq!(request["error"]["code"], "invalid_arguments", "{request}");
        let request = cli_agent_start(&runtime, &path, &["claude", "--shield-mode", mode]);
        assert_eq!(request["error"]["code"], "shield_mode_retired", "{request}");
    }

    let id = fresh_id();
    let args = ["claude", "--shield-mode", "default", "--request-id", &id];
    let detached = cli_agent_start(&runtime, &path, &args);
    assert_eq!(
        detached["data"]["outcome"], "terminal_started",
        "{detached}"
    );
    assert_eq!(cli_agent_start(&runtime, &path, &args), detached);
    let mut terminal = Terminal::spawn(&runtime, &["agent", "attach", &id], checkout);
    assert_eq!(
        terminal.expect("policy checkout: "),
        checkout.display().to_string()
    );
    terminal.send("done\n");
    assert_eq!(terminal.wait(), Some(0));
    assert!(!checkout.join("shield-calls").exists());
    assert!(client.close().success());
}

#[test]
fn agent_terminal_uses_a_real_pty_and_transfers_control_to_the_operator() {
    // Configured environment, such as Shield's Ask handling, reaches every
    // agent terminal without the starting client carrying it.
    let manager = Manager::new();
    let test_user_dir = user_dir(&manager.root);
    let hook_reports = manager.temp().join("hook-reports.jsonl");
    let runtime = Runtime::with_manager(
        manager,
        json!({"version":2,"env":{
            "PATH":"tools:/usr/bin:/bin",
            "ACME_AGENT_SETTING":"block",
            "ACME_TRACE_HOOK":env!("CARGO_BIN_EXE_hub"),
            "ACME_TRACE_TEST_USER_DIR":test_user_dir,
            "ACME_TRACE_REPORT":hook_reports
        }}),
    );
    let path = agent_terminal_fixture_path(&runtime);
    let make_client = || {
        Client::start_with_env(
            &runtime.manager.root,
            &runtime.manager.checkout,
            &[
                ("PATH", &path),
                ("CLAUDECODE", "1"),
                ("ANTHROPIC_API_KEY", "fixture-only"),
            ],
        )
    };
    let mut client = make_client();
    let (execution, cursor) = assert_agent_terminal_start(&runtime, &mut client);

    let mut other = make_client();
    let trace = other.call("trace_show", json!({"id":execution,"span":true}));
    assert_eq!(trace["data"]["trace_id"], execution, "{trace}");
    assert_eq!(trace["data"]["source"], "hub_terminal", "{trace}");
    assert_eq!(trace["data"]["outcome"], "incomplete", "{trace}");
    assert_eq!(trace["data"]["token_coverage"], "unknown", "{trace}");
    assert_eq!(
        trace["data"]["observed_model"], "fixture-native-claude",
        "{trace}"
    );
    let skill = other.call("trace_list", json!({"skill":"review"}));
    assert_eq!(skill["data"]["items"][0]["trace_id"], execution, "{skill}");
    // The first hook verifies its execution against the registry; the
    // others find that answer in the trace store.
    let registry_reads: Vec<u64> = fs::read_to_string(&hook_reports)
        .unwrap()
        .lines()
        .map(|line| {
            let report: Value = serde_json::from_str(line).unwrap();
            report["phases"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|phase| {
                    phase["phase"].as_str().unwrap().rsplit(" > ").next() == Some("state.snapshot")
                })
                .map(|phase| phase["calls"].as_u64().unwrap())
                .sum()
        })
        .collect();
    assert_eq!(registry_reads, [1, 0, 0]);
    assert!(
        !skill.to_string().contains("fixture-private-skill-args"),
        "{skill}"
    );
    assert_eq!(
        other.call("agent_terminal_read", json!({"execution":execution}))["error"]["code"],
        "terminal_missing"
    );
    assert!(other.close().success());

    assert_agent_terminal_attachment(&runtime, &mut client, &execution);
    assert_agent_terminal_prompts(&mut client, &cursor);
    assert!(client.close().success());
    runtime.wait(|status| status["state"] == "stopped");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let trace = runtime.call(&["trace", "show", &execution, "--span"]);
        if trace["outcome"] != "incomplete" {
            break;
        }
        assert!(Instant::now() < deadline, "{trace}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let traces = runtime.call(&["trace", "list", "--all-projects"]);
    assert!(
        traces["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|span| span["id"] == execution),
        "{traces}"
    );
}

#[test]
fn agy_copilot_and_opencode_start_detached_and_mcp_terminals() {
    let runtime = Runtime::new(json!({"version": 2}));
    let path = agent_terminal_fixture_path(&runtime);
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
    );
    for (kind, binary, model, prompt_flag) in [
        (
            "gemini",
            "gemini",
            Some("gemini-2.5-pro"),
            "--prompt-interactive=",
        ),
        (
            "agy",
            "agy",
            Some("gemini-4-neon-high"),
            "--prompt-interactive=",
        ),
        (
            "copilot-cli",
            "copilot",
            Some("claude-sonnet-5.5"),
            "--interactive=",
        ),
        // OpenCode 2 has no model flag, so its model is chosen in the terminal.
        ("opencode", "opencode", None, "--prompt="),
    ] {
        let mut request = json!({"kind": kind, "prompt": "Check adapter"});
        let mut detached_start = vec![kind, "--prompt", "Detached check"];
        if let Some(model) = model {
            request["model"] = json!(model);
            detached_start.extend(["--model", model]);
        } else {
            let refused = client.call("agent_start", json!({"kind":kind, "model":"acme/large"}));
            assert_eq!(refused["error"]["code"], "agent_capability", "{refused}");
        }
        let started = client.call("agent_start", request);
        assert_eq!(
            started["data"]["outcome"], "terminal_started",
            "{kind}: {started}"
        );
        assert!(started["data"].get("pending_prompt").is_none(), "{started}");
        let execution = started["data"]["execution"].as_str().unwrap();
        await_agent_terminal_page(&mut client, execution, |page| {
            terminal_output_contains(page, &format!("program: {binary}"))
                && model.is_none_or(|model| {
                    terminal_output_contains(page, &format!("argument: --model={model}"))
                })
                && terminal_output_contains(page, &format!("argument: {prompt_flag}Check adapter"))
        });

        let detached = cli_agent_start(&runtime, &path, &detached_start);
        assert_eq!(
            detached["data"]["outcome"], "terminal_started",
            "{kind}: {detached}"
        );
        let detached_id = detached["data"]["execution"].as_str().unwrap();
        let shown = client.call("agent_show", json!({"agent": detached_id}));
        assert_eq!(shown["data"]["agent"]["source"], "terminal", "{shown}");
        assert_eq!(shown["data"]["agent"]["kind"], kind, "{shown}");
        assert_eq!(shown["data"]["agent"]["turn_observable"], false, "{shown}");
        let stopped = client.call("process_stop", json!({"execution": detached_id}));
        assert_eq!(stopped["ok"], true, "{stopped}");
    }
    assert!(client.close().success());
    runtime.wait(|status| status["state"] == "stopped");
}

#[test]
fn agent_start_can_hold_more_than_eight_terminals_on_one_connection() {
    let runtime = Runtime::new(json!({"version": 2}));
    let path = agent_terminal_fixture_path(&runtime);
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
    );
    let mut executions = std::collections::BTreeSet::new();
    for launch in 1..=17 {
        let kind = if launch % 2 == 0 { "claude" } else { "codex" };
        let reply = client.call("agent_start", json!({"kind":kind}));
        assert_eq!(
            reply["data"]["outcome"], "terminal_started",
            "launch {launch}: {reply}"
        );
        assert!(executions.insert(reply["data"]["execution"].as_str().unwrap().to_owned()));
    }
    runtime.wait(|status| {
        status["commands"]["active_total"] == executions.len()
            && status["commands"]["active"]
                .as_array()
                .is_some_and(|active| active.iter().all(|command| command["phase"] == "running"))
    });
    assert!(client.close().success());
    runtime.wait(|status| status["state"] == "stopped");
}

#[test]
fn agent_start_with_eight_running_commands_defers_version_one_handover() {
    let runtime = Runtime::new(json!({"version": 2}));
    let mut owners = Vec::new();
    for _ in 0..8 {
        let (reply, owner) = raw_owner(
            &runtime.manager.root,
            &json!({"command":"ad_hoc","input":{
                "workspace":"acme","request_id":fresh_id(),"kind":"exec",
                "argv":["/bin/sleep","300"],"environment":{}
            }}),
        );
        assert!(error_code(&reply).is_empty(), "{reply}");
        owners.push(owner);
    }
    runtime.wait(|status| {
        status["commands"]["active"]
            .as_array()
            .is_some_and(|active| {
                active.len() == 8 && active.iter().all(|command| command["phase"] == "running")
            })
    });

    let path = agent_terminal_fixture_path(&runtime);
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
    );
    let reply = client.call("agent_start", json!({"kind":"claude"}));
    assert_eq!(reply["data"]["outcome"], "terminal_started", "{reply}");
    runtime.wait(|status| {
        status["commands"]["active"]
            .as_array()
            .is_some_and(|active| {
                active.len() == 9 && active.iter().all(|command| command["phase"] == "running")
            })
    });

    let request = fresh_id();
    let candidate = Path::new(env!("CARGO_BIN_EXE_hub"));
    let reply = super::handover::prepare(&runtime, candidate, &request);
    assert!(reply["code"].is_null(), "{reply}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = raw_control(&runtime.manager.root, "handover_status", Value::Null, None);
        if status["data"]["phase"] == "deferred" {
            assert!(
                status
                    .to_string()
                    .contains("version-1 handover supports eight foreground owners"),
                "{status}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "handover did not defer: {status}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(runtime.status()["commands"]["active_total"], 9);
    assert!(client.close().success());
    drop(owners);
    runtime.wait(|status| status["state"] == "stopped");
}

#[test]
fn managed_codex_terminal_uses_its_generation_storage_for_temp() {
    let runtime = Runtime::new(json!({
        "version": 2,
        "env": {"ACME_TEMP": "${hub.paths.tmp}"}
    }));
    let tools = runtime.manager.temp().join("tools");
    fs::create_dir(&tools).unwrap();
    let codex = tools.join("codex");
    fs::write(
        &codex,
        concat!(
            "#!/bin/sh\n",
            "printf 'TMPDIR=%s\\nTMP=%s\\nTEMP=%s\\nACME_TEMP=%s\\n' \\\n",
            "  \"$TMPDIR\" \"$TMP\" \"$TEMP\" \"$ACME_TEMP\"\n",
            "printf '%s\\n' \"$HUB_GENERATION_ID\" > \"$TMPDIR/marker\" || exit 1\n",
            "printf 'temporary storage ready\\n'\n",
            "IFS= read -r line\n",
        ),
    )
    .unwrap();
    fs::set_permissions(codex, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:/usr/bin:/bin", tools.display());
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
    );
    let reply = client.call("agent_start", json!({"kind":"codex"}));
    assert_eq!(reply["data"]["outcome"], "terminal_started", "{reply}");
    let execution = reply["data"]["execution"].as_str().unwrap();
    let page = await_agent_terminal_page(&mut client, execution, |page| {
        terminal_output_contains(page, "temporary storage ready")
    });
    let state = committed_state(&runtime.manager.root);
    let generation = state["executions"]["executions"][execution]["roots"]["command"]
        .as_str()
        .unwrap();
    let plan = state["runs"][generation]["plan_path"].as_str().unwrap();
    let plan = project_of(&runtime.manager.root).join(plan);
    let temporary = plan.parent().unwrap().join(".tmp");
    assert_eq!(temporary.canonicalize().unwrap(), temporary);
    for name in ["TMPDIR", "TMP", "TEMP", "ACME_TEMP"] {
        let expected = format!("{name}={}", temporary.display());
        assert!(
            page["output"]
                .as_str()
                .unwrap()
                .lines()
                .any(|line| line == expected),
            "{page}"
        );
    }
    assert_eq!(
        fs::read_to_string(temporary.join("marker")).unwrap().trim(),
        generation
    );
    assert!(client.close().success());
    runtime.wait(|status| status["state"] == "stopped");
}

#[test]
fn agent_list_reports_live_agent_terminals_to_every_caller_until_they_end() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = agent_terminal_fixture_path(&runtime);
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
    );
    let mut started = Vec::new();
    for kind in ["claude", "codex"] {
        let reply = client.call("agent_start", json!({"kind":kind}));
        assert_eq!(reply["data"]["outcome"], "terminal_started", "{reply}");
        started.push((
            kind,
            reply["data"]["execution"].as_str().unwrap().to_owned(),
            reply["data"]["attach_command"].as_str().unwrap().to_owned(),
        ));
    }
    let terminals = |agents: &Value| -> Vec<Value> {
        agents
            .as_array()
            .unwrap()
            .iter()
            .filter(|agent| agent["source"] == "terminal")
            .cloned()
            .collect()
    };
    // The starting connection, another connection and the CLI all see them.
    let mut other = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
    );
    let listed = [
        client.call("agent_list", json!({}))["data"]["agents"].clone(),
        other.call("agent_list", json!({}))["data"]["agents"].clone(),
        runtime.call(&["agent", "list", "-w", "acme"])["agents"].clone(),
    ];
    for agents in &listed {
        let terminals = terminals(agents);
        assert_eq!(terminals.len(), 2, "{agents}");
        for (kind, execution, attach) in &started {
            let entry = terminals
                .iter()
                .find(|entry| entry["execution"] == execution.as_str())
                .unwrap_or_else(|| panic!("{execution} missing from {agents}"));
            assert_eq!(entry["kind"], *kind, "{entry}");
            assert_eq!(entry["attach_command"], attach.as_str(), "{entry}");
            assert!(
                matches!(
                    entry["state"].as_str(),
                    Some("accepted" | "planning" | "waiting" | "running")
                ),
                "{entry}"
            );
        }
    }
    let page = client.call("agent_list", json!({"limit":1}));
    let cursor = page["data"]["next_cursor"].as_str().unwrap();
    let next = client.call("agent_list", json!({"limit":1,"cursor":cursor}));
    assert_eq!(
        next["data"]["agents"].as_array().unwrap().len(),
        1,
        "{next}"
    );
    assert_ne!(page["data"]["agents"][0], next["data"]["agents"][0]);
    for (_, execution, _) in &started {
        inspect_and_stop_agent_terminal(&runtime, &mut other, execution);
    }
    assert!(other.close().success());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let agents = client.call("agent_list", json!({}))["data"]["agents"].clone();
        if terminals(&agents).is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "ended terminals still listed: {agents}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(client.close().success());
    runtime.wait(|status| status["state"] == "stopped");
}

/// A batch stops the terminals its connection started, as single calls do.
/// Another connection's terminal keeps running and keeps its stop action.
#[test]
fn agent_stop_batch_ends_only_the_terminals_its_connection_started() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = agent_terminal_fixture_path(&runtime);
    let env = [("PATH", path.as_str())];
    let connect = || Client::start_with_env(&runtime.manager.root, &runtime.manager.checkout, &env);
    let start = |client: &mut Client, kind: &str| {
        let reply = client.call("agent_start", json!({"kind":kind}));
        assert_eq!(reply["data"]["outcome"], "terminal_started", "{reply}");
        reply["data"]["execution"].as_str().unwrap().to_owned()
    };
    let mut client = connect();
    let mut other = connect();
    let first = start(&mut client, "claude");
    let foreign = start(&mut other, "codex");
    let last = start(&mut client, "codex");

    let stopped = client.call("agent_stop", json!({"agents":[first, foreign, last]}));
    let data = &stopped["data"];
    assert_eq!(data["total"], 3, "{stopped}");
    assert_eq!(data["succeeded"], 2, "{stopped}");
    assert_eq!(data["failed"], 1, "{stopped}");
    for (index, execution) in [(0, &first), (2, &last)] {
        let result = &data["results"][index];
        assert_eq!(result["item"], execution.as_str(), "{stopped}");
        assert_eq!(result["ok"], true, "{stopped}");
    }
    let kept = &data["results"][1];
    assert_eq!(kept["item"], foreign.as_str(), "{stopped}");
    assert_eq!(kept["error"]["code"], "agent_terminal_stop", "{stopped}");
    let action = &kept["error"]["context"]["stop_tool"];
    assert_eq!(action["tool"], "process_stop", "{stopped}");
    runtime.wait(|status| {
        status["commands"]["active"]
            .as_array()
            .is_some_and(|active| {
                active.len() == 1 && active[0]["execution_id"] == foreign.as_str()
            })
    });

    // The returned action stops what the batch left running.
    let ended = client.call("process_stop", action["arguments"].clone());
    assert_eq!(ended["ok"], true, "{ended}");
    runtime.wait(|status| status["state"] == "stopped");
    assert!(client.close().success());
    assert!(other.close().success());
}

fn inspect_and_stop_agent_terminal(runtime: &Runtime, other: &mut Client, execution: &str) {
    let request = json!({"agent":execution,"refresh":true});
    let shown = other.call("agent_show", request);
    let terminal = &shown["data"]["agent"];
    assert_eq!(terminal["source"], "terminal", "{shown}");
    assert_eq!(terminal["execution"], execution, "{shown}");
    let cli = runtime.call(&["agent", "show", execution, "-w", "acme"]);
    assert_eq!(cli["agent"]["attach_command"], terminal["attach_command"]);
    assert_eq!(
        terminal["turn_observable"],
        matches!(terminal["kind"].as_str(), Some("claude" | "codex"))
    );

    let stopped = other.call("agent_stop", json!({"agent":execution}));
    assert_eq!(stopped["error"]["code"], "agent_terminal_stop", "{stopped}");
    let error = &stopped["error"]["context"];
    assert_eq!(error["execution"], execution, "{stopped}");
    assert_eq!(error["workspace_id"], terminal["workspace_id"], "{stopped}");
    assert!(
        error["stop_command"]
            .as_str()
            .unwrap()
            .ends_with(&format!("process stop --execution {execution}")),
        "{stopped}"
    );
    assert_eq!(error["stop_tool"]["tool"], "process_stop", "{stopped}");
    let still_running = other.call("agent_show", json!({"agent":execution}));
    assert_eq!(
        still_running["data"]["agent"]["state"], "running",
        "{still_running}"
    );
    let stopped = other.call("process_stop", error["stop_tool"]["arguments"].clone());
    assert_eq!(stopped["ok"], true, "{stopped}");
}

#[test]
fn terminal_stop_action_keeps_another_projects_foreground_owner_with_the_same_id() {
    let runtime = Runtime::new(json!({"version":2,"services":{"web":{
        "kind":"process","command":["/bin/sleep","300"],
        "ready":{"exec":{"command":["/usr/bin/true"]}}
    }}}));
    let agent_project = runtime.manager.project.with_file_name("agent-project");
    let agent_checkout = runtime.manager.checkout.with_file_name("agent-checkout");
    fs::create_dir(&agent_project).unwrap();
    fs::create_dir(&agent_checkout).unwrap();
    let agent_root = project_dir(&agent_project);
    let mut agent_manager = crate::owned_child::OwnedChild(
        command(&agent_root)
            .args(["manager", "start"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_ready(&agent_root, Some(&mut agent_manager.0));
    call(
        &agent_root,
        &[
            "workspace",
            "attach",
            "agent",
            agent_checkout.to_str().unwrap(),
        ],
    );

    let path = agent_terminal_fixture_path(&runtime);
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
    );
    let execution = fresh_id();
    let process = client.call(
        "process_run",
        json!({"targets":["web"],"request_id":execution,"wait_ms":8000}),
    );
    assert_eq!(process["data"]["execution"]["id"], execution, "{process}");
    assert_eq!(process["data"]["ready"], true, "{process}");
    let terminal = client.call(
        "agent_start",
        json!({"project":agent_project,"workspace":"agent","request_id":execution,"kind":"codex"}),
    );
    assert_eq!(terminal["data"]["execution"], execution, "{terminal}");
    await_terminal_page(
        &mut client,
        &json!({"project":agent_project,"execution":execution}),
        |page| terminal_output_contains(page, "program: codex"),
    );
    let mut other = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let missing = other.call(
        "agent_terminal_read",
        json!({"project":agent_project,"execution":execution}),
    );
    assert_eq!(missing["error"]["code"], "terminal_missing", "{missing}");
    let stopped = client.call(
        "agent_stop",
        json!({"project":agent_project,"workspace":"agent","agent":execution}),
    );
    assert_eq!(stopped["ok"], true, "{stopped}");
    let exited = client.call(
        "agent_wait",
        json!({"project":agent_project,"execution":execution,"states":["exited"],"timeout_ms":10000}),
    );
    assert_eq!(exited["data"]["state"], "exited", "{exited}");
    // The owner's stop closes the terminal it reads and settles its execution.
    let page = await_terminal_page(
        &mut client,
        &json!({"project":agent_project,"execution":execution}),
        |page| page["exit_status"].is_number(),
    );
    assert_eq!(page["closed"], true, "{page}");
    assert_eq!(page["execution_state"], "cancelled", "{page}");
    assert_eq!(page["reason"], "user_stop", "{page}");
    let status = runtime.status();
    assert_eq!(status["state"], "running", "{status}");
    assert_eq!(
        missing["error"]["context"]["attach_command"], terminal["data"]["attach_command"],
        "{missing}"
    );
    assert!(other.close().success());
    assert!(client.close().success());
    runtime.wait(|status| status["state"] == "stopped");
    call(&agent_root, &["manager", "stop"]);
    assert!(agent_manager.0.wait().unwrap().success());
}

fn agent_terminal_fixture_path(runtime: &Runtime) -> String {
    let checkout_tools = runtime.manager.checkout.join("tools");
    fs::create_dir(&checkout_tools).unwrap();
    let competing = checkout_tools.join("claude");
    fs::write(&competing, "#!/bin/sh\nprintf 'checkout launcher\\n'\n").unwrap();
    fs::set_permissions(&competing, fs::Permissions::from_mode(0o700)).unwrap();
    let tools = runtime.manager.temp().join("tools");
    fs::create_dir(&tools).unwrap();
    for name in [
        "claude", "gemini", "codex", "amp", "agy", "copilot", "opencode",
    ] {
        let path = tools.join(name);
        fs::write(
            &path,
            concat!(
                "#!/bin/sh\n",
                "test -t 0 && test -t 1 && test -t 2 || exit 91\n",
                "test -z \"${CLAUDECODE+x}\" && test -z \"${ANTHROPIC_API_KEY+x}\" || exit 92\n",
                "test -n \"$TERM\" || exit 93\n",
                "printf 'program: %s\\n' \"${0##*/}\"\n",
                "printf 'checkout: %s\\n' \"$PWD\"\n",
                "printf 'agent setting: %s\\n' \"${ACME_AGENT_SETTING-unset}\"\n",
                "if [ -n \"${ACME_TRACE_HOOK-}\" ]; then\n",
                "  printf '%s\\n' '{\"session_id\":\"fixture-native-session\",\"hook_event_name\":\"SessionStart\",\"model\":\"fixture-native-claude\"}' | HUB_TRACE=\"${ACME_TRACE_REPORT-}\" HUB_TEST_USER_DIR=\"$ACME_TRACE_TEST_USER_DIR\" \"$ACME_TRACE_HOOK\" __trace-hook claude\n",
                "  printf '%s\\n' '{\"session_id\":\"fixture-native-session\",\"prompt_id\":\"fixture-native-prompt\",\"hook_event_name\":\"UserPromptSubmit\"}' | HUB_TRACE=\"${ACME_TRACE_REPORT-}\" HUB_TEST_USER_DIR=\"$ACME_TRACE_TEST_USER_DIR\" \"$ACME_TRACE_HOOK\" __trace-hook claude\n",
                "  printf '%s\\n' '{\"session_id\":\"fixture-native-session\",\"prompt_id\":\"fixture-native-prompt\",\"hook_event_name\":\"PostToolUse\",\"tool_use_id\":\"fixture-native-skill\",\"tool_name\":\"Skill\",\"tool_input\":{\"skill\":\"review\",\"args\":\"fixture-private-skill-args\"}}' | HUB_TRACE=\"${ACME_TRACE_REPORT-}\" HUB_TEST_USER_DIR=\"$ACME_TRACE_TEST_USER_DIR\" \"$ACME_TRACE_HOOK\" __trace-hook claude\n",
                "fi\n",
                "printf 'argument: %s\\n' \"$@\"\n",
                "while IFS= read -r line; do\n",
                "  if [ \"$line\" = detached-reply ]; then\n",
                "    printf 'detached reply queued\\n'\n",
                "    while [ ! -f release-detached-reply ]; do /bin/sleep 0.02; done\n",
                "    printf 'detached reply arrived\\n'\n",
                "    continue\n",
                "  fi\n",
                "  if [ \"$line\" = private-delayed ]; then\n",
                "    printf 'private reply queued\\n'\n",
                "    while [ ! -f release-private-reply ]; do /bin/sleep 0.02; done\n",
                "    printf 'delayed private reply\\n'\n",
                "    exit 7\n",
                "  fi\n",
                "  printf 'reply: %s\\n' \"$line\"\n",
                "done\n",
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    format!("{}:/usr/bin:/bin", tools.display())
}

/// The schema bounds both length and pattern and explains the expected hex format.
fn assert_malformed_agent_request_id_is_explained(client: &mut Client) {
    let malformed = client.call(
        "agent_start",
        json!({"kind":"claude","request_id":"0123456789abcdefx123456789abcdef"}),
    );
    assert_eq!(
        malformed["error"]["code"], "invalid_arguments",
        "{malformed}"
    );
    let message = malformed.to_string();
    assert!(
        message.contains("^[0-9a-f]{32}$") && message.contains("32 lowercase hexadecimal digits"),
        "{malformed}"
    );
}

fn assert_agent_terminal_start(runtime: &Runtime, client: &mut Client) -> (String, String) {
    let missing_host = format!(
        "unix://{}",
        runtime.manager.temp().join("missing-codex.sock").display()
    );
    let explicit_host = client.call("agent_start", json!({"kind":"codex","host":missing_host}));
    assert_eq!(
        explicit_host["data"]["outcome"], "requires_terminal",
        "{explicit_host}"
    );
    assert_eq!(
        explicit_host["data"]["capabilities"]["start"]["status"], "unverified",
        "{explicit_host}"
    );
    let editor = client.call(
        "agent_start",
        json!({"kind":"copilot-vscode","prompt":"Review"}),
    );
    assert_eq!(editor["data"]["outcome"], "requires_terminal", "{editor}");
    let request = json!({"kind":"claude","request_id":"1234567890abcdef1234567890abcdef","model":"fixture","prompt":"--help; touch escaped"});
    let started = client.call("agent_start", request.clone());
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    let execution = started["data"]["execution"].as_str().unwrap();
    assert_eq!(started["data"]["span_id"], execution, "{started}");
    assert_eq!(client.call("agent_start", request.clone()), started);
    let mut modified = request;
    modified["prompt"] = json!("changed input");
    assert_eq!(
        client.call("agent_start", modified)["error"]["code"],
        "request_id"
    );
    assert_malformed_agent_request_id_is_explained(client);
    let page = await_agent_terminal_page(client, execution, |page| {
        terminal_output_contains(page, "argument: --help; touch escaped")
    });
    assert!(terminal_output_contains(
        &page,
        &format!(
            "checkout: {}",
            runtime.manager.checkout.canonicalize().unwrap().display()
        )
    ));
    assert!(terminal_output_contains(&page, "argument: --model=fixture"));
    // Without Shield as the project's permission authority, Claude Code keeps
    // its own default mode and the result says why.
    assert_eq!(
        started["data"]["permission_mode"], "host_default",
        "{started}"
    );
    assert_eq!(
        started["data"]["permission_mode_reason"], "shield_not_authority",
        "{started}"
    );
    assert!(
        !terminal_output_contains(&page, "argument: --permission-mode"),
        "{page}"
    );
    assert!(
        terminal_output_contains(&page, "agent setting: block"),
        "{page}"
    );
    assert!(
        !terminal_output_contains(&page, "checkout launcher"),
        "{page}"
    );
    assert!(!runtime.manager.checkout.join("escaped").exists());

    let first = client.call(
        "agent_terminal_read",
        json!({"execution":execution,"limit":4}),
    );
    assert_eq!(first["data"]["output"], "prog", "{first}");
    let cursor = first["data"]["next_cursor"].as_str().unwrap();
    let next = client.call(
        "agent_terminal_read",
        json!({"execution":execution,"cursor":cursor,"limit":4}),
    );
    assert_eq!(next["data"]["output"], "ram:", "{next}");
    // Another process reads the same pages without attaching.
    for (arguments, options) in [
        (
            json!({"cursor":cursor,"limit":4}),
            &["--cursor", cursor, "--limit", "4"][..],
        ),
        (json!({"rendered":true}), &["--rendered"]),
        (json!({"tail":1}), &["--tail", "1"]),
    ] {
        let mut request = arguments;
        request["execution"] = json!(execution);
        let owned = client.call("agent_terminal_read", request);
        let read = agent_read(runtime, execution, options);
        assert_eq!(read["data"], owned["data"], "{read}");
        assert_eq!(read["data"]["operator_attached"], false, "{read}");
    }
    let tail = agent_read(runtime, execution, &["--tail", "1"]);
    assert_eq!(
        tail["data"]["output"], "argument: --help; touch escaped",
        "{tail}"
    );
    let malformed = client.call(
        "agent_terminal_read",
        json!({"execution":execution,"cursor":"bad cursor"}),
    );
    assert_eq!(malformed["error"]["code"], "invalid_cursor", "{malformed}");
    (execution.to_owned(), cursor.to_owned())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one terminal's start, replay, detach and stop for each agent kind"
)]
fn cli_agent_terminal_survives_the_start_command_and_detaches_without_stopping() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = agent_terminal_fixture_path(&runtime);
    let prompt = "--help; touch escaped\nsecond line with 'quotes' and $HOME";
    let file = runtime.manager.temp().join("prompt.md");
    fs::write(&file, prompt).unwrap();

    let inline = format!("--prompt={prompt}");
    for (kind, arguments, id) in [
        (
            "claude",
            &["--prompt-file", file.to_str().unwrap()][..],
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ),
        (
            "codex",
            &[inline.as_str()],
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        ),
    ] {
        let start = || {
            let mut args = vec![kind, "--request-id", id];
            args.extend_from_slice(arguments);
            cli_agent_start(&runtime, &path, &args)
        };
        let started = start();
        assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
        assert_eq!(started["data"]["execution"], id, "{started}");
        assert_eq!(started["data"]["kind"], kind, "{started}");
        assert!(started["data"]["pending_prompt"].is_null(), "{started}");
        // A replay below reports the same selection, read from the live owner.
        let mode = (kind == "claude").then_some("host_default");
        assert_eq!(
            started["data"]["permission_mode"].as_str(),
            mode,
            "{started}"
        );
        let attach = started["data"]["attach_command"].as_str().unwrap();
        assert!(attach.ends_with(&format!("agent attach {id}")), "{attach}");
        assert!(
            !attach.contains("escaped") && !attach.contains("prompt.md"),
            "{attach}"
        );
        assert_eq!(start(), started, "exact replay");
        // The start command has exited; its detached terminal stays listed.
        let agents = runtime.call(&["agent", "list", "-w", "acme"])["agents"].clone();
        let listed = agents
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["execution"] == id)
            .unwrap_or_else(|| panic!("{id} missing from {agents}"));
        assert_eq!(listed["source"], "terminal", "{listed}");
        assert_eq!(listed["kind"], kind, "{listed}");
        assert_eq!(listed["attach_command"], attach, "{listed}");
        let shown = runtime.call(&["agent", "show", id, "-w", "acme"]);
        for row in [listed, &shown["agent"]] {
            for field in ["permission_mode", "permission_mode_reason"] {
                assert_eq!(row.get(field), started["data"].get(field), "{row}");
            }
        }
        let changed = cli_agent_start(
            &runtime,
            &path,
            &[kind, "--prompt", "changed input", "--request-id", id],
        );
        assert_eq!(changed["error"]["code"], "request_id", "{changed}");

        let mut operator =
            Terminal::spawn(&runtime, &["agent", "attach", id], runtime.manager.temp());
        operator.expect_bytes(&format!("program: {kind}"));
        operator.expect_bytes("argument: --");
        operator.expect_bytes("argument: --help; touch escaped");
        operator.expect_bytes("second line with 'quotes' and $HOME");
        assert!(!runtime.manager.checkout.join("escaped").exists());
        operator.send("first attachment\n");
        operator.expect_bytes("reply: first attachment");
        operator.send("detached-reply\n");
        operator.expect_bytes("detached reply queued");
        operator.send("\u{1d}");
        assert_eq!(operator.wait(), Some(0));

        let release = runtime.manager.checkout.join("release-detached-reply");
        fs::write(&release, []).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let screen = loop {
            let screen = agent_read(&runtime, id, &["--rendered"]);
            if screen["data"]["output"] != "" {
                break screen;
            }
            assert!(Instant::now() < deadline, "{screen}");
            std::thread::sleep(Duration::from_millis(20));
        };
        // Text from the attachment never reaches a reader.
        assert_eq!(
            screen["data"]["output"], "detached reply arrived",
            "{screen}"
        );
        assert_eq!(screen["data"]["truncated"], true, "{screen}");
        let mut operator =
            Terminal::spawn(&runtime, &["agent", "attach", id], runtime.manager.temp());
        operator.expect_bytes("detached reply arrived");
        fs::remove_file(release).unwrap();
        operator.send("reattached\n");
        operator.expect_bytes("reply: reattached");
        if kind == "claude" {
            operator.send("private-delayed\n");
            operator.expect_bytes("private reply queued");
            fs::write(runtime.manager.checkout.join("release-private-reply"), []).unwrap();
        } else {
            runtime.call(&["process", "stop", "--execution", id]);
        }
        assert_eq!(operator.wait(), Some(0));
        runtime.wait(|status| status["state"] == "stopped");
        let mut ended = Terminal::spawn(&runtime, &["agent", "attach", id], runtime.manager.temp());
        ended.expect_bytes("the agent terminal is unavailable");
        assert_ne!(ended.wait(), Some(0));
        // The owner answers readers briefly after the terminal closes. Then
        // the refusal still says how the execution ended.
        let deadline = Instant::now() + Duration::from_secs(15);
        let gone = loop {
            let read = agent_read(&runtime, id, &["--rendered"]);
            if read["ok"] == false {
                break read;
            }
            assert_eq!(read["data"]["closed"], true, "{read}");
            assert!(Instant::now() < deadline, "{read}");
            std::thread::sleep(Duration::from_millis(200));
        };
        assert_eq!(gone["error"]["code"], "terminal_missing", "{gone}");
        assert!(
            gone["error"]["context"]["execution_state"].is_string(),
            "{gone}"
        );
        let replay = start();
        assert_eq!(replay["error"]["code"], "terminal_missing", "{replay}");
    }
}

#[test]
fn cli_agent_start_attaches_by_default_and_can_detach_and_reattach() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = agent_terminal_fixture_path(&runtime);
    let id = fresh_id();
    let arguments = [
        "agent",
        "start",
        "claude",
        "--request-id",
        &id,
        "--tag",
        "library=fixture",
    ];
    let environment = [("PATH", path.as_str())];
    let mut terminal = Terminal::spawn_with_environment(
        &runtime,
        &arguments,
        &runtime.manager.checkout,
        &environment,
    );
    terminal.expect_bytes("program: claude");
    terminal.send("foreground reply\n");
    terminal.expect_bytes("reply: foreground reply");
    terminal.send("\u{1d}");
    assert_eq!(terminal.wait(), Some(0));
    let shown = runtime.call(&["agent", "show", &id, "-w", "acme"]);
    assert_eq!(shown["agent"]["execution"], id, "{shown}");
    let trace = runtime.call(&["trace", "show", &id, "--span"]);
    assert_eq!(trace["trace_id"], id, "{trace}");
    assert_eq!(trace["tags"], json!({"library":"fixture"}), "{trace}");
    let background = cli_agent_start(
        &runtime,
        &path,
        &["claude", "--request-id", &id, "--tag", "library=fixture"],
    );
    assert_eq!(background["data"]["execution"], id, "{background}");
    // Attachment mode is not launch identity; retry attaches to the same execution.
    let mut terminal = Terminal::spawn_with_environment(
        &runtime,
        &arguments,
        &runtime.manager.checkout,
        &environment,
    );
    terminal.send("reattached foreground\n");
    terminal.expect_bytes("reply: reattached foreground");
    runtime.call(&["process", "stop", "--execution", &id]);
    assert_eq!(terminal.wait(), Some(130));
    runtime.wait(|status| status["state"] == "stopped");
}

#[test]
fn cli_foreground_agent_reports_a_quick_exit_status() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = agent_terminal_fixture_path(&runtime);
    fs::write(
        runtime.manager.temp().join("tools/claude"),
        "#!/bin/sh\nprintf 'foreground complete\\n'\nexit 7\n",
    )
    .unwrap();
    let mut terminal = Terminal::spawn_with_environment(
        &runtime,
        &["agent", "start", "claude"],
        &runtime.manager.checkout,
        &[("PATH", path.as_str())],
    );
    terminal.expect_bytes("foreground complete");
    assert_eq!(terminal.wait(), Some(7));
    runtime.wait(|status| status["state"] == "stopped");
}

#[test]
fn cli_foreground_agent_requires_a_terminal_before_starting() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = agent_terminal_fixture_path(&runtime);
    for arguments in [
        vec!["agent", "start", "claude"],
        vec!["--json", "agent", "start", "claude"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_hub"))
            .current_dir(&runtime.manager.checkout)
            .envs(scope_env(&runtime.manager.root))
            .env("PATH", &path)
            .args(&arguments)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(text.contains("--background"), "{text}");
        if arguments[0] == "--json" {
            let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(reply["error"]["code"], "terminal_required", "{reply}");
        }
        assert_eq!(runtime.status()["state"], "stopped");
        assert_eq!(
            runtime.call(&["agent", "list", "-w", "acme"])["agents"],
            json!([])
        );
    }
}

#[test]
fn cli_foreground_agent_rejects_json_even_on_a_terminal() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = agent_terminal_fixture_path(&runtime);
    let mut terminal = Terminal::spawn_with_environment(
        &runtime,
        &["--json", "agent", "start", "claude"],
        &runtime.manager.checkout,
        &[("PATH", path.as_str())],
    );
    terminal.expect_bytes("\"code\":\"terminal_required\"");
    assert_ne!(terminal.wait(), Some(0));
    assert_eq!(runtime.status()["state"], "stopped");
}

#[test]
fn cli_foreground_agent_keeps_a_manual_first_prompt_visible() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = agent_terminal_fixture_path(&runtime);
    let id = fresh_id();
    let file = runtime.manager.temp().join("prompt.md");
    fs::write(&file, "manual prompt ".repeat(3000)).unwrap();
    let mut terminal = Terminal::spawn_with_environment(
        &runtime,
        &[
            "agent",
            "start",
            "claude",
            "--request-id",
            &id,
            "--prompt-file",
            file.to_str().unwrap(),
        ],
        &runtime.manager.checkout,
        &[("PATH", path.as_str())],
    );
    terminal.expect_bytes("Pending prompt (not delivered):");
    terminal.expect_bytes("manual prompt manual prompt");
    terminal.expect_bytes("program: claude");
    terminal.send("\u{1d}");
    assert_eq!(terminal.wait(), Some(0));
    runtime.call(&["process", "stop", "--execution", &id]);
    runtime.wait(|status| status["state"] == "stopped");
}

fn cli_agent_start(runtime: &Runtime, path: &str, arguments: &[&str]) -> Value {
    // No --project, -w, or TTY. Discover the workspace from its checkout.
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
        .current_dir(&runtime.manager.checkout)
        .envs(scope_env(&runtime.manager.root))
        .env("PATH", path)
        .args(["--json", "agent", "start", "--background"])
        .args(arguments)
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    assert_eq!(output.status.success(), result["ok"] == true, "{result}");
    result
}

#[test]
fn cli_agent_terminal_uses_the_selected_recipe_and_binds_it_to_replay() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = agent_terminal_fixture_path(&runtime);
    let checkout = &runtime.manager.checkout;
    let outside = checkout.parent().unwrap().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(
        checkout.join("guarded.yml"),
        r#"{"version":2,"sandbox":{"mode":"write_guard"}}"#,
    )
    .unwrap();
    fs::write(
        runtime.manager.temp().join("tools/claude"),
        concat!(
            "#!/bin/sh\n",
            "touch inside || exit 2\n",
            "touch ../outside/denied 2>/dev/null\n",
            "printf 'outside write: %s\\n' \"$?\"\n",
            "while IFS= read -r line; do :; done\n",
        ),
    )
    .unwrap();
    let id = "cccccccccccccccccccccccccccccccc";
    let started = cli_agent_start(
        &runtime,
        &path,
        &["claude", "--config", "guarded.yml", "--request-id", id],
    );
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    let mut operator = Terminal::spawn(&runtime, &["agent", "attach", id], checkout);
    assert_eq!(operator.expect("outside write: "), "1");
    assert!(checkout.join("inside").is_file());
    assert!(!outside.join("denied").exists());
    operator.send("\u{1d}");
    assert_eq!(operator.wait(), Some(0));

    let retry = cli_agent_start(&runtime, &path, &["claude", "--request-id", id]);
    assert_eq!(retry["error"]["code"], "request_id", "{retry}");
    runtime.call(&["process", "stop", "--execution", id]);
    runtime.wait(|status| status["state"] == "stopped");
}

#[test]
fn cli_agent_terminal_preserves_handoffs_and_reports_missing_local_program() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = agent_terminal_fixture_path(&runtime);
    let missing_host = format!(
        "unix://{}",
        runtime.manager.temp().join("missing.sock").display()
    );
    for arguments in [
        &[
            "codex",
            "--host",
            &missing_host,
            "--prompt",
            "attended prompt",
        ][..],
        &["qwen", "--prompt", "attended prompt"],
    ] {
        let handoff = cli_agent_start(&runtime, &path, arguments);
        assert_eq!(handoff["data"]["outcome"], "requires_terminal", "{handoff}");
        assert_eq!(handoff["data"]["prompt"], "attended prompt", "{handoff}");
        assert!(
            !handoff["data"]["terminal_command"]
                .as_str()
                .unwrap()
                .contains("attended prompt")
        );
    }
    let unavailable = cli_agent_start(&runtime, "/usr/bin:/bin", &["claude"]);
    assert_eq!(
        unavailable["error"]["code"], "runtime_executable",
        "{unavailable}"
    );
    assert!(
        unavailable["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("claude")
    );
    assert_eq!(runtime.status()["state"], "stopped");
}

#[test]
fn cli_agent_terminal_validates_oversized_prompts_before_admission() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = agent_terminal_fixture_path(&runtime);
    let file = runtime.manager.temp().join("oversized.md");
    // Controls are six bytes each in JSON. Reject by prompt size even when
    // the invalid request would exceed the owner's transport frame limit.
    fs::write(&file, "\u{1}".repeat(180 * 1024)).unwrap();
    let refusal = cli_agent_start(
        &runtime,
        &path,
        &["claude", "--prompt-file", file.to_str().unwrap()],
    );
    assert_eq!(refusal["error"]["code"], "invocation", "{refusal}");
    assert!(
        refusal["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("131072"),
        "{refusal}"
    );
    assert_eq!(runtime.status()["state"], "stopped");
}

fn assert_agent_terminal_attachment(runtime: &Runtime, client: &mut Client, execution: &str) {
    let mut operator = Terminal::spawn(
        runtime,
        &["agent", "attach", execution],
        &runtime.manager.checkout,
    );
    operator.expect_bytes("argument: --help; touch escaped");
    await_agent_terminal_page(client, execution, |page| page["operator_attached"] == true);
    operator.send("operator-only\n");
    operator.expect_bytes("reply: operator-only");
    operator.send("\u{1d}");
    assert_eq!(operator.wait(), Some(0));
    let page =
        await_agent_terminal_page(client, execution, |page| page["operator_attached"] == false);
    assert!(!terminal_output_contains(&page, "operator-only"), "{page}");
    assert_eq!(page["capture_paused"], true, "{page}");

    let mut resume = Terminal::spawn(
        runtime,
        &["agent", "attach", execution, "--resume-capture"],
        &runtime.manager.checkout,
    );
    assert_eq!(resume.wait(), Some(0));
    let page = await_agent_terminal_page(client, execution, |page| page["capture_paused"] == false);
    assert!(!terminal_output_contains(&page, "operator-only"), "{page}");

    let mut operator = Terminal::spawn(
        runtime,
        &["agent", "attach", execution],
        &runtime.manager.checkout,
    );
    operator.expect_bytes("argument: --help; touch escaped");
    operator.send("\u{1e}");
    assert_eq!(operator.wait(), Some(0));
    await_agent_terminal_page(client, execution, |page| {
        page["operator_attached"] == false && page["capture_paused"] == false
    });
    let mut operator = Terminal::spawn(
        runtime,
        &["agent", "attach", execution],
        &runtime.manager.checkout,
    );
    operator.expect_bytes("argument: --help; touch escaped");
    operator.send("private-delayed\n");
    operator.expect_bytes("private reply queued");
    operator.send("\u{1d}");
    assert_eq!(operator.wait(), Some(0));
    await_agent_terminal_page(client, execution, |page| page["operator_attached"] == false);
    fs::write(runtime.manager.checkout.join("release-private-reply"), []).unwrap();
    let page = await_agent_terminal_page(client, execution, |page| page["exit_status"] == 7);
    assert!(page["next_cursor"].is_null(), "{page}");
    assert_eq!(page["capture_paused"], true, "{page}");
    assert!(
        !terminal_output_contains(&page, "delayed private reply"),
        "{page}"
    );
}

fn assert_agent_terminal_prompts(client: &mut Client, cursor: &str) {
    for (kind, expected) in [
        ("gemini", Some("argument: --prompt-interactive=Vote for A")),
        ("codex", Some("argument: Vote for A")),
        ("amp", None),
    ] {
        let request_id = if kind == "amp" {
            Some("22222222222222222222222222222222")
        } else {
            None
        };
        let mut request = json!({"kind":kind,"prompt":"Vote for A"});
        if let Some(request_id) = request_id {
            request["request_id"] = json!(request_id);
        }
        let started = client.call("agent_start", request.clone());
        assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
        let id = started["data"]["execution"]
            .as_str()
            .expect("terminal execution");
        let foreign = client.call(
            "agent_terminal_read",
            json!({"execution":id,"cursor":cursor}),
        );
        assert_eq!(foreign["error"]["code"], "invalid_cursor", "{foreign}");
        assert_eq!(
            started["data"]["pending_prompt"],
            json!(expected.is_none().then_some("Vote for A"))
        );
        if expected.is_none() {
            assert_eq!(client.call("agent_start", request.clone()), started);
            request["prompt"] = json!("Vote for B");
            assert_eq!(
                client.call("agent_start", request)["error"]["code"],
                "request_id"
            );
        }
        let marker = format!("program: {kind}");
        let page = await_agent_terminal_page(client, id, |page| {
            terminal_output_contains(page, &marker)
                && expected.is_none_or(|text| terminal_output_contains(page, text))
        });
        if expected.is_none() {
            assert!(!terminal_output_contains(&page, "Vote for A"));
        }
    }
}

fn await_agent_terminal_page(
    client: &mut Client,
    execution: &str,
    ready: impl Fn(&Value) -> bool,
) -> Value {
    await_terminal_page(client, &json!({"execution":execution}), ready)
}

fn await_terminal_page(
    client: &mut Client,
    arguments: &Value,
    ready: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let page = client.call("agent_terminal_read", arguments.clone());
        assert_eq!(page["ok"], true, "{page}");
        if ready(&page["data"]) {
            return page["data"].clone();
        }
        assert!(Instant::now() < deadline, "{page}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn terminal_output_contains(page: &Value, marker: &str) -> bool {
    page["output"].as_str().unwrap().contains(marker)
}

#[test]
fn agent_terminal_respects_one_argument_prompt_budget() {
    let runtime = Runtime::new(json!({"version":2}));
    let tools = runtime.manager.temp().join("tools");
    fs::create_dir(&tools).unwrap();
    for kind in ["claude", "gemini"] {
        let path = tools.join(kind);
        fs::write(
            &path,
            "#!/bin/sh\nfor arg in \"$@\"; do printf 'argument bytes: %s\\n' \"${#arg}\"; done\n",
        )
        .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &format!("{}:/usr/bin:/bin", tools.display()))],
    );
    for (kind, budget) in [
        ("claude", 32 * 1024),
        ("gemini", 32 * 1024 - "--prompt-interactive=".len()),
    ] {
        for (length, manual) in [(budget, false), (budget + 1, true)] {
            let prompt = "x".repeat(length);
            let started = client.call("agent_start", json!({"kind":kind,"prompt":prompt}));
            assert_eq!(
                started["data"]["outcome"], "terminal_started",
                "{kind} {length}"
            );
            assert_eq!(
                started["data"]["pending_prompt"].as_str(),
                manual.then_some(prompt.as_str()),
                "{kind} {length}"
            );
            let execution = &started["data"]["execution"];
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let page = client.call("agent_terminal_read", json!({"execution":execution}));
                assert_eq!(page["ok"], true, "{page}");
                if !page["data"]["exit_status"].is_null() {
                    assert_eq!(page["data"]["exit_status"], 0, "{page}");
                    let output = page["data"]["output"].as_str().unwrap();
                    assert_eq!(
                        output.contains("argument bytes: 32768"),
                        !manual,
                        "{output}"
                    );
                    break;
                }
                assert!(Instant::now() < deadline, "{page}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    assert!(client.close().success());
}

#[test]
fn claude_terminal_messages_respect_prompt_setting_and_reports_notify_the_owner() {
    let runtime = Runtime::new(json!({"version":2,"agent_input":{"block_on_prompt":true}}));
    let tools = runtime.manager.temp().join("tools");
    fs::create_dir(&tools).unwrap();
    let claude = tools.join("claude");
    // A permission prompt, then Claude Code's idle input prompt, then one
    // pasted turn that the agent answers with a report through Hub.
    fs::write(
        &claude,
        format!(
            concat!(
                "#!/bin/sh\n",
                "printf '\\033[2K Do you want to proceed?\\r\\n \\342\\235\\257 1. Yes\\r\\n Esc to cancel\\r\\n'\n",
                "while [ ! -f release-prompt ]; do /bin/sleep 0.02; done\n",
                "printf '\\033[2K\\033[G> \\r\\n ? for shortcuts'\n",
                "IFS= read -r line\n",
                "line=$(printf '%s' \"$line\" | /usr/bin/tr -cd '[:alnum:] ')\n",
                "HUB_TEST_USER_DIR='{user}' '{hub}' agent report done \"received $line\" >/dev/null || exit 9\n",
                "printf '\\r\\nreported\\r\\n'\n",
                "while true; do /bin/sleep 1; done\n",
            ),
            user = crate::workspaces::user_dir(&runtime.manager.root).display(),
            hub = env!("CARGO_BIN_EXE_hub"),
        ),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &format!("{}:/usr/bin:/bin", tools.display()))],
    );
    client.send(
        &json!({"jsonrpc":"2.0","id":"listen","method":"subscriptions/listen","params":{
        "notifications":{"resourceSubscriptions":["hub://agents/reports"]},
        "_meta":{
            canonic_mcp_kit::modern::VERSION_KEY:canonic_mcp_kit::modern::PROTOCOL_VERSION,
            canonic_mcp_kit::modern::CAPABILITIES_KEY:{},
            canonic_mcp_kit::modern::CLIENT_KEY:{"name":"acme-host","version":"1.0"}
        }}}),
    );
    let listen = client.recv();
    assert_eq!(
        listen["params"]["notifications"]["resourceSubscriptions"],
        json!(["hub://agents/reports"]),
        "{listen}"
    );
    let started = client.call("agent_start", json!({"kind":"claude"}));
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    let execution = started["data"]["execution"].as_str().unwrap().to_owned();
    let settled = |client: &mut Client, marker: &str| {
        await_agent_terminal_page(client, &execution, |page| {
            terminal_output_contains(page, marker)
        });
        // The screen must stay unchanged for a second before input is allowed.
        std::thread::sleep(Duration::from_millis(1200));
    };
    settled(&mut client, "Esc to cancel");
    let message = json!({"agent":execution,"prompt":"Run the tests"});
    let refused = client.call("agent_message", message.clone());
    assert_eq!(refused["error"]["code"], "agent_busy", "{refused}");
    assert_eq!(
        refused["error"]["context"]["state"], "waiting_prompt",
        "{refused}"
    );
    // Removing the opt-in restriction takes effect on this same terminal:
    // the message reaches the permission prompt before it is released.
    fs::write(runtime.manager.checkout.join("hub.yml"), "version: 2\n").unwrap();
    let delivered = client.call("agent_message", message);
    assert_eq!(delivered["data"]["outcome"], "delivered", "{delivered}");
    assert!(delivered["data"]["message_id"].is_string(), "{delivered}");
    fs::write(runtime.manager.checkout.join("release-prompt"), "").unwrap();
    // The owner hears about the change without polling the task.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let message = client.recv();
        if message["method"] == "notifications/resources/updated" {
            assert_eq!(
                message["params"]["uri"], "hub://agents/reports",
                "{message}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "{message}");
    }
    await_agent_terminal_page(&mut client, &execution, |page| {
        terminal_output_contains(page, "reported")
    });
    let messages = client.call("task_show", json!({"section":"messages"}));
    let objects = messages["data"]["objects"].as_array().unwrap();
    assert_eq!(objects.len(), 2, "{messages}");
    assert_eq!(objects[0]["direction"], "from_agent", "{messages}");
    assert_eq!(objects[0]["kind"], "done", "{messages}");
    // The fixture strips only escape bytes, so the bracketed paste shows.
    assert_eq!(
        objects[0]["text"], "received 200Run the tests201",
        "{messages}"
    );
    assert_eq!(objects[0]["identity"], "verified", "{messages}");
    assert_eq!(objects[0]["execution_id"], execution, "{messages}");
    assert_eq!(objects[1]["direction"], "to_agent", "{messages}");
    assert_eq!(objects[1]["bytes"], 13, "{messages}");
    assert!(objects[1].get("text").is_none(), "{messages}");
    assert!(objects[1].get("digest").is_none(), "{messages}");
    let stopped = client.call("process_stop", json!({"execution":execution}));
    assert_eq!(stopped["ok"], true, "{stopped}");
    assert!(client.close().success());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one conversation's completion, resume and refusals"
)]
fn a_one_shot_claude_terminal_ends_on_done_and_its_conversation_resumes() {
    let runtime = Runtime::new(json!({"version":2}));
    let tools = runtime.manager.temp().join("tools");
    let sessions = runtime.manager.temp().join("claude/projects/acme");
    fs::create_dir(&tools).unwrap();
    fs::create_dir_all(&sessions).unwrap();
    // Saves the conversation its arguments name, then answers one pasted turn
    // with a done report and returns to an idle prompt without exiting.
    let claude = tools.join("claude");
    fs::write(
        &claude,
        format!(
            concat!(
                "#!/bin/sh\n",
                "for word in \"$@\"; do\n",
                "  case \"$option\" in --session-id|--resume)\n",
                "    printf '%s %s\\n' \"$option\" \"$word\" >> launches\n",
                "    printf '{{\"type\":\"user\",\"cwd\":\"%s\"}}\\n' \"$PWD\" > '{sessions}'/\"$word.jsonl\"\n",
                "  esac\n",
                "  option=$word\n",
                "done\n",
                "idle() {{ printf '\\033[2J\\033[H> \\r\\n  ? for shortcuts'; }}\n",
                "idle\n",
                "IFS= read -r line\n",
                // Reports carry whole seconds, and this one must follow the message.
                "/bin/sleep 1.1\n",
                "HUB_TEST_USER_DIR='{user}' '{hub}' agent report done finished >/dev/null || exit 9\n",
                "idle\n",
                "while true; do /bin/sleep 1; done\n",
            ),
            sessions = sessions.display(),
            user = crate::workspaces::user_dir(&runtime.manager.root).display(),
            hub = env!("CARGO_BIN_EXE_hub"),
        ),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();
    let connect = || {
        Client::start_with_env(
            &runtime.manager.root,
            &runtime.manager.checkout,
            &[
                ("PATH", &format!("{}:/usr/bin:/bin", tools.display())),
                (
                    "CLAUDE_CONFIG_DIR",
                    runtime.manager.temp().join("claude").to_str().unwrap(),
                ),
            ],
        )
    };
    let mut client = connect();
    let mut other = connect();
    let send = |client: &mut Client, execution: &str| {
        await_agent_terminal_page(client, execution, |page| {
            terminal_output_contains(page, "for shortcuts")
        });
        // The screen must stay unchanged for a second before input is allowed.
        std::thread::sleep(Duration::from_millis(1200));
        let sent = client.call(
            "agent_message",
            json!({"agent":execution,"prompt":"Run the tests"}),
        );
        assert_eq!(sent["data"]["outcome"], "delivered", "{sent}");
    };
    let started = client.call("agent_start", json!({"kind":"claude","end_on_done":true}));
    assert_eq!(started["data"]["lifetime"], "until_done", "{started}");
    let first = started["data"]["execution"].as_str().unwrap().to_owned();
    send(&mut client, &first);
    let deadline = Instant::now() + Duration::from_secs(20);
    let ended = loop {
        let shown = client.call("agent_show", json!({"agent":first}));
        let agent = shown["data"]["agent"].clone();
        if agent["ended"] == true {
            break agent;
        }
        assert!(Instant::now() < deadline, "{shown}");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(ended["reason"], "completed", "{ended}");
    assert_eq!(ended["state"], "succeeded", "{ended}");
    assert_eq!(
        ended["resume_tool"]["arguments"]["resume"], first,
        "{ended}"
    );

    assert!(
        ended["resume_command"]
            .as_str()
            .unwrap()
            .ends_with(&format!(
                "agent start claude -w {} --resume {first}",
                ended["workspace_id"].as_str().unwrap()
            )),
        "{ended}"
    );

    // The hint starts a terminal in the same conversation, for only one of two
    // connections that ask at once. It is reusable, so the same report leaves
    // it open.
    let resume = ended["resume_tool"]["arguments"].clone();
    let requests = [&mut client, &mut other].map(|c| c.request("agent_start", resume.clone()));
    let mut resumed = client.result(requests[0]);
    let mut busy = other.result(requests[1]);
    if resumed["ok"] != true {
        std::mem::swap(&mut client, &mut other);
        std::mem::swap(&mut resumed, &mut busy);
    }
    assert_eq!(resumed["data"]["lifetime"], "reusable", "{resumed}");
    let second = resumed["data"]["execution"].as_str().unwrap().to_owned();
    assert_eq!(busy["error"]["code"], "agent_session_running", "{busy}");
    assert_eq!(busy["error"]["context"]["execution"], second, "{busy}");
    send(&mut client, &second);
    let read_launches = || {
        let launches = fs::read_to_string(runtime.manager.checkout.join("launches")).unwrap();
        launches.lines().map(str::to_owned).collect::<Vec<_>>()
    };
    let launches = read_launches();
    let session = launches[0].strip_prefix("--session-id ").unwrap();
    assert_eq!(launches[1..], [format!("--resume {session}")]);
    await_messages(&runtime, |messages| {
        messages
            .iter()
            .any(|message| message["execution_id"] == second && message["kind"] == "done")
    });
    std::thread::sleep(Duration::from_millis(1500));
    let shown = client.call("agent_show", json!({"agent":second}));
    assert_eq!(shown["data"]["agent"]["state"], "running", "{shown}");
    let stopped = client.call("process_stop", json!({"execution":second}));
    assert_eq!(stopped["ok"], true, "{stopped}");

    // A Claude Code someone else runs in the workspace also holds it.
    let mut held = Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .current_dir(&runtime.manager.checkout)
        .args(["process", "exec", "--"])
        .arg(&claude)
        .args(["--resume", session])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while read_launches().len() < 3 {
        assert!(Instant::now() < deadline, "the program never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let busy = client.call("agent_start", resume.clone());
    assert_eq!(busy["error"]["code"], "agent_session_running", "{busy}");
    let holder = busy["error"]["context"]["execution"].clone();
    let stopped = client.call("process_stop", json!({"execution":holder}));
    assert_eq!(stopped["ok"], true, "{stopped}");
    held.wait().unwrap();

    // A conversation Claude Code no longer has, or saved elsewhere, is refused.
    let saved = sessions.join(format!("{session}.jsonl"));
    fs::write(&saved, "{\"type\":\"user\",\"cwd\":\"/srv/other\"}\n").unwrap();
    let elsewhere = client.call("agent_start", json!({"kind":"claude","resume":session}));
    assert_eq!(
        elsewhere["error"]["code"], "agent_session_elsewhere",
        "{elsewhere}"
    );
    fs::remove_file(&saved).unwrap();
    let missing = client.call("agent_start", resume);
    assert_eq!(
        missing["error"]["code"], "agent_session_missing",
        "{missing}"
    );
    assert!(client.close().success());
    assert!(other.close().success());
}

/// A Codex that waits for one pasted turn, reports it through Hub and stays
/// open, on a PATH that finds it first.
fn codex_turn_fixture(runtime: &Runtime) -> String {
    let tools = runtime.manager.temp().join("tools");
    fs::create_dir(&tools).unwrap();
    let codex = tools.join("codex");
    fs::write(
        &codex,
        format!(
            concat!(
                "#!/bin/sh\n",
                "printf '\\033]7501;state=idle:app=codex\\033\\\\ready'\n",
                "IFS= read -r line\n",
                "printf '\\033]7501;state=working:app=codex\\033\\\\'\n",
                "line=$(printf '%s' \"$line\" | /usr/bin/tr -cd '[:alnum:] ')\n",
                "HUB_TEST_USER_DIR='{user}' '{hub}' agent report progress \"received $line\" >/dev/null || exit 9\n",
                "while true; do /bin/sleep 1; done\n",
            ),
            user = crate::workspaces::user_dir(&runtime.manager.root).display(),
            hub = env!("CARGO_BIN_EXE_hub"),
        ),
    )
    .unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    format!("{}:/usr/bin:/bin", tools.display())
}

/// The task's messages, newest first, once `ready` accepts them.
fn await_messages(runtime: &Runtime, ready: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let shown = runtime.call(&["task", "show", "-w", "acme", "--section", "messages"]);
        let messages = shown["objects"].as_array().unwrap();
        if ready(messages) {
            return messages.clone();
        }
        assert!(Instant::now() < deadline, "{shown}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The delivery and the agent's report of it, which race to be recorded.
fn assert_turn_recorded(messages: &[Value], execution: &str) {
    for (direction, text) in [
        ("to_agent", None),
        ("from_agent", Some("received 200Run the tests201")),
    ] {
        let message = messages
            .iter()
            .find(|message| message["direction"] == direction)
            .unwrap_or_else(|| panic!("{direction} missing from {messages:?}"));
        assert_eq!(message["text"].as_str(), text, "{messages:?}");
        assert_eq!(message["execution_id"], execution, "{messages:?}");
    }
}

#[test]
fn codex_takes_a_message_and_a_lost_session_leaves_its_reason_for_the_next_one() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = codex_turn_fixture(&runtime);
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
    );
    let started = client.call("agent_start", json!({"kind":"codex"}));
    let execution = started["data"]["execution"].as_str().unwrap().to_owned();
    await_agent_terminal_page(&mut client, &execution, |page| {
        terminal_output_contains(page, "ready")
    });

    // Another process cannot send a turn on the starting connection's behalf.
    let output = command(&runtime.manager.root)
        .args(["agent", "message", &execution, "--prompt", "Not yours"])
        .output()
        .unwrap();
    let refused: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        refused["error"]["code"], "agent_terminal_owner",
        "{refused}"
    );

    let delivered = client.call(
        "agent_message",
        json!({"agent":execution,"prompt":"Run the tests"}),
    );
    assert_eq!(delivered["data"]["outcome"], "delivered", "{delivered}");
    assert!(delivered["data"]["message_id"].is_string(), "{delivered}");
    let messages = await_messages(&runtime, |messages| messages.len() == 2);
    assert_turn_recorded(&messages, &execution);

    // The session ends while its agent is still running.
    assert!(client.close().success());
    let messages = await_messages(&runtime, |messages| messages.len() == 3);
    assert_eq!(messages[0]["kind"], "blocked", "{messages:?}");
    assert_eq!(messages[0]["execution_id"], execution, "{messages:?}");
    assert!(
        messages[0]["text"]
            .as_str()
            .unwrap()
            .starts_with("Recorded by Hub: this codex agent was stopped"),
        "{messages:?}"
    );
    // The ID alone finds the ended agent, also after it moves to history.
    runtime.wait(|status| status["state"] == "stopped");
    let shown = runtime.call(&["agent", "show", &execution]);
    assert_eq!(shown["agent"]["ended"], true, "{shown}");
    assert_eq!(shown["agent"]["state"], "cancelled", "{shown}");
    assert_eq!(shown["agent"]["reason"], "client_disconnected", "{shown}");
}

#[test]
fn a_cli_started_agent_is_shown_and_messaged_by_its_execution_id_alone() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = codex_turn_fixture(&runtime);
    let started = cli_agent_start(&runtime, &path, &["codex"]);
    let execution = started["data"]["execution"].as_str().unwrap();
    // These run in the project, outside every registered checkout.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let shown = runtime.call(&["agent", "show", execution]);
        assert_eq!(shown["agent"]["execution"], execution, "{shown}");
        if shown["agent"]["turn_state"] == "idle" {
            break;
        }
        assert!(Instant::now() < deadline, "{shown}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let delivered = runtime.call(&["agent", "message", execution, "--prompt", "Run the tests"]);
    assert_eq!(delivered["outcome"], "delivered", "{delivered}");
    assert!(delivered["message_id"].is_string(), "{delivered}");
    let messages = await_messages(&runtime, |messages| messages.len() == 2);
    assert_turn_recorded(&messages, execution);
    // Any MCP connection reaches the same owner, which still sees the turn.
    let mut client = Client::start_with_env(&runtime.manager.root, &runtime.manager.checkout, &[]);
    let follow_up = json!({"agent":execution,"prompt":"Continue"});
    let busy = client.call("agent_message", follow_up.clone());
    assert_eq!(busy["error"]["code"], "agent_busy", "{busy}");
    assert_eq!(busy["error"]["context"]["state"], "working", "{busy}");

    // A requested stop already has its reason and adds no message.
    runtime.call(&["process", "stop", "--execution", execution]);
    runtime.wait(|status| status["state"] == "stopped");
    let shown = runtime.call(&["agent", "show", execution]);
    assert_eq!(shown["agent"]["reason"], "user_stop", "{shown}");
    let ended = client.call("agent_message", follow_up);
    assert_eq!(ended["error"]["code"], "agent_stopped", "{ended}");
    assert!(client.close().success());
    assert_eq!(await_messages(&runtime, |_| true).len(), 2);
}

/// Starts `hub agent <command> EXECUTION --json` with `arguments` as another
/// process, the way an orchestrator runs it as a background command.
pub(super) fn spawn_agent_follow(
    runtime: &Runtime,
    command: &str,
    execution: &str,
    arguments: &[&str],
) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args(["agent", command, execution, "--json"])
        .args(arguments)
        .current_dir(&runtime.manager.checkout)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn spawn_agent_wait(runtime: &Runtime, execution: &str, arguments: &[&str]) -> std::process::Child {
    spawn_agent_follow(runtime, "wait", execution, arguments)
}

/// The envelope `hub agent read --json` prints.
fn agent_read(runtime: &Runtime, execution: &str, arguments: &[&str]) -> Value {
    let output = spawn_agent_follow(runtime, "read", execution, arguments)
        .wait_with_output()
        .unwrap();
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)))
}

/// Runs a returned `resume` command and gives its JSON lines.
fn run_resume(runtime: &Runtime, resume: &Value) -> Vec<Value> {
    let words: Vec<&str> = resume
        .as_array()
        .unwrap()
        .iter()
        .map(|word| word.as_str().unwrap())
        .collect();
    assert_eq!(words[0], "hub", "{resume}");
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .args(&words[1..])
        .output()
        .unwrap();
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The wait's exit status and result data.
pub(super) fn agent_wait_result(child: std::process::Child) -> (i32, Value) {
    let output = child.wait_with_output().unwrap();
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert_eq!(envelope["ok"], true, "{envelope}");
    (output.status.code().unwrap(), envelope["data"].clone())
}

#[test]
fn codex_terminal_wait_guides_recovery_and_preserves_reports_exit_and_raw_output() {
    let runtime = Runtime::new(json!({"version":2}));
    let tools = runtime.manager.temp().join("tools");
    fs::create_dir(&tools).unwrap();
    let codex = tools.join("codex");
    fs::write(
        &codex,
        format!(
            concat!(
                "#!/bin/sh\n",
                "test -t 0 && test -t 1 || exit 91\n",
                "printf '\\033[2K\\rWorking'\n",
                "while [ ! -f release-codex ]; do /bin/sleep 0.02; done\n",
                "HUB_TEST_USER_DIR='{user}' '{hub}' agent report done 'fixture finished' >/dev/null 2>/dev/null || exit 9\n",
                "printf 'finished\\n'\n",
                "exit 7\n",
            ),
            user = crate::workspaces::user_dir(&runtime.manager.root).display(),
            hub = env!("CARGO_BIN_EXE_hub"),
        ),
    )
    .unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &format!("{}:/usr/bin:/bin", tools.display()))],
    );
    let started = client.call("agent_start", json!({"kind":"codex"}));
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    let execution = started["data"]["execution"].as_str().unwrap();
    let attach = &started["data"]["attach_command"];
    let page = await_agent_terminal_page(&mut client, execution, |page| {
        page["output"] == "\x1b[2K\rWorking"
    });
    assert_eq!(page["attach_command"], *attach, "{page}");
    let refused = client.call(
        "agent_message",
        json!({"agent":execution,"prompt":"follow up"}),
    );
    // A Codex that reports no status is never assumed to be idle.
    assert_eq!(refused["error"]["code"], "agent_busy", "{refused}");
    assert_eq!(refused["error"]["context"]["state"], "unknown", "{refused}");
    assert_eq!(
        refused["error"]["context"]["attach_command"], *attach,
        "{refused}"
    );

    let waited = client.call(
        "agent_wait",
        json!({"execution":execution,"states":["done"],"timeout_ms":1400}),
    );
    let data = &waited["data"];
    assert_eq!(data["outcome"], "timeout", "{waited}");
    assert_eq!(data["state"], "unknown", "{waited}");
    assert_eq!(data["reason"], "not_observable", "{waited}");
    assert_eq!(data["attach_command"], *attach, "{waited}");
    assert!(
        data["observation_hint"]
            .as_str()
            .unwrap()
            .contains("agent reports"),
        "{waited}"
    );
    let since = data["cursor"].as_str().unwrap();

    fs::write(runtime.manager.checkout.join("release-codex"), "").unwrap();
    let done = client.call(
        "agent_wait",
        json!({"execution":execution,"states":["done"],"since":since,"timeout_ms":5000}),
    );
    let milestone = &done["data"]["milestone"];
    assert_eq!(milestone["type"], "agent.report", "{done}");
    assert_eq!(milestone["identity"], "verified", "{done}");
    assert_eq!(milestone["text"], "fixture finished", "{done}");
    let (status, exited) = agent_wait_result(spawn_agent_wait(&runtime, execution, &[]));
    assert_eq!(status, 1, "{exited}");
    assert_eq!(exited["milestone"]["type"], "agent.exited", "{exited}");
    assert_eq!(exited["milestone"]["exit_status"], 7, "{exited}");
    assert_closed_terminal_pages(
        &mut client,
        execution,
        page["next_cursor"].as_str().unwrap(),
    );
    assert!(client.close().success());
}

fn write_codex_osc_7501_fixture(tools: &Path, received_prompt: &Path) {
    let codex = tools.join("codex");
    fs::write(
        &codex,
        format!(
            concat!(
                "#!/bin/sh\n",
                "test -t 0 && test -t 1 || exit 91\n",
                "while [ \"$#\" -gt 0 ]; do\n",
                "  if [ \"$1\" = '--' ]; then shift; break; fi\n",
                "  shift\n",
                "done\n",
                "printf '%s' \"$1\" > '{prompt_file}'\n",
                "printf '\\033]7501;state=idle:app=codex\\033\\\\'\n",
                "while [ ! -f step-block ]; do /bin/sleep 0.02; done\n",
                "printf '\\033[7;1H  1. Review hooks\\033[8;3H2.\\033[8;6HTrust\\033[8;12Hall'\n",
                "printf '\\033]7501;state=blocked:app=codex:kind=permission:id=startup/hooks\\033\\\\'\n",
                "while [ ! -f step-draw ]; do /bin/sleep 0.02; done\n",
                "printf '\\033[9;1HAllow reading file?\\033[10;1H$ cat README.md'\n",
                "while [ ! -f step-work ]; do /bin/sleep 0.02; done\n",
                "printf '\\033]7501;state=working:app=codex\\033\\\\'\n",
                "while [ ! -f step-idle ]; do /bin/sleep 0.02; done\n",
                "printf '\\033]7501;state=idle:app=codex\\033\\\\'\n",
                "while [ ! -f step-fast ]; do /bin/sleep 0.02; done\n",
                "printf '\\033]7501;state=working:app=codex\\033\\\\\\033]7501;state=done:app=codex\\033\\\\'\n",
                "while [ ! -f step-exit ]; do /bin/sleep 0.02; done\n",
                "exit 0\n",
            ),
            prompt_file = received_prompt.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one Codex terminal through its blocked, working and idle milestones"
)]
fn codex_terminal_osc_7501_milestones_report_blocked_working_and_idle() {
    let runtime = Runtime::new(json!({"version":2}));
    let tools = runtime.manager.temp().join("tools");
    fs::create_dir(&tools).unwrap();
    let received_prompt = runtime.manager.checkout.join("received-prompt.txt");
    write_codex_osc_7501_fixture(&tools, &received_prompt);
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &format!("{}:/usr/bin:/bin", tools.display()))],
    );
    let multiline_prompt = format!(
        "{}End of prompt.",
        "Paragraph with review instructions.\n\n".repeat(60)
    );
    let started = client.call(
        "agent_start",
        json!({"kind":"codex","prompt":multiline_prompt}),
    );
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    assert!(started["data"]["pending_prompt"].is_null(), "{started}");
    let execution = started["data"]["execution"].as_str().unwrap();
    let attach = &started["data"]["attach_command"];

    // Initial startup idle shows state=idle on timeout without a spurious turn_settled.
    let idle = client.call(
        "agent_wait",
        json!({"execution":execution,"states":["idle"],"timeout_ms":500}),
    );
    assert_eq!(idle["data"]["outcome"], "timeout", "{idle}");
    assert_eq!(idle["data"]["state"], "idle", "{idle}");
    assert_eq!(
        fs::read_to_string(&received_prompt).unwrap(),
        multiline_prompt
    );
    let since = idle["data"]["cursor"].as_str().unwrap();

    let step = |name: &str| fs::write(runtime.manager.checkout.join(name), "").unwrap();

    // Blocked on a permission prompt wakes attention with exit status 2 and a readable excerpt.
    step("step-block");
    let wait_args = [
        "--state",
        "attention",
        "--since",
        since,
        "--timeout-ms",
        "5000",
    ];
    let (status, blocked) = agent_wait_result(spawn_agent_wait(&runtime, execution, &wait_args));
    assert_eq!(status, 2, "{blocked}");
    assert_eq!(
        blocked["milestone"]["type"], "agent.needs_input",
        "{blocked}"
    );
    assert_eq!(blocked["milestone"]["kind"], "approval", "{blocked}");
    assert_eq!(
        blocked["milestone"]["excerpt"], "  1. Review hooks\n2. Trust all",
        "{blocked}"
    );
    assert_eq!(blocked["attach_command"], *attach, "{blocked}");
    let since = blocked["cursor"].as_str().unwrap();

    // The host adds the command after the status report. No duplicate event,
    // and both a resumed wait and a new observer can see the current request.
    step("step-draw");
    let live = client.call(
        "agent_wait",
        json!({
            "execution":execution,"states":["attention"],"since":since,"timeout_ms":500
        }),
    );
    assert_eq!(live["data"]["outcome"], "timeout", "{live}");
    assert!(
        live["data"]["excerpt"]
            .as_str()
            .unwrap()
            .contains("cat README.md"),
        "{live}"
    );
    assert!(live["data"]["terminal_cursor"].is_string(), "{live}");
    let replay = client.call(
        "agent_wait",
        json!({
            "execution":execution,"states":["attention"],"timeout_ms":500
        }),
    );
    assert_eq!(
        replay["data"]["milestone"]["id"], blocked["milestone"]["id"],
        "{replay}"
    );
    assert_eq!(
        replay["data"]["milestone"]["excerpt"],
        live["data"]["excerpt"]
    );

    // Resolving the prompt and starting work emits agent.input_resolved.
    step("step-work");
    let resolved = client.call(
        "agent_wait",
        json!({"execution":execution,"events":["agent.input_resolved"],"since":since,"timeout_ms":5000}),
    );
    assert_eq!(
        resolved["data"]["milestone"]["type"], "agent.input_resolved",
        "{resolved}"
    );
    let since = resolved["data"]["cursor"].as_str().unwrap();

    // Settling back to idle after working emits agent.turn_settled.
    step("step-idle");
    let settled = client.call(
        "agent_wait",
        json!({"execution":execution,"states":["idle"],"since":since,"timeout_ms":5000}),
    );
    assert_eq!(
        settled["data"]["milestone"]["type"], "agent.turn_settled",
        "{settled}"
    );
    assert_eq!(
        settled["data"]["milestone"]["outcome"], "unknown",
        "{settled}"
    );
    let since = settled["data"]["cursor"].as_str().unwrap();

    // A fast working -> done turn in one chunk still emits agent.turn_settled.
    step("step-fast");
    let fast = client.call(
        "agent_wait",
        json!({"execution":execution,"states":["idle"],"since":since,"timeout_ms":5000}),
    );
    assert_eq!(
        fast["data"]["milestone"]["type"], "agent.turn_settled",
        "{fast}"
    );

    step("step-exit");
    let (status, exited) = agent_wait_result(spawn_agent_wait(&runtime, execution, &[]));
    assert_eq!(status, 0, "{exited}");
    assert_eq!(exited["milestone"]["type"], "agent.exited", "{exited}");
    assert!(client.close().success());
}

#[test]
fn codex_terminal_without_osc_7501_settles_to_not_observable_despite_redraws() {
    let runtime = Runtime::new(json!({"version":2}));
    let tools = runtime.manager.temp().join("tools");
    fs::create_dir(&tools).unwrap();
    let codex = tools.join("codex");
    fs::write(
        &codex,
        concat!(
            "#!/bin/sh\n",
            "while [ ! -f stop-redraw ]; do\n",
            "  printf '\\033[2K\\rspinner'\n",
            "  /bin/sleep 0.1\n",
            "done\n",
        ),
    )
    .unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &format!("{}:/usr/bin:/bin", tools.display()))],
    );
    let started = client.call("agent_start", json!({"kind":"codex"}));
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    let execution = started["data"]["execution"].as_str().unwrap();
    let unknown = client.call(
        "agent_wait",
        json!({
            "execution": execution,
            "events": ["agent.unknown"],
            "timeout_ms": 4000,
        }),
    );
    assert_eq!(unknown["data"]["outcome"], "reached", "{unknown}");
    assert_eq!(
        unknown["data"]["milestone"]["reason"], "not_observable",
        "{unknown}"
    );
    assert!(
        unknown["data"]["observation_hint"]
            .as_str()
            .unwrap()
            .contains("agent reports"),
        "{unknown}"
    );
    fs::write(runtime.manager.checkout.join("stop-redraw"), "").unwrap();
    assert!(client.close().success());
}

fn assert_closed_terminal_pages(client: &mut Client, execution: &str, cursor: &str) {
    let first = client.call(
        "agent_terminal_read",
        json!({"execution":execution,"cursor":cursor,"limit":4}),
    );
    let page = &first["data"];
    assert_eq!(page["closed"], true, "{first}");
    assert_eq!(page["output"], "fini", "{first}");
    let last = client.call(
        "agent_terminal_read",
        json!({"execution":execution,"cursor":page["next_cursor"]}),
    );
    let page = &last["data"];
    assert_eq!(page["output"], "shed\r\n", "{last}");
    assert_eq!(page["exit_status"], 7, "{last}");
    assert!(page["next_cursor"].is_null(), "{last}");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one agent's whole milestone sequence"
)]
fn agent_wait_and_watch_follow_prompts_turns_reports_and_exit_from_another_process() {
    let runtime = Runtime::new(json!({"version":2}));
    let tools = runtime.manager.temp().join("tools");
    let profile = runtime.manager.temp().join("claude");
    let sessions = profile.join("projects/acme");
    fs::create_dir(&tools).unwrap();
    fs::create_dir_all(&sessions).unwrap();
    let claude = tools.join("claude");
    // A permission prompt, Claude Code's idle input prompt, then one pasted
    // turn that works, saves what it wrote, reports done and returns to the
    // idle prompt.
    fs::write(
        &claude,
        format!(
            concat!(
                "#!/bin/sh\n",
                "for word in \"$@\"; do\n",
                "  if [ \"$option\" = --session-id ]; then session=$word; fi\n",
                "  option=$word\n",
                "done\n",
                "printf '\\033[2K Bash command\\r\\n rm -rf build\\r\\n Do you want to proceed?\\r\\n \\342\\235\\257 1. Yes\\r\\n Esc to cancel\\r\\n'\n",
                "while [ ! -f release-prompt ]; do /bin/sleep 0.02; done\n",
                "printf '\\033[2K\\033[G> \\r\\n ? for shortcuts'\n",
                "IFS= read -r line\n",
                "printf '{{\"type\":\"assistant\",\"uuid\":\"m1\",\"sessionId\":\"%s\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Running them now.\"}}]}}}}\\n' \"$session\" > '{sessions}'/\"$session.jsonl\"\n",
                "printf '\\033[2K working (esc to interrupt)'\n",
                // Long enough for the screen to settle on working.
                "/bin/sleep 2\n",
                "HUB_TEST_USER_DIR='{user}' '{hub}' agent report done 'tests pass' >/dev/null || exit 9\n",
                "printf '\\033[2K\\033[G> \\r\\n ? for shortcuts'\n",
                "while true; do /bin/sleep 1; done\n",
            ),
            sessions = sessions.display(),
            user = crate::workspaces::user_dir(&runtime.manager.root).display(),
            hub = env!("CARGO_BIN_EXE_hub"),
        ),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();
    let mut client = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[
            ("PATH", &format!("{}:/usr/bin:/bin", tools.display())),
            ("CLAUDE_CONFIG_DIR", profile.to_str().unwrap()),
        ],
    );
    let started = client.call("agent_start", json!({"kind":"claude"}));
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    let execution = started["data"]["execution"].as_str().unwrap().to_owned();
    let watch = spawn_agent_follow(&runtime, "watch", &execution, &[]);

    // A permission prompt ends a default wait run by another process, with
    // exit status 2, even when it was asked before the wait began.
    let begun = Instant::now();
    let (status, attention) = agent_wait_result(spawn_agent_wait(&runtime, &execution, &[]));
    assert!(begun.elapsed() < Duration::from_secs(10), "{attention}");
    assert_eq!(
        (status, &attention["outcome"]),
        (2, &json!("reached")),
        "{attention}"
    );
    assert_eq!(attention["state"], "attention", "{attention}");
    let asked = &attention["milestone"];
    assert_eq!(
        (&asked["type"], &asked["kind"], &asked["source"]),
        (
            &json!("agent.needs_input"),
            &json!("approval"),
            &json!("terminal")
        ),
        "{attention}"
    );
    assert_eq!(asked["execution"], execution, "{attention}");
    assert!(
        asked["excerpt"]
            .as_str()
            .unwrap()
            .contains("Do you want to proceed?"),
        "{attention}"
    );
    assert!(
        attention["attach_command"]
            .as_str()
            .unwrap()
            .ends_with(&format!("agent attach {execution}")),
        "{attention}"
    );
    let asked_id = asked["id"].as_str().unwrap().to_owned();

    // A watch that begins with the prompt open shows it, then where it starts.
    // Killed there, it continues below from that cursor.
    let mut killed = spawn_agent_follow(&runtime, "watch", &execution, &[]);
    let mut shown = BufReader::new(killed.stdout.take().unwrap()).lines();
    let mut next = || serde_json::from_str::<Value>(&shown.next().unwrap().unwrap()).unwrap();
    let (replayed, opened) = (next(), next());
    assert_eq!(replayed["id"], asked_id, "{replayed}");
    assert_eq!(opened["type"], "watch.started", "{opened}");
    assert_eq!(opened["cursor"], replayed["cursor"], "{opened}");
    kill(
        Pid::from_raw(killed.id().try_into().unwrap()),
        Signal::SIGTERM,
    )
    .unwrap();
    killed.wait().unwrap();
    let killed_at = opened["cursor"].as_str().unwrap().to_owned();

    // A timeout is not an error, and reports the current state.
    let (status, timeout) = agent_wait_result(spawn_agent_wait(
        &runtime,
        &execution,
        &["--state", "idle", "--timeout-ms", "300"],
    ));
    assert_eq!(
        (status, &timeout["outcome"]),
        (124, &json!("timeout")),
        "{timeout}"
    );
    assert_eq!(timeout["state"], "attention", "{timeout}");
    let waited = client.call(
        "agent_wait",
        json!({"execution":execution,"states":["done"],"timeout_ms":300}),
    );
    assert_eq!(waited["data"]["outcome"], "timeout", "{waited}");
    assert_eq!(waited["data"]["state"], "attention", "{waited}");
    assert_eq!(waited["data"]["next"]["tool"], "agent_wait", "{waited}");

    // Concurrent waits on idle and done each end at their own milestone.
    let idle = spawn_agent_wait(&runtime, &execution, &["--state", "idle"]);
    let done = spawn_agent_wait(
        &runtime,
        &execution,
        &["--state", "done", "--timeout-ms", "30000"],
    );
    fs::write(runtime.manager.checkout.join("release-prompt"), "").unwrap();
    await_agent_terminal_page(&mut client, &execution, |page| {
        terminal_output_contains(page, "? for shortcuts")
    });
    // The screen must stay unchanged for a second before input is allowed.
    std::thread::sleep(Duration::from_millis(1200));
    let delivered = client.call(
        "agent_message",
        json!({"agent":execution,"prompt":"Run the tests"}),
    );
    assert_eq!(delivered["data"]["outcome"], "delivered", "{delivered}");
    let (status, done) = agent_wait_result(done);
    assert_eq!((status, &done["state"]), (0, &json!("done")), "{done}");
    assert_eq!(
        (&done["milestone"]["type"], &done["milestone"]["source"]),
        (&json!("agent.report"), &json!("report")),
        "{done}"
    );
    assert_eq!(done["milestone"]["text"], "tests pass", "{done}");
    let (status, idle) = agent_wait_result(idle);
    assert_eq!((status, &idle["state"]), (0, &json!("idle")), "{idle}");
    assert_eq!(idle["milestone"]["type"], "agent.turn_settled", "{idle}");
    // The screen cannot tell a completed turn from a failed one.
    assert_eq!(idle["milestone"]["outcome"], "unknown", "{idle}");
    assert!(idle.get("attach_command").is_none(), "{idle}");

    // Resuming after a milestone ID sees what followed it; resuming after
    // the done report's cursor never repeats it.
    let (status, resumed) = agent_wait_result(spawn_agent_wait(
        &runtime,
        &execution,
        &["--state", "done", "--since", &asked_id],
    ));
    assert_eq!(status, 0, "{resumed}");
    assert_eq!(
        resumed["milestone"]["id"], done["milestone"]["id"],
        "{resumed}"
    );
    let cursor = done["milestone"]["cursor"].as_str().unwrap();
    let (status, repeated) = agent_wait_result(spawn_agent_wait(
        &runtime,
        &execution,
        &["--state", "done", "--since", cursor, "--timeout-ms", "300"],
    ));
    assert_eq!(
        (status, &repeated["outcome"]),
        (124, &json!("timeout")),
        "{repeated}"
    );

    // The watch printed one line per milestone and ended at the done report.
    let output = watch.wait_with_output().unwrap();
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(output.status.code(), Some(0), "{lines:?}");
    let types: Vec<&str> = lines
        .iter()
        .filter_map(|line| line["type"].as_str())
        .collect();
    let position = |kind: &str| {
        types
            .iter()
            .position(|seen| *seen == kind)
            .unwrap_or_else(|| panic!("no {kind} in {types:?}"))
    };
    assert!(
        position("agent.needs_input") < position("agent.input_resolved"),
        "{types:?}"
    );
    assert!(
        position("agent.input_resolved") < position("agent.report"),
        "{types:?}"
    );
    let ended = lines.last().unwrap();
    assert_eq!(ended["type"], "watch.ended", "{types:?}");
    assert_eq!(
        (&ended["reason"], &ended["exit_code"]),
        (&json!("done"), &json!(0))
    );

    // The killed watch continues with what followed the prompt it had shown.
    let since_killed = |options: &[&str]| -> Vec<Value> {
        let output = spawn_agent_follow(
            &runtime,
            "watch",
            &execution,
            &[&["--since", &killed_at][..], options].concat(),
        )
        .wait_with_output()
        .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    let continued = since_killed(&[]);
    assert_eq!(continued[0]["cursor"], killed_at, "{continued:?}");
    assert_eq!(
        continued[1]["type"], "agent.input_resolved",
        "{continued:?}"
    );

    // Only a follower that asks for the agent's own text gets it.
    assert!(!types.contains(&"agent.message"), "{types:?}");
    let written = since_killed(&["--events", "agent.message"]);
    let kinds: Vec<_> = written.iter().map(|line| &line["type"]).collect();
    assert_eq!(
        kinds,
        ["watch.started", "agent.message", "watch.ended"],
        "{written:?}"
    );
    assert_eq!(written[1]["text"], "Running them now.", "{written:?}");

    // The command an ended watch returns keeps its filter and repeats nothing.
    let shown = since_killed(&["--events", "agent.report", "--timeout-ms", "300"]);
    assert_eq!(shown[1]["text"], "tests pass", "{shown:?}");
    let resumed = run_resume(&runtime, &shown.last().unwrap()["resume"]);
    let kinds: Vec<_> = resumed.iter().map(|line| &line["type"]).collect();
    assert_eq!(kinds, ["watch.started", "watch.ended"], "{resumed:?}");
    assert_eq!(resumed[1]["reason"], "timeout", "{resumed:?}");
    let again = run_resume(&runtime, &repeated["resume"]);
    assert_eq!(again[0]["data"]["outcome"], "timeout", "{again:?}");

    // After the terminal ends, MCP agent_wait reports it exited.
    let stopped = client.call("process_stop", json!({"execution":execution}));
    assert_eq!(stopped["ok"], true, "{stopped}");
    let exited = client.call(
        "agent_wait",
        json!({"execution":execution,"states":["idle"],"timeout_ms":10000}),
    );
    assert_eq!(exited["data"]["outcome"], "reached", "{exited}");
    assert_eq!(exited["data"]["state"], "exited", "{exited}");
    assert_eq!(
        exited["data"]["milestone"]["id"],
        format!("agent.exited:{execution}"),
        "{exited}"
    );
    // An unknown execution is an error, not a state.
    let (status, missing) = {
        let output = spawn_agent_wait(&runtime, &"0".repeat(32), &[])
            .wait_with_output()
            .unwrap();
        (
            output.status.code().unwrap(),
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        )
    };
    assert_eq!(status, 1, "{missing}");
    assert_eq!(missing["error"]["code"], "terminal_missing", "{missing}");
    assert!(client.close().success());
}

/// A `hub shell` client on a PTY that this test drives as its terminal.
struct Terminal {
    child: OwnedChild,
    master: File,
    output: mpsc::Receiver<Vec<u8>>,
    seen: String,
}

impl Terminal {
    fn open(runtime: &Runtime) -> Self {
        Self::spawn(
            runtime,
            &["shell", "--workspace", "acme", "--shell", "/bin/sh"],
            &runtime.manager.checkout,
        )
    }

    /// An owned shell bound to a running execution's services.
    fn bound(runtime: &Runtime, execution: &str) -> Self {
        Self::spawn(
            runtime,
            &[
                "shell",
                "--workspace",
                "acme",
                "--execution",
                execution,
                "--shell",
                "/bin/sh",
            ],
            &runtime.manager.checkout,
        )
    }

    fn spawn(runtime: &Runtime, arguments: &[&str], directory: &Path) -> Self {
        Self::spawn_with_environment(runtime, arguments, directory, &[])
    }

    fn spawn_with_environment(
        runtime: &Runtime,
        arguments: &[&str],
        directory: &Path,
        environment: &[(&str, &str)],
    ) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hub"));
        command
            .envs(scope_env(&runtime.manager.root))
            .args(project_args(&runtime.manager.root))
            .args(arguments)
            .envs(environment.iter().copied())
            .current_dir(directory);
        Self::spawn_command(command)
    }

    fn spawn_command(mut command: Command) -> Self {
        let size = nix::pty::Winsize {
            ws_row: 30,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = private_pty(Some(&size));
        let slave = File::from(pty.slave);
        let child = command
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave))
            .spawn()
            .unwrap();
        let child = OwnedChild(child);
        let master = File::from(pty.master);
        let mut reader = master.try_clone().unwrap();
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(count) = reader.read(&mut buffer) {
                if count == 0 || sender.send(buffer[..count].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            master,
            child,
            output,
            seen: String::new(),
        }
    }

    fn send(&mut self, text: &str) {
        self.master.write_all(text.as_bytes()).unwrap();
    }

    fn expect_bytes(&mut self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(start) = self.seen.find(text) {
                self.seen = self.seen[start + text.len()..].into();
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "missing {text:?} in {:?}", self.seen);
            if let Ok(bytes) = self.output.recv_timeout(remaining) {
                self.seen.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }

    /// Waits for a marker line and returns the text that follows its prefix.
    fn expect(&mut self, prefix: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(start) = self.seen.find(prefix) {
                let rest = &self.seen[start + prefix.len()..];
                if let Some(end) = rest.find(['\r', '\n']) {
                    let value = rest[..end].to_owned();
                    self.seen = rest[end..].to_owned();
                    return value;
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "missing {prefix:?} in {:?}",
                self.seen
            );
            if let Ok(bytes) = self.output.recv_timeout(remaining) {
                self.seen.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }

    fn wait(&mut self) -> Option<i32> {
        self.wait_with_budget(Duration::from_secs(20))
    }

    fn wait_with_budget(&mut self, budget: Duration) -> Option<i32> {
        let deadline = Instant::now() + budget;
        loop {
            if let Some(status) = self.child.0.try_wait().unwrap() {
                return status.code();
            }
            assert!(Instant::now() < deadline, "shell client did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn alive(pid: &str) -> bool {
    kill(Pid::from_raw(pid.trim().parse().unwrap()), None).is_ok()
}

#[test]
fn shell_hangup_reaches_the_manager_while_terminal_output_is_blocked() {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::os::fd::AsFd;

    let runtime = Runtime::new(json!({"version":2}));
    let pty = private_pty(None);
    let slave = File::from(pty.slave);
    let _unread_master = pty.master;
    let child = Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args([
            "shell",
            "-w",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            "printf '%s %s' \"$HUB_EXECUTION_ID\" \"$$\" > output-owner; exec /usr/bin/yes line",
        ])
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave.try_clone().unwrap()))
        .spawn()
        .unwrap();
    let mut launcher = OwnedChild(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    let owner = runtime.manager.checkout.join("output-owner");
    let (execution, process) = loop {
        let mut output = [PollFd::new(slave.as_fd(), PollFlags::POLLOUT)];
        if poll(&mut output, PollTimeout::ZERO).unwrap() == 0
            && let Ok(marker) = fs::read_to_string(&owner)
            && let Some((execution, process)) = marker.split_once(' ')
        {
            break (execution.to_owned(), process.to_owned());
        }
        assert!(
            Instant::now() < deadline,
            "the launcher did not fill its terminal"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(alive(&process));
    kill(
        Pid::from_raw(i32::try_from(launcher.0.id()).unwrap()),
        Signal::SIGHUP,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = launcher.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "a blocked terminal prevented hangup"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(129));
    let result = runtime.call(&["operation", "show", &execution]);
    assert_eq!(result["execution"]["references_released"], true, "{result}");
    assert!(!alive(&process));
}

#[test]
fn handover_pty_keeps_input_output_resize_and_exit_through_two_managers() {
    let runtime = Runtime::new(json!({"version":2}));
    let mut terminal = Terminal::open(&runtime);
    terminal.send("printf 'B''IRTH=%s|%s\\n' \"$$\" \"$HUB_EXECUTION_ID\"\n");
    let birth = terminal.expect("BIRTH=");
    let (pid, execution) = birth.split_once('|').unwrap();
    super::targets::wait_execution(&runtime, execution, |state| {
        state["execution"]["phase"] == "running"
    });
    for _ in 0..2 {
        let request = fresh_id();
        let reply =
            super::handover::prepare(&runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &request);
        assert!(reply["code"].is_null(), "{reply}");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if super::handover::progress(&runtime)
                .is_some_and(|status| status["phase"] == "candidate_validation")
            {
                break;
            }
            assert!(Instant::now() < deadline, "predecessor did not pause");
            std::thread::sleep(Duration::from_millis(5));
        }
        terminal.send("printf 'D''URING=%s|%s\\n' \"$$\" \"$HUB_EXECUTION_ID\"\n");
        assert_eq!(terminal.expect("DURING="), birth);
        super::handover::await_replacement(&runtime, &request);
        terminal.send("printf 'A''FTER=%s|%s\\n' \"$$\" \"$HUB_EXECUTION_ID\"\n");
        assert_eq!(terminal.expect("AFTER="), birth);
    }
    terminal.send("printf 'W''=ready\\n'; while :; do size=$(stty size); if [ \"$size\" = '40 120' ]; then printf 'R''=%s\\n' \"$size\"; break; fi; done\n");
    assert_eq!(terminal.expect("W="), "ready");
    rustix::termios::tcsetwinsize(
        &terminal.master,
        rustix::termios::Winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();
    kill(
        Pid::from_raw(i32::try_from(terminal.child.0.id()).unwrap()),
        Signal::SIGWINCH,
    )
    .unwrap();
    assert_eq!(terminal.expect("R="), "40 120");
    terminal.send("exit 7\n");
    assert_eq!(terminal.wait(), Some(7));
    assert!(!alive(pid));
}

#[test]
fn handover_pty_exiting_during_pause_keeps_its_real_exit_status() {
    let runtime = Runtime::new(json!({"version":2}));
    let mut terminal = Terminal::open(&runtime);
    terminal.send("printf 'O''WNED=%s\\n' \"$HUB_EXECUTION_ID\"\n");
    let execution = terminal.expect("OWNED=");
    super::targets::wait_execution(&runtime, &execution, |state| {
        state["execution"]["phase"] == "running"
    });
    let reply =
        super::handover::prepare(&runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &fresh_id());
    assert!(reply["code"].is_null(), "{reply}");
    super::handover::await_paused(&runtime);
    terminal.send("exit 7\n");
    // Completion may wait for the existing 35s + 35s transfer budgets and
    // ordinary 30s cleanup. The non-handover fixtures retain their 20s bound.
    let status = terminal.wait_with_budget(Duration::from_secs(100));
    while let Ok(bytes) = terminal.output.recv_timeout(Duration::from_millis(100)) {
        terminal.seen.push_str(&String::from_utf8_lossy(&bytes));
    }
    assert_eq!(
        status,
        Some(7),
        "{}; {}",
        terminal.seen,
        fs::read_to_string(runtime.manager.root.join("manager-start.log")).unwrap_or_default()
    );
}

fn recipe() -> Value {
    json!({"version":2,"services":{"web":{"kind":"process",
        "command":[node(),"-e","require('http').createServer((q,s)=>s.end('web')).listen(Number(process.env.WEB_PORT),'127.0.0.1')"],
        "ports":{"WEB_PORT":{"protocol":"tcp"}},"ready":{"http":{"url":"http://127.0.0.1:${hub.ports.WEB_PORT}/"}}}}})
}

/// A runtime with its web service running, and that execution's ID.
fn running() -> (Runtime, String) {
    let runtime = Runtime::new(recipe());
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    let execution = started["execution"]["id"].as_str().unwrap().to_owned();
    (runtime, execution)
}

#[test]
fn bare_shells_are_owned_executions_and_self_stop_is_guarded() {
    let (runtime, _) = running();
    let workspace = runtime.status()["id"].as_str().unwrap().to_owned();
    let mut terminal = Terminal::open(&runtime);
    let executable = format!("{} --json", shell_hub(&runtime.manager.root));
    terminal.send(&format!(
        "echo \"I\"\"=$$|${{HUB_EXECUTION_ID-unset}}\"; printf 'C''TX='; {executable} status\n"
    ));
    let identity = terminal.expect("I=");
    let (shell, execution) = identity.split_once('|').unwrap();
    assert_eq!(execution.len(), 32);
    let context_line = terminal.expect("CTX=");
    let context: Value = serde_json::from_str(&context_line).unwrap_or_else(|error| {
        panic!(
            "{error}: {context_line:?}; remaining terminal output: {:?}",
            terminal.seen
        )
    });
    assert_eq!(
        context["data"]["caller"]["hosting"][0]["execution_id"], execution,
        "{context}"
    );
    assert_eq!(
        context["data"]["caller"]["hints"]["workspace"], workspace,
        "{context}"
    );
    assert_eq!(
        context["data"]["caller"]["directory_workspaces"][0]["workspace_id"], workspace,
        "{context}"
    );
    // While it runs, the workspace cannot be removed under it.
    let removal = command(&runtime.manager.root)
        .args(keep_all("acme"))
        .output()
        .unwrap();
    let removal: Value = serde_json::from_slice(&removal.stdout).unwrap();
    assert_eq!(removal["error"]["code"], "runtime_active", "{removal}");
    // The shell belongs to workspace ownership and refuses its own stop.
    terminal.send(&format!(
        "printf 'S''TOP='; {executable} process stop -w acme\n"
    ));
    let stop_line = terminal.expect("STOP=");
    let stopped: Value = serde_json::from_str(&stop_line).unwrap_or_else(|error| {
        panic!(
            "{error}: {stop_line:?}; remaining terminal output: {:?}",
            terminal.seen
        )
    });
    assert_eq!(stopped["error"]["code"], "self_stop", "{stopped}");
    assert!(alive(shell), "workspace stop ended its hosting shell");
    terminal.send("exit 4\n");
    assert_eq!(terminal.wait(), Some(4));
}

#[test]
fn a_command_on_its_controlling_terminal_reports_verified_cleanup() {
    let mut runtime = Runtime::new(json!({"version":2}));
    runtime.manager.stop();
    // `script` gives Hub a controlling terminal. The nested PTY is guarded too.
    let output = Command::new("/usr/bin/script")
        .arg("-q")
        .arg("/dev/null")
        .arg(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args([
            "--json",
            "shell",
            "--workspace",
            "acme",
            "--",
            "/usr/bin/true",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .find(|line| line.contains("\"execution\""))
        .unwrap_or_else(|| panic!("no execution result in {text:?}"));
    // The terminal echoes control characters before the result.
    let json = &line[line.find('{').unwrap_or_default()..];
    let ran: Value =
        serde_json::from_str(json.trim()).unwrap_or_else(|error| panic!("{error}: {line:?}"));
    assert!(ran["data"]["execution"]["id"].is_string(), "{ran}");
    assert_eq!(ran["data"]["command"]["cleanup_errors"], json!([]), "{ran}");
}

#[test]
fn self_stop_ends_an_interactive_shell_and_closes_its_workspace() {
    let mut runtime = Runtime::new(json!({"version":2}));
    let workspace = runtime.status()["id"].as_str().unwrap().to_owned();
    runtime.manager.stop();
    // Interactive bash ignores SIGTERM, as a terminal's login shell does.
    let mut terminal = Terminal::spawn(
        &runtime,
        &[
            "shell",
            "--workspace",
            "acme",
            "--",
            "/bin/bash",
            "--norc",
            "--noprofile",
            "-i",
        ],
        &runtime.manager.checkout,
    );
    terminal.send("echo \"S\"\"HELL=$$\"\n");
    let shell = terminal.expect("SHELL=");
    terminal.send(&format!(
        "{} --json workspace remove -w acme --keep checkout --keep branches --keep data --allow-self-stop\n",
        shell_hub(&runtime.manager.root)
    ));
    terminal.wait();
    assert!(!alive(&shell), "the interactive shell kept running");
    let removed = call(
        &runtime.manager.root,
        &["workspace", "show", "-w", &workspace],
    );
    assert!(removed["data"]["removal"].is_object(), "{removed}");
}

#[test]
fn workspace_closure_on_a_pty_drains_multiple_mcp_servers_and_a_stubborn_detached_worker() {
    let runtime = Runtime::new(json!({"version":2}));
    let workspace = runtime.status()["id"].as_str().unwrap().to_owned();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workspace-close.mjs");
    let mut terminal = Terminal::spawn(
        &runtime,
        &[
            "shell",
            "--workspace",
            "acme",
            "--",
            &node(),
            fixture.to_str().unwrap(),
            env!("CARGO_BIN_EXE_hub"),
            runtime.manager.checkout.to_str().unwrap(),
            "tree",
            user_dir(&runtime.manager.root).to_str().unwrap(),
        ],
        &runtime.manager.checkout,
    );
    terminal.expect_bytes("Hub removed the workspace");
    assert_eq!(terminal.wait(), Some(0));
    let status = call(
        &runtime.manager.root,
        &["workspace", "show", "-w", &workspace],
    );
    assert_eq!(status["data"]["closure"]["state"], "succeeded", "{status}");
    let pids: Vec<u32> = serde_json::from_slice(
        &fs::read(runtime.manager.checkout.join("owned-pids.json")).unwrap(),
    )
    .unwrap();
    for pid in pids {
        assert!(
            !alive(&pid.to_string()),
            "owned child {pid} survived PTY closure"
        );
    }
}

#[test]
fn shells_preserve_client_terminal_capabilities_color_preferences_and_styled_output() {
    let runtime = Runtime::new(json!({"version":2}));
    for color in ["0", "1"] {
        let environment = [
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("TERM_PROGRAM", "acme-terminal"),
            ("TERM_PROGRAM_VERSION", "1.0"),
            ("NO_COLOR", color),
            ("FORCE_COLOR", color),
            ("CLICOLOR", color),
            ("CLICOLOR_FORCE", color),
            ("COLORFGBG", "15;0"),
            ("ACME_TERMINAL_THEME", color),
        ];
        let mut terminal = Terminal::spawn_with_environment(
            &runtime,
            &[
                "--",
                "/bin/sh",
                "-c",
                "printf 'E=%s|%s|%s|%s|%s|%s|%s|%s|%s|%s\\n' \"$TERM\" \"$COLORTERM\" \"$TERM_PROGRAM\" \"$TERM_PROGRAM_VERSION\" \"$NO_COLOR\" \"$FORCE_COLOR\" \"$CLICOLOR\" \"$CLICOLOR_FORCE\" \"$COLORFGBG\" \"$ACME_TERMINAL_THEME\"; printf 'O=\\033[1;38;2;12;34;56;48;2;65;43;21mstyled\\033[0m\\n'; printf 'S=\\033[3;4;44mstyled\\033[0m\\n' >&2",
            ],
            &runtime.manager.checkout,
            &environment,
        );
        assert_eq!(
            terminal.expect("E="),
            format!(
                "xterm-256color|truecolor|acme-terminal|1.0|{color}|{color}|{color}|{color}|15;0|{color}"
            )
        );
        assert_eq!(
            terminal.expect("O="),
            "\x1b[1;38;2;12;34;56;48;2;65;43;21mstyled\x1b[0m"
        );
        assert_eq!(terminal.expect("S="), "\x1b[3;4;44mstyled\x1b[0m");
        assert_eq!(terminal.wait(), Some(0));
    }
}

#[test]
fn shells_keep_recipe_overrides_and_do_not_inherit_parent_hub_identities_or_ports() {
    let mut config = recipe();
    config["env"] = json!({"ACME_THEME":"configured"});
    let runtime = Runtime::new(config);
    let workspace = runtime.status()["id"].as_str().unwrap().to_owned();
    let mut terminal = Terminal::spawn_with_environment(
        &runtime,
        &[
            "--",
            "/bin/sh",
            "-c",
            "printf 'E=%s|%s|%s|%s|%s|%s|%s\\n' \"$ACME_THEME\" \"$ACME_SETTING\" \"$HUB_WORKSPACE_ID\" \"$HUB_PARENT_ONLY\" \"$WEB_PORT\" \"$XDG_CONFIG_HOME\" \"$HUB_CONFIG_DIR\"",
        ],
        &runtime.manager.checkout,
        &[
            ("ACME_THEME", "caller"),
            ("ACME_SETTING", "literal $HOME"),
            ("HUB_WORKSPACE_ID", "outer-workspace"),
            ("HUB_PARENT_ONLY", "outer-value"),
            ("WEB_PORT", "12345"),
            ("XDG_CONFIG_HOME", "/acme/outer-config"),
        ],
    );
    let output = terminal.expect("E=");
    let fields: Vec<_> = output.split('|').collect();
    // The caller's XDG folders, and the logins kept there, stay visible.
    assert_eq!(
        &fields[..6],
        &[
            "configured",
            "literal $HOME",
            &workspace,
            "",
            "",
            "/acme/outer-config"
        ]
    );
    assert!(Path::new(fields[6].trim_end()).starts_with(&runtime.manager.root));
    assert_eq!(terminal.wait(), Some(0));
}

#[test]
fn shell_startup_trace_records_each_process_without_reaching_the_application() {
    let mut runtime = Runtime::new(json!({"version":2}));
    let trace = runtime.manager.temp().join("shell-trace.jsonl");
    runtime.manager.stop();
    runtime.manager.start_with_trace(Some(&trace));
    let mut terminal = Terminal::spawn_with_environment(
        &runtime,
        &[
            "shell",
            "-w",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            "printf 'TRACE=%s\\n' \"${HUB_TRACE-unset}\"",
        ],
        &runtime.manager.checkout,
        &[("HUB_TRACE", trace.to_str().unwrap())],
    );
    assert_eq!(terminal.expect("TRACE="), "unset");
    assert_eq!(terminal.wait(), Some(0));
    runtime.manager.stop();
    assert_guard_birth_follows_admission(&runtime.manager.root);

    let reports: Vec<Value> = fs::read_to_string(trace)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for (command, names) in [
        (
            json!(["shell"]),
            &[
                "terminal.admission > terminal.owner_admission",
                "terminal.admission > terminal.connect",
            ][..],
        ),
        (
            json!(["manager", "start"]),
            &["guard.authorization > guard.waiting_report"][..],
        ),
        (
            json!(["process-guard"]),
            &[
                "guard.startup",
                "guard.wait_for_run",
                "terminal.attach",
                "terminal.spawn",
                "guard.application_receipt",
            ][..],
        ),
        (
            json!(["terminal-child"]),
            &["terminal.helper_setup > terminal.application_receipt"][..],
        ),
    ] {
        let report = reports
            .iter()
            .find(|report| report["command"] == command)
            .unwrap_or_else(|| panic!("missing trace for {command}"));
        assert!(report["started_at_unix_us"].as_u64().unwrap() > 0);
        for name in names {
            let phase = report["phases"]
                .as_array()
                .unwrap()
                .iter()
                .find(|phase| phase["phase"] == *name)
                .unwrap_or_else(|| panic!("missing phase {name} in {report}"));
            assert_eq!(phase["calls"], 1);
            let start = phase["first_start_us"].as_u64().unwrap();
            let end = phase["last_end_us"].as_u64().unwrap();
            assert!(start <= end && end <= report["us"].as_u64().unwrap());
        }
    }
}

/// The fast first launch admits the shell's instance as starting and records
/// its guard's birth in a later durable commit, never in the admission.
fn assert_guard_birth_follows_admission(root: &Path) {
    let journal = fs::read_to_string(root.join("journal.jsonl")).unwrap();
    let entries: Vec<Value> = journal
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let (admission, book) = entries
        .iter()
        .enumerate()
        .find_map(|(index, entry)| {
            entry["changes"].as_array()?.iter().find_map(|change| {
                (change["path"] == json!(["executions"])).then_some((index, &change["value"]))
            })
        })
        .expect("first execution admission");
    let instance = book["instances"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    let generation = instance["id"].as_str().unwrap();
    assert_eq!(instance["phase"], "starting", "{book}");
    assert!(
        entries[admission + 1..].iter().any(|entry| {
            entry["changes"].as_array().unwrap().iter().any(|change| {
                change["path"] == json!(["runs", generation, "services", "command", "guard"])
                    && change["value"].is_object()
            })
        }),
        "guard birth must have a separate durable receipt"
    );
}

#[test]
fn a_trace_destination_without_a_reader_never_delays_the_shell() {
    let runtime = Runtime::new(json!({"version":2}));
    let fifo = runtime.manager.temp().join("trace.fifo");
    nix::unistd::mkfifo(
        &fifo,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    let mut terminal = Terminal::spawn_with_environment(
        &runtime,
        &[
            "shell",
            "-w",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            "echo STARTED=yes",
        ],
        &runtime.manager.checkout,
        &[("HUB_TRACE", fifo.to_str().unwrap())],
    );
    assert_eq!(terminal.expect("STARTED="), "yes");
    assert_eq!(terminal.wait(), Some(0));
}

#[test]
fn shells_relay_background_color_queries_and_terminal_replies() {
    let runtime = Runtime::new(json!({"version":2}));
    let mut terminal = Terminal::spawn(
        &runtime,
        &[
            "--",
            &node(),
            "-e",
            "process.stdin.setRawMode(true); let reply = ''; process.stdin.on('data', bytes => { reply += bytes; if (reply.endsWith('\\x1b\\\\')) { process.stdout.write('B=' + JSON.stringify(reply) + '\\n'); process.stdin.pause(); } }); process.stdout.write('Q=\\x1b]11;?\\x1b\\\\\\n');",
        ],
        &runtime.manager.checkout,
    );
    assert_eq!(terminal.expect("Q="), "\x1b]11;?\x1b\\");
    let reply = "\x1b]11;rgb:1212/3434/5656\x1b\\";
    terminal.send(reply);
    assert_eq!(terminal.expect("B="), serde_json::to_string(reply).unwrap());
    assert_eq!(terminal.wait(), Some(0));
}

#[test]
fn a_leading_double_dash_runs_the_command_in_the_workspace_containing_the_current_folder() {
    let runtime = Runtime::new(json!({"version":2}));
    let workspace = runtime.status()["id"].as_str().unwrap().to_owned();
    let nested = runtime.manager.checkout.join("nested");
    fs::create_dir(&nested).unwrap();
    let mut terminal = Terminal::spawn(&runtime, &["--", "/bin/sh"], &nested);
    terminal.send("echo T''=$HUB_WORKSPACE_ID; exit 3\n");
    assert_eq!(terminal.expect("T="), workspace);
    assert_eq!(terminal.wait(), Some(3));
}

#[test]
fn a_sandboxed_shell_keeps_its_terminal_and_cannot_write_outside_the_workspace() {
    let runtime = Runtime::new(json!({"version":2,"sandbox":{"mode":"write_guard"}}));
    let outside = runtime.manager.checkout.parent().unwrap().join("outside");
    fs::create_dir(&outside).unwrap();
    let mut terminal = Terminal::open(&runtime);
    terminal.send(&format!(
        "touch inside && echo I''=ok; touch '{}/denied' 2>/dev/null; echo O''=$?; tty | sed 's/^/T''=/'\n",
        outside.display()
    ));
    assert_eq!(terminal.expect("I="), "ok");
    assert_eq!(terminal.expect("O="), "1");
    assert!(terminal.expect("T=").starts_with("/dev/tty"));
    terminal.send("exit 0\n");
    assert_eq!(terminal.wait(), Some(0));
    assert!(runtime.manager.checkout.join("inside").is_file());
    assert!(!outside.join("denied").exists());
}

#[test]
fn shells_bind_the_generation_resize_forward_ctrl_c_and_clean_up_on_exit() {
    let runtime = Runtime::new(recipe());
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded");
    let port = runtime.status()["runtime"]["ports"]["WEB_PORT"]["port"].clone();
    let mut terminal = Terminal::spawn(
        &runtime,
        &[
            "shell",
            "--workspace",
            "acme",
            "--execution",
            started["execution"]["id"].as_str().unwrap(),
            "--shell",
            "/bin/sh",
        ],
        &runtime.manager.checkout,
    );
    terminal.send("echo \"P\"\"=$WEB_PORT\"; tty | sed 's/^/T''=/'; stty size | sed 's/^/S''=/'\n");
    assert_eq!(terminal.expect("P="), port.to_string());
    assert!(terminal.expect("T=").starts_with("/dev/tty"));
    assert_eq!(terminal.expect("S="), "30 100");
    // Keep one foreground command active across resize. macOS sh's Readline
    // reads and writes the window size during prompt setup, so entering another
    // prompt concurrently can restore its stale size after a successful relay.
    terminal.send("printf 'W''=ready\\n'; while :; do size=$(stty size); if [ \"$size\" = '40 120' ]; then printf 'R''=%s\\n' \"$size\"; break; fi; done\n");
    assert_eq!(terminal.expect("W="), "ready");
    rustix::termios::tcsetwinsize(
        &terminal.master,
        rustix::termios::Winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();
    kill(
        Pid::from_raw(i32::try_from(terminal.child.0.id()).unwrap()),
        Signal::SIGWINCH,
    )
    .unwrap();
    assert_eq!(terminal.expect("R="), "40 120");
    // Ctrl+C reaches the foreground job inside the shell, not the shell or Hub.
    terminal.send("sleep 30; echo \"C\"\"=$?\"\n");
    std::thread::sleep(Duration::from_millis(500));
    terminal.send("\x03");
    assert_eq!(terminal.expect("C="), "130");
    terminal.send("sleep 300 & echo B''=$!\n");
    let background = terminal.expect("B=");
    assert!(alive(&background));
    terminal.send("exit 7\n");
    assert_eq!(terminal.wait(), Some(7));
    let deadline = Instant::now() + Duration::from_secs(15);
    while alive(&background) {
        assert!(
            Instant::now() < deadline,
            "background job {background} outlived its shell; native process: {}; workspace: {}",
            String::from_utf8_lossy(
                &Command::new("/bin/ps")
                    .args([
                        "-p",
                        background.trim(),
                        "-o",
                        "pid,ppid,pgid,sess,state,command"
                    ])
                    .output()
                    .unwrap()
                    .stdout
            ),
            runtime.status(),
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(runtime.status()["state"], "running");
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn a_lost_client_hangs_up_its_shell_and_stop_ends_bound_shells() {
    let (runtime, execution) = running();
    let mut lost = Terminal::bound(&runtime, &execution);
    lost.send("echo \"I\"\"=$$\"\n");
    let shell = lost.expect("I=");
    assert!(alive(&shell));
    lost.child.0.kill().unwrap();
    lost.child.0.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while alive(&shell) {
        assert!(Instant::now() < deadline, "detached shell kept running");
        std::thread::sleep(Duration::from_millis(50));
    }
    runtime.wait(|s| s["state"] == "running");
    let mut bound = Terminal::bound(&runtime, &execution);
    bound.send("echo \"J\"\"=$$\"\n");
    let shell = bound.expect("J=");
    assert_eq!(runtime.stop()["state"], "stopped");
    assert!(!alive(&shell));
    assert_eq!(bound.wait(), Some(130));
}

#[test]
fn a_shell_whose_guard_dies_is_hung_up_by_its_closed_terminal() {
    let runtime = Runtime::new(json!({"version":2}));
    let mut terminal = Terminal::open(&runtime);
    // The terminal helper execs the shell, so its parent is the guard.
    terminal.send("echo \"G\"\"=$$ $PPID\"\n");
    let ids = terminal.expect("G=");
    let (shell, guard) = ids.split_once(' ').unwrap();
    assert!(alive(shell));
    // Only the guard holds the PTY master: once it dies, the kernel hangs up
    // the session. A master inherited by the shell would keep it running.
    kill(
        Pid::from_raw(guard.trim().parse().unwrap()),
        Signal::SIGKILL,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while alive(shell) {
        assert!(
            Instant::now() < deadline,
            "shell {shell} outlived its guard {guard}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // A lost guard leaves the client waiting for a session result; end it here.
    terminal.child.0.kill().unwrap();
    terminal.child.0.wait().unwrap();
}

#[test]
fn caller_context_and_self_stop_follow_native_ownership_after_cwd_and_environment_changes() {
    for exact in [false, true] {
        let (runtime, execution) = running();
        let mut terminal = Terminal::bound(&runtime, &execution);
        let executable = format!("{} --json", shell_hub(&runtime.manager.root));
        terminal.send(&format!("E=$HUB_EXECUTION_ID; unset HUB_WORKSPACE_ID HUB_EXECUTION_ID; cd /; printf 'C''TX='; {executable} status\n"));
        let context: Value = serde_json::from_str(&terminal.expect("CTX=")).unwrap();
        let caller = &context["data"]["caller"];
        assert_eq!(caller["evidence"], "verified", "{context}");
        assert_eq!(caller["directory_workspaces"], json!([]));
        assert_eq!(caller["hosting"].as_array().unwrap().len(), 1);
        // The shell can answer before the manager publishes its running phase.
        let shell_execution = caller["hosting"][0]["execution_id"].as_str().unwrap();
        super::targets::wait_execution(&runtime, shell_execution, |state| {
            state["execution"]["phase"] == "running"
        });
        let selected = if exact {
            "--execution \"$E\""
        } else {
            "-w acme"
        };
        terminal.send(&format!(
            "printf 'R''EFUSED='; {executable} process stop {selected}; echo S''URVIVED\n"
        ));
        let refused: Value = serde_json::from_str(&terminal.expect("REFUSED=")).unwrap();
        assert_eq!(refused["error"]["code"], "self_stop", "{refused}");
        terminal.expect_bytes("SURVIVED");
        let status = runtime.status();
        assert!(
            status["executions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|execution| execution["phase"] == "running"),
            "{status}"
        );
        terminal.send(&format!(
            "{executable} process stop {selected} --allow-self-stop\n"
        ));
        assert_eq!(terminal.wait(), Some(130));
        if exact {
            // Stopping the shell's own execution leaves the service running.
            runtime.stop();
        }
        runtime.wait(|status| status["state"] == "stopped");
    }
}

#[test]
fn focus_reporting_restores_the_prior_setting_after_exit_hangup_and_stop() {
    for (enabled, ending) in [(false, "exit"), (true, "hangup"), (false, "stop")] {
        let (runtime, execution) = running();
        let mut terminal = Terminal::bound(&runtime, &execution);
        terminal.expect_bytes("\x1b[?1004$p");
        terminal.send(if enabled {
            "\x1b[?1004;1$y"
        } else {
            "\x1b[?1004;2$y"
        });
        terminal.send("printf '\\033[?1004h'; echo F''OCUS\n");
        terminal.expect_bytes("FOCUS\r\n");
        match ending {
            "exit" => terminal.send("exit 0\n"),
            "hangup" => terminal.send("kill -HUP $$\n"),
            _ => {
                runtime.stop();
            }
        }
        terminal.wait();
        terminal.expect_bytes(if enabled {
            "\x1b[?1004h"
        } else {
            "\x1b[?1004l"
        });
    }
}

#[test]
fn a_late_focus_reply_never_reaches_the_shell_as_input() {
    let (runtime, execution) = running();
    let mut terminal = Terminal::bound(&runtime, &execution);
    terminal.expect_bytes("\x1b[?1004$p");
    // A slow terminal, such as one over SSH, answers after capture gives up.
    std::thread::sleep(std::time::Duration::from_millis(300));
    terminal.send("\x1b[?1004;2$y");
    // A leaked reply would prefix this command and the marker would never print.
    terminal.send("echo L''ATE\n");
    terminal.expect_bytes("LATE\r\n");
    terminal.send("exit 0\n");
    assert_eq!(terminal.wait(), Some(0));
}

#[test]
fn caller_context_preserves_enclosing_execution_ownership_across_nested_hub_shells() {
    let (runtime, execution) = running();
    let mut terminal = Terminal::bound(&runtime, &execution);
    let executable = shell_hub(&runtime.manager.root);
    terminal.send(&format!(
        "{executable} shell --workspace acme --execution {execution} -- /bin/sh -c 'echo NESTED_READY; exec /bin/sh'; echo O''UTER_RETURNED\n"
    ));
    terminal.expect_bytes("NESTED_READY\r\n");
    terminal.send(&format!(
        "unset HUB_WORKSPACE_ID HUB_EXECUTION_ID; cd /; printf 'N''EST='; {executable} --json status\n"
    ));
    let context: Value = serde_json::from_str(&terminal.expect("NEST=")).unwrap();
    assert_eq!(
        context["data"]["caller"]["evidence"], "verified",
        "{context}"
    );
    assert_eq!(
        context["data"]["caller"]["hosting"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{context}"
    );
    // Both nested executions belong to one workspace, which status reports.
    assert_eq!(
        context["data"]["workspace"]["selected_by"], "hosting",
        "{context}"
    );
    terminal.send(&format!(
        "printf 'B''LOCK='; {executable} --json process stop -w acme\n"
    ));
    let line = terminal.expect("BLOCK=");
    let refused: Value = serde_json::from_str(&line).unwrap_or_else(|error| {
        panic!(
            "{error}: {line:?}; remaining terminal output: {:?}",
            terminal.seen
        )
    });
    assert_eq!(refused["error"]["code"], "self_stop");
    terminal.send("exit 0\n");
    terminal.expect_bytes("OUTER_RETURNED\r\n");
    terminal.send("exit 0\n");
    assert_eq!(terminal.wait(), Some(0));
}

#[test]
fn caller_stop_acknowledgement_survives_retry_and_rejects_changed_arguments() {
    let runtime = Runtime::new(json!({"version":2}));
    let request = "0000000000000000000000000000ca11";
    let stop = [
        "process",
        "stop",
        "-w",
        "acme",
        "--request-id",
        request,
        "--allow-self-stop",
    ];
    let first = runtime.call(&stop);
    let second = runtime.call(&stop);
    assert_eq!(first["operation"]["id"], second["operation"]["id"]);
    let output = command(&runtime.manager.root)
        .args(["process", "stop", "-w", "acme", "--request-id", request])
        .output()
        .unwrap();
    let refused: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(refused["error"]["code"], "request_conflict", "{refused}");
}
