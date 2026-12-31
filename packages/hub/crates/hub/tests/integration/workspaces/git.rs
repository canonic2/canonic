//! Real CLI/manager Git creation, races, restart and borrowed checkout boundaries.

use super::*;

pub(super) fn git(root: &Path, args: &[&str]) -> String {
    git_using(Command::new("git"), root, args)
}

fn git_using(mut command: Command, root: &Path, args: &[&str]) -> String {
    let output = command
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
        .expect("fixture git");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("fixture git")
        .trim()
        .into()
}

/// Fixtures race Git's detached automatic maintenance, which holds
/// objects/maintenance.lock, unless the test configuration turns it off.
#[test]
fn test_git_runs_without_automatic_maintenance() {
    let hostile = TempDir::new().unwrap();
    fs::write(
        hostile.path().join(".gitconfig"),
        "[maintenance]\n auto = true\n[gc]\n auto = 1\n[user]\n name = Foreign\n email = foreign@example.com\n",
    )
    .unwrap();
    let unprotected = Command::new("git")
        .env("HOME", hostile.path())
        .env_remove("GIT_CONFIG_GLOBAL")
        .args(["config", "--get", "maintenance.auto"])
        .output()
        .unwrap();
    assert!(unprotected.status.success());
    assert_eq!(String::from_utf8_lossy(&unprotected.stdout).trim(), "true");
    for scrubbed in [false, true] {
        for (key, value) in [
            ("maintenance.auto", "false"),
            ("gc.auto", "0"),
            ("user.name", "Acme"),
            ("user.email", "acme@example.com"),
        ] {
            let mut git = if scrubbed {
                let mut git = Command::new(std::env::var_os("HUB_GIT").unwrap());
                git.env_remove("GIT_CONFIG_GLOBAL");
                git
            } else {
                Command::new("git")
            };
            let output = git
                .env("HOME", hostile.path())
                .args(["config", "--get", key])
                .output()
                .expect("run git config");
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                value,
                "{key} (scrubbed={scrubbed}): the test environment must override user Git configuration"
            );
        }
    }
}

fn initialize(manager: &Manager) {
    initialize_using(&manager.project, || Command::new("git"));
}

pub(super) fn initialize_using(project: &Path, command: impl Fn() -> Command) {
    git_using(command(), project, &["init", "-b", "main"]);
    fs::write(project.join("tracked"), "committed\n").expect("fixture initialize");
    git_using(command(), project, &["add", "."]);
    git_using(command(), project, &["commit", "-m", "fixture"]);
}

fn args(manager: &Manager, name: &str, request: &str) -> Vec<String> {
    vec![
        "--project".into(),
        manager.project.to_str().expect("fixture args").into(),
        "workspace".into(),
        "create".into(),
        name.into(),
        "--path".into(),
        manager
            .project
            .parent()
            .expect("fixture args")
            .join(name)
            .to_str()
            .expect("fixture args")
            .into(),
        "--branch".into(),
        name.into(),
        "--request-id".into(),
        request.into(),
        "--from".into(),
        "HEAD".into(),
    ]
}

fn invoke(manager: &Manager, args: &[String]) -> Value {
    settled(
        manager,
        call(
            &manager.root,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
        ),
    )
}

#[test]
fn workspace_reference_retry_preserves_accepted_selection_without_remote() {
    let manager = Manager::create(true);
    initialize(&manager);
    let commit = git(&manager.project, &["rev-parse", "HEAD"]);
    git(
        &manager.project,
        &["remote", "add", "origin", "https://github.com/acme/app.git"],
    );
    git(
        &manager.project,
        &["update-ref", "refs/remotes/origin/Fix_first", &commit],
    );
    let request = fresh_id();
    let arguments = [
        "workspace",
        "create",
        "origin/Fix_first",
        "--no-fetch",
        "--request-id",
        &request,
    ];
    let first = settled(&manager, call(&manager.root, &arguments));
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["data"]["workspace"]["name"], "Fix_first", "{first}");
    let checkout = first["data"]["workspace"]["checkout"]["path"]
        .as_str()
        .unwrap();
    assert_eq!(git(Path::new(checkout), &["rev-parse", "HEAD"]), commit);
    assert_eq!(
        git(
            Path::new(checkout),
            &["rev-parse", "--symbolic-full-name", "@{upstream}"]
        ),
        "refs/remotes/origin/Fix_first"
    );
    git(&manager.project, &["remote", "remove", "origin"]);
    let replay = settled(&manager, call(&manager.root, &arguments));
    assert_eq!(replay["ok"], true, "{replay}");
    assert_eq!(
        replay["data"]["workspace"]["id"], first["data"]["workspace"]["id"],
        "{replay}"
    );
    let changed = command(&manager.root)
        .args([
            "workspace",
            "create",
            "origin/Fix_first",
            "--no-fetch",
            "--request-id",
            &request,
            "--goal",
            "Different task",
        ])
        .output()
        .unwrap();
    assert!(!changed.status.success());
    let changed: Value = serde_json::from_slice(&changed.stdout).unwrap();
    assert_eq!(changed["error"]["code"], "request_conflict", "{changed}");
}

#[test]
fn workspace_reference_literal_retries_keep_explicit_option_conflicts() {
    let manager = Manager::create(true);
    initialize(&manager);
    let request = fresh_id();
    let first = settled(
        &manager,
        call(
            &manager.root,
            &[
                "workspace",
                "create",
                "literal",
                "--branch",
                "chosen",
                "--request-id",
                &request,
            ],
        ),
    );
    assert_eq!(first["ok"], true, "{first}");
    let changed = command(&manager.root)
        .args(["workspace", "create", "literal", "--request-id", &request])
        .output()
        .unwrap();
    assert!(!changed.status.success());
    let changed: Value = serde_json::from_slice(&changed.stdout).unwrap();
    assert_eq!(changed["error"]["code"], "request_conflict", "{changed}");
    let request = fresh_id();
    let arguments = ["workspace", "create", "plain", "--request-id", &request];
    let first = settled(&manager, call(&manager.root, &arguments));
    let again = settled(&manager, call(&manager.root, &arguments));
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(again["ok"], true, "{again}");
    assert_eq!(
        first["data"]["workspace"]["id"],
        again["data"]["workspace"]["id"]
    );
}

#[test]
fn managed_checkout_attestation_follows_verified_directory_lifecycle() {
    use std::os::unix::fs::MetadataExt;

    let mut manager = Manager::create(true);
    initialize(&manager);
    let path = endpoints(&manager.root).join("workspaces.json");
    let registry = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(registry()["workspaces"], json!([]));
    let created = invoke(&manager, &args(&manager, "alpha", &fresh_id()));
    assert_eq!(
        created["data"]["operation"]["phase"], "succeeded",
        "{created}"
    );
    let checkout = manager
        .project
        .with_file_name("alpha")
        .canonicalize()
        .unwrap();
    // A linked default source ancestor is irrelevant without a publication.
    std::os::unix::fs::symlink(&manager.project, checkout.join(".config")).unwrap();
    let shown = call(&manager.root, &["workspace", "show", "-w", "alpha"]);
    assert_eq!(shown["ok"], true, "{shown}");
    assert!(shown["data"].get("agent_setup").is_none(), "{shown}");
    let metadata = fs::metadata(&checkout).unwrap();
    let live = registry();
    let entry = &live["workspaces"][0];
    assert_eq!(entry["checkout"], json!(checkout));
    assert_eq!(entry["binding"]["inode"], metadata.ino());
    assert_eq!(entry["binding"]["gitfiles"], json!([".git"]));
    assert!(entry["binding"]["birth"].as_u64().is_some());

    manager.stop();
    let moved = checkout.with_file_name("moved-aside");
    fs::rename(&checkout, &moved).unwrap();
    manager.start();
    assert_eq!(registry()["workspaces"], json!([]));
    manager.stop();
    fs::create_dir(&checkout).unwrap();
    manager.start();
    assert_eq!(registry()["workspaces"], json!([]));
    assert_eq!(registry()["retained_bindings"][0], *entry);
    manager.stop();
    fs::remove_dir(&checkout).unwrap();
    fs::rename(&moved, &checkout).unwrap();
    manager.start();
    assert_eq!(registry()["workspaces"][0], *entry);

    let removed = settled(&manager, call(&manager.root, &keep_all("alpha")));
    assert_eq!(
        removed["data"]["operation"]["phase"], "succeeded",
        "{removed}"
    );
    assert_eq!(registry()["workspaces"], json!([]));
    assert!(checkout.is_dir(), "registration removal keeps the checkout");
    manager.stop();
}

/// The route Hub names when it refuses to create a checkout: a worktree the
/// user adds and attaches is a member of the project, as other folders aren't.
#[test]
fn an_attached_worktree_joins_the_workspace_record() {
    let mut manager = Manager::create(true);
    initialize(&manager);
    let project = manager.project.clone();
    let path = endpoints(&manager.root).join("workspaces.json");
    let record = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    let attach = |name: &str| {
        let folder = project.with_file_name(name).canonicalize().unwrap();
        let attached = settled(
            &manager,
            call(
                &manager.root,
                &["workspace", "attach", name, folder.to_str().unwrap()],
            ),
        );
        assert_eq!(
            attached["data"]["operation"]["phase"], "succeeded",
            "{attached}"
        );
        folder
    };

    git(&project, &["worktree", "add", "-b", "review", "../review"]);
    let review = attach("review");
    // A plain folder, and one holding a copy of the worktree's Git file.
    fs::create_dir(project.with_file_name("plain")).unwrap();
    attach("plain");
    fs::create_dir(project.with_file_name("copied")).unwrap();
    fs::copy(review.join(".git"), project.with_file_name("copied/.git")).unwrap();
    attach("copied");

    let listed = record();
    // Hub did not create it, so nothing vouches for its configuration.
    assert_eq!(listed["workspaces"], json!([]), "{listed}");
    let attached = listed["attached"].as_array().unwrap();
    assert_eq!(attached.len(), 1, "{listed}");
    assert_eq!(attached[0]["checkout"], json!(review));
    assert_eq!(attached[0]["binding"]["gitfiles"], json!([".git"]));

    manager.stop();
    git(&project, &["worktree", "remove", "--force", "../review"]);
    manager.start();
    assert!(record().get("attached").is_none(), "{}", record());
    manager.stop();
}

#[test]
fn checkout_hooks_sync_ignored_files_and_can_be_disabled_locally() {
    let manager = Manager::new();
    initialize(&manager);
    fs::write(
        manager.project.join(".gitignore"),
        ".env\n.env.local\nhub.local.yml\n.hub/\n",
    )
    .unwrap();
    fs::write(
        manager.project.join("hub.yml"),
        "version: 2\n\
         commands:\n  app: {command: [/bin/sh, -c, 'touch started']}\n\
         secrets:\n  app:\n    files:\n      APP_ENV: {path: .env.local, dotenv: {TOKEN: dotenv}}\n\
         hooks:\n  after_checkout:\n    - {id: app-env, action: secrets_sync, target: app, file: APP_ENV}\n",
    )
    .unwrap();
    git(&manager.project, &["add", ".gitignore", "hub.yml"]);
    git(
        &manager.project,
        &["commit", "-m", "configure checkout hook"],
    );
    fs::write(manager.project.join(".env"), "TOKEN=fixture-first\n").unwrap();

    let arguments = args(&manager, "with-hook", &fresh_id());
    let created = invoke(&manager, &arguments);
    assert_eq!(
        created["data"]["preparation"]["outcome"], "ready",
        "{created}"
    );
    assert_eq!(
        created["data"]["workspace"]["hooks"]["after_checkout"],
        json!([{"id":"app-env","action":"secrets_sync","target":"app","file":"APP_ENV","status":"completed"}])
    );
    assert!(!created.to_string().contains("fixture-first"));
    let checkout = manager.project.with_file_name("with-hook");
    let file = checkout.join(".env.local");
    assert!(fs::read_to_string(&file).unwrap().contains("fixture-first"));
    assert!(!checkout.join("started").exists());
    assert!(!manager.project.join(".env.local").exists());

    // Replaying create returns the recorded operation and does not refresh files.
    fs::write(manager.project.join(".env"), "TOKEN=fixture-second\n").unwrap();
    let replay = invoke(&manager, &arguments);
    assert_eq!(
        replay["data"]["operation"]["id"],
        created["data"]["operation"]["id"]
    );
    assert!(fs::read_to_string(file).unwrap().contains("fixture-first"));

    fs::write(
        manager.project.join("hub.local.yml"),
        "version: 2\nhooks:\n  after_checkout: []\n",
    )
    .unwrap();
    let disabled = invoke(&manager, &args(&manager, "without-hook", &fresh_id()));
    assert_eq!(
        disabled["data"]["preparation"]["outcome"], "ready",
        "{disabled}"
    );
    assert!(disabled["data"]["workspace"].get("hooks").is_none());
    assert!(
        !manager
            .project
            .with_file_name("without-hook")
            .join(".env.local")
            .exists()
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "A single checkout and operation prove that resuming runs only the blocked step"
)]
fn checkout_hooks_resume_at_the_blocked_step_in_the_same_checkout() {
    let mut manager = Manager::new();
    initialize(&manager);
    fs::write(
        manager.project.join(".gitignore"),
        ".env\n.env.local\n.env.other\nhub.local.yml\n.hub/\n",
    )
    .unwrap();
    fs::write(
        manager.project.join("hub.yml"),
        "version: 2\n\
         commands:\n  app: {command: [/bin/true]}\n\
         secrets:\n  app:\n    files:\n      APP_ENV: {path: .env.local, dotenv: {TOKEN: dotenv}}\n      OTHER_ENV: {path: .env.other, dotenv: {SECOND: dotenv}}\n\
         hooks:\n  after_checkout:\n    - {id: app-env, action: secrets_sync, target: app, file: APP_ENV}\n    - {id: other-env, action: secrets_sync, target: app, file: OTHER_ENV}\n",
    )
    .unwrap();
    git(&manager.project, &["add", ".gitignore", "hub.yml"]);
    git(
        &manager.project,
        &["commit", "-m", "configure two checkout hooks"],
    );
    fs::write(manager.project.join(".env"), "TOKEN=fixture-first\n").unwrap();

    let original = fresh_id();
    let create = invoke(&manager, &args(&manager, "blocked-hook", &original));
    assert_eq!(
        create["data"]["preparation"]["outcome"], "blocked",
        "{create}"
    );
    let blocked = call(&manager.root, &["operation", "show", &original]);
    assert_eq!(
        blocked["data"]["preparation"]["outcome"], "blocked",
        "{blocked}"
    );
    assert_eq!(
        blocked["data"]["preparation"]["blocker"]["context"]["hook"],
        "other-env"
    );
    let hooks = &blocked["data"]["workspace"]["hooks"]["after_checkout"];
    assert_eq!(hooks[0]["status"], "completed", "{blocked}");
    assert_eq!(hooks[1]["status"], "blocked", "{blocked}");
    let generation = blocked["data"]["operation"]["generation_id"]
        .as_str()
        .unwrap();
    let workspace = blocked["data"]["workspace"]["id"].as_str().unwrap();
    let retry_command = blocked["data"]["workspace"]["retry_command"]
        .as_str()
        .unwrap();
    assert!(
        retry_command.ends_with(&format!("workspace prepare -w {workspace}")),
        "{retry_command}"
    );
    let retry = blocked["data"]["preparation"]["next_actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|action| action["tool"] == "workspace_prepare")
        .unwrap();
    assert_eq!(retry["arguments"]["operation"], original);
    assert_eq!(retry["arguments"]["generation"], generation);
    let failure = command(&manager.root)
        .args(["workspace", "prepare", "-w", workspace])
        .output()
        .unwrap();
    assert!(!failure.status.success(), "{failure:?}");
    let failure: Value = serde_json::from_slice(&failure.stdout).unwrap();
    assert_eq!(failure["error"]["code"], "workspace_hook", "{failure}");

    manager.stop();
    let saved = call(&manager.root, &["operation", "show", &original]);
    assert_eq!(
        saved["data"]["workspace"]["hooks"]["after_checkout"],
        *hooks
    );
    let checkout = manager.project.with_file_name("blocked-hook");
    fs::write(checkout.join(".env.local"), "user edit").unwrap();
    assert!(!checkout.join(".env.other").exists());
    fs::write(
        manager.project.join(".env"),
        "TOKEN=fixture-first\nSECOND=fixture-second\n",
    )
    .unwrap();
    // The pending action was frozen even though future workspaces opt out.
    fs::write(
        manager.project.join("hub.local.yml"),
        "version: 2\nhooks:\n  after_checkout: []\n",
    )
    .unwrap();
    manager.start();
    let shown = call(&manager.root, &["workspace", "show", "-w", workspace]);
    let next = shown["data"]["preparation"]["next_actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|action| action["tool"] == "workspace_prepare")
        .unwrap();
    let mut client =
        crate::workspaces::mcp::Client::start(&manager.root, &manager.project, json!({}));
    let call_id = client.request("workspace_prepare", next["arguments"].clone());
    let prepared = settled(&manager, client.result(call_id));
    assert_eq!(
        prepared["data"]["preparation"]["outcome"], "ready",
        "{prepared}"
    );
    assert_eq!(prepared["data"]["operation"]["id"], original);
    assert_eq!(prepared["data"]["operation"]["generation_id"], generation);
    assert!(client.close().success());
    assert_eq!(
        fs::read_to_string(checkout.join(".env.local")).unwrap(),
        "user edit"
    );
    assert!(
        fs::read_to_string(checkout.join(".env.other"))
            .unwrap()
            .contains("fixture-second")
    );
}

#[test]
fn local_approval_covers_checkout_and_removal_commands_with_exact_confirmation() {
    let manager = Manager::new();
    initialize(&manager);
    fs::create_dir(manager.project.join("scripts")).unwrap();
    fs::write(manager.project.join("scripts/marker"), "fixture").unwrap();
    fs::write(
        manager.project.join(".gitignore"),
        "hub.local.yml\n.hook-marker\n.hub/\n",
    )
    .unwrap();
    fs::write(
        manager.project.join("hub.yml"),
        "version: 2
commands:
  create-marker:
    cwd: scripts
    command: [/usr/bin/touch, ../.hook-marker]
hooks:
  after_checkout:
    - id: create-marker
      action: command
      command: create-marker
  before_remove:
    - id: export-marker
      action: command
      command: [/bin/cp, .hook-marker, ../hook-export]
",
    )
    .unwrap();
    git(
        &manager.project,
        &["add", ".gitignore", "hub.yml", "scripts"],
    );
    git(
        &manager.project,
        &["commit", "-m", "configure command hooks"],
    );

    let approval = manager.project.with_file_name("approval.yml");
    fs::write(&approval, "version: 2\nhooks: {allow_commands: true}\n").unwrap();
    let local = manager.project.join("hub.local.yml");
    std::os::unix::fs::symlink(approval, &local).unwrap();
    let refused = command(&manager.root)
        .args([
            "--project",
            manager.project.to_str().unwrap(),
            "config",
            "check",
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stdout).contains("not a symlink"),
        "{}",
        String::from_utf8_lossy(&refused.stdout)
    );
    fs::remove_file(local).unwrap();
    fs::write(
        manager.project.join("hub.local.yml"),
        "version: 2\nhooks: {allow_commands: true}\n",
    )
    .unwrap();
    let mut create = args(&manager, "with-approval", &fresh_id());
    create.truncate(create.len() - 2);
    let created = invoke(&manager, &create);
    assert_eq!(
        created["data"]["preparation"]["outcome"], "ready",
        "{created}"
    );
    let base = &created["data"]["workspace"]["base_selection"]["git"];
    assert_eq!(base["reason"], "local_head", "{created}");
    assert_eq!(
        base["commit"],
        git(&manager.project, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        created["data"]["workspace"]["hooks"]["after_checkout"][0]["status"], "completed",
        "{created}"
    );
    let checkout = manager.project.with_file_name("with-approval");
    assert!(checkout.join(".hook-marker").exists());
    assert_removal_requires_current_hook_preview(&manager, &checkout);

    git(&manager.project, &["add", "-f", "hub.local.yml"]);
    let applied = command(&manager.root)
        .args(args(&manager, "tracked-approval", &fresh_id()))
        .output()
        .unwrap();
    let reply: Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(reply["error"]["code"], "runtime_configuration", "{reply}");
    assert!(
        reply["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("ignored, untracked")
    );
    assert!(!manager.project.with_file_name("tracked-approval").exists());
}

fn assert_removal_requires_current_hook_preview(manager: &Manager, checkout: &Path) {
    let preview = call(
        &manager.root,
        &[
            "workspace",
            "remove",
            "-w",
            "with-approval",
            "--keep",
            "branches",
            "--keep",
            "data",
        ],
    );
    assert_eq!(
        preview["data"]["hooks"]["before_remove"][0]["command"],
        json!(["/bin/cp", ".hook-marker", "../hook-export"]),
        "{preview}"
    );
    let exported = manager.project.with_file_name("hook-export");
    assert!(!exported.exists());
    let digest = preview["data"]["digest"].as_str().unwrap();
    let local = manager.project.join("hub.local.yml");
    fs::write(
        &local,
        "version: 2\nhooks: {allow_commands: true, before_remove: []}\n",
    )
    .unwrap();
    let stale = command(&manager.root)
        .args([
            "workspace",
            "remove",
            "-w",
            "with-approval",
            "--keep",
            "branches",
            "--keep",
            "data",
            "--confirm",
            digest,
        ])
        .output()
        .unwrap();
    let reply: Value = serde_json::from_slice(&stale.stdout).unwrap();
    assert_eq!(reply["error"]["code"], "inventory_changed", "{reply}");
    assert!(checkout.is_dir());
    assert!(!exported.exists());
    fs::write(local, "version: 2\nhooks: {allow_commands: true}\n").unwrap();
    let removed = settled(
        manager,
        call(
            &manager.root,
            &[
                "workspace",
                "remove",
                "-w",
                "with-approval",
                "--keep",
                "branches",
                "--keep",
                "data",
                "--confirm",
                digest,
            ],
        ),
    );
    assert_eq!(
        removed["data"]["operation"]["phase"], "succeeded",
        "{removed}"
    );
    assert!(exported.exists());
    assert!(!checkout.exists());
}

fn approved_checkout_command(manager: &Manager, script: &str) {
    initialize(manager);
    fs::write(manager.project.join(".gitignore"), "hub.local.yml\n.hub/\n").unwrap();
    let recipe = json!({"version":2,"hooks":{"after_checkout":[{
        "id":"setup","action":"command","command":["/bin/sh","-c",script],"timeout_ms":600_000
    }]}});
    fs::write(manager.project.join("hub.yml"), recipe.to_string()).unwrap();
    git(&manager.project, &["add", ".gitignore", "hub.yml"]);
    git(
        &manager.project,
        &["commit", "-m", "Configure checkout command"],
    );
    fs::write(
        manager.project.join("hub.local.yml"),
        "version: 2\nhooks: {allow_commands: true}\n",
    )
    .unwrap();
}

fn wait_for_checkout_command(manager: &Manager, name: &str, request: &str) -> std::process::Child {
    let child = command(&manager.root)
        .args(args(manager, name, request))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let marker = manager.project.with_file_name(name).join("hook-started");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !marker.is_file() {
        assert!(Instant::now() < deadline, "checkout hook did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    child
}

#[test]
fn interrupted_checkout_command_has_no_retry_and_prepare_explains_why() {
    let mut manager = Manager::new();
    approved_checkout_command(&manager, "echo first >> hook-started; exec /bin/sleep 60");
    let request = fresh_id();
    let mut client = wait_for_checkout_command(&manager, "interrupted-hook", &request);
    manager.kill();
    client.wait().unwrap();
    manager.start();
    let view = settled(
        &manager,
        call(&manager.root, &["operation", "show", &request]),
    );
    let operation = &view["data"]["operation"];
    let generation = operation["generation_id"].as_str().unwrap();
    assert_eq!(operation["detail"], "workspace_hook_interrupted", "{view}");
    assert!(
        view["data"]["workspace"]["retry_command"].is_null(),
        "{view}"
    );
    assert!(
        view["data"]["preparation"]["next_actions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|action| action["tool"] != "workspace_prepare"),
        "{view}"
    );
    let retry = command(&manager.root)
        .args([
            "workspace",
            "prepare",
            "-w",
            "interrupted-hook",
            "--operation",
            &request,
            "--generation",
            generation,
            "--request-id",
            &fresh_id(),
        ])
        .output()
        .unwrap();
    let retry: Value = serde_json::from_slice(&retry.stdout).unwrap();
    assert_eq!(
        retry["error"]["code"], "workspace_hook_interrupted",
        "{retry}"
    );
    assert_eq!(
        fs::read_to_string(
            manager
                .project
                .with_file_name("interrupted-hook")
                .join("hook-started")
        )
        .unwrap(),
        "first\n"
    );
}

#[test]
fn checkout_command_retry_rechecks_local_approval() {
    let manager = Manager::new();
    approved_checkout_command(&manager, "echo attempt >> hook-started; exit 7");
    let request = fresh_id();
    let view = invoke(&manager, &args(&manager, "revoked-hook", &request));
    let generation = view["data"]["operation"]["generation_id"].as_str().unwrap();
    fs::remove_file(manager.project.join("hub.local.yml")).unwrap();
    let retry = command(&manager.root)
        .args([
            "workspace",
            "prepare",
            "-w",
            "revoked-hook",
            "--operation",
            &request,
            "--generation",
            generation,
            "--request-id",
            &fresh_id(),
        ])
        .output()
        .unwrap();
    assert!(!retry.status.success());
    let retry: Value = serde_json::from_slice(&retry.stdout).unwrap();
    assert_eq!(retry["error"]["code"], "hook_approval_required", "{retry}");
    // The manager checks again, whatever its caller settled first. Its reply
    // may already carry the outcome.
    let accepted = raw(
        &manager.root,
        &json!({"command":"prepare","workspace":view["data"]["workspace"]["id"],"selection":{
            "operation":request,"generation":generation,"from":null,"repo_from":[]
        },"request_id":fresh_id()}),
    );
    assert!(
        matches!(error_code(&accepted), "" | "workspace_hook"),
        "{accepted}"
    );
    let blocked = settled(
        &manager,
        call(&manager.root, &["operation", "show", &request]),
    );
    let preparation = &blocked["data"]["preparation"];
    let context = &preparation["blocker"]["context"];
    assert_eq!(context["cause"], "hook_approval_required", "{blocked}");
    assert_eq!(context["hook"], "setup", "{blocked}");
    let retry = preparation["next_actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|action| action["tool"] == "workspace_prepare")
        .unwrap();
    assert_eq!(retry["actor"], "user", "{blocked}");
    assert_eq!(
        fs::read_to_string(
            manager
                .project
                .with_file_name("revoked-hook")
                .join("hook-started")
        )
        .unwrap(),
        "attempt\n"
    );
}

#[test]
fn a_copied_dependency_folder_says_when_the_checkouts_lockfile_differs() {
    let manager = Manager::new();
    let project = &manager.project;
    fs::write(project.join(".gitignore"), "node_modules/\n.env\n.hub/\n").unwrap();
    fs::write(
        project.join("hub.yml"),
        "version: 2\ncheckout:\n  copy: {node_modules: true, .env: true}\n",
    )
    .unwrap();
    fs::write(project.join("yarn.lock"), "one\n").unwrap();
    initialize(&manager);
    fs::write(project.join("yarn.lock"), "two\n").unwrap();
    git(project, &["commit", "-am", "Update dependencies"]);
    fs::create_dir(project.join("node_modules")).unwrap();
    fs::write(project.join("node_modules/lib"), "dependency").unwrap();
    fs::write(project.join(".env"), "TOKEN=fixture\n").unwrap();
    let messages = |name: &str, from: &str| {
        let created = invoke(
            &manager,
            &["workspace", "create", name, "--from", from].map(String::from),
        );
        let copies = created["data"]["workspace"]["copies"].as_array().unwrap();
        assert_eq!(copies[0]["path"], ".env", "{created}");
        assert_eq!(copies[1]["path"], "node_modules", "{created}");
        [copies[0]["message"].clone(), copies[1]["message"].clone()]
    };
    assert_eq!(messages("current", "HEAD"), [Value::Null, Value::Null]);
    let [environment, dependencies] = messages("earlier", "HEAD^");
    assert_eq!(
        dependencies,
        "install needed: yarn.lock differs from the copy source"
    );
    assert!(
        environment.as_str().unwrap().starts_with("may be stale: "),
        "{environment}"
    );
    let shown = call(&manager.root, &["workspace", "show", "-w", "earlier"]);
    assert_eq!(shown["data"]["copies"][1]["message"], dependencies);
}

#[test]
fn copied_secret_file_is_preserved_and_sync_can_resume_at_a_vacant_destination() {
    let manager = Manager::new();
    initialize(&manager);
    fs::write(
        manager.project.join(".gitignore"),
        ".env\n.env.local\n.hub/\n",
    )
    .unwrap();
    let config = json!({"version":2,"checkout":{"copy":{".env.local":true}},
        "commands":{"app":{"command":["/usr/bin/true"]}},
        "secrets":{"app":{"files":{"APP_ENV":{"path":".env.local","dotenv":{"TOKEN":"dotenv"}}}}},
        "hooks":{"after_checkout":[{"id":"env","action":"secrets_sync","target":"app","file":"APP_ENV"}]}});
    fs::write(manager.project.join("hub.yml"), config.to_string()).unwrap();
    git(&manager.project, &["add", ".gitignore", "hub.yml"]);
    git(
        &manager.project,
        &["commit", "-m", "Configure copy and secret sync"],
    );
    fs::write(manager.project.join(".env.local"), "copied-value").unwrap();
    fs::write(manager.project.join(".env"), "TOKEN=fixture\n").unwrap();
    let request = fresh_id();
    let view = invoke(&manager, &args(&manager, "copied-secret", &request));
    assert_eq!(
        view["data"]["preparation"]["blocker"]["context"]["cause"], "secret_file_conflict",
        "{view}"
    );
    let checkout = manager.project.with_file_name("copied-secret");
    let output = checkout.join(".env.local");
    fs::rename(&output, checkout.join("preserved")).unwrap();
    let generation = view["data"]["operation"]["generation_id"].as_str().unwrap();
    let result = settled(
        &manager,
        call(
            &manager.root,
            &[
                "workspace",
                "prepare",
                "-w",
                "copied-secret",
                "--operation",
                &request,
                "--generation",
                generation,
                "--request-id",
                &fresh_id(),
            ],
        ),
    );
    assert_eq!(
        result["data"]["preparation"]["outcome"], "ready",
        "{result}"
    );
    assert_eq!(fs::read_to_string(output).unwrap(), "TOKEN='fixture'\n");
    assert_eq!(
        fs::read_to_string(checkout.join("preserved")).unwrap(),
        "copied-value"
    );
}

#[test]
fn cancelling_a_running_checkout_hook_leaves_the_checkout_unpublished() {
    let manager = Manager::new();
    approved_checkout_command(&manager, "touch hook-started; exec /bin/sleep 60");
    let request = fresh_id();
    let mut client = wait_for_checkout_command(&manager, "cancelled-hook", &request);
    let view = call(&manager.root, &["operation", "show", &request]);
    let generation = view["data"]["operation"]["generation_id"].as_str().unwrap();
    call(
        &manager.root,
        &["operation", "cancel", &request, "--generation", generation],
    );
    client.wait().unwrap();
    let view = settled(
        &manager,
        call(&manager.root, &["operation", "show", &request]),
    );
    assert_eq!(view["data"]["operation"]["phase"], "cancelled", "{view}");
    assert_eq!(
        view["data"]["workspace"]["hooks"]["after_checkout"][0]["status"], "cancelled",
        "{view}"
    );
    assert!(
        view["data"]["workspace"]["data_receipt"].is_null(),
        "{view}"
    );
}

#[test]
fn workspace_base_cli_mcp_and_direct_creation_share_remote_and_copy_defaults() {
    let mut manager = Manager::new();
    initialize(&manager);
    fs::write(manager.project.join(".gitignore"), ".env\n.hub/\n").unwrap();
    fs::write(
        manager.project.join("hub.yml"),
        "version: 2\ncheckout:\n  base: {branch: main}\n  copy_source: main\n  copy: {.env: true}\n",
    )
    .unwrap();
    git(&manager.project, &["add", ".gitignore", "hub.yml"]);
    git(&manager.project, &["commit", "-m", "project configuration"]);
    let base = git(&manager.project, &["rev-parse", "HEAD"]);
    let remote = manager.project.parent().unwrap().join("remote.git");
    git(
        &manager.project,
        &["clone", "--bare", ".", remote.to_str().unwrap()],
    );
    git(
        &manager.project,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    fs::write(manager.project.join("tracked"), "unpublished source work").unwrap();
    git(&manager.project, &["commit", "-am", "local only"]);
    let local = git(&manager.project, &["rev-parse", "HEAD"]);
    fs::write(manager.project.join(".env"), "MAIN=fixture").unwrap();
    let mut arguments = args(&manager, "optimization", "000000000000000000000000000000a1");
    arguments.truncate(arguments.len() - 2);
    let created = invoke(&manager, &arguments);
    assert_eq!(
        created["data"]["operation"]["phase"], "succeeded",
        "{created}"
    );
    assert_eq!(
        created["data"]["workspace"]["base_selection"]["git"]["commit"],
        base
    );
    let checkout = manager.project.parent().unwrap().join("optimization");
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), base);
    assert_eq!(
        fs::read_to_string(checkout.join(".env")).unwrap(),
        "MAIN=fixture"
    );
    assert_eq!(git(&manager.project, &["rev-parse", "HEAD"]), local);
    assert_eq!(
        git(
            &checkout,
            &[
                "for-each-ref",
                "--format=%(upstream)",
                "refs/heads/optimization"
            ]
        ),
        ""
    );
    fs::write(checkout.join("tracked"), "feature follow-up").unwrap();
    git(&checkout, &["commit", "-am", "feature work"]);
    let feature = git(&checkout, &["rev-parse", "HEAD"]);
    fs::write(checkout.join(".env"), "FEATURE=fixture").unwrap();
    let mut client = super::mcp::Client::start(&manager.root, &manager.project, json!({}));
    let continued = client.call("workspace_create", json!({"name":"continued","from":"HEAD","source":"optimization","copy_source":"optimization","no_fetch":true}));
    assert_eq!(
        continued["data"]["preparation"]["outcome"], "ready",
        "{continued}"
    );
    let continued_path = PathBuf::from(
        continued["data"]["workspace"]["checkout"]["path"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(git(&continued_path, &["rev-parse", "HEAD"]), feature);
    assert_eq!(
        fs::read_to_string(continued_path.join(".env")).unwrap(),
        "FEATURE=fixture"
    );
    drop(client);
    manager.stop();
    direct_creation_observes_base(&mut manager, &base);
}

#[test]
fn sha256_repositories_create_show_and_remove_managed_checkouts() {
    let mut manager = Manager::new();
    git(
        &manager.project,
        &["init", "-b", "main", "--object-format=sha256"],
    );
    fs::write(manager.project.join("tracked"), "committed\n").unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let published = git(&manager.project, &["rev-parse", "HEAD"]);
    assert_eq!(published.len(), 64);
    let remote = manager.project.parent().unwrap().join("remote.git");
    let remote = remote.to_str().unwrap();
    git(&manager.project, &["clone", "--bare", ".", remote]);
    git(&manager.project, &["remote", "add", "origin", remote]);
    git(
        &manager.project,
        &["commit", "--allow-empty", "-m", "local only"],
    );
    let local = git(&manager.project, &["rev-parse", "HEAD"]);

    let from_local = args(&manager, "from-local", &fresh_id());
    let mut from_remote = args(&manager, "from-remote", &fresh_id());
    from_remote.truncate(from_remote.len() - 2);
    for (name, arguments, commit, freshness) in [
        ("from-local", from_local, local, "local"),
        ("from-remote", from_remote, published, "fetched"),
    ] {
        let created = invoke(&manager, &arguments);
        assert_eq!(
            created["data"]["operation"]["phase"], "succeeded",
            "{created}"
        );
        // The next manager reads the full commit back from saved state.
        manager.stop();
        manager.start();
        let shown = call(&manager.root, &["workspace", "show", "-w", name]);
        let base = &shown["data"]["base_selection"]["git"];
        assert_eq!(base["commit"], commit, "{shown}");
        assert_eq!(base["freshness"], freshness, "{shown}");
        let checkout = manager.project.with_file_name(name);
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), commit);

        let plan = call(&manager.root, &["workspace", "remove", "-w", name]);
        let digest = plan["data"]["digest"].as_str().unwrap();
        let removed = settled(
            &manager,
            call(
                &manager.root,
                &["workspace", "remove", "-w", name, "--confirm", digest],
            ),
        );
        assert_eq!(
            removed["data"]["operation"]["phase"], "succeeded",
            "{removed}"
        );
        assert!(!checkout.exists());
        assert_eq!(git(&manager.project, &["branch", "--list", name]), "");
    }
}

#[test]
fn terminal_creations_prepare_side_by_side_from_an_absent_manager() {
    let mut manager = Manager::new();
    // Each hook finishes only once the other's has started, so creations that
    // took turns would fail when the script stops waiting.
    let script = "touch \"../started-$(basename \"$PWD\")\"; \
        for _ in $(seq 200); do \
        [ -e ../started-first ] && [ -e ../started-second ] && exit 0; \
        sleep 0.1; done; exit 1";
    approved_checkout_command(&manager, script);
    manager.stop();
    let parent = manager.project.parent().unwrap();
    let clients = ["first", "second"].map(|name| {
        scoped(&manager.root, &["workspace", "create", name, "--path"])
            .arg(parent.join(name))
            .args(["--from", "HEAD"])
            .current_dir(&manager.project)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    });
    // Collect both outcomes before asserting: when one hook gives up, the
    // other creation's output and record show where that creation stood.
    let outputs = clients.map(|client| client.wait_with_output().unwrap());
    let views = ["first", "second"].map(|name| {
        command(&manager.root)
            .args(["workspace", "show", "-w", name])
            .output()
            .unwrap()
    });
    let report = || {
        use std::fmt::Write as _;
        let mut report = String::new();
        for (name, (output, view)) in ["first", "second"].iter().zip(outputs.iter().zip(&views)) {
            let _ = write!(
                report,
                "--- {name}: {}\n{}{}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&view.stdout)
            );
        }
        report
    };
    for (output, view) in outputs.iter().zip(&views) {
        assert!(output.status.success(), "{}", report());
        let view: Value = serde_json::from_slice(&view.stdout).unwrap_or_default();
        assert_eq!(
            view["data"]["hooks"]["after_checkout"][0]["status"],
            "completed",
            "{}",
            report()
        );
    }
}

fn direct_creation_observes_base(manager: &mut Manager, base: &str) {
    let trace_path = manager
        .project
        .parent()
        .expect("fixture direct creation observes base")
        .join("base-trace.jsonl");
    let output = scoped(&manager.root, &["workspace", "create", "direct-base"])
        .env("HUB_TRACE", &trace_path)
        .current_dir(&manager.project)
        .output()
        .expect("fixture direct creation observes base");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let direct = manager
        .project
        .parent()
        .expect("fixture direct creation observes base")
        .join("project-direct-base");
    assert_eq!(git(&direct, &["rev-parse", "HEAD"]), base);
    assert_eq!(
        fs::read_to_string(direct.join(".env")).expect("fixture direct creation observes base"),
        "MAIN=fixture"
    );
    // The next creation starts its own traced manager.
    manager.stop();
    let local_trace = manager
        .project
        .parent()
        .expect("fixture direct creation observes base")
        .join("local-trace.jsonl");
    let local_output = scoped(
        &manager.root,
        &["workspace", "create", "local-baseline", "--from", "HEAD"],
    )
    .env("HUB_TRACE", &local_trace)
    .current_dir(&manager.project)
    .output()
    .expect("fixture direct creation observes base");
    assert!(
        local_output.status.success(),
        "{}",
        String::from_utf8_lossy(&local_output.stderr)
    );
    manager.stop();
    // The manager a creation starts prepares the checkout and appends its own
    // report to the same file when it exits.
    let report = |path: &Path, command: &Value| -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let found = fs::read_to_string(path)
                .expect("fixture direct creation observes base")
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find(|value| value["command"] == *command);
            if let Some(found) = found {
                return found;
            }
            assert!(Instant::now() < deadline, "no {command} trace report");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let creation = json!(["workspace", "create"]);
    let serving = json!(["manager", "start"]);
    let remote_us = report(&trace_path, &creation)["us"].clone();
    let local_us = report(&local_trace, &creation)["us"].clone();
    let remote_report = report(&trace_path, &serving);
    let local_report = report(&local_trace, &serving);
    let calls = |report: &Value, name: &str| -> u64 {
        report["phases"]
            .as_array()
            .expect("fixture direct creation observes base")
            .iter()
            .filter(|row| {
                row["phase"]
                    .as_str()
                    .expect("fixture direct creation observes base")
                    .rsplit(" > ")
                    .next()
                    == Some(name)
            })
            .map(|row| {
                row["calls"]
                    .as_u64()
                    .expect("fixture direct creation observes base")
            })
            .sum()
    };
    assert_eq!(calls(&remote_report, "create.base.fetch"), 1);
    assert_eq!(calls(&local_report, "create.base.fetch"), 0);
    assert_eq!(calls(&remote_report, "create.base.resolve"), 1);
    eprintln!(
        "workspace base fresh-process fixture (warm host cache, local bare remote): fetched {} us / {} Git calls; local {} us / {} Git calls",
        remote_us,
        calls(&remote_report, "spawn git"),
        local_us,
        calls(&local_report, "spawn git")
    );
}

pub(super) fn settled(manager: &Manager, mut value: Value) -> Value {
    // Create may return a durable pending handle after its documented five-second
    // CLI wait. The native fixture's final success assertion applies to completion.
    let deadline = Instant::now() + Duration::from_secs(30);
    while matches!(
        value["data"]["operation"]["phase"].as_str(),
        Some("accepted" | "effect_pending")
    ) {
        assert!(Instant::now() < deadline, "create did not settle: {value}");
        std::thread::sleep(Duration::from_millis(20));
        value = call(
            &manager.root,
            &[
                "operation",
                "show",
                value["data"]["operation"]["id"]
                    .as_str()
                    .expect("fixture settled"),
            ],
        );
    }
    value
}

/// Runs `script` in a direct exec of `workspace`, which keeps no manager running.
/// `process exec` needs the native process runtime.
#[cfg(target_os = "macos")]
fn inside(manager: &Manager, workspace: &str, script: &str) -> std::process::Output {
    scoped(
        &manager.root,
        &[
            "process",
            "exec",
            "--workspace",
            workspace,
            "--",
            "/bin/sh",
            "-c",
            script,
        ],
    )
    .stdin(Stdio::null())
    .output()
    .expect("fixture inside")
}

#[cfg(unix)]
#[test]
fn a_created_checkout_starts_with_the_projects_private_agent_configuration() {
    use std::os::unix::fs::PermissionsExt;
    let manager = Manager::new();
    let project = &manager.project;
    fs::create_dir_all(project.join(".hub")).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(project.join(".hub/.gitignore"), "/local/\n").unwrap();
    initialize(&manager);
    fs::create_dir_all(project.join(".hub/local/mcp")).unwrap();
    fs::write(
        project.join(".hub/local/mcp/acme.yml"),
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n",
    )
    .unwrap();
    fs::write(project.join(".hub/local/config.yml"), "schema_version: 1\n").unwrap();
    for (path, mode) in [
        (".hub/local", 0o700),
        (".hub/local/mcp", 0o700),
        (".hub/local/mcp/acme.yml", 0o600),
        (".hub/local/config.yml", 0o600),
    ] {
        fs::set_permissions(project.join(path), fs::Permissions::from_mode(mode)).unwrap();
    }

    let created = invoke(
        &manager,
        &args(&manager, "alpha", "00000000000000000000000000000081"),
    );
    assert_eq!(
        created["data"]["operation"]["phase"], "succeeded",
        "{created}"
    );
    let checkout = project.parent().unwrap().join("alpha");
    for copied in [".hub/local/config.yml", ".hub/local/mcp/acme.yml"] {
        assert_eq!(
            fs::read(checkout.join(copied)).unwrap(),
            fs::read(project.join(copied)).unwrap(),
            "{copied}"
        );
        let mode = fs::metadata(checkout.join(copied))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{copied}");
    }
    // Publication state stays with the project; the checkout takes its choice
    // on first sync.
    assert!(!checkout.join(".hub/local/agent-config").exists());
}

/// Asserts a created workspace's agent setup status and the recorded reason.
fn assert_withheld(created: &Value, status: &str, kind: &str) {
    let setup = &created["data"]["workspace"]["agent_setup"];
    assert_eq!(setup["status"], status, "{created}");
    assert_eq!(setup["reason"]["kind"], kind, "{created}");
}

fn assert_invalid_agent_source(
    created: &Value,
    preview: &Value,
    scope: &str,
    root: &Path,
    path: Option<&str>,
) {
    assert_eq!(
        preview["error"]["code"], "configuration_invalid",
        "{preview}"
    );
    assert_withheld(created, "configuration_invalid", "invalid_source");
    let setup = &created["data"]["workspace"]["agent_setup"];
    assert_eq!(setup["reason"]["scope"], scope);
    assert_eq!(setup["reason"]["code"], preview["error"]["code"]);
    assert_eq!(
        setup["reason"]["message"],
        preview["error"]["context"]["message"]
    );
    assert_eq!(setup["reason"]["path"].as_str(), path);
    let action = &setup["next_action"];
    assert_eq!(action["kind"], "fix_source");
    assert_eq!(action["project"], json!(root));
    assert_eq!(action["path"].as_str(), path);
    assert_eq!(action["then"]["tool"], "setup");
    assert_eq!(action["then"]["arguments"]["project"], json!(root));
    if scope == "project" {
        assert_eq!(action["checkout_setup"]["tool"], "setup");
        assert_eq!(
            action["checkout_setup"]["arguments"]["project"],
            created["data"]["workspace"]["checkout"]["path"]
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one approved project covers both source scopes, redaction and repair"
)]
fn managed_checkout_reports_invalid_agent_sources() {
    let manager = Manager::create(true);
    let project = &manager.project;
    let home = manager.home.as_ref().unwrap();
    let hub = || isolated_command(env!("CARGO_BIN_EXE_hub"), home, "/usr/bin:/bin".as_ref());
    fs::create_dir_all(project.join(".hub/mcp")).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(project.join(".hub/.gitignore"), "/local/\n").unwrap();
    fs::write(project.join("hub.yml"), "version: 2\n").unwrap();
    let server = ".hub/mcp/acme.yml";
    let valid = "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\n";
    fs::write(project.join(server), valid).unwrap();
    initialize(&manager);
    let setup = |cwd: &Path| {
        let applied = hub()
            .current_dir(cwd)
            .envs(scope_env(&manager.root))
            .args(["setup", "--agent", "codex", "--yes", "--json"])
            .output()
            .unwrap();
        assert!(applied.status.success(), "{applied:?}");
    };
    setup(project);
    assert!(project.join(".codex/config.toml").is_file());

    let mut client = super::mcp::Client::start_command(&manager.root, project, hub());
    let create = |client: &mut super::mcp::Client, name: &str| {
        let checkout = project.with_file_name(name);
        let result = client.call(
            "workspace_create",
            json!({"name":name,"path":checkout,"from":"HEAD","no_fetch":true}),
        );
        assert_eq!(result["ok"], true, "{result}");
        let created = settled(&manager, result);
        assert_eq!(
            created["data"]["preparation"]["outcome"], "ready",
            "{created}"
        );
        assert!(checkout.is_dir());
        for native in [
            ".codex/config.toml",
            ".hub/local/agent-config/receipts.json",
        ] {
            assert!(!checkout.join(native).exists(), "published {native}");
        }
        (created, checkout)
    };
    // Root-only shared and private edits must withhold setup even with a valid HEAD.
    fs::create_dir_all(project.join(".hub/local/mcp")).unwrap();
    for (name, unsupported) in [
        ("invalid-project", ".hub/mcp/invalid.txt"),
        ("invalid-private", ".hub/local/mcp/invalid.txt"),
    ] {
        fs::write(project.join(unsupported), "unused fixture content\n").unwrap();
        let preview = client.call("setup_preview", json!({"agents":["codex"]}));
        let (created, checkout) = create(&mut client, name);
        assert_invalid_agent_source(&created, &preview, "project", project, Some(unsupported));
        assert!(!checkout.join(unsupported).exists());
        fs::remove_file(project.join(unsupported)).unwrap();
    }

    let skill = project.join(".hub/skills/acme");
    fs::create_dir_all(&skill).unwrap();
    let preview = client.call("setup_preview", json!({"agents":["codex"]}));
    let (created, _) = create(&mut client, "invalid-skill");
    assert_invalid_agent_source(&created, &preview, "project", project, None);
    assert!(
        preview["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("skill acme")
    );
    fs::remove_dir(skill).unwrap();

    // A regular private source can have been copied before validation fails.
    let local = ".hub/local/config.yml";
    fs::write(project.join(local), "mcp: [\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(project.join(local), fs::Permissions::from_mode(0o600)).unwrap();
    let preview = client.call("setup_preview", json!({"agents":["codex"]}));
    let (created, checkout) = create(&mut client, "invalid-private-yaml");
    assert_invalid_agent_source(&created, &preview, "project", project, Some(local));
    let summary = hub()
        .current_dir(&checkout)
        .envs(scope_env(&manager.root))
        .args(["workspace", "show"])
        .output()
        .unwrap();
    assert!(summary.status.success(), "{summary:?}");
    let summary = String::from_utf8(summary.stdout).unwrap();
    assert!(
        summary.contains(&format!("Fix {local} in {}", project.display())),
        "{summary}"
    );
    assert!(
        summary.contains("apply any corrected private agent sources in the checkout"),
        "{summary}"
    );
    fs::write(project.join(local), "schema_version: 1\n").unwrap();
    setup(project);
    fs::copy(project.join(local), checkout.join(local)).unwrap();
    setup(&checkout);
    let repaired = client.call(
        "workspace_show",
        json!({"workspace":"invalid-private-yaml"}),
    );
    assert_eq!(
        repaired["data"]["agent_setup"]["status"], "configured",
        "{repaired}"
    );

    // Keep the current project valid while selecting a revision with a bad definition.
    let private_value = "private-fixture-value";
    fs::write(
        project.join(server),
        format!("schema_version: 1\nconnection: {{transport: 'expected {private_value}'}}\n"),
    )
    .unwrap();
    git(project, &["add", server]);
    git(project, &["commit", "-m", "Seed invalid checkout source"]);
    fs::write(project.join(server), valid).unwrap();
    let (created, checkout) = create(&mut client, "invalid-checkout");
    let preview = client.call(
        "setup_preview",
        json!({"project":checkout,"agents":["codex"]}),
    );
    assert_invalid_agent_source(&created, &preview, "checkout", &checkout, Some(server));
    assert!(!created.to_string().contains(private_value));
    let id = &created["data"]["operation"]["id"];
    let saved = client.call("operation_show", json!({"id":id}));
    assert_eq!(
        saved["data"]["workspace"]["agent_setup"],
        created["data"]["workspace"]["agent_setup"]
    );
    assert!(!saved.to_string().contains(private_value));
    assert!(client.close().success());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one project approval sequence covers publication and later inspection"
)]
fn managed_checkout_publishes_only_the_project_reviewed_agent_configuration() {
    let mut manager = Manager::new();
    let home = manager.project.with_file_name("home");
    fs::create_dir(&home).unwrap();
    manager.stop();
    manager.home = Some(home.clone());
    manager.start();
    let project = &manager.project;
    fs::create_dir_all(project.join(".hub/mcp")).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(project.join(".hub/.gitignore"), "/local/\n").unwrap();
    let server = project.join(".hub/mcp/acme.yml");
    fs::write(
        &server,
        "schema_version: 1\nconnection: {transport: stdio, command: acme-guard}\nhooks:\n  - agents: [codex]\n    events: [pre_tool_use]\n    matcher: '.*'\n    command: '{command} check --context'\n",
    )
    .unwrap();
    fs::write(project.join("hub.yml"), "version: 2\n").unwrap();
    initialize(&manager);
    let setup = |mode: &str| {
        let result = command(&manager.root)
            .env("HOME", &home)
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("CODEX_HOME", home.join(".codex"))
            .args(["setup", "--agent", "codex", "--agent", "claude", mode])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    assert!(
        setup("--dry-run")["data"]["changes"]
            .as_array()
            .unwrap()
            .contains(&json!(
                "Use this agent configuration in future managed workspaces"
            ))
    );
    assert!(!project.join(".codex/config.toml").exists());
    let unreviewed = invoke(&manager, &args(&manager, "unreviewed", &fresh_id()));
    assert_withheld(
        &unreviewed,
        "project_review_required",
        "project_not_approved",
    );
    assert!(
        !project
            .with_file_name("unreviewed")
            .join(".codex/config.toml")
            .exists()
    );
    assert_eq!(setup("--yes")["data"]["applied"], true);
    assert_eq!(setup("--yes")["data"]["changed"], false);

    let created = invoke(&manager, &args(&manager, "configured", &fresh_id()));
    let workspace = &created["data"]["workspace"];
    assert_eq!(
        created["data"]["preparation"]["outcome"], "ready",
        "{created}"
    );
    assert_eq!(
        workspace["agent_setup"]["status"], "configured",
        "{created}"
    );
    let checkout = project.with_file_name("configured");
    let codex = fs::read_to_string(checkout.join(".codex/config.toml")).unwrap();
    let claude: Value =
        serde_json::from_slice(&fs::read(checkout.join(".mcp.json")).unwrap()).unwrap();
    let settings: Value =
        serde_json::from_slice(&fs::read(checkout.join(".claude/settings.local.json")).unwrap())
            .unwrap();
    assert!(codex.contains("[mcp_servers.acme]"), "{codex}");
    assert_eq!(claude["mcpServers"]["acme"]["command"], "acme-guard");
    let mut expected = json!({"enabledMcpjsonServers":["acme","hub"]});
    if cfg!(target_os = "macos") {
        expected["hooks"] = [
            "Interrupt",
            "PostModelSwitch",
            "PostToolUse",
            "PostToolUseFailure",
            "SessionEnd",
            "SessionStart",
            "Stop",
            "SubagentStart",
            "SubagentStop",
            "UserPromptSubmit",
        ]
        .into_iter()
        .map(|event| {
            (
                event.to_owned(),
                json!([{"hooks":[{
                    "type":"command", "command":"hub __trace-hook claude", "timeout":5
                }]}]),
            )
        })
        .collect();
    }
    assert_eq!(settings, expected);
    let hooks: Value =
        serde_json::from_slice(&fs::read(checkout.join(".codex/hooks.json")).unwrap()).unwrap();
    assert_eq!(
        hooks["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "'acme-guard' check --context"
    );
    if cfg!(target_os = "macos") {
        assert_eq!(
            hooks["hooks"]["SessionStart"],
            json!([{"hooks":[{
                "type":"command", "command":"hub __trace-hook codex", "timeout":5
            }]}])
        );
        assert_eq!(hooks["hooks"].as_object().unwrap().len(), 9);
    }
    assert!(
        checkout
            .join(".hub/local/agent-config/receipts.json")
            .is_file()
    );
    let show = || call(&manager.root, &["workspace", "show", "-w", "configured"]);
    assert_eq!(
        show()["data"]["agent_setup"],
        json!({"status":"configured"})
    );
    fs::remove_file(checkout.join(".hub/local/agent-config/receipts.json")).unwrap();
    let unverified = show();
    assert_eq!(
        unverified["data"]["agent_setup"]["status"], "publication_failed",
        "{unverified}"
    );

    fs::write(
        &server,
        "schema_version: 1\nconnection: {transport: stdio, command: different-guard}\n",
    )
    .unwrap();
    git(project, &["add", ".hub/mcp/acme.yml"]);
    git(project, &["commit", "-m", "Change agent configuration"]);
    let changed = invoke(&manager, &args(&manager, "changed", &fresh_id()));
    let checkout = project.with_file_name("changed");
    let setup = &changed["data"]["workspace"]["agent_setup"];
    assert_withheld(&changed, "checkout_review_required", "entry_differs");
    assert_eq!(
        setup["next_action"]["arguments"]["project"],
        json!(checkout)
    );
    // The reason names the integration and file, never the changed value.
    let reason = &setup["reason"];
    assert_eq!(reason["integration"], "acme", "{changed}");
    assert!(reason["path"].is_string(), "{changed}");
    assert!(!reason.to_string().contains("guard"), "{changed}");
    let codex = fs::read_to_string(checkout.join(".codex/config.toml")).unwrap();
    assert!(codex.contains("[mcp_servers.hub]"), "{codex}");
    assert!(!codex.contains("acme"), "{codex}");
    let claude: Value =
        serde_json::from_slice(&fs::read(checkout.join(".mcp.json")).unwrap()).unwrap();
    assert_eq!(claude["mcpServers"]["hub"]["command"], "hub");
    assert!(claude["mcpServers"].get("acme").is_none());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one setup flow across live and saved inspection"
)]
fn workspace_show_observes_adopted_checkout_setup() {
    let mut manager = Manager::create(true);
    let root = manager.root.clone();
    let project = &manager.project;
    let home = manager.home.as_ref().unwrap();
    let hub = || isolated_command(env!("CARGO_BIN_EXE_hub"), home, "/usr/bin:/bin".as_ref());
    let setup = |folder: &Path, selection: &[&str]| {
        let output = hub()
            .envs(scope_env(&root))
            .arg("--project")
            .arg(folder)
            .args(["setup", "--yes", "--json", "--agent", "codex"])
            .args(selection)
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(output.status.success(), "{value}");
        value
    };
    fs::create_dir_all(project.join(".hub/mcp")).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(project.join(".hub/.gitignore"), "/local/\n").unwrap();
    fs::write(project.join("hub.yml"), "version: 2\n").unwrap();
    let server = project.join(".hub/mcp/acme.yml");
    let definition = "schema_version: 1\nconnection: {transport: stdio, command: project-guard}\n";
    fs::write(&server, definition).unwrap();
    initialize(&manager);
    assert_eq!(
        setup(project, &["--agent", "claude"])["data"]["applied"],
        true
    );
    fs::write(
        &server,
        definition.replace("project-guard", "checkout-guard"),
    )
    .unwrap();
    fs::write(
        project.join(".hub/mcp/other.yml"),
        "schema_version: 1\nconnection: {transport: stdio, command: other-guard}\n",
    )
    .unwrap();
    git(project, &["add", ".hub/mcp"]);
    git(project, &["commit", "-m", "Change agent configuration"]);

    let created = invoke(&manager, &args(&manager, "changed", &fresh_id()));
    let historical = &created["data"]["workspace"]["agent_setup"];
    let operation = &created["data"]["operation"];
    let checkout = project.with_file_name("changed");
    assert_withheld(&created, "checkout_review_required", "entry_differs");
    assert_eq!(historical["reason"]["integration"], "acme", "{created}");
    assert_eq!(
        operation["checkout_agent_setup_reason"]["kind"],
        "entry_differs"
    );
    assert_eq!(
        historical["next_action"]["arguments"]["project"],
        json!(checkout)
    );
    let mut client = super::mcp::Client::start_command(&root, &checkout, hub());
    let show = || call(&root, &["workspace", "show", "-w", "changed"]);
    let shown = client.call("workspace_show", json!({}));
    assert_eq!(&shown["data"]["agent_setup"], historical, "{shown}");
    assert_eq!(&show()["data"]["agent_setup"], historical);

    // Take ownership of a native entry that was added outside Hub.
    let native = checkout.join(".codex/config.toml");
    let initial = fs::read_to_string(&native).unwrap();
    assert!(initial.contains("[mcp_servers.hub]"));
    assert!(!initial.contains("[mcp_servers.acme]"));
    let published = fs::read_to_string(project.join(".codex/config.toml")).unwrap();
    fs::write(
        &native,
        published.replace("project-guard", "checkout-guard"),
    )
    .unwrap();
    assert_eq!(&show()["data"]["agent_setup"], historical);
    let adoption = client.call(
        "setup_preview",
        json!({"agents":["codex"], "adopt":true, "details":true}),
    );
    assert!(
        adoption["data"]["entries"]
            .as_array()
            .is_some_and(|entries| entries
                .iter()
                .any(|entry| entry["server"] == "acme" && entry["action"] == "adopt")),
        "{adoption}"
    );
    let partial = setup(&checkout, &["--adopt", "--server", "acme"]);
    assert_eq!(partial["data"]["applied"], true, "{partial}");
    let shown = client.call("workspace_show", json!({}));
    assert_eq!(&shown["data"]["agent_setup"], historical, "{shown}");
    assert_eq!(&show()["data"]["agent_setup"], historical);
    assert_eq!(setup(&checkout, &["--adopt"])["data"]["applied"], true);
    let preview = client.call("setup_preview", json!({"adopt":true}));
    assert_eq!(preview["data"]["state"], "unchanged", "{preview}");
    // Creation published Hub for Claude too. Selecting only Codex withdraws
    // the registration while preserving the native document.
    let claude: Value =
        serde_json::from_slice(&fs::read(checkout.join(".mcp.json")).unwrap()).unwrap();
    assert!(
        claude == json!({}) || claude == json!({"mcpServers": {}}),
        "{claude}"
    );

    for observation in ["verified", "unobserved"] {
        for shown in [show(), client.call("workspace_show", json!({}))] {
            assert_eq!(
                shown["data"]["checkout_observation"], observation,
                "{shown}"
            );
            assert_eq!(
                shown["data"]["agent_setup"],
                json!({"status":"configured"}),
                "{shown}"
            );
        }
        let saved = client.call("operation_show", json!({"id":operation["id"]}));
        assert_eq!(
            &saved["data"]["workspace"]["agent_setup"], historical,
            "{saved}"
        );
        assert_eq!(
            saved["data"]["operation"]["checkout_agent_setup"],
            "checkout_review_required"
        );
        assert_eq!(
            saved["data"]["operation"]["checkout_agent_setup_reason"],
            operation["checkout_agent_setup_reason"]
        );
        if observation == "verified" {
            manager.stop();
        }
    }

    fs::remove_file(native).unwrap();
    let incomplete = client.call("workspace_show", json!({}));
    assert_eq!(
        incomplete["data"]["agent_setup"]["status"], "publication_failed",
        "{incomplete}"
    );
    assert_eq!(
        incomplete["data"]["agent_setup"]["next_action"]["arguments"]["project"],
        json!(checkout)
    );
    assert!(incomplete["data"]["agent_setup"].get("reason").is_none());
    assert!(client.close().success());
}

/// A replay must not repeat the first start's repairs.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one checkout before review, after setup and after deletion"
)]
fn agent_start_continues_without_publication_and_repairs_a_lost_document() {
    let mut manager = Manager::new();
    let home = manager.project.with_file_name("home");
    let tools = manager.project.with_file_name("tools");
    let launched = manager.project.with_file_name("claude-launched");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&tools).unwrap();
    #[cfg(target_os = "macos")]
    {
        fs::create_dir(home.join(".claude")).unwrap();
        fs::write(home.join(".claude/.claude.json"), "{}").unwrap();
    }
    // A fixture agent that records its launch; no real agent ever starts.
    for name in ["claude", "gemini", "qwen"] {
        let path = tools.join(name);
        fs::write(
            &path,
            format!(
                "#!/bin/sh\ntouch '{}-{name}'\nprintf 'fixture %s\\n' {name}\nwhile IFS= read -r line; do :; done\n",
                launched.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    manager.stop();
    manager.home = Some(home.clone());
    manager.start();
    let project = manager.project.clone();
    fs::create_dir_all(project.join(".hub/mcp")).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(project.join(".hub/.gitignore"), "/local/\n").unwrap();
    fs::write(
        project.join(".hub/mcp/acme.yml"),
        "schema_version: 1\nconnection: {transport: stdio, command: acme-guard}\n",
    )
    .unwrap();
    fs::write(project.join("hub.yml"), "version: 2\n").unwrap();
    initialize(&manager);
    let created = invoke(&manager, &args(&manager, "unready", &fresh_id()));
    assert_withheld(&created, "project_review_required", "project_not_approved");
    let checkout = project.with_file_name("unready");
    let hub = |arguments: &[&str]| {
        let output = command(&manager.root)
            .env("HOME", &home)
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("CODEX_HOME", home.join(".codex"))
            .args(arguments)
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.success(), value["ok"] == true, "{value}");
        value
    };
    let missing_host = format!("unix://{}", home.join("missing.sock").display());
    let handoff = hub(&[
        "agent",
        "start",
        "claude",
        "-w",
        "unready",
        "--host",
        &missing_host,
    ]);
    assert_eq!(handoff["data"]["outcome"], "requires_terminal", "{handoff}");
    let generic = hub(&["agent", "start", "qwen", "-w", "unready"]);
    assert_eq!(generic["data"]["outcome"], "requires_terminal", "{generic}");

    // Both supported adapters and generic shells can start before setup.
    #[cfg(target_os = "macos")]
    let path = format!("{}:/usr/bin:/bin", tools.display());
    #[cfg(target_os = "macos")]
    let mut client = super::mcp::Client::start_command(
        &manager.root,
        &checkout,
        isolated_command(env!("CARGO_BIN_EXE_hub"), &home, path.as_ref()),
    );
    #[cfg(not(target_os = "macos"))]
    let mut client = super::mcp::Client::start(&manager.root, &checkout, json!({}));
    let request = json!({"kind":"claude","request_id":"00000000000000000000000000000124"});
    #[cfg(target_os = "macos")]
    {
        let first = client.call("agent_start", json!({"kind":"claude"}));
        assert_eq!(first["data"]["outcome"], "terminal_started", "{first}");
        assert_eq!(
            first["data"]["permission_mode_reason"],
            "publication_unavailable"
        );
        let generic = client.call("agent_start", json!({"kind":"qwen"}));
        assert_eq!(generic["data"]["outcome"], "terminal_started", "{generic}");
    }

    let show_text = || {
        let output = Command::new(env!("CARGO_BIN_EXE_hub"))
            .current_dir(&project)
            .env_remove("_HUB_SESSION_OWNER")
            .envs(scope_env(&manager.root))
            .args(["workspace", "show", "-w", "unready"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let text = show_text();
    assert!(
        text.contains("Why: the project's setup hasn't approved"),
        "{text}"
    );

    // Setup in the checkout settles it, though creation recorded a review.
    let setup = hub(&[
        "--project",
        checkout.to_str().unwrap(),
        "setup",
        "--agent",
        "claude",
        "--yes",
    ]);
    assert_eq!(setup["data"]["applied"], true, "{setup}");
    let shown = hub(&["workspace", "show", "-w", "unready"]);
    assert_eq!(
        shown["data"]["agent_setup"],
        json!({"status":"configured"}),
        "{shown}"
    );
    let text = show_text();
    assert!(!text.contains("Why:"), "{text}");
    assert!(
        !text.contains("Review agent configuration for this checkout"),
        "{text}"
    );
    assert!(
        !text.contains("Review setup for future workspaces"),
        "{text}"
    );
    let handoff = hub(&[
        "agent",
        "start",
        "claude",
        "-w",
        "unready",
        "--host",
        &missing_host,
    ]);
    assert_eq!(handoff["data"]["outcome"], "requires_terminal", "{handoff}");
    // The native Claude terminal also needs the project's approval before it
    // can vouch for checkout server connections.
    #[cfg(target_os = "macos")]
    {
        let started = client.call("agent_start", json!({"kind":"claude"}));
        assert_eq!(
            started["data"]["permission_mode"], "host_default",
            "{started}"
        );
        assert_eq!(
            started["data"]["permission_mode_reason"],
            "publication_unavailable"
        );
        let project_setup = hub(&["setup", "--agent", "claude", "--yes"]);
        assert_eq!(project_setup["data"]["applied"], true, "{project_setup}");
    }
    let started = client.call("agent_start", request.clone());
    #[cfg(target_os = "macos")]
    {
        assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !launched.with_file_name("claude-launched-claude").exists() {
            assert!(Instant::now() < deadline, "fixture claude never launched");
            std::thread::sleep(Duration::from_millis(20));
        }
        let file = checkout.join(".mcp.json");
        let reviewed = fs::read(&file).unwrap();
        fs::remove_file(&file).unwrap();
        assert_eq!(client.call("agent_start", request), started);
        assert!(!file.exists());
        let fresh = client.call("agent_start", json!({"kind":"claude"}));
        assert_eq!(fresh["data"]["outcome"], "terminal_started", "{fresh}");
        assert_eq!(fs::read(file).unwrap(), reviewed);
    }
    #[cfg(not(target_os = "macos"))]
    assert_eq!(started["data"]["outcome"], "requires_terminal", "{started}");
    assert!(client.close().success());
}

/// Claude Code launches with `--permission-mode auto` only while Shield is the
/// checkout's permission authority with its hooks published and its status
/// reporting enforcement working, and Claude Code's own settings let project
/// hooks run. Each start reports the selection.
#[cfg(target_os = "macos")]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one checkout's launches across every Shield status"
)]
fn agent_start_selects_claude_auto_mode_only_while_shield_enforces_the_checkout() {
    let manager = Manager::create(true);
    let project = &manager.project;
    let home = manager.home.as_ref().unwrap();
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(home.join(".claude/.claude.json"), "{}").unwrap();
    let tools = project.with_file_name("tools");
    fs::create_dir(&tools).unwrap();
    // Claude records each launch's arguments and waits for input. Shield
    // prints the status the test leaves in its file, or fails without one.
    let launches = project.with_file_name("claude-launches");
    let status = project.with_file_name("shield-status.json");
    for (name, script) in [
        (
            "claude",
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nwhile IFS= read -r line; do :; done\n",
                launches.display()
            ),
        ),
        ("shield", format!("#!/bin/sh\ncat '{}'\n", status.display())),
    ] {
        fs::write(tools.join(name), script).unwrap();
        fs::set_permissions(tools.join(name), fs::Permissions::from_mode(0o700)).unwrap();
    }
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
    fs::write(project.join("hub.yml"), "version: 2\n").unwrap();
    fs::create_dir_all(project.join(".shield")).unwrap();
    fs::write(project.join(".shield/config.yml"), "schema_version: 1\n").unwrap();
    initialize(&manager);
    let path = format!("{}:/usr/bin:/bin", tools.display());
    let hub = || isolated_command(env!("CARGO_BIN_EXE_hub"), home, path.as_ref());
    let setup = hub()
        .current_dir(project)
        .envs(scope_env(&manager.root))
        .args(["setup", "--agent", "claude", "--yes", "--json"])
        .output()
        .unwrap();
    assert!(setup.status.success(), "{setup:?}");

    let mut client = super::mcp::Client::start_command(&manager.root, project, hub());
    let checkout = project.with_file_name("shielded");
    let created = client.call(
        "workspace_create",
        json!({"name":"shielded","path":checkout,"from":"HEAD","no_fetch":true}),
    );
    let created = settled(&manager, created);
    assert_eq!(
        created["data"]["preparation"]["outcome"], "ready",
        "{created}"
    );
    // The arguments of the `launch`th Claude Code launch, counting from 1.
    let arguments_of = |launch: usize| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = fs::read_to_string(&launches).unwrap_or_default();
            if let Some(arguments) = text.lines().nth(launch - 1) {
                return arguments.to_owned();
            }
            assert!(Instant::now() < deadline, "fixture claude never launched");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let set_shield = |reply: Option<Value>| match reply {
        Some(reply) => fs::write(&status, reply.to_string()).unwrap(),
        None => fs::remove_file(&status).unwrap(),
    };
    // `shield --json status` as the CLI prints it for an enrolled project.
    let shield = |enforcement: &str, repair_needed: bool| {
        Some(
            json!({"schema_version":1,"project_root":checkout,"enforcement":enforcement,
            "integration_state":"defined-for-hub","repair_needed":repair_needed,
            "policy_files":{"digest":"sha256:acme"}}),
        )
    };
    let start = |client: &mut super::mcp::Client| {
        let reply = client.call(
            "agent_start",
            json!({"kind":"claude","workspace":"shielded"}),
        );
        assert_eq!(reply["data"]["outcome"], "terminal_started", "{reply}");
        reply["data"].clone()
    };
    let list = |client: &mut super::mcp::Client| {
        client.call("agent_list", json!({"workspace":"shielded"}))["data"]["agents"]
            .as_array()
            .unwrap()
            .clone()
    };
    let mut inspection = super::mcp::Client::start_command(&manager.root, project, hub());
    let assert_modes =
        |client: &mut super::mcp::Client, execution: &Value, mode: &str, reason: Option<&str>| {
            let listed = list(client)
                .into_iter()
                .find(|row| row["execution"] == *execution)
                .unwrap();
            let shown = client.call(
                "agent_show",
                json!({"workspace":"shielded","agent":execution}),
            );
            for row in [&listed, &shown["data"]["agent"]] {
                assert_eq!(row["permission_mode"], mode, "{row}");
                assert_eq!(
                    row.get("permission_mode_reason").and_then(Value::as_str),
                    reason,
                    "{row}"
                );
                assert_eq!(
                    row.get("permission_mode_reason").is_some(),
                    reason.is_some(),
                    "{row}"
                );
            }
        };
    let inspect_relay = |client: &mut super::mcp::Client,
                         inspection: &mut super::mcp::Client,
                         launch: usize,
                         mode: &str,
                         reason: Option<&str>| {
        let before = list(inspection);
        let task = client.agent_task(json!({
            "kind":"claude","workspace":"shielded","prompt":"Report the mode"
        }));
        let arguments = arguments_of(launch);
        assert!(arguments.contains(" -p "), "{arguments}");
        // Hub names the conversation only for terminals, which can resume it.
        assert!(!arguments.contains("--session-id"), "{arguments}");
        assert_eq!(
            arguments.contains("--permission-mode auto"),
            mode == "auto",
            "{arguments}"
        );
        let agents = list(inspection);
        let relay = agents
            .iter()
            .find(|row| {
                !before
                    .iter()
                    .any(|previous| previous["execution"] == row["execution"])
            })
            .unwrap_or_else(|| panic!("{agents:?}"));
        // A new probe now would select a different mode from this launch.
        set_shield(shield("enabled", mode == "auto"));
        assert_modes(inspection, &relay["execution"], mode, reason);
        let cancelled = client.tasks("tasks/cancel", json!({"taskId":task}));
        assert_eq!(cancelled["result"]["resultType"], "complete", "{cancelled}");
    };

    set_shield(shield("enabled", false));
    let working = start(&mut client);
    assert_eq!(working["permission_mode"], "auto", "{working}");
    assert!(working.get("permission_mode_reason").is_none(), "{working}");
    let arguments = arguments_of(1);
    assert!(arguments.contains("--permission-mode auto"), "{arguments}");
    inspect_relay(&mut client, &mut inspection, 2, "auto", None);
    assert_modes(&mut inspection, &working["execution"], "auto", None);

    // Claude Code settings that skip project hooks leave the mode to the host,
    // naming the setting and the file that holds it.
    set_shield(shield("enabled", false));
    let settings_dir = home.join("managed/Library/Application Support/ClaudeCode");
    fs::create_dir_all(&settings_dir).unwrap();
    let policy_settings = settings_dir.join("managed-settings.json");
    let user = home.join(".claude/settings.json");
    for (file, settings, launch, layer) in [
        (
            &policy_settings,
            json!({"allowManagedHooksOnly": true}),
            3,
            "managed",
        ),
        (&user, json!({"disableAllHooks": true}), 5, "user"),
    ] {
        fs::write(file, settings.to_string()).unwrap();
        let suppressed = start(&mut client);
        let setting = settings.as_object().unwrap().keys().next().unwrap().clone();
        assert_eq!(
            (
                &suppressed["permission_mode"],
                &suppressed["permission_mode_reason"],
                &suppressed["permission_mode_detail"]
            ),
            (
                &json!("host_default"),
                &json!("shield_hooks_suppressed"),
                &json!({"layer": layer, "path": file, "setting": setting})
            ),
            "{suppressed}"
        );
        let arguments = arguments_of(launch);
        assert!(!arguments.contains("--permission-mode"), "{arguments}");
        let listed = list(&mut inspection)
            .into_iter()
            .find(|row| row["execution"] == suppressed["execution"])
            .unwrap();
        assert_eq!(
            listed["permission_mode_detail"], suppressed["permission_mode_detail"],
            "{listed}"
        );
        if layer == "managed" {
            inspect_relay(
                &mut client,
                &mut inspection,
                4,
                "host_default",
                Some("shield_hooks_suppressed"),
            );
        }
        fs::remove_file(file).unwrap();
    }
    let restored = start(&mut client);
    assert_eq!(restored["permission_mode"], "auto", "{restored}");
    assert!(arguments_of(6).contains("--permission-mode auto"));

    let broken_rule = shield("enabled", false).map(|mut status| {
        status["policy_files"] = json!({"error":"rule acme is invalid","code":"invalid_rule"});
        status
    });
    for reply in [
        shield("enabled", true),
        shield("disabled", false),
        broken_rule,
        shield("enabled", false).map(|mut status| {
            status["project_root"] = json!(project);
            status
        }),
        None,
    ] {
        set_shield(reply);
        for (tool, arguments) in [
            (
                "agent_start",
                json!({"kind":"claude","workspace":"shielded"}),
            ),
            (
                "agent_run",
                json!({"kind":"claude","workspace":"shielded","prompt":"Do not start"}),
            ),
        ] {
            let refused = client.call(tool, arguments);
            assert_eq!(
                refused["error"]["code"], "agent_shield_not_ready",
                "{refused}"
            );
        }
        // Failed fresh launches don't change an existing agent's recorded mode.
        assert_modes(&mut inspection, &working["execution"], "auto", None);
    }
    assert_eq!(fs::read_to_string(&launches).unwrap().lines().count(), 6);
    assert!(inspection.close().success());
    assert!(client.close().success());
}

/// A relayed Claude turn records Claude Code's trust like a terminal start,
/// and removing the workspace removes only the record the profile keeps for
/// the deleted checkout.
#[cfg(target_os = "macos")]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "One workspace carries the trust record from a relayed turn through removal"
)]
fn claude_trust_is_recorded_for_relayed_turns_and_the_checkout_record_leaves_with_it() {
    let manager = Manager::create(true);
    let project = &manager.project;
    let home = manager.home.as_ref().unwrap();
    let state_file = home.join(".claude/.claude.json");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(&state_file, "{}").unwrap();
    let tools = project.with_file_name("tools");
    fs::create_dir(&tools).unwrap();
    let launches = project.with_file_name("claude-launches");
    fs::write(
        tools.join("claude"),
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nwhile IFS= read -r line; do :; done\n",
            launches.display()
        ),
    )
    .unwrap();
    fs::set_permissions(tools.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(project.join(".hub/mcp")).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(project.join(".hub/.gitignore"), "/local/\n").unwrap();
    fs::write(
        project.join(".hub/mcp/acme.yml"),
        "schema_version: 1\nconnection: {transport: stdio, command: acme-guard}\n",
    )
    .unwrap();
    fs::write(project.join("hub.yml"), "version: 2\n").unwrap();
    initialize(&manager);
    let path = format!("{}:/usr/bin:/bin", tools.display());
    let hub = || {
        let mut command = isolated_command(env!("CARGO_BIN_EXE_hub"), home, path.as_ref());
        command.current_dir(project).envs(scope_env(&manager.root));
        command
    };
    let json_of = |output: std::process::Output| -> Value {
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"))
    };
    let setup = hub()
        .args(["setup", "--agent", "claude", "--yes", "--json"])
        .output()
        .unwrap();
    assert!(setup.status.success(), "{setup:?}");

    let mut client = super::mcp::Client::start_command(&manager.root, project, hub());
    let checkout = project.with_file_name("trusted");
    let created = client.call(
        "workspace_create",
        json!({"name":"trusted","path":checkout,"from":"HEAD","no_fetch":true}),
    );
    let created = settled(&manager, created);
    assert_eq!(
        created["data"]["preparation"]["outcome"], "ready",
        "{created}"
    );
    let saved = || -> Value { serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap() };

    // The relayed turn is the checkout's first launch.
    let task = client.agent_task(json!({
        "kind":"claude","workspace":"trusted","prompt":"Report the trust"
    }));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(&launches).is_ok_and(|text| text.contains(" -p ")) {
        assert!(Instant::now() < deadline, "fixture claude never launched");
        std::thread::sleep(Duration::from_millis(20));
    }
    // A Git worktree's record is its main repository's, as Claude's own
    // dialog saves it.
    let repository = project.canonicalize().unwrap();
    let repository = repository.to_str().unwrap();
    assert_eq!(
        saved()["projects"][repository]["hasTrustDialogAccepted"],
        true,
        "{}",
        saved()
    );
    let cancelled = client.tasks("tasks/cancel", json!({"taskId":task}));
    assert_eq!(cancelled["result"]["resultType"], "complete", "{cancelled}");
    assert!(client.close().success());

    // Claude Code keeps its own record for the folder it ran in.
    let checkout_key = created["data"]["workspace"]["checkout"]["path"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut state = saved();
    state["projects"][&checkout_key] = json!({"allowedTools": [], "lastCost": 0.5});
    fs::write(&state_file, state.to_string()).unwrap();

    let preview = json_of(
        hub()
            .args([
                "workspace",
                "remove",
                "-w",
                "trusted",
                "--discard-changes",
                "--keep",
                "record",
                "--json",
            ])
            .output()
            .unwrap(),
    );
    let digest = preview["data"]["digest"]
        .as_str()
        .unwrap_or_else(|| panic!("{preview}"));
    let removed = settled(
        &manager,
        json_of(
            hub()
                .args([
                    "workspace",
                    "remove",
                    "-w",
                    "trusted",
                    "--discard-changes",
                    "--keep",
                    "record",
                    "--confirm",
                    digest,
                    "--json",
                ])
                .output()
                .unwrap(),
        ),
    );
    assert_eq!(
        removed["data"]["operation"]["phase"], "succeeded",
        "{removed}"
    );
    assert!(
        removed["data"].get("claude_profile_error").is_none(),
        "{removed}"
    );
    assert!(!checkout.exists());
    let after = saved();
    assert!(
        after["projects"].get(&checkout_key).is_none(),
        "{after}\n{removed}"
    );
    assert_eq!(
        after["projects"][repository]["hasTrustDialogAccepted"], true,
        "{after}"
    );

    // A later workspace may reuse the path. Neither repeating the removal,
    // which answers with the earlier operation, nor forgetting the removed
    // workspace deletes a checkout, so neither touches that folder's record.
    let mut state = saved();
    state["projects"][&checkout_key] = json!({"allowedTools": [], "lastCost": 0.25});
    fs::write(&state_file, state.to_string()).unwrap();
    let id = removed["data"]["workspace"]["id"].as_str().unwrap();
    let repeated = json_of(
        hub()
            .args(["workspace", "remove", "-w", id, "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(
        saved()["projects"][&checkout_key]["lastCost"],
        0.25,
        "{repeated}"
    );
    let preview = json_of(
        hub()
            .args(["workspace", "remove", "-w", id, "--forget", "--json"])
            .output()
            .unwrap(),
    );
    let digest = preview["data"]["digest"]
        .as_str()
        .unwrap_or_else(|| panic!("{preview}"));
    let forgotten = settled(
        &manager,
        json_of(
            hub()
                .args([
                    "workspace",
                    "remove",
                    "-w",
                    id,
                    "--forget",
                    "--confirm",
                    digest,
                    "--json",
                ])
                .output()
                .unwrap(),
        ),
    );
    assert_eq!(
        saved()["projects"][&checkout_key]["lastCost"],
        0.25,
        "{forgotten}"
    );
}

/// A workspace-routed `catalog: true` server whose `tools` Allow decisions
/// apply to Codex. Workspace MCP connections publish only on macOS.
#[cfg(target_os = "macos")]
fn managed_grant_definition(tools: &str) -> String {
    format!(
        "schema_version: 1\nagents: [claude, codex]\nconnection:\n  transport: http\n  url: {{owner: hub, route: db, path: /mcp, catalog: true}}\npermissions:\n  agents: [codex]\n  default: ask\n  tools: {{{tools}}}\n"
    )
}

/// Writes the routed service, the server definition, its shared catalog and a
/// tool capture for `hub mcp catalog import`; returns the capture's path.
#[cfg(target_os = "macos")]
fn write_managed_grant_project(project: &Path) -> PathBuf {
    fs::create_dir_all(project.join(".hub/mcp")).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(project.join(".hub/.gitignore"), "/local/\n").unwrap();
    fs::write(
        project.join("hub.yml"),
        "version: 2\nservices:\n  db:\n    kind: process\n    command: [/bin/sleep, '300']\n    ports: {DB_PORT: {protocol: tcp}}\n    ready: {http: {url: 'http://127.0.0.1:${hub.ports.DB_PORT}/'}}\n    route: {port: DB_PORT}\n",
    )
    .unwrap();
    fs::write(
        project.join(".hub/mcp/acme-db.yml"),
        managed_grant_definition("list_tables: allow"),
    )
    .unwrap();
    let tool = |name: &str| json!({"name": name, "inputSchema": {"type": "object"}});
    let describe_table = tool("describe_table");
    let list_tables = tool("list_tables");
    let tools = json!({"describe_table": describe_table, "list_tables": list_tables});
    fs::write(
        project.join(".hub/mcp/acme-db.catalog.json"),
        format!(
            "{}\n",
            json!({"version": 1, "server": "acme-db", "route": {"owner": "hub", "route": "db", "path": "/mcp", "catalog": true}, "tools": tools})
        ),
    )
    .unwrap();
    let capture = project.with_file_name("acme-db-tools.json");
    fs::write(
        &capture,
        json!([{"tools": [describe_table, list_tables], "nextCursor": null}]).to_string(),
    )
    .unwrap();
    capture
}

/// Commits the reviewed grant on route `db-v2` instead of `db`, under the same
/// server ID, with its shared catalog and service moved along.
#[cfg(target_os = "macos")]
fn move_managed_grant_route(project: &Path) {
    let reroute = |relative: &str, from: &str, to: &str| {
        let path = project.join(relative);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(from), "{relative}: {text}");
        fs::write(&path, text.replace(from, to)).unwrap();
    };
    fs::write(
        project.join(".hub/mcp/acme-db.yml"),
        managed_grant_definition("list_tables: allow"),
    )
    .unwrap();
    reroute(".hub/mcp/acme-db.yml", "route: db,", "route: db-v2,");
    reroute(
        ".hub/mcp/acme-db.catalog.json",
        "\"route\":\"db\"",
        "\"route\":\"db-v2\"",
    );
    reroute("hub.yml", "  db:\n", "  db-v2:\n");
    git(project, &["add", "hub.yml", ".hub/mcp"]);
    git(project, &["commit", "-m", "Move the database route"]);
}

/// Entry IDs and guarded grants from a checkout's publication receipts.
#[cfg(target_os = "macos")]
fn guarded_grants(root: &Path) -> impl Iterator<Item = (String, Value)> {
    let mut receipts: Value = serde_json::from_slice(
        &fs::read(root.join(".hub/local/agent-config/receipts.json")).unwrap(),
    )
    .unwrap();
    std::mem::take(receipts["entries"].as_object_mut().unwrap())
        .into_iter()
        .filter_map(|(entry, mut receipt)| {
            let grant = receipt.as_object_mut()?.remove("managed_grant")?;
            let guarded = grant["default_allow"] == true
                || !grant["approved"].as_object().unwrap().is_empty();
            guarded.then_some((entry, grant))
        })
}

/// Records catalog drift for the project's managed grant, as the relay does:
/// an owner-only marker named for the entry and generation. Returns its path.
#[cfg(target_os = "macos")]
fn pause_managed_grant(project: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    use std::{fmt::Write as _, os::unix::fs::PermissionsExt};
    let hex = |bytes: &[u8]| {
        Sha256::digest(bytes)
            .iter()
            .fold(String::new(), |mut text, byte| {
                write!(text, "{byte:02x}").unwrap();
                text
            })
    };
    let (entry, grant) = guarded_grants(project).next().unwrap();
    let generation = grant["generation"].as_str().unwrap();
    let folder = project.join(".hub/local/agent-config/catalog-drift");
    fs::create_dir_all(&folder).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    let marker = folder.join(hex(format!("{entry}\0{generation}").as_bytes()));
    fs::write(&marker, hex(b"drifted catalog")).unwrap();
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    marker
}

#[cfg(target_os = "macos")]
#[test]
fn managed_checkout_continues_the_projects_reviewed_managed_mcp_grant() {
    let mut manager = Manager::new();
    let home = manager.project.with_file_name("home");
    fs::create_dir(&home).unwrap();
    manager.stop();
    manager.home = Some(home.clone());
    manager.start();
    let project = &manager.project;
    let capture = write_managed_grant_project(project);
    initialize(&manager);
    let imported = command(&manager.root)
        .env("HOME", &home)
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("CODEX_HOME", home.join(".codex"))
        .arg("--project")
        .arg(project)
        .args(["mcp", "catalog", "import", "acme-db", "--from"])
        .arg(&capture)
        .output()
        .unwrap();
    assert!(
        imported.status.success(),
        "{}{}",
        String::from_utf8_lossy(&imported.stdout),
        String::from_utf8_lossy(&imported.stderr)
    );
    serde_json::from_slice::<Value>(&imported.stdout).unwrap();
    // Tool approvals need the developer's terminal confirmation.
    let (status, output) = crate::setup::confirm_path_in_terminal_with(
        project,
        &home,
        "\\x1b[B\\r",
        &["setup", "--agent", "codex", "--agent", "claude"],
        "Set up these agents?",
        |command| {
            command.envs(scope_env(&manager.root));
        },
    );
    assert_eq!(status, 0, "{output}");
    let only_grant = |root: &Path| {
        let mut grants = guarded_grants(root);
        let (_, grant) = grants.next().expect("expected one guarded grant");
        assert!(grants.next().is_none(), "expected only one guarded grant");
        grant
    };
    let mut approved = only_grant(project);
    let codex = |root: &Path| fs::read_to_string(root.join(".codex/config.toml")).unwrap();

    // The project's review covers the identical grant in a new checkout.
    let created = invoke(&manager, &args(&manager, "granted", &fresh_id()));
    let checkout = project.with_file_name("granted");
    assert_eq!(
        created["data"]["workspace"]["agent_setup"]["status"], "configured",
        "{created}"
    );
    // The checkout holds the same approvals under its own generation, which
    // keeps its clients from falling back to the project's receipts.
    let mut granted = only_grant(&checkout);
    let take_generation =
        |grant: &mut Value| grant.as_object_mut().unwrap().remove("generation").unwrap();
    assert_ne!(
        take_generation(&mut granted),
        take_generation(&mut approved)
    );
    assert_eq!(granted, approved);
    assert!(codex(&checkout).contains("[mcp_servers.acme-db]"));

    // Approvals the project paused after catalog drift stay paused: a new
    // checkout waits for the project's review instead of resuming them.
    let marker = pause_managed_grant(project);
    let paused = invoke(&manager, &args(&manager, "paused", &fresh_id()));
    assert_withheld(&paused, "project_review_required", "grant_paused");
    let checkout = project.with_file_name("paused");
    assert!(codex(&checkout).contains("[mcp_servers.hub]"));
    assert!(!codex(&checkout).contains("acme-db"));
    assert!(guarded_grants(&checkout).next().is_none());
    fs::remove_file(&marker).unwrap();

    // A grant the project did not review still needs the checkout's own review.
    fs::write(
        project.join(".hub/mcp/acme-db.yml"),
        managed_grant_definition("list_tables: allow, describe_table: allow"),
    )
    .unwrap();
    git(project, &["add", ".hub/mcp/acme-db.yml"]);
    git(project, &["commit", "-m", "Allow another tool"]);
    let widened = invoke(&manager, &args(&manager, "widened", &fresh_id()));
    let checkout = project.with_file_name("widened");
    assert_withheld(&widened, "checkout_review_required", "entry_differs");
    // The project asks before the tool; the checkout would allow it.
    let reason = &widened["data"]["workspace"]["agent_setup"]["reason"];
    assert_eq!(
        reason,
        &json!({"kind":"entry_differs","integration":"acme-db","agents":["codex"],
            "path":".codex/config.toml","tool":"describe_table","approved_mode":"ask",
            "proposed_mode":"allow","message":reason["message"]}),
        "{widened}"
    );
    assert!(!codex(&checkout).contains("acme-db"));

    // A branch that moves the server to another route under the same ID needs
    // its own review: the project's evidence for the old route is not seeded.
    move_managed_grant_route(project);
    let moved = invoke(&manager, &args(&manager, "moved", &fresh_id()));
    let checkout = project.with_file_name("moved");
    assert_eq!(
        moved["data"]["workspace"]["agent_setup"]["status"], "checkout_review_required",
        "{moved}"
    );
    assert!(
        !checkout
            .join(".hub/local/agent-config/tool-catalogs/acme-db.json")
            .exists()
    );
    assert!(!codex(&checkout).contains("acme-db"));
}

#[cfg(target_os = "macos")]
#[test]
fn checkout_deletion_confirmed_from_inside_waits_for_the_session_and_keeps_later_work() {
    let mut manager = Manager::new();
    initialize(&manager);
    for (name, request) in [
        ("alpha", "00000000000000000000000000000071"),
        ("beta", "00000000000000000000000000000072"),
    ] {
        let created = invoke(&manager, &args(&manager, name, request));
        assert_eq!(
            created["data"]["operation"]["phase"], "succeeded",
            "{created}"
        );
    }
    manager.stop();
    let outside = manager.project.parent().unwrap().to_owned();
    // No --project: inside a managed sibling checkout, its link names the project.
    let executable = format!(
        "HUB_TEST_USER_DIR='{}' '{}' --json",
        user_dir(&manager.root).display(),
        env!("CARGO_BIN_EXE_hub"),
    );
    for (name, after) in [("alpha", ""), ("beta", "touch later-work; ")] {
        assert!(
            outside
                .join(name)
                .join(".hub/local/workspace.json")
                .is_file()
        );
        let checkout = outside.join(name);
        // The preview works from inside and says the session keeps running.
        let plan = outside.join(format!("{name}-plan.json"));
        let output = inside(
            &manager,
            name,
            &format!(
                "{executable} workspace remove -w {name} --keep branches --keep data > '{}'",
                plan.display()
            ),
        );
        assert!(output.status.success());
        let plan: Value = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
        assert_eq!(plan["data"]["closes_after_session"], true, "{plan}");
        let digest = plan["data"]["digest"].as_str().unwrap();
        // Confirmed from inside, the deletion waits for this session to exit.
        let result = outside.join(format!("{name}-closing.json"));
        let output = inside(
            &manager,
            name,
            &format!(
                "{executable} workspace remove -w {name} --keep branches --keep data --confirm {digest} > '{}'; test -d . && {after}touch '{}/{name}-alive'",
                result.display(),
                outside.display()
            ),
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(outside.join(format!("{name}-alive")).exists(), "{stderr}");
        let result: Value = serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
        assert_eq!(result["data"]["closing"], true, "{result}");
        assert_eq!(
            result["data"]["resources"]["checkout"], "delete",
            "{result}"
        );
        assert_eq!(result["data"]["resources"]["data"], "retain", "{result}");
        if after.is_empty() {
            assert!(!checkout.exists(), "{stderr}");
            assert!(stderr.contains("deleted its checkout"), "{stderr}");
        } else {
            // Work written after confirmation keeps the checkout and the workspace.
            assert!(checkout.join("later-work").exists(), "{stderr}");
            assert!(stderr.contains("blocked"), "{stderr}");
            let status = call(&manager.root, &["workspace", "show", "-w", name]);
            assert!(status["data"]["removal"].is_null());
            assert_eq!(status["data"]["closure"]["state"], "blocked", "{status}");
            assert_eq!(
                status["data"]["closure"]["code"], "checkout_dirty",
                "{status}"
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_checkout_deletion_preview_from_inside_leaves_running_work_until_confirmed() {
    let manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(
        manager.project.join("hub.yml"),
        "version: 2\nservices:\n  sleeper:\n    kind: process\n    command: [/bin/sleep, '300']\n",
    )
    .unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let created = invoke(
        &manager,
        &args(&manager, "gamma", "00000000000000000000000000000073"),
    );
    assert_eq!(
        created["data"]["operation"]["phase"], "succeeded",
        "{created}"
    );
    let started = call(
        &manager.root,
        &[
            "process",
            "run",
            "sleeper",
            "--workspace",
            "gamma",
            "--detach",
        ],
    );
    assert_eq!(started["ok"], true, "{started}");
    let running = |manager: &Manager| {
        call(&manager.root, &["workspace", "show", "-w", "gamma"])["data"]["executions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|execution| {
                !matches!(
                    execution["phase"].as_str(),
                    Some("succeeded" | "failed" | "cancelled")
                )
            })
    };
    assert!(running(&manager));
    let outside = manager.project.parent().unwrap().to_owned();
    let executable = format!("{} --json", shell_hub(&manager.root));
    // The preview stops nothing; declining it leaves the service running.
    let plan = outside.join("gamma-plan.json");
    let output = inside(
        &manager,
        "gamma",
        &format!(
            "{executable} workspace remove -w gamma --keep branches --keep data > '{}'",
            plan.display()
        ),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan: Value = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
    assert_eq!(plan["data"]["stops_running_work"], true, "{plan}");
    assert!(
        running(&manager),
        "the preview stopped the workspace's work"
    );
    // Confirming stops it, then deletes the checkout when the session exits.
    let digest = plan["data"]["digest"].as_str().unwrap();
    let output = inside(
        &manager,
        "gamma",
        &format!(
            "{executable} workspace remove -w gamma --keep branches --keep data --confirm {digest} > /dev/null"
        ),
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("deleted its checkout"), "{stderr}");
    assert!(!outside.join("gamma").exists(), "{stderr}");
}

#[test]
fn concurrent_create_retries_survive_manager_kill_and_reciprocal_moves_are_visible() {
    let mut manager = Manager::new();
    initialize(&manager);
    fs::write(manager.project.join("tracked"), "source edits\n").unwrap();
    git(&manager.project, &["add", "tracked"]);
    let index = fs::read(manager.project.join(".git/index")).unwrap();
    let request = "00000000000000000000000000000091";
    let arguments = args(&manager, "alpha", request);
    let clients: Vec<_> = (0..4)
        .map(|_| {
            command(&manager.root)
                .args(&arguments)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut ids = Vec::new();
    for client in clients {
        let output = client.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let value = settled(&manager, serde_json::from_slice(&output.stdout).unwrap());
        assert_eq!(value["data"]["operation"]["phase"], "succeeded");
        ids.push(value["data"]["workspace"]["id"].clone());
    }
    assert!(ids.iter().all(|id| id == &ids[0]));
    let beta = invoke(
        &manager,
        &args(&manager, "beta", "00000000000000000000000000000092"),
    );
    assert_eq!(beta["data"]["operation"]["phase"], "succeeded");
    assert_eq!(fs::read(manager.project.join(".git/index")).unwrap(), index);
    let alpha_path = manager.project.parent().unwrap().join("alpha");
    assert_eq!(
        fs::read_to_string(alpha_path.join("tracked")).unwrap(),
        "committed\n"
    );
    manager.kill();
    let repeated = invoke(&manager, &arguments); // JSON creation starts a new manager.
    assert_eq!(repeated["data"]["workspace"]["id"], ids[0]);
    // Live checkout observation uses the manager started by JSON creation.
    assert!(call(&manager.root, &["manager", "status"])["data"]["manager_id"].is_string());
    assert_eq!(
        call(&manager.root, &["workspace", "remove", "-w", "alpha"])["data"]["confirmation_required"],
        true
    );
    let moved = manager.project.parent().unwrap().join("moved");
    git(
        &manager.project,
        &[
            "worktree",
            "move",
            alpha_path.to_str().unwrap(),
            moved.to_str().unwrap(),
        ],
    );
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", "alpha"])["data"]["state"],
        "recovery_required"
    );
    fs::create_dir(&alpha_path).unwrap();
    fs::write(alpha_path.join("foreign"), "replacement").unwrap();
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", "alpha"])["data"]["checkout_observation"],
        "missing_or_replaced"
    );
    let output = command(&manager.root)
        .args(["workspace", "remove", "-w", "alpha"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(
        fs::read_to_string(alpha_path.join("foreign")).unwrap(),
        "replacement"
    );
    manager.stop();
}

#[test]
fn occupied_paths_branches_and_attached_removal_refuse_without_source_mutation() {
    let mut manager = Manager::new();
    initialize(&manager);
    // A destination inside the project's private state folder is refused.
    let invalid = manager.project.join(".hub/local/invalid");
    let output = command(&manager.root)
        .args([
            "workspace",
            "create",
            "invalid",
            "--path",
            invalid.to_str().unwrap(),
            "--branch",
            "invalid",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["code"],
        "path_overlap"
    );
    assert!(!invalid.exists());
    let attached = manager.attach();
    let output = command(&manager.root)
        .args([
            "workspace",
            "remove",
            "-w",
            attached["data"]["workspace"]["id"].as_str().unwrap(),
            "--discard-changes",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["code"],
        "checkout_borrowed"
    );
    let mut arguments = args(&manager, "alpha", "00000000000000000000000000000093");
    arguments.truncate(arguments.len() - 2);
    let branch = arguments.iter().position(|a| a == "--branch").unwrap();
    arguments[branch] = "--existing-branch".into();
    arguments[branch + 1] = "main".into();
    let output = command(&manager.root).args(&arguments).output().unwrap();
    assert!(!output.status.success());
    git(&manager.project, &["branch", "available"]);
    arguments[branch + 1] = "available".into();
    assert_eq!(
        invoke(&manager, &arguments)["data"]["operation"]["phase"],
        "succeeded"
    );
    assert_eq!(git(&manager.project, &["status", "--porcelain"]), "");
    assert_eq!(
        fs::read_to_string(manager.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    manager.stop();
}
