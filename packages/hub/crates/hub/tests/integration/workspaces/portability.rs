//! A project and its sibling workspaces are their files: renaming, moving or
//! copying them needs no follow-up command, and nothing Hub writes records
//! where they are.

use super::{mcp::Client, short_parent};
use assert_fs::TempDir;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Hub run in `cwd` with test-owned per-user endpoints in `user`.
fn run(user: &Path, cwd: &Path, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
        .current_dir(cwd)
        .env("HUB_TEST_USER_DIR", user)
        .arg("--json")
        .args(args)
        .output()
        .expect("run Hub fixture client");
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "Hub {args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn ok(user: &Path, cwd: &Path, args: &[&str]) -> Value {
    let value = run(user, cwd, args);
    assert_eq!(value["ok"], true, "Hub {args:?}: {value}");
    value["data"].clone()
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir(to).unwrap();
    fs::set_permissions(to, fs::metadata(from).unwrap().permissions()).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            copy_tree(&entry.path(), &target);
        } else if kind.is_file() {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Every file under `folder`'s `.hub/local/` other than lock files.
fn written(folder: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            written(&path, files);
        } else if path.extension().is_none_or(|ext| ext != "lock") {
            files.push(path);
        }
    }
}

/// No file Hub wrote in the group names where the group is or a native
/// identity of a folder in it.
fn assert_portable(group: &Path, folders: &[&Path]) {
    let mut files = Vec::new();
    for folder in folders {
        written(&folder.join(".hub/local"), &mut files);
    }
    assert_ne!(files, [] as [PathBuf; 0]);
    let location = group.to_str().unwrap();
    for file in files {
        let text = String::from_utf8_lossy(&fs::read(&file).unwrap()).into_owned();
        assert!(
            !text.contains(location),
            "{} names the group location",
            file.display()
        );
        assert!(
            !text.contains("\"volume\"") && !text.contains("\"inode\":1"),
            "{} records a native identity",
            file.display()
        );
    }
}

struct Fixture {
    _temp: TempDir,
    user: PathBuf,
    /// The folder holding the project and its sibling checkout.
    group: PathBuf,
    workspace: String,
}

/// `group/acme` with a sibling workspace attached at `group/acme-feature`
/// and a saved task.
fn group() -> Fixture {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let base = temp.path().canonicalize().unwrap();
    let user = base.join("u");
    let group = base.join("group");
    let project = group.join("acme");
    let feature = group.join("acme-feature");
    fs::create_dir_all(project.join(".hub")).unwrap();
    fs::create_dir_all(&feature).unwrap();
    ok(
        &user,
        &project,
        &["workspace", "attach", "feature", feature.to_str().unwrap()],
    );
    let workspace = feature_of(&ok(&user, &project, &["workspace", "list"]))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(
        &user,
        &feature,
        &[
            "task",
            "update",
            "-w",
            "feature",
            "--if-revision",
            "0",
            "--goal",
            "Keep portable work",
        ],
    );
    Fixture {
        _temp: temp,
        user,
        group,
        workspace,
    }
}

fn feature_of(listed: &Value) -> &Value {
    listed["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["name"] == "feature")
        .unwrap()
}

/// The feature workspace's saved goal, read from `cwd`.
fn goal(user: &Path, cwd: &Path) -> Value {
    fn find(value: &Value) -> Option<Value> {
        match value {
            Value::Object(object) => object
                .get("goal")
                .filter(|goal| goal.is_string())
                .cloned()
                .or_else(|| object.values().find_map(find)),
            Value::Array(items) => items.iter().find_map(find),
            _ => None,
        }
    }
    let shown = ok(
        user,
        cwd,
        &[
            "task",
            "show",
            "--workspace",
            "feature",
            "--section",
            "summary",
        ],
    );
    find(&shown).unwrap_or_else(|| panic!("no goal in {shown}"))
}

#[test]
fn renaming_or_moving_a_project_with_its_siblings_needs_no_follow_up() {
    let g = group();
    assert_portable(
        &g.group,
        &[&g.group.join("acme"), &g.group.join("acme-feature")],
    );
    let elsewhere = g.group.with_file_name("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let moved = elsewhere.join("renamed group");
    fs::rename(&g.group, &moved).unwrap();
    for cwd in [moved.join("acme"), moved.join("acme-feature")] {
        let listed = ok(&g.user, &cwd, &["workspace", "list"]);
        assert!(listed["diagnostics"].is_null(), "{listed}");
        assert_eq!(feature_of(&listed)["id"], g.workspace);
        assert_eq!(goal(&g.user, &cwd), "Keep portable work");
    }
    ok(
        &g.user,
        &moved.join("acme-feature"),
        &[
            "task",
            "update",
            "-w",
            "feature",
            "--if-revision",
            "1",
            "--goal",
            "Moved work",
        ],
    );
    assert_eq!(goal(&g.user, &moved.join("acme")), "Moved work");
    assert_portable(&moved, &[&moved.join("acme"), &moved.join("acme-feature")]);
}

#[test]
fn a_recursive_copy_of_the_group_is_independent_through_cli_and_mcp() {
    let g = group();
    let copy = g.group.with_file_name("copy");
    copy_tree(&g.group, &copy);
    ok(
        &g.user,
        &copy.join("acme-feature"),
        &[
            "task",
            "update",
            "-w",
            "feature",
            "--if-revision",
            "1",
            "--goal",
            "Copied work",
        ],
    );
    assert_eq!(goal(&g.user, &copy.join("acme")), "Copied work");
    assert_eq!(goal(&g.user, &g.group.join("acme")), "Keep portable work");
    let state = copy.join("acme/.hub/local/state");
    let mut client = Client::start(&state, &copy.join("acme-feature"), json!({}));
    let listed = client.call("workspace_list", json!({}));
    assert_eq!(listed["ok"], true, "{listed}");
    let checkout = feature_of(&listed["data"])["checkout"].clone();
    assert!(
        checkout
            .as_str()
            .is_none_or(|path| path.starts_with(copy.to_str().unwrap())),
        "{checkout}"
    );
    assert!(client.close().success());
    assert_portable(&copy, &[&copy.join("acme"), &copy.join("acme-feature")]);
    assert_portable(
        &g.group,
        &[&g.group.join("acme"), &g.group.join("acme-feature")],
    );
}

#[test]
fn moving_only_one_side_names_the_relative_link_that_no_longer_resolves() {
    let g = group();
    let alone = g.group.with_file_name("alone");
    fs::create_dir(&alone).unwrap();
    fs::rename(g.group.join("acme"), alone.join("acme")).unwrap();
    let refused = run(
        &g.user,
        &g.group.join("acme-feature"),
        &["workspace", "list"],
    );
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["error"]["code"], "project_missing", "{refused}");
    assert_eq!(refused["error"]["context"]["link"], "../acme");
    let doctor = ok(&g.user, &alone.join("acme"), &["doctor"]);
    let resources = doctor.to_string();
    assert!(resources.contains("path_missing"), "{doctor}");
    assert!(resources.contains("../acme-feature"), "{doctor}");
    // Moving the project back beside its sibling restores everything.
    fs::rename(alone.join("acme"), g.group.join("acme")).unwrap();
    assert_eq!(
        goal(&g.user, &g.group.join("acme-feature")),
        "Keep portable work"
    );
}

#[test]
fn attaching_a_moved_checkout_by_its_workspace_name_updates_the_saved_path() {
    let g = group();
    let project = g.group.join("acme");
    let moved = project.join("worktrees/feature");
    let original = g.group.join("acme-feature");
    fs::create_dir(project.join("worktrees")).unwrap();
    copy_tree(&original, &moved);
    let path = moved.to_str().unwrap();
    let copied = run(&g.user, &project, &["workspace", "attach", "feature", path]);
    assert_eq!(copied["error"]["code"], "checkout_bound", "{copied}");
    fs::remove_dir_all(&moved).unwrap();
    fs::rename(&original, &moved).unwrap();
    let refused = run(&g.user, &project, &["workspace", "attach", "other", path]);
    assert_eq!(refused["error"]["code"], "checkout_moved", "{refused}");
    assert_eq!(refused["error"]["context"]["workspace"], "feature");
    let attached = ok(&g.user, &project, &["workspace", "attach", "feature", path]);
    assert_eq!(attached["workspace"]["id"], g.workspace, "{attached}");
    for cwd in [&project, &moved] {
        let listed = ok(&g.user, cwd, &["workspace", "list"]);
        assert!(listed["diagnostics"].is_null(), "{listed}");
        assert_eq!(feature_of(&listed)["id"], g.workspace);
        assert_eq!(goal(&g.user, cwd), "Keep portable work");
    }
    // The next manager reads the saved path from disk.
    ok(&g.user, &project, &["manager", "stop"]);
    let shown = ok(&g.user, &moved, &["workspace", "show", "-w", "feature"]);
    assert_eq!(shown["checkout"]["path"], json!(moved), "{shown}");
}

#[test]
fn attaching_a_moved_created_checkout_says_to_move_it_back() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let base = temp.path().canonicalize().unwrap();
    let user = base.join("u");
    let project = base.join("acme");
    fs::create_dir_all(project.join(".hub")).unwrap();
    super::git::git(&project, &["init", "-b", "main"]);
    fs::write(project.join(".gitignore"), ".hub/local/\n").unwrap();
    super::git::git(&project, &["add", "."]);
    super::git::git(&project, &["commit", "-m", "fixture"]);
    let created = base.join("acme-feature");
    let (from, to) = (
        created.to_str().unwrap().to_owned(),
        base.join("acme-moved").to_str().unwrap().to_owned(),
    );
    settled(
        &user,
        &project,
        &[
            "workspace",
            "create",
            "feature",
            "--from",
            "HEAD",
            "--path",
            &from,
        ],
    );
    super::git::git(&project, &["worktree", "move", &from, &to]);
    let refused = run(&user, &project, &["workspace", "attach", "feature", &to]);
    assert_eq!(refused["error"]["code"], "checkout_moved", "{refused}");
    assert_eq!(
        refused["error"]["context"]["saved_checkout"],
        json!(created)
    );
    super::git::git(&project, &["worktree", "move", &to, &from]);
    let listed = ok(&user, &project, &["workspace", "list"]);
    assert!(listed["diagnostics"].is_null(), "{listed}");
    ok(&user, &project, &["manager", "stop"]);
}

/// Runs `args` until its operation settles, as `workspace create` can return
/// a pending handle.
fn settled(user: &Path, cwd: &Path, args: &[&str]) -> Value {
    let mut value = run(user, cwd, args);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while matches!(
        value["data"]["operation"]["phase"].as_str(),
        Some("accepted" | "effect_pending")
    ) {
        assert!(std::time::Instant::now() < deadline, "{value}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        let id = value["data"]["operation"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        value = run(user, cwd, &["operation", "show", &id]);
    }
    assert_eq!(value["ok"], true, "{value}");
    value
}

#[test]
fn a_git_worktree_moved_with_its_project_keeps_working_for_git_and_hub() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let base = temp.path().canonicalize().unwrap();
    let user = base.join("u");
    let group = base.join("group");
    let project = group.join("acme");
    fs::create_dir_all(project.join(".hub")).unwrap();
    super::git::git(&project, &["init", "-b", "main"]);
    fs::write(project.join(".gitignore"), ".hub/local/\n").unwrap();
    fs::write(project.join("tracked"), "committed\n").unwrap();
    super::git::git(&project, &["add", "."]);
    super::git::git(&project, &["commit", "-m", "fixture"]);
    let destination = group.join("acme-feature");
    settled(
        &user,
        &project,
        &[
            "workspace",
            "create",
            "feature",
            "--from",
            "HEAD",
            "--path",
            destination.to_str().unwrap(),
            "--branch",
            "feature",
        ],
    );
    ok(&user, &project, &["manager", "stop"]);
    let moved = base.join("elsewhere");
    fs::rename(&group, &moved).unwrap();
    let worktree = moved.join("acme-feature");
    assert_eq!(super::git::git(&worktree, &["status", "--porcelain"]), "");
    assert_eq!(
        Path::new(&super::git::git(
            &worktree,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"]
        )),
        moved.join("acme/.git")
    );
    // Git's own links are relative, so the moved group needs no `worktree repair`.
    let gitfile = fs::read_to_string(worktree.join(".git")).unwrap();
    assert!(!gitfile.contains(base.to_str().unwrap()), "{gitfile}");
    let status = ok(&user, &worktree, &["workspace", "show", "-w", "feature"]);
    assert_ne!(status["state"], "recovery_required", "{status}");
    assert_eq!(status["checkout"]["path"], json!(worktree), "{status}");
    assert_eq!(status["copy_source"], json!(moved.join("acme")), "{status}");
    assert_eq!(status["base_selection"]["git"]["freshness"], "local");
    assert_eq!(
        status["git_receipt"]["common"]["path"],
        json!(moved.join("acme/.git"))
    );
    ok(&user, &moved.join("acme"), &["manager", "stop"]);
    assert_portable(&moved, &[&moved.join("acme"), &worktree]);
}
