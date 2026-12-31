//! Ownership conflicts, interrupted writes and recovery.
use super::*;

#[test]
fn install_repeat_relocate_and_remove_preserve_other_servers_and_comments() {
    let (_temp, mut context) = fixture();
    let path = context.root.join("opencode.jsonc");
    fs::write(&path, "{\n // user comment\n \"mcp\": {\"other\": {\"url\": \"https://example.com/mcp\"},},\n \"setting\": true,\n}\n").unwrap();
    prepare(&context, &options(&["opencode"]))
        .unwrap()
        .apply()
        .unwrap();
    let installed = fs::read_to_string(&path).unwrap();
    assert!(installed.contains("// user comment"));
    assert!(installed.contains("\"other\": {\"url\": \"https://example.com/mcp\"}"));
    // A shareable project file names the command, not this user's paths.
    assert!(installed.contains("\"acme\""));
    assert!(!installed.contains("Program Files"));
    assert!(!installed.contains("cwd"));
    prepare(&context, &options(&["opencode"]))
        .unwrap()
        .apply()
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), installed);
    // Relocating the install leaves project files as they are.
    context.program = context.home.join("new acme");
    prepare(&context, &options(&["opencode"]))
        .unwrap()
        .apply()
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), installed);
    // User files keep the absolute install path and follow a relocation.
    let mut user = options(&["codex"]);
    user.scope = Scope::User;
    prepare(&context, &user).unwrap().apply().unwrap();
    let user_file = fs::read_to_string(context.home.join(".codex/config.toml")).unwrap();
    assert!(user_file.contains("new acme"));
    let mut remove = options(&["opencode"]);
    remove.remove = true;
    prepare(&context, &remove).unwrap().apply().unwrap();
    let removed = fs::read_to_string(&path).unwrap();
    assert!(!removed.contains("acme"));
    assert!(removed.contains("// user comment"));
    assert!(removed.contains("\"setting\": true"));
    prepare(&context, &remove).unwrap().apply().unwrap();
}

#[test]
fn project_scope_from_home_or_above_writes_nothing() {
    let (_temp, mut context) = fixture();
    let home = context.home.clone();
    for root in [home.clone(), home.parent().unwrap().to_path_buf()] {
        context.root = root;
        for agent in ["codex", "gemini", "cursor", "claude"] {
            assert!(prepare(&context, &options(&[agent])).is_err(), "{agent}");
        }
    }
    assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
    assert!(!context.state.exists());
    // User scope from home stays available.
    let mut user = options(&["codex"]);
    user.scope = Scope::User;
    prepare(&context, &user).unwrap().apply().unwrap();
    assert!(home.join(".codex/config.toml").is_file());
}

#[test]
fn user_settings_keep_their_own_ledger_when_the_project_contains_home() {
    let (_temp, mut context) = fixture();
    context.root = context.home.parent().unwrap().to_path_buf();
    let policy = SetupPolicy {
        project_ledger_dir: Some(".acme/local/agent-setup"),
        ..SetupPolicy::DEFAULT
    };
    let mut user = options(&["codex"]);
    user.scope = Scope::User;
    let plan = prepare_with_policy(&context, &user, policy).unwrap();
    assert!(!plan.uses_project_ledgers());
    plan.apply().unwrap();
    assert!(!context.root.join(".acme/local/agent-setup").exists());
    assert!(!prepare(&context, &user).unwrap().has_changes());
}

#[test]
fn all_selected_files_are_validated_before_writes() {
    let (_temp, context) = fixture();
    fs::create_dir(context.root.join(".codex")).unwrap();
    fs::write(context.root.join(".codex/config.toml"), "not valid [toml").unwrap();
    assert!(prepare(&context, &options(&["claude", "codex"])).is_err());
    assert!(!context.root.join(".mcp.json").exists());
    assert!(!context.state.exists());
}

#[test]
fn ownership_conflicts_and_concurrent_review_changes_are_refused() {
    let (_temp, context) = fixture();
    let path = context.root.join(".mcp.json");
    fs::write(&path, "{\"mcpServers\":{\"acme\":{\"command\":\"mine\"}}}").unwrap();
    assert!(matches!(
        prepare(&context, &options(&["claude"])),
        Err(Error::Conflict(_))
    ));
    fs::write(&path, "{}").unwrap();
    let plan = prepare(&context, &options(&["claude"])).unwrap();
    fs::write(&path, "{\"concurrent\":true}").unwrap();
    assert!(matches!(plan.apply(), Err(Error::Conflict(_))));
    assert_eq!(fs::read_to_string(&path).unwrap(), "{\"concurrent\":true}");
    let retry = prepare(&context, &options(&["claude"])).unwrap();
    assert!(retry.requires_confirmation());
    retry.apply().unwrap();
    let source = fs::read_to_string(&path)
        .unwrap()
        .replace("serve", "changed");
    fs::write(&path, &source).unwrap();
    assert!(matches!(
        prepare(&context, &options(&["claude"])),
        Err(Error::Conflict(_))
    ));
    let mut remove = options(&["claude"]);
    remove.remove = true;
    assert!(prepare(&context, &remove).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
}

#[test]
fn staged_replacement_refuses_destinations_edited_after_preparation() {
    let (_temp, context) = fixture();
    let path = context.root.join(".mcp.json");
    fs::write(&path, "{}").unwrap();
    let staged = storage::stage(&path, "{\"mcpServers\":{}}", false).unwrap();
    fs::write(&path, "{\"concurrent\":true}").unwrap();
    assert!(staged.replace(Some("{}")).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "{\"concurrent\":true}");
    let created = context.root.join(".cursor.json");
    let staged = storage::stage(&created, "{}", false).unwrap();
    fs::write(&created, "{\"concurrent\":true}").unwrap();
    assert!(staged.replace(None).is_err());
    assert_eq!(
        fs::read_to_string(&created).unwrap(),
        "{\"concurrent\":true}"
    );
    assert_eq!(fs::read_dir(&context.root).unwrap().count(), 2);
    storage::stage(&path, "{}", false)
        .unwrap()
        .replace(Some("{\"concurrent\":true}"))
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
}

#[test]
fn missing_owned_entry_is_repaired_and_shared_surfaces_are_deduplicated() {
    let (_temp, context) = fixture();
    let options = options(&["claude", "copilot-cli", "claude"]);
    let plan = prepare(&context, &options).unwrap();
    assert_eq!(plan.review()["registrations"].as_array().unwrap().len(), 1);
    plan.apply().unwrap();
    fs::write(context.root.join(".mcp.json"), "{\"user\":true}").unwrap();
    let repair = prepare(&context, &options).unwrap();
    assert!(!repair.requires_confirmation());
    repair.apply().unwrap();
    let text = fs::read_to_string(context.root.join(".mcp.json")).unwrap();
    assert!(text.contains("\"user\":true"));
    assert!(text.contains("acme"));
}

#[test]
fn partial_write_repair_preserves_the_reviewed_entry() {
    let (_temp, context) = fixture();
    let plan = prepare(&context, &options(&["claude"])).unwrap();
    let review = plan.review();
    let path = context.root.join(".mcp.json");
    let identity = storage::identity(&path);
    let ledger = context.state.join("acme").join(format!("{identity}.json"));
    let record = storage::Record {
        version: 1,
        path: path.clone(),
        product: "acme".into(),
        previous: None,
        desired: Some(review["registrations"][0]["entry"].clone()),
        pending: true,
    };
    storage::write(
        &ledger,
        &serde_json::to_string(&record).unwrap(),
        true,
        None,
    )
    .unwrap();
    prepare(&context, &options(&["claude"]))
        .unwrap()
        .apply()
        .unwrap();
    assert!(path.exists());
    let record: storage::Record =
        serde_json::from_str(&fs::read_to_string(ledger).unwrap()).unwrap();
    assert!(!record.pending);
    assert_eq!(record.desired, record.previous);
}

#[test]
fn unchanged_setup_checks_inputs_under_the_destination_lock() {
    let (_temp, context) = fixture();
    let options = options(&["claude"]);
    prepare(&context, &options).unwrap().apply().unwrap();
    let plan = prepare(&context, &options).unwrap();
    let path = context.root.join(".mcp.json");
    let lock = storage::lock(&context.state, &storage::identity(&path)).unwrap();
    assert!(matches!(plan.apply(), Err(Error::Conflict(_))));
    drop(lock);
    let result = prepare(&context, &options).unwrap().apply().unwrap();
    assert_eq!(result["status"], "unchanged");
    assert_eq!(result["registration_verified"], true);
    assert_eq!(result["configuration_written"], false);
}

#[test]
fn publication_failure_reports_completed_and_pending_agents() {
    let (_temp, context) = fixture();
    let path = context.root.join(".qwen/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Valid input fits the read budget; adding the server exceeds the write budget.
    fs::write(
        &path,
        format!(
            "{{\"padding\":\"{}\"}}",
            "x".repeat(usize::try_from(storage::LIMIT).unwrap() - 32)
        ),
    )
    .unwrap();
    let error = prepare(&context, &options(&["claude", "qwen"]))
        .unwrap()
        .apply()
        .unwrap_err();
    let Error::Partial {
        completed,
        pending,
        source,
    } = error
    else {
        panic!("Expected a partial publication failure")
    };
    assert_eq!(completed, ["claude", "copilot-cli"]);
    assert_eq!(pending, ["qwen"]);
    assert!(matches!(*source, Error::Invalid(_)));
    assert!(
        fs::read_to_string(context.root.join(".mcp.json"))
            .unwrap()
            .contains("acme")
    );
    assert!(!fs::read_to_string(path).unwrap().contains("acme"));
}

#[cfg(unix)]
#[test]
fn linked_destinations_refuse_and_existing_file_modes_survive() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let (_temp, context) = fixture();
    symlink(&context.home, context.root.join(".qwen")).unwrap();
    assert!(prepare(&context, &options(&["qwen"])).is_err());
    let path = context.root.join(".mcp.json");
    fs::write(&path, "{}").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    prepare(&context, &options(&["claude"]))
        .unwrap()
        .apply()
        .unwrap();
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[cfg(unix)]
#[test]
fn special_settings_files_are_refused_without_blocking() {
    let (_temp, context) = fixture();
    let path = context.root.join(".qwen/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut preview = options(&["qwen"]);
        preview.dry_run = true;
        let _ = sender.send(run(&context, preview, true).is_err());
    });
    // A regression blocks in open; the deadline only bounds that hang.
    assert_eq!(
        receiver.recv_timeout(std::time::Duration::from_secs(10)),
        Ok(true)
    );
}

#[test]
fn removal_of_an_already_missing_file_clears_ownership_without_recreating_it() {
    let (_temp, context) = fixture();
    let selected = options(&["claude"]);
    prepare(&context, &selected).unwrap().apply().unwrap();
    let path = context.root.join(".mcp.json");
    let ledger = context
        .state
        .join("acme")
        .join(format!("{}.json", storage::identity(&path)));
    assert!(ledger.exists());
    fs::remove_file(&path).unwrap();
    let mut remove = selected;
    remove.remove = true;
    prepare(&context, &remove).unwrap().apply().unwrap();
    assert!(!path.exists());
    assert!(!ledger.exists());
}
