//! The everyday CLI for people: defaults, addresses, text output and confirmation prompts.

use super::*;
use std::{io::Read, sync::mpsc};

fn git(root: &Path, args: &[&str]) {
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
}

/// The CLI as a person runs it: no `--json`, output piped to this test.
fn text(manager: &Manager, cwd: &Path, args: &[&str]) -> (String, i32) {
    let output = scoped(&manager.root, args)
        .env_remove("NO_COLOR")
        .env("TERM", "xterm-256color")
        .current_dir(cwd)
        .output()
        .unwrap();
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (text, output.status.code().unwrap_or(-1))
}

#[test]
fn preparation_json_create_polls_to_verified_readiness_from_an_absent_manager() {
    let mut manager = Manager::new();
    manager.stop();
    fs::write(manager.project.join("tracked"), "fixture\n").unwrap();
    git(&manager.project, &["init", "-b", "main"]);
    git(&manager.project, &["add", "tracked"]);
    git(&manager.project, &["commit", "-m", "fixture"]);
    let created = call(
        &manager.root,
        &["workspace", "create", "review", "--from", "HEAD"],
    );
    assert_eq!(created["ok"], true);
    let operation = created["data"]["operation"]["id"].as_str().unwrap();
    let workspace = created["data"]["workspace"]["id"].clone();
    assert!(
        matches!(
            created["data"]["preparation"]["outcome"].as_str(),
            Some("pending" | "ready")
        ),
        "{created}"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let observed = call(&manager.root, &["operation", "show", operation]);
        assert_eq!(observed["data"]["workspace"]["id"], workspace);
        match observed["data"]["preparation"]["outcome"].as_str() {
            Some("ready") => break,
            Some("pending") => {}
            _ => panic!("{observed}"),
        }
        assert!(Instant::now() < deadline, "preparation did not reach ready");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(call(&manager.root, &["manager", "status"])["data"]["manager_id"].is_string());
    let checkout = PathBuf::from(
        created["data"]["workspace"]["checkout"]["path"]
            .as_str()
            .unwrap(),
    );
    fs::remove_file(checkout.join(".hub/local/workspace.json")).unwrap();
    let missing_link = call(&manager.root, &["operation", "show", operation]);
    assert_eq!(missing_link["data"]["preparation"]["outcome"], "unknown");
    assert_eq!(
        missing_link["data"]["workspace"]["checkout_problem"]["code"],
        "workspace_link"
    );
}

#[test]
#[cfg(target_os = "macos")]
fn create_runs_a_terminal_command_in_the_new_checkout_and_returns_its_status() {
    let manager = Manager::new();
    let project = &manager.project;
    fs::write(project.join("tracked"), "fixture").unwrap();
    fs::write(
        project.join("hub.yml"),
        serde_json::to_vec(&json!({
            "version":2,"commands":{"setup":{"command":["/usr/bin/touch","provisioned"]}}
        }))
        .unwrap(),
    )
    .unwrap();
    git(project, &["init", "-b", "main"]);
    git(project, &["add", "."]);
    git(project, &["commit", "-m", "fixture"]);
    let (output, code) = text(
        &manager,
        project,
        &[
            "workspace",
            "create",
            "feature",
            "--from",
            "HEAD",
            "--",
            "/bin/sh",
            "-c",
            "printf '%s' \"$1\" > literal; pwd > location; printf '%s' \"$HUB_WORKSPACE_ID\" > workspace-id; exit 7",
            "fixture",
            "literal ; $HOME",
        ],
    );
    assert_eq!(code, 7, "{output}");
    assert!(output.contains("created project#feature"), "{output}");
    let checkout = project.parent().unwrap().join("project-feature");
    assert_eq!(
        fs::read_to_string(checkout.join("literal")).unwrap(),
        "literal ; $HOME"
    );
    assert_eq!(
        Path::new(
            fs::read_to_string(checkout.join("location"))
                .unwrap()
                .trim()
        ),
        checkout
    );
    let shown = call(
        &manager.root,
        &["workspace", "show", "-w", "project#feature"],
    );
    let workspace = shown["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        fs::read_to_string(checkout.join("workspace-id")).unwrap(),
        workspace
    );
    assert!(!checkout.join("provisioned").exists());
    let (started, code) = text(
        &manager,
        project,
        &[
            "workspace",
            "create",
            "started",
            "--from",
            "HEAD",
            "--",
            "/bin/sh",
            "-c",
            "test ! -f provisioned || exit 42; exit 9",
        ],
    );
    assert_eq!(code, 9, "{started}");
    assert!(started.contains("created project#started"), "{started}");
    assert!(
        !project
            .parent()
            .unwrap()
            .join("project-started/provisioned")
            .exists()
    );
    // Creation failure must not admit a command or touch the source checkout.
    let (_, code) = text(
        &manager,
        project,
        &[
            "workspace",
            "create",
            "feature",
            "--",
            "/usr/bin/touch",
            "must-not-run",
        ],
    );
    assert_ne!(code, 0);
    assert!(!project.join("must-not-run").exists());
    assert!(!checkout.join("must-not-run").exists());
}

#[test]
#[cfg(target_os = "macos")]
fn root_activation_keeps_init_independent_and_enables_the_root_shortcut() {
    let manager = Manager::new();
    call(&manager.root, &["init"]);
    assert_eq!(
        call(&manager.root, &["workspace", "list"])["data"]["workspaces"],
        json!([])
    );
    let attached = manager.attach();
    let root_id = attached["data"]["root_workspace"]["workspace_id"]
        .as_str()
        .unwrap();
    let status = call(&manager.root, &["workspace", "show", "-w", "main"]);
    assert_eq!(status["data"]["id"], root_id);
    assert_eq!(status["data"]["state"], "stopped");
    let output = scoped(&manager.root, &["--", "/bin/pwd"])
        .current_dir(&manager.project)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        manager.project.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(
        call(&manager.root, &["workspace", "list"])["data"]["workspaces"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(!manager.project.join(".hub/local/workspace.json").exists());
    call(
        &manager.root,
        &[
            "task",
            "update",
            "-w",
            "main",
            "--if-revision",
            "0",
            "--goal",
            "Maintain the project",
        ],
    );
    let task = call(&manager.root, &["task", "show", "--workspace", "main"]);
    assert_eq!(task["data"]["goal"], "Maintain the project");
    assert_eq!(task["data"]["revision"], 1);
}

#[test]
fn defaults_addresses_and_plain_text_make_everyday_use_short() {
    let mut manager = Manager::new();
    let project = manager.project.clone();
    fs::write(project.join("tracked"), "committed\n").unwrap();
    #[cfg(target_os = "macos")]
    fs::write(
        project.join("hub.yml"),
        "version: 2\nservices:\n  worker:\n    kind: process\n    command: [/bin/sh, -c, \"trap 'exit 0' TERM; while :; do sleep 0.1; done\"]\n",
    )
    .unwrap();
    git(&project, &["init", "-b", "main"]);
    git(&project, &["add", "."]);
    git(&project, &["commit", "-m", "fixture"]);
    // The branch and path default to the name, beside the repository.
    let (created, code) = text(
        &manager,
        &project,
        &["workspace", "create", "feature", "--from", "HEAD"],
    );
    let checkout = project.parent().unwrap().join("project-feature");
    assert_eq!(code, 0, "{created}");
    assert!(
        created.lines().next().is_some_and(
            |line| line.starts_with("Workspace ") && line.ends_with(" preparation: ready.")
        ) && created.lines().nth(1) == Some("✓ created project#feature"),
        "{created}"
    );
    assert!(checkout.join("tracked").exists());
    let branch = Command::new("git")
        .current_dir(&checkout)
        .args(["branch", "--show-current"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&branch.stdout).trim(), "feature");
    let (refused, code) = text(&manager, &project, &["workspace", "create", "bad/name"]);
    // An unusable name is a usage error.
    assert_eq!(code, 2);
    assert!(
        refused.contains("not a plain folder name; pass --path"),
        "{refused}"
    );
    // Addresses select workspaces; piped output is plain text without escapes.
    let (status, _) = text(
        &manager,
        &project,
        &["workspace", "show", "-w", "project#feature"],
    );
    assert!(
        status.lines().next().is_some_and(
            |line| line.starts_with("Workspace ") && line.ends_with(" preparation: ready.")
        ) && status.lines().nth(1) == Some("project#feature  runtime: stopped"),
        "{status}"
    );
    assert!(status.contains("· branch feature  verified"));
    assert!(!status.contains('\x1b'));
    let (listed, _) = text(&manager, &project, &["workspace", "list"]);
    assert!(
        listed.contains("PROGRESS") && listed.contains("RUNTIME") && !listed.contains("STATUS"),
        "{listed}"
    );
    let row = listed
        .lines()
        .find(|line| line.trim_start().starts_with("project#feature "))
        .unwrap_or_else(|| panic!("feature row missing: {listed}"));
    let columns: Vec<_> = row.split_whitespace().collect();
    assert_eq!(&columns[..4], ["project#feature", "no", "steps", "stopped"]);
    assert_eq!(columns[4], checkout.to_str().unwrap());
    let (stopped, code) = text(&manager, &checkout, &["process", "stop"]);
    assert_eq!(code, 0);
    assert_eq!(stopped, "Stopped project#feature\n");
    // Interrupted work settles by itself; there is no recovery command.
    let (unknown, code) = text(&manager, &project, &["recover", "project#feature"]);
    assert_eq!(code, 2, "{unknown}");
    // JSON stays the machine contract, now with the address.
    let json = call(
        &manager.root,
        &["workspace", "show", "-w", "project#feature"],
    );
    assert_eq!(json["data"]["address"], "project#feature");
    #[cfg(target_os = "macos")]
    {
        let (created, code) = text(
            &manager,
            &project,
            &["workspace", "create", "web", "--from", "HEAD"],
        );
        assert_eq!(code, 0, "{created}");
        assert!(created.contains("✓ created project#web\n"), "{created}");
        let (started, code) = text(
            &manager,
            &project,
            &["process", "run", "worker", "--workspace", "web", "--detach"],
        );
        assert_eq!(code, 0, "{started}");
        assert!(started.contains("startup_operation_id"), "{started}");
        // Workspace stop captures its explicit executions and waits for cleanup.
        let web = project.parent().unwrap().join("project-web");
        let (stopped, code) = text(&manager, &web, &["process", "stop"]);
        assert_eq!((stopped.as_str(), code), ("Stopped project#web\n", 0));
    }
    manager.stop();
}

/// The CLI on a pseudo-terminal that this test answers; it must succeed.
pub(super) fn on_terminal(
    manager: &Manager,
    cwd: &Path,
    args: &[&str],
    prompt: &str,
    answer: &str,
) -> String {
    let (text, code) = answered(manager, cwd, args, prompt, answer);
    assert_eq!(code, Some(0), "{text}");
    text
}

/// The CLI on a pseudo-terminal that this test answers, with its exit code.
pub(super) fn answered(
    manager: &Manager,
    cwd: &Path,
    args: &[&str],
    prompt: &str,
    answer: &str,
) -> (String, Option<i32>) {
    let size = nix::pty::Winsize {
        ws_row: 24,
        ws_col: 240,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = private_pty(Some(&size));
    let slave = fs::File::from(pty.slave);
    let child = scoped(&manager.root, args)
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave))
        .spawn()
        .unwrap();
    let mut child = crate::owned_child::OwnedChild(child);
    let mut master = fs::File::from(pty.master);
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
    let mut seen = String::new();
    let mut reports = 0;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !terminal_text(&seen).contains(prompt) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "no prompt in {seen:?}");
        if let Ok(bytes) = output.recv_timeout(remaining) {
            seen.push_str(&String::from_utf8_lossy(&bytes));
            // The fixture is the terminal emulator for the shared TUI host.
            let requested = seen.matches("\x1b[6n").count();
            while reports < requested {
                master.write_all(b"\x1b[2;1R").unwrap();
                reports += 1;
            }
        }
    }
    if !prompt.is_empty() {
        master.write_all(format!("{answer}\r").as_bytes()).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.0.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "the CLI did not finish: {seen:?}"
        );
        while let Ok(bytes) = output.try_recv() {
            seen.push_str(&String::from_utf8_lossy(&bytes));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // The reader ends once the CLI's last terminal descriptor closes.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match output.recv_timeout(remaining) {
            Ok(bytes) => seen.push_str(&String::from_utf8_lossy(&bytes)),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("the terminal stayed open after the CLI exited: {seen:?}")
            }
        }
    }
    let code = child.0.wait().unwrap().code();
    (terminal_text(&seen), code)
}

/// Preserve cursor-positioned word gaps in the transcript and reject color overrides.
fn terminal_text(raw: &str) -> String {
    let mut text = String::new();
    let mut chars = raw.chars();
    let (mut row, mut column) = (1usize, 1usize);
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.next() != Some('[') {
                continue;
            }
            let mut sequence = String::new();
            for code in chars.by_ref() {
                sequence.push(code);
                if ('@'..='~').contains(&code) {
                    break;
                }
            }
            if let Some(parameters) = sequence.strip_suffix('H') {
                let mut coordinates = parameters.split(';');
                let next_row = coordinates.next().unwrap().parse().unwrap_or(1);
                let next_column = coordinates.next().unwrap_or("1").parse().unwrap_or(1);
                if next_row != row || next_column < column {
                    text.push('\n');
                    column = 1;
                }
                text.extend(std::iter::repeat_n(' ', next_column.saturating_sub(column)));
                (row, column) = (next_row, next_column);
            }
            if let Some(parameters) = sequence.strip_suffix('m') {
                for code in parameters.split(';').filter_map(|s| s.parse::<u16>().ok()) {
                    assert!(
                        !matches!(code, 30..=38 | 40..=48 | 90..=97 | 100..=107),
                        "NO_COLOR emitted a color override: {sequence}"
                    );
                }
            }
        } else if ch == '\r' {
            column = 1;
        } else {
            text.push(ch);
            if ch == '\n' {
                row += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
    }
    text
}

#[test]
fn a_terminal_removes_several_workspaces_only_after_delete_is_chosen() {
    let mut manager = Manager::new();
    manager.attach();
    let second = manager.project.with_file_name("second-checkout");
    fs::create_dir(&second).unwrap();
    call(
        &manager.root,
        &["workspace", "attach", "second", second.to_str().unwrap()],
    );
    let remove = ["workspace", "remove", "project#acme", "project#second"];
    let prompt = "Remove 2 workspaces?";
    let (declined, code) = answered(&manager, &manager.project, &remove, prompt, "");
    assert_eq!(code, Some(130), "{declined}");
    assert!(declined.contains("Checking 2 workspaces..."), "{declined}");
    assert!(
        declined.trim_end().ends_with("Nothing was deleted."),
        "{declined}"
    );
    let removed = on_terminal(&manager, &manager.project, &remove, prompt, "\x1b[B");
    assert!(removed.contains("2/2 succeeded"), "{removed}");
    assert!(second.exists());
    manager.stop();
}

#[test]
fn a_terminal_reviews_only_removable_workspaces_and_names_every_skip() {
    let mut manager = Manager::new();
    manager.attach();
    let remove = ["workspace", "remove", "absent", "acme"];
    let (result, code) = answered(
        &manager,
        &manager.project,
        &remove,
        "Remove 1 workspace?",
        "\x1b[B",
    );
    assert_eq!(code, Some(1), "{result}");
    assert!(result.contains("[skipped] absent"), "{result}");
    assert!(result.contains("1/2 succeeded"), "{result}");
    assert!(result.contains("[ok] acme"), "{result}");
    assert!(result.contains("[failed] absent"), "{result}");
    manager.stop();
}

#[test]
fn a_terminal_deletes_data_only_after_delete_is_chosen() {
    let mut manager = Manager::new();
    let id = manager.attach()["data"]["workspace"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let data = PathBuf::from(
        call(&manager.root, &["workspace", "show", "-w", &id])["data"]["data_path"]
            .as_str()
            .unwrap(),
    );
    fs::write(data.join("counter"), "42").unwrap();
    let (removal, code) = answered(
        &manager,
        &manager.project,
        &["workspace", "remove", "-w", "project#acme"],
        "Remove project#acme?",
        "",
    );
    assert_eq!(code, Some(130), "{removal}");
    assert!(
        removal.contains("borrowed checkout and branches"),
        "{removal}"
    );
    assert!(data.join("counter").exists());
    // The review summarizes the inventory; Enter alone deletes nothing.
    let (declined, code) = answered(
        &manager,
        &manager.project,
        &["workspace", "data-reset", "-w", "project#acme"],
        "Delete the data of project#acme?",
        "",
    );
    assert_eq!(code, Some(130), "{declined}");
    assert!(declined.contains("data reset  project#acme"), "{declined}");
    assert!(declined.contains("workspace data (1 entry)"), "{declined}");
    assert!(
        declined.contains("Delete the data of project#acme?"),
        "{declined}"
    );
    assert!(
        declined.trim_end().ends_with("Nothing was deleted."),
        "{declined}"
    );
    assert!(data.join("counter").exists());
    // Choosing Delete deletes exactly the inventory that was shown.
    let confirmed = on_terminal(
        &manager,
        &manager.project,
        &["workspace", "data-reset", "-w", "project#acme"],
        "Delete the data of project#acme?",
        "\x1b[B",
    );
    assert!(
        confirmed
            .trim_end()
            .ends_with("ok reset data of project#acme"),
        "{confirmed}"
    );
    assert!(!data.join("counter").exists());
    assert_eq!(
        fs::read_to_string(manager.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    manager.stop();
}

#[test]
fn a_terminal_asks_for_a_path_only_when_the_name_needs_one() {
    let mut manager = Manager::new();
    let project = manager.project.clone();
    fs::write(project.join("tracked"), "committed\n").unwrap();
    git(&project, &["init", "-b", "main"]);
    git(&project, &["add", "."]);
    git(&project, &["commit", "-m", "fixture"]);
    let parent = project.parent().unwrap().to_path_buf();
    // A plain name accepts the default without reading any input.
    let accepted = on_terminal(
        &manager,
        &project,
        &["workspace", "create", "feature", "--from", "HEAD"],
        "",
        "",
    );
    assert!(!accepted.contains("Checkout path"), "{accepted}");
    assert!(
        accepted.contains("ok created project#feature"),
        "{accepted}"
    );
    assert!(parent.join("project-feature/tracked").exists());
    // A branch-style name needs a path, relative to the current directory.
    let typed = on_terminal(
        &manager,
        &parent,
        &[
            "--project",
            project.to_str().unwrap(),
            "workspace",
            "create",
            "review/topic",
            "--from",
            "HEAD",
        ],
        "Checkout path",
        "elsewhere",
    );
    assert!(typed.contains("ok created project#review/topic"), "{typed}");
    assert!(parent.join("elsewhere/tracked").exists());
    assert!(!parent.join("project-review").exists());
    // --path never asks.
    let (given, code) = text(
        &manager,
        &project,
        &[
            "workspace",
            "create",
            "given",
            "--from",
            "HEAD",
            "--path",
            parent.join("given").to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{given}");
    assert!(parent.join("given/tracked").exists());
    manager.stop();
}
