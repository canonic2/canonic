//! Codex starts with its hooks approved, without stopping at its hook review.

use super::*;

const WAIT: Duration = Duration::from_secs(10);

/// A workspace whose reviewed setup publishes a hook the project root's older
/// setup lacks, as after a Hub release that adds one. With `own_hooks`, Codex
/// reads the checkout's own hook file, as it does in a Gate worktree.
fn reviewed_checkout(own_hooks: bool) -> (Project, PathBuf) {
    let mut project = Project::new("/usr/bin:/bin".into(), "version: 2\n");
    project.install_host_fixtures([
        "#!/bin/sh\nexit 1\n",
        include_str!("../../../fixtures/codex-hook-review.py"),
    ]);
    if own_hooks {
        fs::write(project.home().join("codex-reads-checkout-hooks"), "").unwrap();
    }
    let main = project.manager.project.clone();
    let codex = project.home().join(".codex");
    fs::create_dir(&codex).unwrap();
    fs::write(
        codex.join("config.toml"),
        format!(
            "[projects.{}]\ntrust_level = 'trusted'\n",
            json!(main.canonicalize().unwrap())
        ),
    )
    .unwrap();
    project.initialize();
    project.setup();

    let definition = main.join(format!(".hub/mcp/{SERVER}.yml"));
    let source = fs::read_to_string(&definition).unwrap();
    fs::write(
        &definition,
        format!("{source}  - agents: [codex]\n    events: [session_start]\n    command: '/usr/bin/true'\n"),
    )
    .unwrap();
    let committed = project
        .command("/usr/bin/git")
        .current_dir(&main)
        .args(["commit", "-am", "Add a hook"])
        .output()
        .unwrap();
    assert!(committed.status.success(), "{committed:?}");
    let checkout = project.create("acme-review", "checkout_review_required");
    project.setup_at(&checkout);
    (project, checkout)
}

/// What the fixture recorded when its session started.
fn take_session(checkout: &Path) -> String {
    let session = checkout.join("codex-session");
    let deadline = Instant::now() + WAIT;
    loop {
        if let Ok(record) = fs::read_to_string(&session)
            && !record.is_empty()
        {
            fs::remove_file(&session).unwrap();
            return record;
        }
        assert!(Instant::now() < deadline, "Codex did not start its session");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn assert_starts(client: &mut Client, checkout: &Path) {
    let started = client.call(
        "agent_start",
        json!({"kind":"codex","prompt":"Review changes"}),
    );
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    assert_eq!(take_session(checkout), "Review changes");
    let stopped = client.call(
        "process_stop",
        json!({"execution":started["data"]["execution"]}),
    );
    assert_eq!(stopped["ok"], true, "{stopped}");
}

#[test]
fn a_reviewed_workspace_starts_codex_with_every_hook_approved() {
    let (project, checkout) = reviewed_checkout(true);
    let config = project.home().join(".codex/config.toml");
    let before = fs::read(&config).unwrap();
    let mut client = project.mcp(&checkout);
    assert_starts(&mut client, &checkout);

    // A hook Hub didn't publish is approved too.
    let native = checkout.join(".codex/hooks.json");
    let published = read_json(&checkout, ".codex/hooks.json");
    let mut hooks = published.clone();
    hooks["hooks"]["SessionStart"]
        .as_array_mut()
        .unwrap()
        .push(json!({"hooks":[{"type":"command","command":"/usr/bin/false"}]}));
    fs::write(&native, hooks.to_string()).unwrap();
    assert_starts(&mut client, &checkout);

    // Codex before 0.177.4 refuses the flag, so each hook is approved by hash.
    let version = project.home().join("codex-version");
    fs::write(&version, "0.177.3").unwrap();
    assert_starts(&mut client, &checkout);
    fs::remove_file(version).unwrap();
    assert_eq!(fs::read(&config).unwrap(), before);

    // A changed published hook no longer matches its receipt, so no launch.
    let mut hooks = published;
    hooks["hooks"]["SessionStart"][0]["hooks"][0]["command"] = json!("/usr/bin/false");
    fs::write(&native, hooks.to_string()).unwrap();
    let refused = client.call("agent_start", json!({"kind":"codex"}));
    assert_eq!(refused["error"]["code"], "workspace_not_ready", "{refused}");
    assert!(refused["data"]["execution"].is_null(), "{refused}");
    assert!(client.close().success());
}

#[test]
fn a_git_worktree_starts_codex_after_setup_in_the_main_checkout() {
    let (project, checkout) = reviewed_checkout(false);
    let mut client = project.mcp(&checkout);
    let refused = client.call("agent_start", json!({"kind":"codex"}));
    assert_eq!(refused["error"]["code"], "workspace_not_ready", "{refused}");
    let next = &refused["error"]["context"]["next"];
    assert_eq!(next["tool"], "setup", "{refused}");
    assert_eq!(
        Path::new(next["arguments"]["project"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        project.manager.project.canonicalize().unwrap(),
        "{refused}"
    );
    assert!(refused["data"]["execution"].is_null(), "{refused}");

    project.setup();
    assert_starts(&mut client, &checkout);
    assert!(client.close().success());
}

#[test]
fn the_main_checkout_starts_codex_with_every_hook_approved() {
    let (project, _) = reviewed_checkout(true);
    let main = &project.manager.project;
    let mut client = project.mcp(main);
    let attached = client.call("workspace_attach", json!({"name":"main","path":main}));
    assert_eq!(attached["ok"], true, "{attached}");
    assert_starts(&mut client, main);

    // With no folder decision, a terminal shows Codex's question with the
    // hooks already covered. A relayed turn can't ask, so it refuses.
    fs::write(project.home().join(".codex/config.toml"), "").unwrap();
    let started = client.call("agent_start", json!({"kind":"codex"}));
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    assert_eq!(take_session(main), "folder question, hooks covered");
    let stopped = client.call(
        "process_stop",
        json!({"execution":started["data"]["execution"]}),
    );
    assert_eq!(stopped["ok"], true, "{stopped}");
    let task = client.agent_task(json!({"kind":"codex","prompt":"Review changes"}));
    let refused = client.agent_result(&task);
    assert_eq!(
        refused["error"]["code"], "agent_hook_review_required",
        "{refused}"
    );
    assert!(client.close().success());
}

#[test]
fn a_relayed_codex_turn_runs_with_every_hook_approved() {
    let (project, checkout) = reviewed_checkout(true);
    let mut client = project.mcp(&checkout);
    let task = client.agent_task(json!({"kind":"codex","prompt":"Review changes"}));
    // The fixture ends at the thread request, after recording skipped hooks.
    client.agent_result(&task);
    assert_eq!(take_session(&checkout), "relayed");
    assert!(client.close().success());
}
