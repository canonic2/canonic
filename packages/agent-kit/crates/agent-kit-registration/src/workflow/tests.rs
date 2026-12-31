//! Work-count regressions for inspection, preparation and unchanged publication.
use super::ownership::ledger;
use super::*;
use crate::{Tool, document::edits};
use serde_json::json;
use std::{collections::BTreeMap, fmt::Write as _, fs};

/// Large unrelated JSON, TOML and YAML user configuration, plus Claude
/// permission rules, with Acme already installed in each.
fn installed(prompt_hook: Option<Value>) -> (tempfile::TempDir, Context, Options, Vec<PathBuf>) {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let context = Context {
        product: "acme".into(),
        program: base.join("acme"),
        arguments: vec!["mcp".into(), "serve".into()],
        launch_command: None,
        check_arguments: Vec::new(),
        root: base.join("project"),
        home: base.join("home"),
        state: base.join("state"),
        agent_homes: BTreeMap::new(),
        tools: vec![
            Tool::new("observe", "Observe.", true),
            Tool::new("remove", "Remove.", false),
        ],
        prompt_hook,
    };
    let history = "h".repeat(1024);
    let projects: serde_json::Map<_, _> = (0..256)
        .map(|i| (format!("/work/p{i}"), json!({"history":[&history]})))
        .collect();
    let (mut toml, mut yaml) = (String::new(), String::from("extensions:\n"));
    for i in 0..256 {
        writeln!(toml, "[mcp_servers.other{i}]\ncommand = \"other\"\n").unwrap();
        writeln!(yaml, "  other{i}:\n    cmd: other").unwrap();
    }
    let rules: Vec<_> = (0..64).map(|i| format!("Bash(tool{i}:*)")).collect();
    let goose_path = agents::destination(&context, "goose", Scope::User)
        .unwrap()
        .path;
    let files = [
        (
            context.home.join(".claude.json"),
            json!({"projects":projects}).to_string(),
        ),
        (context.home.join(".codex/config.toml"), toml),
        (goose_path, yaml),
        (
            context.home.join(".claude/settings.json"),
            json!({"permissions":{"allow":rules}}).to_string(),
        ),
    ];
    let paths: Vec<_> = files
        .into_iter()
        .map(|(path, text)| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        })
        .collect();
    fs::create_dir_all(&context.root).unwrap();
    assert_eq!(paths[3], agents::claude_settings(&context, Scope::User));
    let options = Options {
        agents: vec!["claude".into(), "codex".into(), "goose".into()],
        scope: Scope::User,
        ..Options::default()
    };
    prepare(&context, &options).unwrap().apply().unwrap();
    (temp, context, options, paths)
}

#[test]
fn unchanged_rerun_inspects_without_edits_and_bounds_preparation_edits() {
    let hook = json!({"hooks":[{"type":"command","command":"acme hook","timeout":5}]});
    // Without a hook: three server entries and Claude's rules, one edit each.
    // A hook adds Codex's hooks.json. Claude still renders its settings once.
    for (prompt_hook, expected_changes) in [(None, 4), (Some(hook), 5)] {
        let (_temp, context, options, paths) = installed(prompt_hook);
        let ledgers: Vec<_> = paths.iter().map(|p| ledger(&context, p)).collect();
        let snapshot =
            |paths: &[PathBuf]| -> Vec<_> { paths.iter().map(|p| fs::read(p).unwrap()).collect() };
        let (files_before, ledgers_before) = (snapshot(&paths), snapshot(&ledgers));
        let inputs = Inputs::default();
        let start = edits();
        for (id, _) in agents::catalog() {
            let status = inspect_inputs(&context, id, Scope::User, false, &inputs);
            if options.agents.iter().any(|a| a == id) {
                assert_eq!(status.detail, "configured; ownership checked on review");
            }
        }
        // Read-only inspection never constructs a discarded edited document.
        assert_eq!(edits(), start);
        let plan = prepare_inputs(&context, &options, &inputs, SetupPolicy::default()).unwrap();
        assert_eq!(edits() - start, expected_changes);
        assert_eq!(plan.changes.len(), expected_changes);
        for path in &paths {
            assert_eq!(inputs.counts(path), (1, 1), "{}", path.display());
        }
        let review = plan.apply().unwrap();
        assert!(
            review["registrations"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["change"] == "unchanged")
        );
        assert_eq!(snapshot(&paths), files_before);
        assert_eq!(snapshot(&ledgers), ledgers_before);
        // The reduced reads still refuse a file changed after review.
        let plan = prepare(&context, &options).unwrap();
        fs::write(&paths[1], "[mcp_servers.external]\ncommand = \"x\"\n").unwrap();
        assert!(matches!(plan.apply(), Err(Error::Conflict(_))));
    }
}

fn minimal_context() -> (tempfile::TempDir, Context) {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let context = Context {
        product: "acme".into(),
        program: base.join("acme"),
        arguments: vec!["mcp".into(), "serve".into()],
        launch_command: None,
        check_arguments: vec!["--check".into()],
        root: base.join("project"),
        home: base.join("home"),
        state: base.join("state"),
        agent_homes: BTreeMap::new(),
        tools: vec![
            Tool::new("observe", "Observe.", true),
            Tool::new("remove", "Remove.", false),
        ],
        prompt_hook: None,
    };
    fs::create_dir_all(&context.root).unwrap();
    fs::create_dir_all(&context.home).unwrap();
    (temp, context)
}

#[test]
fn opencode_setup_keeps_version_2_servers_and_a_server_named_servers() {
    let (_temp, context) = minimal_context();
    let path = context.root.join("opencode.jsonc");
    let v2 =
        "{\n  // OpenCode 2.x\n  \"mcp\": {\"servers\": {\"example\": {\"type\": \"local\"}}}\n}\n";
    fs::write(&path, v2).unwrap();
    let options = Options {
        agents: vec!["opencode".into()],
        ..Options::default()
    };
    prepare(&context, &options).unwrap().apply().unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("// OpenCode 2.x"), "{text}");
    let file = crate::document::parse_json_value(&text, false).unwrap();
    assert_eq!(file["mcp"]["servers"], json!({"example":{"type":"local"}}));
    assert_eq!(file["mcp"][context.product.as_str()]["type"], "local");

    // OpenCode 2 would use its own definition of the same name instead.
    let (_temp, context) = minimal_context();
    let path = context.root.join("opencode.jsonc");
    let taken = v2.replace("example", &context.product);
    fs::write(&path, &taken).unwrap();
    let error = prepare(&context, &options).err().expect("name taken");
    assert!(matches!(error, Error::Conflict(_)), "{error}");
    assert_eq!(fs::read_to_string(&path).unwrap(), taken);

    let (_temp, context) = minimal_context();
    let path = context.root.join("opencode.jsonc");
    let v1 = r#"{"mcp":{"servers":{"type":"local","command":["other"]}}}"#;
    fs::write(&path, v1).unwrap();
    let plan = prepare(&context, &options).unwrap();
    let review = plan.review();
    assert!(
        review["version_requirements"][0]
            .as_str()
            .unwrap()
            .contains("select opencode explicitly")
    );
    assert!(human(&review).contains("select opencode explicitly"));
    plan.apply().unwrap();
    let file: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(file["mcp"]["servers"]["command"], json!(["other"]));
    assert_eq!(file["mcp"]["acme"]["type"], "local");
}

#[test]
fn unknown_approve_tool_is_rejected_without_writing() {
    let (_temp, context) = minimal_context();
    let options = Options {
        agents: vec!["codex".into()],
        approved: Some(vec!["nonexistent".into()]),
        ..Options::default()
    };
    let error = prepare(&context, &options)
        .err()
        .expect("unknown tool refused");
    assert!(matches!(error, Error::InvalidSelection(_)));
    assert!(
        error.to_string().contains("Unknown --approve-tool"),
        "{error}"
    );
    assert!(!context.root.join(".codex/config.toml").exists());
}

#[test]
fn omit_default_approvals_skips_fresh_approvals_and_keeps_new_tools_unapproved() {
    let (_temp, mut context) = minimal_context();
    let policy = SetupPolicy {
        omit_default_approvals: true,
        ..SetupPolicy::DEFAULT
    };
    let options = Options {
        agents: vec!["claude".into(), "codex".into()],
        ..Options::default()
    };
    let session = PreparationSession::new(&context, Scope::Project, policy);
    assert_eq!(
        session.picker_defaults(&options),
        (vec!["observe".into()], false)
    );
    let fresh = session.prepare(&options).unwrap();
    assert!(fresh.approvals().is_empty());
    assert!(fresh.review()["tool_approvals"].is_null());
    fresh.apply().unwrap();
    assert!(!context.root.join(".claude/settings.local.json").exists());
    let codex_text = fs::read_to_string(context.root.join(".codex/config.toml")).unwrap();
    assert!(!codex_text.contains("approval_mode"));

    // Explicit reset writes catalog defaults; newly added tools stay unapproved.
    let reset = Options {
        reset_tool_permissions: true,
        ..options.clone()
    };
    prepare_with_policy(&context, &reset, policy)
        .unwrap()
        .apply()
        .unwrap();
    context
        .tools
        .push(Tool::new("new_default", "Added later.", true));
    let repeat = prepare_with_policy(&context, &options, policy)
        .unwrap()
        .review();
    assert_eq!(repeat["tool_approvals"]["approved"], json!(["observe"]));
    assert_eq!(
        repeat["tool_approvals"]["ask"],
        json!(["remove", "new_default"])
    );

    // Removal writes no approvals, whatever was saved.
    let removal = Options {
        remove: true,
        ..options
    };
    let plan = prepare_with_policy(&context, &removal, policy).unwrap();
    assert!(plan.approvals().is_empty());
    assert!(plan.review()["tool_approvals"].is_null());
}

#[test]
fn project_ledger_dir_stores_relative_records_and_migrates_legacy_ledgers() {
    let (temp, mut context) = minimal_context();
    let policy = SetupPolicy {
        project_ledger_dir: Some(".acme/local/agent-setup"),
        ..SetupPolicy::DEFAULT
    };
    let options = Options {
        agents: vec!["codex".into()],
        ..Options::default()
    };
    // Seed a pending legacy per-user ledger and confirm setup migrates and retires it.
    let path = context.root.join(".codex/config.toml");
    let legacy = ledger(&context, &path);
    let initial_review = prepare_with_policy(&context, &options, policy)
        .unwrap()
        .review();
    let record = storage::Record {
        version: 1,
        path: path.clone(),
        product: "acme".into(),
        previous: None,
        desired: Some(initial_review["registrations"][0]["entry"].clone()),
        pending: true,
    };
    storage::write(
        &legacy,
        &serde_json::to_string(&record).unwrap(),
        true,
        None,
    )
    .unwrap();

    let plan = prepare_with_policy(&context, &options, policy).unwrap();
    assert!(plan.uses_project_ledgers());
    assert!(plan.has_changes());
    plan.apply().unwrap();
    assert!(!legacy.exists());
    // Joining to a canonical Windows root rewrites separators, and the record's
    // name hashes that spelling, so take the relative path from the joined one.
    let relative = path.strip_prefix(&context.root).unwrap();
    let project_ledger = context
        .root
        .join(".acme/local/agent-setup/acme")
        .join(format!("{}.json", storage::identity(relative)));
    let migrated: storage::Record =
        serde_json::from_str(&fs::read_to_string(&project_ledger).unwrap()).unwrap();
    assert!(!migrated.pending);
    assert_eq!(migrated.path, std::path::Path::new(".codex/config.toml"));

    // A migration interrupted after the project record was written leaves the
    // per-user record behind; the next setup still retires it, so a later
    // removal cannot resurrect stale ownership from it.
    storage::write(
        &legacy,
        &serde_json::to_string(&record).unwrap(),
        true,
        None,
    )
    .unwrap();
    let recovery = prepare_with_policy(&context, &options, policy).unwrap();
    assert!(recovery.has_changes());
    recovery.apply().unwrap();
    assert!(!legacy.exists());
    assert!(
        !prepare_with_policy(&context, &options, policy)
            .unwrap()
            .has_changes()
    );

    // Moving the project folder preserves ownership under project_ledger_dir.
    let moved = temp.path().canonicalize().unwrap().join("moved");
    fs::rename(&context.root, &moved).unwrap();
    context.root = moved;
    let repeat = prepare_with_policy(&context, &options, policy).unwrap();
    assert!(!repeat.has_changes());
}
