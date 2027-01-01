use super::*;
use serde_json::json;
use std::fs;

fn roots(names: &[&str]) -> Roots {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn checkout() -> (assert_fs::TempDir, PathBuf) {
    let temp = assert_fs::TempDir::new().expect("a temporary folder");
    let path = temp.path().canonicalize().expect("a canonical path");
    (temp, path)
}

fn claude_settings(checkout: &Path, directories: &[&str]) {
    fs::create_dir_all(checkout.join(".claude")).expect("the settings folder");
    fs::write(
        checkout.join(".claude/settings.local.json"),
        json!({"theme":"dark","permissions":{"additionalDirectories":directories}}).to_string(),
    )
    .expect("write the settings");
}

fn present(checkout: &Path) -> Vec<String> {
    let source = fs::read_to_string(checkout.join(".claude/settings.local.json")).ok();
    let claude = access::destination("claude").expect("Claude Code's destination");
    access::present(claude, source.as_deref()).expect("readable settings")
}

fn no_roots() -> Vec<String> {
    Vec::new()
}

fn owned(checkout: &Path, agents: &[(&str, &[&str])]) {
    write(
        checkout,
        &Receipt {
            version: VERSION,
            agents: agents
                .iter()
                .map(|(agent, names)| ((*agent).to_owned(), roots(names)))
                .collect(),
        },
    )
    .expect("write the receipt");
}

#[test]
fn shield_takes_over_and_hub_withdraws_only_its_own_entries() {
    let (_temp, checkout) = checkout();
    fs::create_dir_all(checkout.join(".shield")).unwrap();
    fs::write(checkout.join(".shield/config.yml"), "schema_version: 2\n").unwrap();
    claude_settings(&checkout, &["/acme/user", "/acme/sibling"]);
    owned(&checkout, &[("claude", &["/acme/sibling"])]);
    let report = reconcile(&checkout, &checkout);
    assert_eq!(report.publisher, Publisher::Shield);
    assert_eq!(report.changed, ["claude"]);
    assert_eq!(report.errors, BTreeMap::new());
    assert_eq!(present(&checkout), ["/acme/user"]);
    assert_eq!(read(&checkout).unwrap().agents, BTreeMap::new());
    // Settings other than the member stay as written.
    assert!(
        fs::read_to_string(checkout.join(".claude/settings.local.json"))
            .unwrap()
            .contains("dark")
    );
    // Repeating changes nothing.
    let again = reconcile(&checkout, &checkout);
    assert!(again.changed.is_empty() && again.errors.is_empty());
}

#[test]
fn hub_withdraws_grants_for_members_that_are_gone_and_reports_restarts() {
    let (_temp, checkout) = checkout();
    fs::create_dir_all(checkout.join(".codex")).unwrap();
    fs::write(
        checkout.join(".codex/config.toml"),
        "model = 'acme'\n[sandbox_workspace_write]\nwritable_roots = ['/acme/user', '/acme/removed']\n",
    )
    .unwrap();
    owned(&checkout, &[("codex", &["/acme/removed"])]);
    // No per-user record lists this folder, so it has no members.
    let report = reconcile(&checkout, &checkout);
    assert_eq!(report.publisher, Publisher::Hub);
    assert_eq!(report.changed, ["codex"]);
    assert_eq!(report.restart, ["codex"]);
    let source = fs::read_to_string(checkout.join(".codex/config.toml")).unwrap();
    assert!(source.contains("/acme/user") && !source.contains("/acme/removed"));
    assert!(source.contains("model = 'acme'"));
    assert_eq!(read(&checkout).unwrap().agents, BTreeMap::new());
}

#[test]
fn malformed_settings_are_reported_and_ownership_is_kept() {
    let (_temp, checkout) = checkout();
    fs::create_dir_all(checkout.join(".claude")).unwrap();
    fs::write(
        checkout.join(".claude/settings.local.json"),
        r#"{"permissions":{"additionalDirectories":"/acme/x"}}"#,
    )
    .unwrap();
    owned(&checkout, &[("claude", &["/acme/sibling"])]);
    let report = reconcile(&checkout, &checkout);
    assert_eq!(report.changed, no_roots());
    let error = &report.errors["claude"];
    assert!(error.contains(".claude/settings.local.json") && error.contains("hub setup"));
    assert_eq!(
        read(&checkout).unwrap().agents["claude"],
        roots(&["/acme/sibling"])
    );
}

#[test]
fn an_unreadable_receipt_changes_nothing_and_names_the_recovery() {
    let (_temp, checkout) = checkout();
    claude_settings(&checkout, &["/acme/sibling"]);
    owned(&checkout, &[]);
    // Corrupt content names the file to remove; a newer format names the
    // upgrade, since removing it would abandon the ownership it records.
    for (content, recovery) in [
        (r#"{"version":"#, "remove"),
        (r#"{"version":9}"#, "Update Hub"),
    ] {
        fs::write(checkout.join(receipt_path()), content).unwrap();
        let report = reconcile(&checkout, &checkout);
        assert_eq!(report.changed, no_roots());
        let error = &report.errors["hub"];
        assert!(error.contains(recovery), "{error}");
        assert_eq!(present(&checkout), ["/acme/sibling"]);
        assert_eq!(
            fs::read_to_string(checkout.join(receipt_path())).unwrap(),
            content
        );
    }
}

/// A run claims the roots it is about to add before writing settings, and
/// never a root already there, so an interruption between the two writes
/// leaves nothing unowned and adopts nothing of the user's.
#[test]
fn roots_are_claimed_before_they_are_added_and_never_adopted() {
    let (_temp, checkout) = checkout();
    claude_settings(&checkout, &["/acme/user"]);
    let selected = BTreeMap::from([("claude".to_owned(), roots(&["/acme/user", "/acme/sibling"]))]);
    let intent = intended(&checkout, &BTreeMap::new(), &selected);
    assert_eq!(intent["claude"], roots(&["/acme/sibling"]));
    // Interrupted after the settings write: the claim and the entry remain.
    claude_settings(&checkout, &["/acme/user", "/acme/sibling"]);
    owned(&checkout, &[("claude", &["/acme/sibling"])]);
    // The member is gone by the next run, which withdraws only Hub's entry.
    let report = reconcile(&checkout, &checkout);
    assert_eq!(report.changed, ["claude"]);
    assert_eq!(present(&checkout), ["/acme/user"]);
    assert_eq!(read(&checkout).unwrap().agents, BTreeMap::new());
}

fn git(checkout: &Path, arguments: &[&str]) {
    let status = std::process::Command::new("git")
        .args(arguments)
        .current_dir(checkout)
        .status()
        .expect("run git");
    assert!(status.success(), "git {arguments:?}");
}

/// Grants name folders on this computer, so they go only into settings files
/// Git ignores; a file Git would commit, untracked or tracked, is skipped
/// with the step that lets Hub write it.
fn granted(checkout: &Path, selected: BTreeMap<String, Roots>) -> Selection {
    let files: Vec<&str> = access::DESTINATIONS.iter().map(|d| d.file).collect();
    let ignored = crate::execution::secrets::ignored_project_paths(checkout, &files);
    uncommitted(&ignored, selected)
}

#[test]
fn grants_go_only_into_settings_files_git_ignores() {
    let (_outside, outside) = checkout();
    let (_temp, checkout) = checkout();
    git(&checkout, &["init", "--quiet"]);
    fs::write(
        checkout.join(".gitignore"),
        ".claude/settings.local.json\n.gemini/\n",
    )
    .unwrap();
    let selected: BTreeMap<String, Roots> = ["claude", "codex", "gemini"]
        .into_iter()
        .map(|agent| (agent.to_owned(), roots(&["/acme/sibling"])))
        .collect();
    let selection = granted(&checkout, selected.clone());
    assert_eq!(
        selection.grants.keys().collect::<Vec<_>>(),
        ["claude", "gemini"]
    );
    // The same checkout reached through a symlink gets the same answer.
    #[cfg(unix)]
    {
        let link = outside.join("acme-link");
        std::os::unix::fs::symlink(&checkout, &link).unwrap();
        assert_eq!(
            granted(&link, selected.clone())
                .grants
                .keys()
                .collect::<Vec<_>>(),
            ["claude", "gemini"]
        );
    }
    assert_eq!(selection.skipped.keys().collect::<Vec<_>>(), ["codex"]);
    let step = &selection.skipped["codex"];
    assert!(
        step.contains(".codex/config.toml") && step.contains("hub setup"),
        "{step}"
    );

    // A tracked file is committed even where an ignore pattern matches it.
    claude_settings(&checkout, &[]);
    git(
        &checkout,
        &["add", "--force", ".claude/settings.local.json"],
    );
    let selection = granted(&checkout, selected);
    assert_eq!(selection.grants.keys().collect::<Vec<_>>(), ["gemini"]);
    assert_eq!(
        selection.skipped.keys().collect::<Vec<_>>(),
        ["claude", "codex"]
    );

    // A folder outside any Git work tree can't tell, so it gets nothing.
    let selection = granted(
        &outside,
        BTreeMap::from([("claude".to_owned(), roots(&["/acme/sibling"]))]),
    );
    assert!(selection.grants.is_empty());
}

/// Where Shield publishes, a launch hands a membership change to Shield's
/// setup and records it once applied, so an unchanged membership runs no
/// setup and a refused one is retried.
#[test]
fn shield_setup_runs_at_launch_only_when_membership_changed() {
    let (_other, other) = checkout();
    let (_temp, checkout) = checkout();
    let setups = std::cell::Cell::new(0);
    let applied = || {
        setups.set(setups.get() + 1);
        Some(Ok(()))
    };
    // No membership was handed over yet: Shield's setup runs and is recorded.
    hand_over(&checkout, &checkout, applied).unwrap();
    assert_eq!(setups.get(), 1);
    let recorded = fs::read_to_string(checkout.join(handover_path())).unwrap();
    // The same membership again: nothing to hand over.
    hand_over(&checkout, &checkout, applied).unwrap();
    assert_eq!(setups.get(), 1);

    // The project's workspaces changed since the last handover.
    let stale = Handover {
        version: VERSION,
        members: "acme-earlier".into(),
    };
    fs::write(
        checkout.join(handover_path()),
        serde_json::to_vec(&stale).unwrap(),
    )
    .unwrap();
    // Shield refuses (a person must review): the error carries Shield's step
    // and nothing is recorded, so the next launch retries.
    let refused = hand_over(&checkout, &checkout, || {
        Some(Err("run shield --project /acme setup".into()))
    })
    .unwrap_err();
    assert!(refused.contains("shield"), "{refused}");
    assert_eq!(
        fs::read(checkout.join(handover_path())).unwrap(),
        serde_json::to_vec(&stale).unwrap()
    );
    hand_over(&checkout, &checkout, applied).unwrap();
    assert_eq!(setups.get(), 2);
    assert_eq!(
        fs::read_to_string(checkout.join(handover_path())).unwrap(),
        recorded
    );

    // Without Shield detected there, nothing runs and nothing is recorded.
    hand_over(&other, &other, || None).unwrap();
    assert!(!other.join(handover_path()).exists());
}

#[test]
fn another_process_reconciling_the_checkout_is_not_interleaved() {
    let (_temp, checkout) = checkout();
    claude_settings(&checkout, &["/acme/sibling"]);
    owned(&checkout, &[("claude", &["/acme/sibling"])]);
    let held = mcp_project::try_lease(&checkout, Path::new(LOCK))
        .unwrap()
        .unwrap();
    // A run that finds the lock held waits for it, then applies the
    // membership it reads under the lock, instead of giving up.
    let waiting = std::thread::spawn({
        let checkout = checkout.clone();
        move || reconcile(&checkout, &checkout)
    });
    assert_eq!(present(&checkout), ["/acme/sibling"]);
    drop(held);
    let report = waiting.join().unwrap();
    assert_eq!(report.errors, BTreeMap::new());
    assert_eq!(report.changed, ["claude"]);
    assert_eq!(present(&checkout), no_roots());
}

#[test]
fn background_reconciliation_coalesces_and_skips_removed_checkouts() {
    let (_temp, root) = checkout();
    let project = root.join("acme");
    let kept = root.join("acme-kept");
    let missing = root.join("acme-missing");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&kept).unwrap();
    claude_settings(&kept, &["/acme/sibling"]);
    owned(&kept, &[("claude", &["/acme/sibling"])]);
    reconcile_in_background(project.clone(), vec![kept.clone(), missing.clone()]);
    reconcile_in_background(project.clone(), vec![kept.clone(), missing]);
    finish_background();
    assert_eq!(present(&kept), no_roots());
}
