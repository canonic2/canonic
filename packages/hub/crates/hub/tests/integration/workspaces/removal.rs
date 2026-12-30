//! Real CLI removal and reset, including manager termination around checkout deletion.

use super::*;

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

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn operation(manager: &Manager, id: &str) -> Value {
    call(&manager.root, &["operation", "show", id])["data"].clone()
}

/// Waits for an operation a new owner settles by itself to reach a terminal phase.
fn settled(manager: &Manager, id: &str) -> Value {
    let mut value = operation(manager, id);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !matches!(
        value["operation"]["phase"].as_str(),
        Some("succeeded" | "failed" | "cancelled")
    ) && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(50));
        value = operation(manager, id);
    }
    value
}

/// A Git wrapper that holds `worktree remove` until the test releases it, so the
/// manager can be killed while the effect is in flight.
struct HeldGit {
    directory: PathBuf,
}

impl HeldGit {
    fn install(manager: &mut Manager) -> Self {
        let directory = manager.project.parent().unwrap().join("tools");
        fs::create_dir(&directory).unwrap();
        let real = String::from_utf8(
            Command::new("sh")
                .args(["-c", "command -v git"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let real = fs::canonicalize(real.trim()).unwrap();
        let script = format!(
            "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = remove ] && [ -e '{dir}/block' ]; then\n    : > '{dir}/entered'\n    while [ ! -e '{dir}/release' ]; do sleep 0.05; done\n    if [ -e '{dir}/fail' ]; then : > '{dir}/done'; exit 1; fi\n  fi\ndone\nexec '{real}' \"$@\"\n",
            dir = directory.display(),
            real = real.display()
        );
        let git = directory.join("git");
        fs::write(&git, script).unwrap();
        fs::set_permissions(&git, fs::Permissions::from_mode(0o700)).unwrap();
        let mut path = std::ffi::OsString::from(&directory);
        path.push(":/usr/bin:/bin");
        manager.stop();
        manager.path = Some(path);
        manager.start();
        Self { directory }
    }
    fn flag(&self, name: &str) {
        fs::write(self.directory.join(name), "").unwrap();
    }
    fn clear(&self) {
        for name in ["block", "entered", "release", "fail", "done"] {
            let _ = fs::remove_file(self.directory.join(name));
        }
    }
}

fn create(manager: &Manager, name: &str) -> PathBuf {
    let path = manager.project.parent().unwrap().join(name);
    let mut value = call(
        &manager.root,
        &[
            "--project",
            manager.project.to_str().unwrap(),
            "workspace",
            "create",
            name,
            "--path",
            path.to_str().unwrap(),
            "--branch",
            name,
            "--from",
            "HEAD",
        ],
    );
    let id = value["data"]["operation"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_until("creation", || {
        value = call(&manager.root, &["operation", "show", &id]);
        value["data"]["operation"]["phase"] == "succeeded"
    });
    path
}

/// Fail an admitted provider effect, rather than a checkout preview. The
/// operation is durable and terminal before its closure becomes blocked.
#[cfg(target_os = "macos")]
fn failed_closure(manager: &Manager, tool: &HeldGit, discard: bool) -> (String, String, String) {
    let checkout = create(manager, "alpha");
    if discard {
        fs::write(checkout.join("draft"), "confirmed loss").unwrap();
    }
    let workspace = call(&manager.root, &["workspace", "show", "-w", "alpha"])["data"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut args = vec![
        "workspace",
        "remove",
        "-w",
        "alpha",
        "--keep",
        "branches",
        "--keep",
        "data",
    ];
    if discard {
        args.push("--discard-changes");
    }
    let plan = call(&manager.root, &args);
    let digest = plan["data"]["digest"].as_str().unwrap();
    tool.flag("block");
    let script = format!(
        "{} --json workspace remove -w alpha --keep branches --keep data{} --confirm {digest}",
        shell_hub(&manager.root),
        if discard { " --discard-changes" } else { "" }
    );
    let client = command(&manager.root)
        .args([
            "shell",
            "--workspace",
            "alpha",
            "--",
            "/bin/sh",
            "-c",
            &script,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("the closure's Git effect", || {
        tool.directory.join("entered").exists()
    });
    let active = call(&manager.root, &["workspace", "show", "-w", &workspace]);
    let close = active["data"]["closure"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let refused = command(&manager.root)
        .args(["operation", "cancel", &close, "--generation", &close])
        .output()
        .unwrap();
    let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(
        refused["error"]["code"], "operation_not_cancellable",
        "{refused}"
    );
    tool.flag("fail");
    tool.flag("release");
    let output = client.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(checkout.join("tracked").exists());
    let blocked = operation(manager, &close);
    assert_eq!(blocked["state"], "blocked", "{blocked}");
    assert_eq!(blocked["code"], "cleanup_incomplete", "{blocked}");
    // The blocked closure names the removal operation it ran.
    let removal = blocked["message"]
        .as_str()
        .and_then(|message| message.rsplit(' ').next())
        .unwrap()
        .to_owned();
    let failed = operation(manager, &removal);
    assert_eq!(failed["operation"]["phase"], "failed", "{failed}");
    assert_eq!(failed["operation"]["cleanup"]["digest"], digest, "{failed}");
    (workspace, close, removal)
}

/// Waits until a retried closure reaches `state` with error `code`.
#[cfg(target_os = "macos")]
fn closure_outcome(manager: &Manager, close: &str, state: &str, code: Option<&str>) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let value = operation(manager, close);
        if value["state"] == state && code.is_none_or(|code| value["code"] == code) {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "closure retry did not reach {state} ({code:?}): {value}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A blocked closure retries on the next owner; the restart stands in for
/// any later manager or in-process owner.
#[cfg(target_os = "macos")]
fn restart(manager: &mut Manager) {
    manager.kill();
    manager.start();
}

/// Any mutating command retries records a reconciliation left blocked; the
/// removal preview's own outcome does not matter here. A command that arrives
/// while an earlier pass is still finishing joins it, so the command repeats
/// until the closure succeeds.
#[cfg(target_os = "macos")]
fn retried_by_next_mutation(manager: &Manager, close: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        command(&manager.root)
            .args([
                "workspace",
                "remove",
                "-w",
                "alpha",
                "--keep",
                "branches",
                "--keep",
                "data",
            ])
            .output()
            .unwrap();
        let polled = Instant::now() + Duration::from_secs(2);
        while Instant::now() < polled {
            let value = operation(manager, close);
            if value["state"] == "succeeded" {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            Instant::now() < deadline,
            "closure did not succeed: {}",
            operation(manager, close)
        );
    }
}

#[test]
#[cfg(target_os = "macos")]
fn failed_closure_retries_automatically_with_its_original_confirmation() {
    let mut manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "committed\n").unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let tool = HeldGit::install(&mut manager);
    let (workspace, close, failed) = failed_closure(&manager, &tool, false);
    let digest = operation(&manager, &failed)["operation"]["cleanup"]["digest"].clone();
    tool.clear();
    let draft = manager.project.parent().unwrap().join("alpha/draft");
    fs::write(&draft, "new work after failure").unwrap();
    // The next owner retries the closure; the unconfirmed draft blocks it.
    restart(&mut manager);
    let blocked = closure_outcome(&manager, &close, "blocked", Some("checkout_dirty"));
    assert!(blocked.get("recovery_command").is_none(), "{blocked}");
    assert_eq!(
        fs::read_to_string(&draft).unwrap(),
        "new work after failure"
    );
    fs::remove_file(draft).unwrap();
    // The next mutating command retries it again with the same confirmation.
    retried_by_next_mutation(&manager, &close);
    let removed = call(&manager.root, &["workspace", "show", "-w", &workspace]);
    assert_eq!(removed["data"]["closure"]["request_id"], close);
    let retried = removed["data"]["removal"]["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(retried, failed);
    assert_eq!(
        operation(&manager, &retried)["operation"]["cleanup"]["digest"],
        digest
    );
    assert!(!manager.project.parent().unwrap().join("alpha").exists());
    assert_eq!(operation(&manager, &failed)["operation"]["phase"], "failed");
}

#[test]
#[cfg(target_os = "macos")]
fn discard_closure_retains_consent_and_never_deletes_unconfirmed_work_on_retry() {
    let mut manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "committed\n").unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let tool = HeldGit::install(&mut manager);
    let (workspace, close, _) = failed_closure(&manager, &tool, true);
    tool.clear();
    let draft = manager.project.parent().unwrap().join("alpha/draft");
    fs::write(&draft, "new unconfirmed work").unwrap();
    restart(&mut manager);
    closure_outcome(&manager, &close, "blocked", Some("inventory_changed"));
    assert_eq!(fs::read_to_string(&draft).unwrap(), "new unconfirmed work");
    fs::write(&draft, "confirmed loss").unwrap();
    retried_by_next_mutation(&manager, &close);
    let removed = call(&manager.root, &["workspace", "show", "-w", &workspace]);
    assert_eq!(removed["data"]["closure"]["discard_changes"], true);
    assert!(!draft.parent().unwrap().exists());
}

#[test]
#[cfg(target_os = "macos")]
fn a_checkout_change_found_by_the_admitted_removal_blocks_the_closure_as_changed() {
    let mut manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "committed\n").unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let tool = HeldGit::install(&mut manager);
    let checkout = create(&manager, "alpha");
    let args = [
        "workspace",
        "remove",
        "-w",
        "alpha",
        "--keep",
        "branches",
        "--keep",
        "data",
    ];
    let digest = call(&manager.root, &args)["data"]["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    tool.flag("block");
    let script = format!(
        "{} --json workspace remove -w alpha --keep branches --keep data --confirm {digest}",
        shell_hub(&manager.root)
    );
    let client = command(&manager.root)
        .args([
            "shell",
            "--workspace",
            "alpha",
            "--",
            "/bin/sh",
            "-c",
            &script,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The removal is admitted and holds in Git's effect.
    wait_until("the closure's Git effect", || {
        tool.directory.join("entered").exists()
    });
    let close =
        call(&manager.root, &["workspace", "show", "-w", "alpha"])["data"]["closure"]["request_id"]
            .as_str()
            .unwrap()
            .to_owned();
    // The manager and the launcher are lost before Git runs, and new work
    // lands in the checkout.
    manager.kill();
    let mut client = client;
    let _ = client.kill();
    let _ = client.wait();
    let draft = checkout.join("draft");
    fs::write(&draft, "new work after confirmation").unwrap();
    tool.flag("fail");
    tool.flag("release");
    wait_until("the held Git to exit", || {
        tool.directory.join("done").exists()
    });
    tool.clear();
    // The next owner resumes the removal, whose recheck finds the change.
    manager.start();
    // Reconciliation can retry after the resumed removal settles. Give it a
    // mutating request and observe fresh pre-admission checkout diagnostics.
    command(&manager.root).args(args).output().unwrap();
    wait_until("the closure's pre-admission checkout recheck", || {
        let blocked = operation(&manager, &close);
        blocked["state"] == "blocked" && blocked["blockers"]["blocker_count"] == 1
    });
    let blocked = closure_outcome(&manager, &close, "blocked", Some("checkout_changed"));
    let cancel = format!("hub operation cancel {close} --generation {close}");
    assert!(
        blocked["message"].as_str().unwrap().contains(&cancel),
        "{blocked}"
    );
    assert_eq!(
        fs::read_to_string(&draft).unwrap(),
        "new work after confirmation"
    );
    let cancelled = call(
        &manager.root,
        &["operation", "cancel", &close, "--generation", &close],
    );
    assert_eq!(cancelled["data"]["state"], "cancelled", "{cancelled}");
    assert!(draft.exists());
}

#[test]
#[cfg(target_os = "macos")]
fn failed_closure_cancellation_reopens_launch_and_cleanup_admission() {
    let mut manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "committed\n").unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let tool = HeldGit::install(&mut manager);
    let (workspace, close, failed) = failed_closure(&manager, &tool, false);
    let cancelled = call(
        &manager.root,
        &["operation", "cancel", &close, "--generation", &close],
    );
    assert_eq!(cancelled["data"]["state"], "cancelled");
    call(
        &manager.root,
        &[
            "process",
            "exec",
            "--workspace",
            &workspace,
            "--",
            "/usr/bin/true",
        ],
    );
    assert!(
        call(
            &manager.root,
            &["workspace", "data-reset", "-w", &workspace]
        )["data"]["digest"]
            .is_string()
    );
    call(&manager.root, &keep_all(&workspace));
    assert!(
        manager
            .project
            .parent()
            .unwrap()
            .join("alpha/tracked")
            .exists()
    );
    assert_eq!(operation(&manager, &failed)["operation"]["phase"], "failed");
}

#[test]
fn ordinary_git_removal_keeps_paused_edits_even_with_discard() {
    let manager = Manager::new();
    let project = &manager.project;
    git(project, &["init", "-b", "main"]);
    fs::write(project.join("tracked"), "original\n").unwrap();
    git(project, &["add", "."]);
    git(project, &["commit", "-m", "base"]);
    let checkout = create(&manager, "alpha");
    let status = call(&manager.root, &["workspace", "show", "-w", "alpha"]);
    let id = status["data"]["id"].as_str().unwrap();
    let args = [
        "workspace",
        "remove",
        "-w",
        id,
        "--keep",
        "data",
        "--keep",
        "branches",
    ];
    let preview = call(&manager.root, &args);
    let digest = preview["data"]["digest"].as_str().unwrap();
    canonic_hub_checkout::test_support::pause_rebase(&checkout);
    for flags in [&["--confirm", digest][..], &["--discard-changes"]] {
        let refused = command(&manager.root)
            .args(args)
            .args(flags)
            .output()
            .unwrap();
        let response: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert!(!refused.status.success(), "{response}");
        assert_eq!(
            response["error"]["code"], "checkout_in_progress",
            "{response}"
        );
    }
    git(&checkout, &["rebase", "--abort"]);
    assert_eq!(
        fs::read_to_string(checkout.join("tracked")).unwrap(),
        "uncommitted work\n"
    );
    git(&checkout, &["commit", "-am", "preserve edit"]);
    let fresh = call(&manager.root, &args);
    let mut confirm = args.to_vec();
    confirm.extend(["--confirm", fresh["data"]["digest"].as_str().unwrap()]);
    let done = call(&manager.root, &confirm);
    assert_eq!(done["data"]["workspace"]["state"], "removed", "{done}");
    assert_eq!(done["data"]["outcomes"]["checkout"], "deleted", "{done}");
    assert!(!checkout.exists());
    assert_eq!(git(project, &["show", "alpha:tracked"]), "uncommitted work");
}

#[test]
fn create_copies_listed_ignored_paths_and_removal_deletes_them_unasked() {
    let manager = Manager::new();
    let project = &manager.project;
    git(project, &["init", "-b", "main"]);
    fs::write(project.join("tracked"), "committed\n").unwrap();
    fs::write(
        project.join(".gitignore"),
        "node_modules/\n.env\nhub.local.yml\n",
    )
    .unwrap();
    fs::write(
        project.join("hub.yml"),
        "version: 2\ncheckout:\n  copy:\n    node_modules: true\n    tracked: true\n    vendor: true\n",
    )
    .unwrap();
    git(project, &["add", "."]);
    git(project, &["commit", "-m", "fixture"]);
    fs::write(
        project.join("hub.local.yml"),
        "version: 2\ncheckout:\n  copy:\n    .env: true\n",
    )
    .unwrap();
    fs::create_dir_all(project.join("node_modules/react")).unwrap();
    fs::write(project.join("node_modules/react/index.js"), "dependency").unwrap();
    fs::write(project.join(".env"), "SECRET=fixture").unwrap();
    let checkout = create(&manager, "alpha");
    assert_eq!(
        fs::read_to_string(checkout.join("node_modules/react/index.js")).unwrap(),
        "dependency"
    );
    assert_eq!(
        fs::read_to_string(checkout.join(".env")).unwrap(),
        "SECRET=fixture"
    );
    let status = call(&manager.root, &["workspace", "show", "-w", "alpha"]);
    let outcomes: Vec<_> = status["data"]["copies"]
        .as_array()
        .unwrap_or_else(|| panic!("{status}"))
        .iter()
        .map(|copy| {
            (
                copy["pattern"].as_str().unwrap().to_owned(),
                copy["outcome"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(outcomes.len(), 4, "{outcomes:?}");
    for (copy, pattern) in outcomes.iter().zip([".env", "node_modules"]) {
        assert_eq!(copy.0, pattern, "{outcomes:?}");
        assert!(matches!(copy.1.as_str(), "cloned" | "copied"), "{copy:?}");
    }
    assert_eq!(outcomes[2], ("tracked".into(), "destination_exists".into()));
    let message = &status["data"]["copies"][2]["message"];
    assert_eq!(message, "the checkout provides it");
    assert_eq!(outcomes[3], ("vendor".into(), "missing".into()));
    fs::write(
        checkout.join("node_modules/react/index.js"),
        "workspace edit",
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(project.join("node_modules/react/index.js")).unwrap(),
        "dependency"
    );
    let workspace = status["data"]["id"].as_str().unwrap().to_owned();
    let plan = call(
        &manager.root,
        &[
            "workspace",
            "remove",
            "-w",
            "alpha",
            "--keep",
            "branches",
            "--keep",
            "data",
        ],
    );
    let digest = plan["data"]["digest"].as_str().unwrap();
    let done = call(
        &manager.root,
        &[
            "workspace",
            "remove",
            "-w",
            &workspace,
            "--keep",
            "branches",
            "--keep",
            "data",
            "--confirm",
            digest,
        ],
    );
    assert_eq!(done["data"]["outcomes"]["checkout"], "deleted", "{done}");
    assert!(!checkout.exists());
    assert!(project.join("node_modules/react/index.js").exists());
}

#[test]
fn removal_cli_deletes_everything_by_default_and_forgets_only_after_success() {
    let absent = assert_fs::TempDir::new_in(short_parent()).unwrap();
    let state = project_dir(&absent.path().join("project"));
    let output = command(&state)
        .args(["workspace", "remove", "-w", "missing", "--forget"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        !state.exists(),
        "removal must not initialize absent project state"
    );
    for retired in [
        &["workspace", "cleanup", "missing"][..],
        &["workspace", "remove", "-w", "missing", "--delete-checkout"],
        &["workspace", "remove", "-w", "missing", "--all"],
    ] {
        let output = command(&state).args(retired).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{retired:?}");
    }
    let manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "committed\n").unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let checkout = create(&manager, "alpha");
    let status = call(&manager.root, &["workspace", "show", "-w", "alpha"]);
    let workspace = status["data"]["id"].as_str().unwrap().to_owned();
    let data = manager
        .root
        .join("workspaces")
        .join(&workspace)
        .join("data/value");
    fs::write(&data, "owned data").unwrap();
    let before = call(&manager.root, &["workspace", "list"])["data"]["sequence"].clone();
    let assessment = call(
        &manager.root,
        &["workspace", "remove", "-w", &workspace, "--dry-run"],
    );
    assert_eq!(assessment["data"]["removal"]["ok"], true, "{assessment}");
    assert_eq!(assessment["data"]["completion"], "unknown");
    assert_eq!(
        call(&manager.root, &["workspace", "list"])["data"]["sequence"],
        before
    );
    assert!(checkout.exists() && data.exists());
    let plan = call(
        &manager.root,
        &["workspace", "remove", "-w", "alpha", "--forget"],
    );
    assert_eq!(plan["data"]["confirmation_required"], true, "{plan}");
    assert!(checkout.exists());
    assert!(data.exists());
    let digest = plan["data"]["digest"].as_str().unwrap();
    let done = call(
        &manager.root,
        &[
            "workspace",
            "remove",
            "-w",
            &workspace,
            "--forget",
            "--confirm",
            digest,
        ],
    );
    assert_eq!(done["data"]["operation"]["phase"], "succeeded", "{done}");
    assert_eq!(done["data"]["forgotten"]["forgotten"], true, "{done}");
    assert_eq!(done["data"]["outcomes"]["registration"], "closed");
    assert_eq!(done["data"]["outcomes"]["checkout"], "deleted");
    assert_eq!(done["data"]["outcomes"]["data"], "cleared");
    assert_eq!(done["data"]["outcomes"]["history"], "forgotten");
    assert!(!checkout.exists());
    assert!(!data.exists());
    assert_eq!(git(&manager.project, &["branch", "--list", "alpha"]), "");
    assert_eq!(
        fs::read_to_string(manager.project.join("tracked")).unwrap(),
        "committed\n"
    );
}

#[test]
fn mcp_removal_preserves_the_batch_when_only_one_workspace_is_eligible() {
    let manager = Manager::new();
    manager.attach();
    let server = Command::new(env!("CARGO_BIN_EXE_hub"));
    let mut client = mcp::Client::launch_command(&manager.root, &manager.project, server);
    client.initialize("2025-11-25", json!({"elicitation":{"form":{}}}));
    let id = client.request(
        "workspace_remove",
        json!({"workspaces":["missing", "acme"]}),
    );
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let message = form["params"]["message"].as_str().unwrap();
    assert!(message.contains("[skipped] missing"), "{message}");
    client.answer(&form, "accept");
    let result = client.result(id);
    assert_eq!(result["data"]["succeeded"], 1, "{result}");
    assert_eq!(result["data"]["failed"], 1);
    assert_eq!(result["data"]["results"][0]["item"], "missing");
    assert_eq!(result["data"]["results"][1]["ok"], true);
    assert!(client.close().success());
}

#[test]
fn mcp_removal_skips_changed_and_newly_eligible_workspaces_after_review() {
    let manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "original").unwrap();
    git(&manager.project, &["add", "tracked"]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let dirty = create(&manager, "dirty");
    let late = create(&manager, "late");
    let clean = create(&manager, "clean");
    fs::write(dirty.join("tracked"), "my work").unwrap();
    let server = Command::new(env!("CARGO_BIN_EXE_hub"));
    let mut client = mcp::Client::launch_command(&manager.root, &manager.project, server);
    client.initialize("2025-11-25", json!({"elicitation":{"form":{}}}));
    let id = client.request(
        "workspace_remove",
        json!({"workspaces":["dirty", "late", "clean"]}),
    );
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    fs::write(dirty.join("tracked"), "original").unwrap();
    fs::write(late.join("draft"), "new work").unwrap();
    client.answer(&form, "accept");
    let result = client.result(id);
    let rows = &result["data"]["results"];
    assert_eq!(rows[0]["error"]["code"], "inventory_changed", "{result}");
    assert_eq!(rows[1]["error"]["code"], "checkout_dirty", "{result}");
    assert_eq!(rows[2]["ok"], true, "{result}");
    assert!(dirty.exists() && !clean.exists());
    assert_eq!(fs::read_to_string(late.join("draft")).unwrap(), "new work");
    assert!(client.close().success());
}

#[test]
fn batch_removal_keeps_blockers_and_confirms_only_reviewed_workspaces() {
    let manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "original").unwrap();
    git(&manager.project, &["add", "tracked"]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let dirty = create(&manager, "dirty").join("tracked");
    let clean = create(&manager, "clean");
    fs::write(&dirty, "my work").unwrap();
    let remove = ["workspace", "remove", "dirty", "clean", "missing"];
    let review = call(&manager.root, &remove);
    let plan = &review["data"];
    assert_eq!(plan["count"], 1, "{review}");
    assert_eq!(plan["workspaces"].as_array().unwrap().len(), 1);
    assert_eq!(plan["skipped"][0]["item"], "dirty");
    assert_eq!(plan["skipped"][0]["error"]["code"], "checkout_dirty");
    assert_eq!(plan["skipped"][1]["item"], "missing");
    let digest = plan["digest"].as_str().unwrap();
    let refused = |args: &[&str]| {
        let output = command(&manager.root).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let confirm = [&remove[..], &["--confirm", digest]].concat();
    fs::write(&dirty, "original").unwrap();
    let stale = refused(&confirm);
    assert_eq!(stale["error"]["code"], "inventory_changed", "{stale}");
    assert!(dirty.exists() && clean.exists());

    fs::write(&dirty, "my work").unwrap();
    let result = refused(&confirm);
    let batch = &result["data"];
    assert_eq!(batch["succeeded"], 1, "{result}");
    assert_eq!(batch["failed"], 2);
    for (index, label) in ["dirty", "clean", "missing"].iter().enumerate() {
        assert_eq!(batch["results"][index]["item"], *label);
        assert_eq!(batch["results"][index]["ok"], *label == "clean");
    }
    assert!(!clean.exists());
    assert_eq!(fs::read_to_string(&dirty).unwrap(), "my work");
    let blocked = refused(&remove);
    assert_eq!(blocked["data"]["failed"], 3, "{blocked}");
    assert!(blocked["data"]["digest"].is_null());
    assert_eq!(
        call(&manager.root, &["workspace", "show", "dirty"])["ok"],
        true
    );
}

#[test]
fn cleanup_assessment_reports_untracked_blockers_not_ignored_content_without_effects() {
    let manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "committed\n").unwrap();
    fs::write(manager.project.join(".gitignore"), "node_modules/\n").unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    git(
        &manager.project,
        &[
            "remote",
            "add",
            "origin",
            "https://example.com/acme/actual-repository.git",
        ],
    );
    let checkout = create(&manager, "alpha");
    fs::create_dir(checkout.join("node_modules")).unwrap();
    fs::write(checkout.join("node_modules/cache"), "retained dependency").unwrap();
    fs::write(checkout.join("draft"), "untracked work").unwrap();
    let before = call(&manager.root, &["workspace", "list"])["data"]["sequence"].clone();
    let assessment = call(
        &manager.root,
        &["workspace", "remove", "-w", "alpha", "--dry-run"],
    )["data"]
        .clone();
    assert_eq!(assessment["removal"]["ok"], false, "{assessment}");
    assert_eq!(
        assessment["removal"]["error"]["groups"],
        serde_json::json!([{"kind":"untracked","directory":".","count":1}]),
        "{assessment}"
    );
    assert_eq!(assessment["independent_data"]["ok"], true, "{assessment}");
    assert_eq!(
        assessment["repositories"]["data"]["repositories"][0]["remotes"][0]["url"],
        "https://example.com/acme/actual-repository.git"
    );
    assert_eq!(
        call(&manager.root, &["workspace", "list"])["data"]["sequence"],
        before
    );
    assert_eq!(
        fs::read_to_string(checkout.join("node_modules/cache")).unwrap(),
        "retained dependency"
    );
    let retired = call(&manager.root, &keep_all("alpha"));
    let workspace = retired["data"]["workspace"]["id"].as_str().unwrap();
    let retained = call(
        &manager.root,
        &["workspace", "remove", "-w", workspace, "--dry-run"],
    )["data"]
        .clone();
    assert_eq!(retained["repositories"]["ok"], true, "{retained}");
    assert_eq!(
        retained["repositories"]["data"]["repositories"][0]["remotes"][0]["url"],
        "https://example.com/acme/actual-repository.git"
    );
    let offline = {
        let mut manager = manager;
        manager.stop();
        let pending = manager.root.join("registry.inspection-fixture.pending");
        fs::write(&pending, "retained partial write").unwrap();
        let sequence = call(&manager.root, &["workspace", "list"])["data"]["sequence"].clone();
        let result = call(
            &manager.root,
            &["workspace", "remove", "-w", workspace, "--dry-run"],
        )["data"]
            .clone();
        assert_eq!(
            fs::read_to_string(pending).unwrap(),
            "retained partial write"
        );
        assert_eq!(
            call(&manager.root, &["workspace", "list"])["data"]["sequence"],
            sequence
        );
        result
    };
    assert_eq!(offline["removal"]["ok"], false);
    assert_eq!(offline["independent_data"]["ok"], true);
}

#[test]
fn removal_cli_keeps_unmerged_branches_without_a_partial_outcome() {
    let manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "committed\n").unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let checkout = create(&manager, "alpha");
    // A content change: an empty commit is already integrated everywhere.
    fs::write(checkout.join("unmerged"), "work\n").unwrap();
    git(&checkout, &["add", "unmerged"]);
    git(&checkout, &["commit", "-m", "unmerged workspace commit"]);
    let plan = call(&manager.root, &["workspace", "remove", "-w", "alpha"]);
    let workspace = plan["data"]["workspace_id"].as_str().unwrap();
    let digest = plan["data"]["digest"].as_str().unwrap();
    assert!(
        plan["data"]["targets"]["branches"][0]["retained_reason"]
            .as_str()
            .is_some_and(|reason| reason.starts_with("branch_unmerged")),
        "{plan}"
    );
    let output = command(&manager.root)
        .args(["workspace", "remove", "-w", workspace, "--confirm", digest])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let done: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(done["data"]["operation"]["detail"].is_null(), "{done}");
    let branch = &done["data"]["operation"]["cleanup"]["results"]["branch/0"];
    assert!(
        branch["kept"]
            .as_str()
            .is_some_and(|reason| reason.starts_with("branch_unmerged")),
        "{done}"
    );
    assert!(branch["failed"].is_null(), "{done}");
    assert!(!checkout.exists());
    assert_ne!(git(&manager.project, &["branch", "--list", "alpha"]), "");
    // The result names the branch it kept, since the record it would be
    // found through is forgotten with the checkout and data.
    assert_eq!(
        done["data"]["kept_branches"][0]["branch"], "alpha",
        "{done}"
    );
    assert!(
        done["data"]["kept_branches"][0]["retained_reason"]
            .as_str()
            .is_some_and(|reason| reason.starts_with("branch_unmerged")),
        "{done}"
    );
    assert_eq!(done["data"]["forgotten"]["forgotten"], true, "{done}");
}

#[test]
fn dry_run_digest_confirms_the_default_removal_of_live_and_removed_workspaces() {
    let manager = Manager::new();
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "committed\n").unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let live = create(&manager, "alpha");
    let leftover = create(&manager, "beta");
    // A removed workspace whose checkout, branch and data were kept.
    let retired = call(&manager.root, &keep_all("beta"));
    let removed = retired["data"]["workspace"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let alpha = call(&manager.root, &["workspace", "show", "-w", "alpha"])["data"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for (workspace, checkout, branch) in [(&alpha, &live, "alpha"), (&removed, &leftover, "beta")] {
        let assessment = call(
            &manager.root,
            &["workspace", "remove", "-w", workspace, "--dry-run"],
        );
        let plan = &assessment["data"]["removal"]["plan"];
        assert_eq!(plan["confirmation_required"], true, "{assessment}");
        let digest = plan["digest"].as_str().unwrap();
        let output = command(&manager.root)
            .args(["workspace", "remove", "-w", workspace, "--confirm", digest])
            .output()
            .unwrap();
        let done: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{done}");
        assert_eq!(done["data"]["operation"]["phase"], "succeeded", "{done}");
        assert!(done["data"]["operation"]["detail"].is_null(), "{done}");
        assert!(!checkout.exists());
        assert_eq!(git(&manager.project, &["branch", "--list", branch]), "");
        // With nothing left, the default removal forgets the record too.
        assert_eq!(done["data"]["forgotten"]["forgotten"], true, "{done}");
        assert_eq!(done["data"]["outcomes"]["history"], "forgotten", "{done}");
    }
}

/// Confirms deletion of `alpha`, kills the manager while Git is held, then lets
/// Git finish (`fail` false) or exit without effects (`fail` true).
fn interrupted_deletion(manager: &mut Manager, tool: &HeldGit, fail: bool) -> Value {
    let plan = call(
        &manager.root,
        &[
            "workspace",
            "remove",
            "-w",
            "alpha",
            "--keep",
            "branches",
            "--keep",
            "data",
        ],
    );
    let digest = plan["data"]["digest"].as_str().unwrap().to_owned();
    tool.flag("block");
    let started = call(
        &manager.root,
        &[
            "workspace",
            "remove",
            "-w",
            "alpha",
            "--keep",
            "branches",
            "--keep",
            "data",
            "--confirm",
            &digest,
            "--no-wait",
        ],
    );
    wait_until("Git removal to start", || {
        tool.directory.join("entered").exists()
    });
    manager.kill();
    if fail {
        tool.flag("fail");
    }
    tool.flag("release");
    let checkout = manager.project.parent().unwrap().join("alpha");
    if fail {
        wait_until("the held Git call to exit", || {
            tool.directory.join("done").exists()
        });
        assert!(checkout.join("tracked").exists());
    } else {
        wait_until("Git to delete the checkout", || !checkout.exists());
    }
    tool.clear();
    manager.start();
    started["data"].clone()
}

/// A removal run inside the MCP call could not reply before its outcome, and
/// held the project's only writer lease while it deleted files.
#[test]
fn mcp_removal_without_a_manager_runs_in_one_that_stays_reachable() {
    let mut manager = Manager::new();
    let tool = HeldGit::install(&mut manager);
    git(&manager.project, &["init", "-b", "main"]);
    git(
        &manager.project,
        &["commit", "--allow-empty", "-m", "fixture"],
    );
    for names in [&["alpha"] as &[&str], &["beta", "gamma"]] {
        let checkouts: Vec<_> = names.iter().map(|name| create(&manager, name)).collect();
        manager.stop();
        no_manager(&manager.root);
        tool.flag("block");
        let mut server = Command::new(env!("CARGO_BIN_EXE_hub"));
        server.env("PATH", manager.path.as_ref().unwrap());
        let mut client = mcp::Client::launch_command(&manager.root, &manager.project, server);
        client.initialize("2025-11-25", json!({"elicitation":{"form":{}}}));
        let id = client.request("workspace_remove", json!({"workspaces":names}));
        let form = client.recv();
        assert_eq!(form["method"], "elicitation/create", "{form}");
        client.answer(&form, "accept");
        wait_until("Git removal to start", || {
            tool.directory.join("entered").exists()
        });
        // Other commands reach the owner while the deletion is held.
        assert!(call(&manager.root, &["manager", "status"])["data"]["manager_id"].is_string());
        tool.flag("release");
        let removed = client.result(id);
        assert_eq!(removed["ok"], true, "{removed}");
        for checkout in checkouts {
            assert!(!checkout.exists(), "{removed}");
        }
        assert!(client.close().success());
        tool.clear();
    }
    // A reply that leaves a deletion running names the call that follows it.
    create(&manager, "delta");
    tool.flag("block");
    let remove = ["workspace", "remove", "-w", "delta"];
    let review = call(&manager.root, &remove);
    let digest = review["data"]["digest"].as_str().unwrap();
    let detached = [&remove[..], &["--confirm", digest, "--no-wait"]].concat();
    let pending = call(&manager.root, &detached);
    let id = pending["data"]["operation"]["id"].as_str().unwrap();
    let next = &pending["data"]["next_actions"][0];
    assert_eq!(next["tool"], "operation_show", "{pending}");
    assert_eq!(next["arguments"]["id"], id, "{pending}");
    tool.flag("release");
    assert_eq!(settled(&manager, id)["operation"]["phase"], "succeeded");
}

/// A removal inside the `hub` command would hold the project's only writer
/// lease while it queues or deletes, out of reach of `operation cancel`.
#[test]
fn terminal_removals_without_a_manager_run_in_one_that_stays_reachable() {
    let mut manager = Manager::new();
    let tool = HeldGit::install(&mut manager);
    git(&manager.project, &["init", "-b", "main"]);
    git(
        &manager.project,
        &["commit", "--allow-empty", "-m", "fixture"],
    );
    for names in [&["alpha"] as &[&str], &["beta", "gamma"]] {
        let checkouts: Vec<_> = names.iter().map(|name| create(&manager, name)).collect();
        manager.stop();
        no_manager(&manager.root);
        let remove = [
            &[
                "--project",
                manager.project.to_str().unwrap(),
                "workspace",
                "remove",
            ],
            names,
        ]
        .concat();
        let review = call(&manager.root, &remove);
        let digest = review["data"]["digest"].as_str().unwrap();
        tool.flag("block");
        let confirmed = [&remove[..], &["--confirm", digest]].concat();
        // The manager this command starts inherits the held Git.
        let removal = command(&manager.root)
            .env("PATH", manager.path.as_ref().unwrap())
            .args(&confirmed)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        wait_until("Git removal to start", || {
            tool.directory.join("entered").exists()
        });
        assert!(call(&manager.root, &["manager", "status"])["data"]["manager_id"].is_string());
        tool.flag("release");
        let output = removal.wait_with_output().unwrap();
        let removed: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(removed["ok"], true, "{removed}");
        if names.len() > 1 {
            assert_eq!(removed["data"]["succeeded"], 2, "{removed}");
            assert_eq!(removed["data"]["results"][0]["item"], "beta");
            assert_eq!(removed["data"]["results"][1]["item"], "gamma");
        }
        for checkout in checkouts {
            assert!(!checkout.exists(), "{removed}");
        }
        tool.clear();
    }
}

#[test]
fn manager_loss_around_checkout_deletion_is_finished_by_the_next_manager() {
    let mut manager = Manager::new();
    let tool = HeldGit::install(&mut manager);
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "committed\n").unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let commit = git(&manager.project, &["rev-parse", "HEAD"]);
    let alpha = create(&manager, "alpha");
    let beta = create(&manager, "beta");
    fs::write(manager.project.join("tracked"), "dirty source\n").unwrap();
    let started = interrupted_deletion(&mut manager, &tool, true);
    let id = started["operation"]["id"].as_str().unwrap();
    // The restarted manager resumes the confirmed inventory by itself: it
    // rechecks the intact checkout and runs Git again.
    let done = settled(&manager, id);
    assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
    assert!(
        done["operation"].get("recovery_command").is_none(),
        "{done}"
    );
    assert_eq!(done["workspace"]["removal"]["checkout"], "deleted");
    assert_eq!(
        done["operation"]["cleanup"]["results"]["checkout"]["deleted"],
        1
    );
    assert!(!alpha.exists());
    // The branch, source edits and the neighbor checkout are untouched.
    assert_eq!(git(&manager.project, &["rev-parse", "alpha"]), commit);
    assert_eq!(
        fs::read_to_string(manager.project.join("tracked")).unwrap(),
        "dirty source\n"
    );
    assert!(beta.join("tracked").exists());
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", "beta"])["data"]["checkout_observation"],
        "verified"
    );
    manager.stop();
}

#[test]
fn manager_loss_after_git_deleted_the_checkout_records_a_verified_absence() {
    let mut manager = Manager::new();
    let tool = HeldGit::install(&mut manager);
    git(&manager.project, &["init", "-b", "main"]);
    fs::write(manager.project.join("tracked"), "committed\n").unwrap();
    git(&manager.project, &["add", "."]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let alpha = create(&manager, "alpha");
    let started = interrupted_deletion(&mut manager, &tool, false);
    let id = started["operation"]["id"].as_str().unwrap();
    assert!(!alpha.exists());
    // The restarted manager settles the operation without a user step.
    let done = settled(&manager, id);
    assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
    assert_eq!(
        done["operation"]["cleanup"]["results"]["checkout"]["absent"],
        1
    );
    assert_eq!(
        git(&manager.project, &["branch", "--list", "alpha"]),
        "alpha"
    );
    manager.stop();
}

#[test]
fn data_reset_and_removal_through_the_cli_preserve_the_neighbor_and_checkout() {
    let manager = Manager::new();
    let a = manager.attach()["data"]["workspace"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let neighbor = manager.project.parent().unwrap().join("neighbor");
    fs::create_dir(&neighbor).unwrap();
    let b = call(
        &manager.root,
        &[
            "--project",
            manager.project.to_str().unwrap(),
            "workspace",
            "attach",
            "neighbor",
            neighbor.to_str().unwrap(),
        ],
    )["data"]["workspace"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let data = |id: &str| {
        PathBuf::from(
            call(&manager.root, &["workspace", "show", "-w", id])["data"]["data_path"]
                .as_str()
                .unwrap(),
        )
    };
    let (data_a, data_b) = (data(&a), data(&b));
    fs::write(data_a.join("counter"), "a").unwrap();
    fs::write(data_b.join("counter"), "b").unwrap();
    let plan = call(&manager.root, &["workspace", "data-reset", "-w", "acme"]);
    assert_eq!(plan["data"]["targets"]["data"]["entries"], 1);
    let refused = command(&manager.root)
        .args([
            "workspace",
            "data-reset",
            "-w",
            "acme",
            "--confirm",
            &"0".repeat(64),
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&refused.stdout).unwrap()["error"]["code"],
        "inventory_changed"
    );
    assert!(data_a.join("counter").exists());
    let reset = call(
        &manager.root,
        &[
            "workspace",
            "data-reset",
            "-w",
            "acme",
            "--confirm",
            plan["data"]["digest"].as_str().unwrap(),
        ],
    );
    assert_eq!(reset["data"]["operation"]["phase"], "succeeded", "{reset}");
    assert!(!data_a.join("counter").exists());
    assert_eq!(fs::read_to_string(data_b.join("counter")).unwrap(), "b");
    let removed = call(&manager.root, &keep_all("acme"));
    assert_eq!(removed["data"]["workspace"]["state"], "removed");
    assert_eq!(
        fs::read_to_string(manager.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    // Workspace inference never selects a tombstone.
    let inferred = command(&manager.root)
        .current_dir(&manager.checkout)
        .args(["workspace", "show"])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&inferred.stdout).unwrap()["error"]["code"],
        "workspace_selection"
    );
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", &b])["data"]["state"],
        "stopped"
    );
    let mut manager = manager;
    manager.stop();
}

#[test]
fn a_removed_workspace_is_forgotten_only_with_its_data_deleted() {
    let mut manager = Manager::new();
    let a = manager.attach()["data"]["workspace"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let neighbor = manager.project.parent().unwrap().join("neighbor");
    fs::create_dir(&neighbor).unwrap();
    call(
        &manager.root,
        &[
            "--project",
            manager.project.to_str().unwrap(),
            "workspace",
            "attach",
            "neighbor",
            neighbor.to_str().unwrap(),
        ],
    );
    let data = PathBuf::from(
        call(&manager.root, &["workspace", "show", "-w", &a])["data"]["data_path"]
            .as_str()
            .unwrap(),
    );
    fs::write(data.join("counter"), "a").unwrap();
    let forget = |manager: &Manager, extra: &[&str]| {
        let output = command(&manager.root)
            .args(["workspace", "remove", "-w", &a, "--forget"])
            .args(extra)
            .output()
            .unwrap();
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    // Forgetting a live workspace previews its whole removal and changes nothing.
    let preview = forget(&manager, &[]);
    assert_eq!(preview["data"]["confirmation_required"], true, "{preview}");
    assert!(data.join("counter").exists());
    call(&manager.root, &keep_all("acme"));
    let hidden = call(&manager.root, &["workspace", "list"]);
    assert_eq!(hidden["data"]["tombstones"], json!([]));
    let listed = call(&manager.root, &["workspace", "list", "--removed"]);
    let address = listed["data"]["tombstones"][0]["address"].as_str().unwrap();
    for selector in ["acme", address] {
        let output = command(&manager.root)
            .args(keep_all(selector))
            .output()
            .unwrap();
        assert!(!output.status.success());
        let refusal: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(refusal["error"]["code"], "workspace_removed");
        assert!(
            refusal["error"]["context"]["message"]
                .as_str()
                .unwrap()
                .contains(&a)
        );
    }
    // Forgetting while keeping the data contradicts itself.
    assert_eq!(
        forget(&manager, &["--keep", "data"])["error"]["code"],
        "invocation"
    );
    assert!(data.join("counter").exists());
    let plan = forget(&manager, &[]);
    assert_eq!(plan["data"]["targets"]["data"]["entries"], 1, "{plan}");
    assert!(data.join("counter").exists());
    let forgotten = call(
        &manager.root,
        &[
            "workspace",
            "remove",
            "-w",
            &a,
            "--forget",
            "--confirm",
            plan["data"]["digest"].as_str().unwrap(),
        ],
    );
    assert_eq!(
        forgotten["data"]["forgotten"]["forgotten"], true,
        "{forgotten}"
    );
    assert_eq!(forgotten["data"]["forgotten"]["data_root_kept"], false);
    assert!(!data.parent().unwrap().exists());
    assert_eq!(
        fs::read_to_string(manager.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    assert_eq!(
        forget(&manager, &[])["error"]["code"],
        "workspace_not_found"
    );
    // The journal stays valid across a restart, and the neighbor is unaffected.
    manager.stop();
    manager.start();
    let list = call(&manager.root, &["workspace", "list"]).to_string();
    assert!(!list.contains(&a), "{list}");
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", "neighbor"])["data"]["state"],
        "stopped"
    );
    manager.stop();
}
