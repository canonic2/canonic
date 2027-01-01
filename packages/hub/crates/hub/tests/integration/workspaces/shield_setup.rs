//! Hub setup runs Shield's setup in a folder that uses Shield, and a new
//! workspace is set up, Shield included, before its `after_checkout` hooks run.

use super::*;

/// A fixture `shield` on the returned `PATH`: it records each call in
/// `shield.log` beside the project, and `--json status` reports a repair
/// until `--json ... setup` has run in the folder. A `shield-refuse` file
/// beside the project makes setup refuse as Shield does under `--json` when a
/// person must review its changes. A `shield-slow` file there makes one status
/// outlast the limit Hub gives a status it only reports.
fn fixture_tools(project: &Path) -> (std::ffi::OsString, PathBuf) {
    let tools = project.with_file_name("tools");
    fs::create_dir(&tools).unwrap();
    let log = project.with_file_name("shield.log");
    let refuse = project.with_file_name("shield-refuse");
    let slow = project.with_file_name("shield-slow");
    let shield = format!(
        r#"#!/bin/sh
echo "shield $* in $PWD" >> '{log}'
# Like Shield, reject discovery under a different Claude session project.
if [ -n "$CLAUDE_PROJECT_DIR" ] && [ "$CLAUDE_PROJECT_DIR" != "$PWD" ]; then exit 1; fi
case "$*" in
  "--project $PWD setup")
    test -t 0 && test -t 1 && test "$SHIELD_SETUP_PROJECT" = "$PWD" || exit 2
    echo "Shield's own review"
    read -r answer
    test "$answer" = accept || exit 130
    touch .shield-fixture-ready ;;
  *" setup")
    if [ -f '{refuse}' ]; then
      echo '{{"schema_version":1,"error":{{"code":"invalid","message":"JSON is read-only; run this command interactively"}}}}'
      exit 1
    fi
    touch .shield-fixture-ready
    echo '{{"schema_version":1,"enforcement":"enabled"}}' ;;
  "--json status")
    if [ -f '{slow}' ]; then rm '{slow}'; sleep 6; fi
    if [ -f .shield-fixture-ready ]; then repair=false hooks=configured; else repair=true hooks=needs_attention; fi
    echo "{{\"schema_version\":1,\"enforcement\":\"enabled\",\"repair_needed\":$repair,\"policy_files\":{{\"digest\":\"sha256:acme\"}},\"enforcement_evidence\":{{\"published_hooks\":\"$hooks\"}}}}" ;;
  *) exit 2 ;;
esac
"#,
        log = log.display(),
        refuse = refuse.display(),
        slow = slow.display(),
    );
    fs::write(tools.join("shield"), shield).unwrap();
    fs::set_permissions(tools.join("shield"), fs::Permissions::from_mode(0o700)).unwrap();
    (format!("{}:/usr/bin:/bin", tools.display()).into(), log)
}

/// Hub's agent configuration with Shield as the permission authority and
/// Shield's pre-tool hook for Claude Code.
fn configure_hub_for_shield(project: &Path) {
    fs::create_dir_all(project.join(".hub/mcp")).unwrap();
    fs::write(
        project.join(".hub/config.yml"),
        "schema_version: 1\npermissions: {authority: shield}\n",
    )
    .unwrap();
    fs::write(project.join(".hub/.gitignore"), "/local/\n").unwrap();
    fs::write(
        project.join(".hub/mcp/shield.yml"),
        "schema_version: 1\nconnection: {transport: stdio, command: shield, args: [mcp, serve]}\nhooks:\n  - agents: [claude]\n    events: [pre_tool_use]\n    command: '{command} hook --agent {agent}'\n",
    )
    .unwrap();
}

fn log_lines(log: &Path) -> Vec<String> {
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn hub_setup(manager: &Manager, path: &std::ffi::OsStr, extra: &[&str]) -> Value {
    let home = manager.home.as_ref().unwrap();
    let output = isolated_command(env!("CARGO_BIN_EXE_hub"), home, path)
        .current_dir(&manager.project)
        .envs(scope_env(&manager.root))
        .args(["setup", "--agent", "claude", "--json"])
        .args(if extra.is_empty() {
            &["--yes"][..]
        } else {
            extra
        })
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// `hub setup` in a project with Shield's configuration runs Shield's setup
/// for the folder after Hub's publication and reports it; a dry run only says
/// it will. Without Shield's configuration, Hub never runs Shield.
#[test]
fn hub_setup_runs_shield_setup_only_where_the_project_uses_shield() {
    let manager = Manager::create(true);
    let project = &manager.project;
    let (path, log) = fixture_tools(project);
    configure_hub_for_shield(project);
    fs::create_dir_all(project.join(".shield")).unwrap();
    fs::write(project.join(".shield/config.yml"), "schema_version: 1\n").unwrap();
    git::initialize_using(project, || Command::new("git"));

    let review = hub_setup(&manager, &path, &["--dry-run"]);
    assert_eq!(
        review["data"]["shield"]["setup"], "after_publication",
        "{review}"
    );
    assert!(log_lines(&log).is_empty(), "a dry run ran Shield");

    let applied = hub_setup(&manager, &path, &[]);
    assert_eq!(
        applied["data"]["shield"]["status"], "configured",
        "{applied}"
    );
    let calls = log_lines(&log);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[1].contains("--json status"), "{calls:?}");
    assert!(
        calls[0].starts_with("shield --json --project ") && calls[0].contains(" setup in "),
        "{calls:?}"
    );

    // A refusal that needs a person comes back with Shield's step: as a
    // review where Shield's status already works, as missing setup elsewhere.
    fs::write(project.with_file_name("shield-refuse"), "").unwrap();
    let repeat = hub_setup(&manager, &path, &[]);
    assert_eq!(repeat["data"]["shield"]["status"], "configured", "{repeat}");
    assert_eq!(log_lines(&log).len(), calls.len() + 1);
    assert!(log_lines(&log).last().unwrap().contains("--json status"));
    for (working, expected) in [(true, "review_required"), (false, "setup_required")] {
        if working {
            fs::write(
                project.join(".hub/mcp/extra.yml"),
                "schema_version: 1\nconnection: {transport: stdio, command: extra}\n",
            )
            .unwrap();
        }
        if !working {
            fs::remove_file(project.join(".shield-fixture-ready")).unwrap();
        }
        let refused = hub_setup(&manager, &path, &[]);
        let shield = &refused["data"]["shield"];
        assert_eq!(shield["status"], expected, "{refused}");
        // The status that asked for the repair stays the cause.
        let refusal = if working {
            &shield["error"]
        } else {
            assert_eq!(shield["error"]["code"], "shield_not_ready", "{refused}");
            &shield["setup_error"]
        };
        assert_eq!(refusal["code"], "invalid", "{refused}");
        assert_eq!(shield["next_action"]["server"], "shield", "{refused}");
        assert_eq!(shield["next_action"]["tool"], "setup", "{refused}");
        assert_eq!(shield["next_action"]["requires_matching_project"], true);
        assert_eq!(shield["next_action"]["actor"], "operator");
    }
    fs::remove_file(project.with_file_name("shield-refuse")).unwrap();
    let repaired = hub_setup(&manager, &path, &[]);
    assert_eq!(repaired["data"]["changed"], true, "{repaired}");
    assert_eq!(repaired["data"]["shield"]["status"], "configured");
    assert_eq!(hub_setup(&manager, &path, &[])["data"]["changed"], false);

    let other = Manager::create(true);
    let (path, log) = fixture_tools(&other.project);
    configure_hub_for_shield(&other.project);
    git::initialize_using(&other.project, || Command::new("git"));
    for extra in [&["--dry-run"][..], &[]] {
        let result = hub_setup(&other, &path, extra);
        assert!(result["data"].get("shield").is_none(), "{result}");
    }
    assert!(!log.exists(), "Hub ran Shield in a project without it");
}

#[test]
fn terminal_setup_hands_the_review_to_shield_even_on_a_healthy_repeat() {
    let manager = Manager::create(true);
    let project = &manager.project;
    let (path, log) = fixture_tools(project);
    configure_hub_for_shield(project);
    fs::create_dir_all(project.join(".shield")).unwrap();
    fs::write(project.join(".shield/config.yml"), "schema_version: 1\n").unwrap();
    git::initialize_using(project, || Command::new("git"));
    assert_eq!(
        hub_setup(&manager, &path, &[])["data"]["shield"]["status"],
        "configured"
    );

    let run = |args: &[&str], keys: &str, nested: bool| {
        fs::write(&log, "").unwrap();
        let prompts = if keys.is_empty() {
            &[][..]
        } else {
            &["Shield's own review"][..]
        };
        let (code, output) = crate::setup::confirm_paths_in_terminal_with(
            project,
            manager.home.as_ref().unwrap(),
            keys,
            args,
            prompts,
            |cmd| {
                cmd.envs(scope_env(&manager.root))
                    .env("PATH", &path)
                    .env("CLAUDE_PROJECT_DIR", "/elsewhere")
                    .env_remove("SHIELD_SETUP_PROJECT");
                if nested {
                    cmd.env("SHIELD_SETUP_PROJECT", project);
                }
            },
        );
        assert_eq!(code, 0, "{output}");
        let calls = log_lines(&log);
        let reviews = calls
            .iter()
            .filter(|line| line.starts_with("shield --project "))
            .count();
        assert_eq!(reviews, usize::from(!keys.is_empty()), "{calls:?} {output}");
        if reviews > 0 {
            assert!(calls.last().unwrap().contains("--json status"), "{calls:?}");
        }
        output
    };
    let cancelled = run(&["setup"], "decline\\r", false);
    assert!(
        cancelled.contains("Shield setup was cancelled"),
        "{cancelled}"
    );
    run(&["setup"], "accept\\r", false);
    run(&["setup", "--server", "shield"], "accept\\r", false);
    run(&["setup"], "", true);
    for option in ["--dry-run", "--yes", "--json"] {
        run(&["setup", option], "", false);
    }
}

/// A manager with an isolated home whose `PATH` holds [`fixture_tools`]:
/// registering a workspace runs in the manager, which finds Shield there.
fn manager_with_fixture_tools() -> (Manager, std::ffi::OsString, PathBuf) {
    let mut manager = Manager::create(true);
    let (path, log) = fixture_tools(&manager.project);
    manager.stop();
    manager.path = Some(path.clone());
    let home = manager.home.clone().unwrap();
    let mut launcher = isolated_command(env!("CARGO_BIN_EXE_hub"), &home, &path);
    launcher
        .current_dir(&manager.project)
        .envs(scope_env(&manager.root))
        .arg("--json");
    manager.start_with_command(launcher, None);
    (manager, path, log)
}

/// Attaching a linked worktree of the project publishes the Shield integration
/// the project approved and runs Shield's setup there, and nothing else: no
/// other server and no checkout hook. A folder with a copied Git file gets
/// neither, and a Shield refusal leaves the worktree attached with its step.
#[test]
fn attaching_a_worktree_of_the_project_sets_up_shield_there() {
    let (manager, path, log) = manager_with_fixture_tools();
    let project = &manager.project;
    let home = manager.home.clone().unwrap();
    configure_hub_for_shield(project);
    fs::create_dir_all(project.join(".shield")).unwrap();
    fs::write(project.join(".shield/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(
        project.join("hub.yml"),
        "version: 2\nhooks:\n  after_checkout:\n    - {id: record, action: command, command: [/bin/sh, -c, 'touch hook-ran']}\n",
    )
    .unwrap();
    fs::write(project.join(".gitignore"), "hub.local.yml\n").unwrap();
    git::initialize_using(project, || Command::new("git"));
    fs::write(
        project.join("hub.local.yml"),
        "version: 2\nhooks: {allow_commands: true}\n",
    )
    .unwrap();
    hub_setup(&manager, &path, &[]);

    let hub = |arguments: &[&str]| {
        let output = isolated_command(env!("CARGO_BIN_EXE_hub"), &home, &path)
            .current_dir(project)
            .envs(scope_env(&manager.root))
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    // Text output waits for the operation, however long Shield takes.
    let attach = |name: &str| {
        let folder = project.with_file_name(name);
        hub(&["workspace", "attach", name, folder.to_str().unwrap()])
    };
    let show = |name: &str| {
        serde_json::from_str::<Value>(&hub(&["--json", "workspace", "show", "-w", name])).unwrap()
            ["data"]
            .take()
    };
    let setups_in = |name: &str| {
        log_lines(&log)
            .iter()
            .filter(|line| line.contains(" setup in ") && line.ends_with(&format!("/{name}")))
            .count()
    };

    git::git(project, &["worktree", "add", "-b", "review", "../review"]);
    let review = project.with_file_name("review");
    let attached = attach("review");
    assert!(!attached.contains("Next:"), "{attached}");
    assert_eq!(setups_in("review"), 1, "{:?}", log_lines(&log));
    let shown = show("review");
    assert_eq!(shown["shield"]["status"], "configured", "{shown}");
    assert!(shown.get("agent_setup").is_none(), "{shown}");
    let servers: Value =
        serde_json::from_slice(&fs::read(review.join(".mcp.json")).unwrap()).unwrap();
    let servers = servers["mcpServers"].as_object().unwrap();
    assert_eq!(servers.keys().collect::<Vec<_>>(), ["shield"]);
    let settings = fs::read_to_string(review.join(".claude/settings.local.json")).unwrap();
    assert!(
        settings.contains("'shield' hook --agent claude"),
        "{settings}"
    );
    assert!(!review.join("hook-ran").exists());

    // The copy holds all the configuration a worktree has, but no repository
    // registers it as one.
    let copied = project.with_file_name("copied");
    fs::create_dir_all(copied.join(".shield")).unwrap();
    fs::create_dir_all(copied.join(".hub/mcp")).unwrap();
    for file in [
        ".git",
        ".shield/config.yml",
        ".hub/config.yml",
        ".hub/.gitignore",
        ".hub/mcp/shield.yml",
    ] {
        fs::copy(review.join(file), copied.join(file)).unwrap();
    }
    attach("copied");
    assert_eq!(setups_in("copied"), 0, "{:?}", log_lines(&log));
    assert!(!copied.join(".mcp.json").exists());

    fs::write(project.with_file_name("shield-refuse"), "").unwrap();
    git::git(project, &["worktree", "add", "-b", "refused", "../refused"]);
    let attached = attach("refused");
    assert_eq!(setups_in("refused"), 1, "{:?}", log_lines(&log));
    assert!(attached.contains("Next: `shield --project "), "{attached}");
    let shown = show("refused");
    assert_eq!(shown["shield"]["status"], "setup_required", "{shown}");
}

/// A project with Shield's configuration and no Hub agent configuration still
/// gets Shield's setup at creation, so its readiness reports Shield too: in
/// the creation result and in the operation a caller that didn't wait follows.
/// Missing readiness evidence without a reported repair points to doctor.
#[cfg(target_os = "macos")]
#[test]
fn workspace_creation_reports_shield_in_a_project_without_hub_agent_configuration() {
    let (manager, path, log) = manager_with_fixture_tools();
    let project = &manager.project;
    let home = manager.home.clone().unwrap();
    fs::create_dir_all(project.join(".shield")).unwrap();
    fs::write(project.join(".shield/config.yml"), "schema_version: 1\n").unwrap();
    git::initialize_using(project, || Command::new("git"));
    fs::write(project.with_file_name("shield-refuse"), "").unwrap();

    let hub = isolated_command(env!("CARGO_BIN_EXE_hub"), &home, path.as_ref());
    let mut client = super::mcp::Client::start_command(&manager.root, project, hub);
    let checkout = project.with_file_name("plain");
    let created = client.call(
        "workspace_create",
        json!({"name":"plain","path":checkout,"from":"HEAD","no_fetch":true,"no_wait":true}),
    );
    let operation = created["data"]["operation"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let settled = git::settled(&manager, created);
    assert_eq!(
        settled["data"]["operation"]["phase"], "succeeded",
        "{settled}"
    );
    assert!(
        log_lines(&log)
            .iter()
            .any(|line| line.ends_with("/plain") && line.contains(" setup in ")),
        "{:?}",
        log_lines(&log)
    );
    let shown = client.call("operation_show", json!({"id": operation}));
    let workspace = &shown["data"]["workspace"];
    assert!(workspace.get("agent_setup").is_none(), "{shown}");
    assert_eq!(workspace["shield"]["status"], "setup_required", "{shown}");
    assert_eq!(
        workspace["shield"]["error"]["code"], "shield_not_ready",
        "{shown}"
    );
    assert_eq!(
        workspace["shield"]["next_action"]["tool"], "doctor",
        "{shown}"
    );
    assert_eq!(
        workspace["shield"]["next_action"]["project"],
        json!(checkout),
        "{shown}"
    );
    let shown = client.call("workspace_show", json!({"workspace":"plain"}));
    assert_eq!(
        shown["data"]["shield"]["status"], "setup_required",
        "{shown}"
    );
    assert!(client.close().success());
}

/// A new workspace in a project set up with Hub and Shield gets Hub's
/// publication and Shield's setup before its `after_checkout` hooks run, and
/// only then is it ready: Shield reports no repair and the first Claude Code
/// agent starts in auto mode. A Shield refusal leaves the workspace usable,
/// with Shield doctor as the step when status has no specific repair action.
#[cfg(target_os = "macos")]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one project's workspaces before and after setup, then a refusal, share fixtures and ordering"
)]
fn workspace_creation_sets_up_shield_before_hooks_and_the_first_claude_launch_is_auto() {
    let (manager, path, log) = manager_with_fixture_tools();
    let home = manager.home.clone().unwrap();
    let project = &manager.project;
    let home = &home;
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(home.join(".claude/.claude.json"), "{}").unwrap();
    let launches = project.with_file_name("claude-launches");
    let claude = project.with_file_name("tools").join("claude");
    fs::write(
        &claude,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nwhile IFS= read -r line; do :; done\n",
            launches.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();
    configure_hub_for_shield(project);
    fs::create_dir_all(project.join(".shield")).unwrap();
    fs::write(project.join(".shield/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(
        project.join("hub.yml"),
        format!(
            "version: 2\nhooks:\n  after_checkout:\n    - id: record\n      action: command\n      command: [/bin/sh, -c, \"echo after_checkout in $PWD >> '{}'\"]\n",
            log.display()
        ),
    )
    .unwrap();
    fs::write(project.join(".gitignore"), "hub.local.yml\n").unwrap();
    git::initialize_using(project, || Command::new("git"));
    fs::write(
        project.join("hub.local.yml"),
        "version: 2\nhooks: {allow_commands: true}\n",
    )
    .unwrap();

    let mut hub = isolated_command(env!("CARGO_BIN_EXE_hub"), home, path.as_ref());
    hub.env("CLAUDE_PROJECT_DIR", project);
    let mut client = super::mcp::Client::start_command(&manager.root, project, hub);
    let create = |client: &mut super::mcp::Client, name: &str| {
        let checkout = project.with_file_name(name);
        let created = client.call(
            "workspace_create",
            json!({"name":name,"path":checkout,"from":"HEAD","no_fetch":true}),
        );
        let created = git::settled(&manager, created);
        assert_eq!(
            created["data"]["preparation"]["outcome"], "ready",
            "{created}"
        );
        created["data"]["workspace"].clone()
    };
    // Calls made in a checkout, in order: Shield's setup there, then the hook.
    let calls_in = |name: &str| {
        log_lines(&log)
            .into_iter()
            .filter(|line| {
                line.ends_with(&format!("/{name}"))
                    && (line.contains(" setup in ") || line.starts_with("after_checkout"))
            })
            .map(|line| line.split(" in ").next().unwrap().to_owned())
            .collect::<Vec<_>>()
    };

    // Shield can settle its own setup before the project's Hub review.
    let workspace = create(&mut client, "unapproved");
    let calls = calls_in("unapproved");
    assert!(calls[0].ends_with("/unapproved setup"), "{calls:?}");
    assert_eq!(calls[1], "after_checkout");
    assert_eq!(
        workspace["agent_setup"]["status"], "project_review_required",
        "{workspace}"
    );
    assert_eq!(workspace["shield"]["status"], "configured", "{workspace}");

    let setup = hub_setup(&manager, &path, &[]);
    assert_eq!(setup["data"]["shield"]["status"], "configured", "{setup}");

    let workspace = create(&mut client, "shielded");
    let calls = calls_in("shielded");
    assert_eq!(
        calls.len(),
        2,
        "{calls:?} {:?} {workspace}",
        log_lines(&log)
    );
    assert!(calls[0].ends_with("/shielded setup"), "{calls:?}");
    assert_eq!(calls[1], "after_checkout", "{calls:?}");
    assert_eq!(
        workspace["agent_setup"]["status"], "configured",
        "{workspace}"
    );
    assert_eq!(workspace["shield"]["status"], "configured", "{workspace}");
    let shown = client.call("workspace_show", json!({"workspace":"shielded"}));
    assert_eq!(shown["data"]["shield"]["status"], "configured", "{shown}");

    // Shield compiles a changed policy before it answers. The launch waits.
    let slow = project.with_file_name("shield-slow");
    fs::write(&slow, "").unwrap();
    let started = client.call(
        "agent_start",
        json!({"kind":"claude","workspace":"shielded"}),
    );
    assert!(!slow.exists(), "the launch asked for no Shield status");
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    assert_eq!(started["data"]["permission_mode"], "auto", "{started}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let first = loop {
        if let Some(line) = fs::read_to_string(&launches)
            .unwrap_or_default()
            .lines()
            .next()
        {
            break line.to_owned();
        }
        assert!(Instant::now() < deadline, "fixture claude never launched");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(first.contains("--permission-mode auto"), "{first}");

    // An existing checkout whose routine setup is incomplete is repaired at
    // launch, without asking the caller to initialize it manually.
    let recoverable = create(&mut client, "recoverable");
    let checkout = PathBuf::from(recoverable["checkout"]["path"].as_str().unwrap());
    fs::remove_file(checkout.join(".shield-fixture-ready")).unwrap();
    let recovered = client.call(
        "agent_start",
        json!({"kind":"claude","workspace":"recoverable"}),
    );
    assert_eq!(recovered["data"]["permission_mode"], "auto", "{recovered}");
    assert_eq!(
        calls_in("recoverable")
            .iter()
            .filter(|line| line.ends_with(" setup"))
            .count(),
        2
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read_to_string(&launches).unwrap().lines().count() < 2 {
        assert!(
            Instant::now() < deadline,
            "recovered fixture Claude never launched"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Shield refuses: the workspace is still created and its hooks run, and
    // its live readiness names Shield doctor in that checkout: this fixture's
    // status reports missing evidence without a specific repair action.
    fs::write(project.with_file_name("shield-refuse"), "").unwrap();
    let workspace = create(&mut client, "refused");
    let calls = calls_in("refused");
    assert!(calls[0].ends_with("/refused setup"), "{calls:?}");
    assert_eq!(calls[1], "after_checkout", "{calls:?}");
    // Creation drops Shield's setup outcome, so it asks for no status before
    // the hooks; only the result's live readiness does.
    let lines = log_lines(&log);
    let before_hook = lines
        .iter()
        .filter(|line| line.ends_with("/refused"))
        .take_while(|line| !line.starts_with("after_checkout"));
    assert_eq!(before_hook.count(), 1, "{lines:?}");
    let shield = &workspace["shield"];
    assert_eq!(shield["status"], "setup_required", "{workspace}");
    assert_eq!(shield["error"]["code"], "shield_not_ready", "{workspace}");
    assert_eq!(shield["next_action"]["tool"], "doctor", "{workspace}");
    assert_eq!(
        shield["next_action"]["project"],
        json!(project.with_file_name("refused")),
        "{workspace}"
    );
    assert!(
        shield["next_action"]["command"]
            .as_str()
            .unwrap()
            .contains("refused"),
        "{workspace}"
    );
    let before = fs::read_to_string(&launches).unwrap();
    for (tool, arguments) in [
        (
            "agent_start",
            json!({"kind":"claude","workspace":"refused"}),
        ),
        (
            "agent_run",
            json!({"kind":"claude","workspace":"refused","prompt":"Do not start"}),
        ),
    ] {
        let refusal = client.call(tool, arguments);
        assert_eq!(
            refusal["error"]["code"], "agent_shield_not_ready",
            "{refusal}"
        );
        // The caller's Shield connection serves the project, so the next step
        // is a terminal command, never a Shield tool for this other checkout.
        let next = &refusal["error"]["context"]["next"];
        assert_eq!(next["project"], json!(project.with_file_name("refused")));
        assert_eq!(next["actor"], "operator", "{refusal}");
        assert!(next["server"].is_null() && next["tool"].is_null(), "{next}");
        let command = next["command"].as_str().unwrap();
        assert!(command.contains("refused"), "{refusal}");
        let message = refusal["error"]["context"]["message"].as_str().unwrap();
        assert!(
            message.contains("Ask the user") && message.ends_with(command),
            "{refusal}"
        );
    }
    // A session in that checkout has a Shield connection that can act there.
    let mut hub = isolated_command(env!("CARGO_BIN_EXE_hub"), home, path.as_ref());
    let refused = project.with_file_name("refused");
    hub.env("CLAUDE_PROJECT_DIR", &refused);
    let mut own = super::mcp::Client::start_command(&manager.root, &refused, hub);
    let refusal = own.call(
        "agent_run",
        json!({"kind":"claude","prompt":"Do not start"}),
    );
    let next = &refusal["error"]["context"]["next"];
    assert_eq!(next["server"], "shield", "{refusal}");
    assert_eq!(next["tool"], "setup", "{refusal}");
    assert!(own.close().success());
    assert_eq!(fs::read_to_string(&launches).unwrap(), before);
    assert!(client.close().success());
}
