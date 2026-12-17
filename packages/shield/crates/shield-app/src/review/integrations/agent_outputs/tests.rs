//! Agent output upkeep against real project files in an isolated home: a main
//! checkout set up through Hub, and fresh worktrees of it. No host loading or
//! platform acceptance is inferred.
#![cfg(not(windows))]
use super::*;
use crate::{
    configuration::Bundle,
    review::integrations::{IntegrationChoice, host_definition::HUB, setup},
};
use serde_json::Value;
use shield_policy::hub_workspace::fixtures;
use std::fs;

const CLAUDE: &str = claude_permissions::SETTINGS;
const CODEX: &str = codex_permissions::CONFIG;
const PREFIX_RULES: &str = ".codex/rules/shield.rules";

/// Run the calling test in a child process whose home this test owns.
fn isolated(test: &str) -> bool {
    shield_test_support::isolated_home_with(test, false, |_| {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_PROJECT_DIR")
            .env_remove("CODEX_HOME");
        command
    })
}

/// Which policy a fixture project uses.
#[derive(Clone, Copy)]
enum Policy {
    /// No pack: nothing to publish.
    Empty,
    /// The Acme pack under explicit access (configuration schema 2).
    Explicit,
    /// The Acme pack under legacy access (configuration schema 1).
    Legacy,
}

/// The Acme pack declares tool permissions for the Acme connector, a Codex
/// prefix for an allowed command and a home-relative executable prefix, whose
/// prefix file comes with the rules folder's ignore file.
fn policy(policy: Policy) -> Bundle {
    let schema = match policy {
        Policy::Empty => {
            return Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
        }
        Policy::Explicit => 2,
        Policy::Legacy => 1,
    };
    let tool = "~/.local/bin/acme-tool";
    let rules = json!([{"id":"acme-list","decision":"allow",
        "agents":{"codex":{"prefixes":[["acme","list"]]}},
        "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["list"]}}},
        {"id":"acme-tool","decision":"allow","conditions":{"domain":"argv","executable":tool,
            "arguments":{"kind":"exact","values":["inspect"]}}}]);
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/fixture","version":"1.0.0",
        "description":"Acme MCP fixture","license":"MIT","maintainers":["Acme"],"engines":{"shield":"*"},
        "capabilities":["agent-outputs-v1","argument-rules-v1","structured-rules-v1",
            "codex-executable-prefixes-v1","codex-home-executable-prefixes-v1",
            "mcp-integrations-v1","mcp-tool-permissions-v1"],"rules":rules,
        "codex_executable_prefixes":[[tool]],
        "mcp_integrations":{"edit":{"transport":"stdio","fields":{"/command":{"exact":"acme-connector"}},
            "permissions":{"image_edit":"allow","image_view":"ask","image_delete":"deny"}}}});
    let mut config = json!({"schema_version":schema,"packs":[
        {"id":"acme/fixture","version":"1.0.0","path":"acme.yml"}]});
    if schema == 2 {
        config["access_paths"] = json!({"write":["."]});
    }
    Bundle::capture(&config.to_string(), &[pack.to_string()], None).unwrap()
}

/// What Hub publishes into a checkout: its configuration, the Acme server for
/// both hosts and Claude settings holding the user's own entries.
fn hub_publications(root: &Path) {
    for folder in [".hub", ".claude", ".codex"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    fs::write(root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(
        root.join(".mcp.json"),
        json!({"mcpServers":{"acme-images":{"type":"stdio","command":"acme-connector"}}})
            .to_string(),
    )
    .unwrap();
    fs::write(
        root.join(CLAUDE),
        json!({"enabledMcpjsonServers":["acme-images"],"userSetting":true,
            "permissions":{"allow":["Read"],"deny":["mcp__acme-images__image_edit"]}})
        .to_string(),
    )
    .unwrap();
    fs::write(
        root.join(CODEX),
        "[mcp_servers.acme_images]\ncommand = \"acme-connector\"\n",
    )
    .unwrap();
}

/// Trust the main checkout in the isolated home's Claude Code and Codex
/// state, as the user did when first opening it there.
fn trust(main: &Path) {
    let home = std::env::home_dir().unwrap();
    let path = main.canonicalize().unwrap();
    let path = path.to_str().unwrap();
    fs::write(
        home.join(".claude.json"),
        json!({"projects":{path:{"hasTrustDialogAccepted":true}}}).to_string(),
    )
    .unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(
        home.join(".codex/config.toml"),
        format!("[projects.{path:?}]\ntrust_level = \"trusted\"\n"),
    )
    .unwrap();
}

/// Hub's records of a workspace checkout it created from `main`: the link,
/// the receipts of the servers it published and its per-user registry. They
/// vouch for those servers in a checkout the user never trusted directly.
fn hub_workspace(main: &Path, worktree: &Path) {
    use crate::agents::hub_workspace::tests::{register, write_private};
    let receipt = |destination: &str, surface: &str, value: Value| {
        json!({"destination":destination,"format":"json","key":[if surface == "codex" {
            "mcp_servers" } else { "mcpServers" }],"alias":if surface == "codex" {
            "acme_images" } else { "acme-images" },"server":"acme-images","surfaces":[surface],
            "value":value,"identity":"","catalog":"","operation":""})
    };
    write_private(
        &worktree.join(".hub/local/agent-config/receipts.json"),
        &json!({"schema_version":1,"next_sequence":2,"agents":["claude","codex"],"entries":{
            "a":receipt(".mcp.json","claude",json!({"type":"stdio","command":"acme-connector"})),
            "b":receipt(CODEX,"codex",json!({"command":"acme-connector"}))}}),
    );
    let project = format!("../{}", main.file_name().unwrap().to_str().unwrap());
    write_private(
        &worktree.join(shield_policy::hub_workspace::LINK),
        &json!({"version":1,"project":project,"project_id":"p","workspace_id":"w"}),
    );
    register(&std::env::home_dir().unwrap(), main, &[worktree]);
}

fn checkpoint(root: &Path) -> State {
    Store::open(root).unwrap().read_checkpoint().unwrap()
}

/// The Claude and Codex permission entries the registration owns.
fn owned(root: &Path) -> Value {
    let integration = &checkpoint(root).operator["integration"];
    json!([
        integration["claude_mcp_permissions"],
        integration["codex_mcp_permissions"]
    ])
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap()
}

fn claude_permissions(root: &Path) -> Value {
    let settings: Value = serde_json::from_str(&read(root, CLAUDE)).unwrap();
    let mut permissions = settings["permissions"].clone();
    for list in ["allow", "ask", "deny"] {
        if let Some(entries) = permissions[list].as_array_mut() {
            entries.retain(|entry| !entry.as_str().unwrap().starts_with("mcp__shield__"));
        }
    }
    permissions
}

/// A main checkout set up through Hub under `policy`, with the native
/// permissions that setup published.
fn main_checkout(main: &Path, kind: Policy) {
    let context = crate::review::mcp::initialize_fixture(main, &policy(kind));
    hub_publications(main);
    let before = checkpoint(main).operator;
    let plan = setup::prepare(main, &before, IntegrationChoice::agent("hub"))
        .unwrap()
        .unwrap();
    super::super::apply(&context, &before, &plan).unwrap();
}

/// A copy of `main` as a Hub workspace carries it: the committed files, the
/// ignored Shield policy files and cache Hub's `checkout.copy` brings along,
/// and Hub's publications and records. It has no runtime state, private pin
/// or other agent output Shield writes, such as the Codex prefix rules and
/// their folder's ignore file, and neither host has been told to trust it.
fn fresh_worktree(main: &Path, worktree: &Path) {
    crate::test_support::copy_fixture_directory(main, worktree);
    fs::remove_dir_all(worktree.join(".shield/state")).unwrap();
    fs::remove_file(worktree.join(HUB.local_path)).unwrap();
    for path in [PREFIX_RULES, prefix_rules::CODEX_RULES_IGNORE] {
        if worktree.join(path).exists() {
            fs::remove_file(worktree.join(path)).unwrap();
        }
    }
    hub_publications(worktree);
    hub_workspace(main, worktree);
}

/// The prefix rules the active policy produces for Codex.
fn expected_prefix_rules(root: &Path) -> String {
    let evaluator = crate::review::files::load(root).unwrap().evaluator;
    crate::agents::find("codex")
        .unwrap()
        .prefix_rules(evaluator.codex_prefixes())
        .unwrap()
}

/// `shield status` for the folder, as Hub reads it before launching an agent.
/// Like the CLI, it opens the folder for diagnostics only and runs no upkeep.
fn status(root: &Path) -> Value {
    crate::review::project::status(&crate::review::open_diagnostics(root).unwrap()).unwrap()
}

/// Each folder publishes its own resolved `.`; every other setting agrees.
fn codex_without_workspace_roots(root: &Path) -> String {
    let mut document: toml_edit::DocumentMut = read(root, CODEX).parse().unwrap();
    let sandbox = document.remove("sandbox_workspace_write").unwrap();
    assert_eq!(sandbox.as_table_like().unwrap().len(), 1);
    let roots = sandbox["writable_roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(
        roots.get(0).unwrap().as_str(),
        root.canonicalize().unwrap().to_str()
    );
    document.to_string()
}

#[test]
fn a_fresh_worktree_gets_the_agent_outputs_of_its_main_checkout() {
    if !isolated(concat!(
        module_path!(),
        "::a_fresh_worktree_gets_the_agent_outputs_of_its_main_checkout"
    )) {
        return;
    }
    let (main, worktree) = (
        assert_fs::TempDir::new().unwrap(),
        assert_fs::TempDir::new().unwrap(),
    );
    trust(main.path());
    main_checkout(main.path(), Policy::Explicit);
    let expected = owned(main.path());
    assert!(
        expected[0]
            .as_object()
            .is_some_and(|rules| rules.len() == 3),
        "{expected}"
    );
    assert!(expected[1]["acme_images"].is_object(), "{expected}");

    fresh_worktree(main.path(), worktree.path());
    // First use: any Shield command or hook in the workspace runs upkeep.
    crate::review::open(worktree.path()).unwrap();
    // Neither the prefix file nor its ignore file was written, and both
    // missing files are advice: the policy has a home-relative prefix.
    assert!(
        !worktree
            .path()
            .join(prefix_rules::CODEX_RULES_IGNORE)
            .exists()
    );
    let report = status(worktree.path());
    assert_eq!(report["repair_needed"], false, "{report}");
    assert!(
        report["coverage"]["host_integration"]["agent_output_drift"].is_null(),
        "{report}"
    );
    let state = checkpoint(worktree.path());
    // The next request's checkpoint read derives the recorded key, so it skips
    // the projection lease and policy loading.
    assert_eq!(
        state.operator[CHECKED],
        json!(key(worktree.path(), &state).unwrap().unwrap())
    );
    assert!(
        registration(&state.operator)
            .unwrap()
            .unwrap()
            .definition
            .is_some()
    );
    assert!(state.operator["integration_pending"].is_null());
    assert_eq!(owned(worktree.path()), expected);
    assert_eq!(
        claude_permissions(worktree.path()),
        claude_permissions(main.path())
    );
    assert_eq!(
        codex_without_workspace_roots(worktree.path()),
        codex_without_workspace_roots(main.path())
    );
    // Explicit policy's sandbox-skipping prefixes wait for a reviewed setup:
    // the missing file is advice, not a repair.
    assert!(!worktree.path().join(PREFIX_RULES).exists());
    assert!(expected_prefix_rules(worktree.path()).contains("\"acme\""));
    assert_eq!(
        report["coverage"]["advisories"],
        json!([prefix_rules::UNPUBLISHED]),
        "{report}"
    );
    // The user's own entries stay, including a conflicting Deny Shield never claims.
    let permissions = claude_permissions(worktree.path());
    assert!(
        permissions["allow"]
            .as_array()
            .unwrap()
            .contains(&json!("Read"))
    );
    assert!(
        permissions["deny"]
            .as_array()
            .unwrap()
            .contains(&json!("mcp__acme-images__image_edit"))
    );
    let settings: Value = serde_json::from_str(&read(worktree.path(), CLAUDE)).unwrap();
    assert_eq!(settings["userSetting"], true);

    // A repeat run changes nothing, including the review state.
    let files = |root: &Path| {
        [CLAUDE, CODEX, ".shield/state/state.json"].map(|path| fs::read(root.join(path)).unwrap())
    };
    let published = files(worktree.path());
    let context = crate::review::open(worktree.path()).unwrap();
    let setup = crate::review::admin::prepare(&context, "setup", &json!({}), &|| Ok(())).unwrap();
    assert!(setup.optional_prefix_setup(), "{:?}", setup.public_review());
    let receipt = crate::review::operator::integrations::json_setup(worktree.path(), &[]).unwrap();
    assert_eq!(receipt["setup_status"], "unchanged");
    assert!(!worktree.path().join(PREFIX_RULES).exists());
    assert!(
        !worktree
            .path()
            .join(prefix_rules::CODEX_RULES_IGNORE)
            .exists()
    );
    crate::review::open(worktree.path()).unwrap();
    assert_eq!(files(worktree.path()), published);

    user_edits_stay(worktree.path(), &expected);
}

/// Install the same native hooks Hub publishes in each checkout. The
/// project is enrolled through the reviewed setup path, including prefixes.
fn published_project(main: &Path) {
    trust(main);
    main_checkout(main, Policy::Explicit);
    let context = crate::review::open(main).unwrap();
    let setup = crate::review::admin::prepare(&context, "setup", &json!({}), &|| Ok(())).unwrap();
    assert!(setup.needs_review());
    setup.commit(&context, &|| Ok(())).unwrap();
    assert!(main.join(PREFIX_RULES).exists());
    let adapter = crate::agents::find("codex").unwrap();
    let binary = std::env::current_exe().unwrap().canonicalize().unwrap();
    let pinned = super::super::native::quoted(&binary).unwrap();
    let hooks: serde_json::Map<_, _> = adapter
        .spec()
        .events
        .iter()
        .map(|(event, _)| {
            let command = super::super::native::posix_hook_command(&pinned, ".", "codex", event);
            ((*event).to_owned(), json!([adapter.hook_group(&command)]))
        })
        .collect();
    fs::write(
        main.join(".codex/hooks.json"),
        json!({"hooks":hooks}).to_string(),
    )
    .unwrap();
    fs::write(main.join(".gitignore"), ".codex/\n").unwrap();
}

fn stage_pending_setup(main: &Path) {
    let context = crate::review::open(main).unwrap();
    let previous = checkpoint(main).operator;
    let plan = setup::prepare(main, &previous, IntegrationChoice::agent("hub"))
        .unwrap()
        .unwrap();
    Store::open(main)
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            activation::stage(&mut state.operator, &plan, None)?;
            Ok(json!({}))
        })
        .unwrap();
}

#[test]
fn verified_workspace_reproduces_only_matching_published_codex_rules() {
    if !isolated(concat!(
        module_path!(),
        "::verified_workspace_reproduces_only_matching_published_codex_rules"
    )) {
        return;
    }
    let folder = assert_fs::TempDir::new().unwrap();
    let base = folder.canonicalize().unwrap();
    let main = base.join("main");
    fs::create_dir(&main).unwrap();
    published_project(&main);
    let checkout = |name: &str| {
        let path = base.join(name);
        fs::create_dir(&path).unwrap();
        fresh_worktree(&main, &path);
        path
    };
    let worktree = checkout("same");
    let other = checkout("different");
    let no_hooks = checkout("no-hooks");
    let unbound = checkout("unbound");
    let stale = checkout("stale");
    let edited = checkout("edited");
    let visible = checkout("visible");
    let pending = checkout("pending");
    assert!(
        crate::test_support::git()
            .current_dir(&main)
            .args(["init", "--quiet"])
            .status()
            .unwrap()
            .success()
    );
    let bind = |path: &Path| {
        let entry = fixtures::checkout(&main, path);
        let admin = main.join(".git/worktrees").join(path.file_name().unwrap());
        fs::write(admin.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
        fixtures::register(&std::env::home_dir().unwrap(), &main, &[&entry]);
    };
    let run = crate::review::operator::integrations::json_setup;
    bind(&worktree);
    let result = run(&worktree, &[]).unwrap();
    assert_eq!(result["setup_status"], "unchanged", "{result}");
    for file in [PREFIX_RULES, prefix_rules::CODEX_RULES_IGNORE] {
        assert_eq!(read(&worktree, file), read(&main, file));
    }
    let context = crate::review::open(&worktree).unwrap();
    let repeat = crate::review::admin::prepare(&context, "setup", &json!({}), &|| Ok(())).unwrap();
    assert_eq!(
        repeat.committed_result().unwrap()["setup_status"],
        "unchanged"
    );
    fs::remove_file(worktree.join(PREFIX_RULES)).unwrap();
    run(&worktree, &[]).unwrap();
    assert!(!worktree.join(PREFIX_RULES).exists());

    // An unrelated policy edit leaves exactly the same rendered rules.
    let config = other.join(".shield/config.yml");
    fs::write(config, format!("{}\n", read(&other, ".shield/config.yml"))).unwrap();
    bind(&other);
    crate::review::open(&other).unwrap();
    assert!(!other.join(PREFIX_RULES).exists());
    bind(&no_hooks);
    fs::remove_file(no_hooks.join(".codex/hooks.json")).unwrap();
    crate::review::open(&no_hooks).unwrap();
    assert!(!no_hooks.join(PREFIX_RULES).exists());
    crate::review::open(&unbound).unwrap();
    assert!(!unbound.join(PREFIX_RULES).exists());

    bind(&edited);
    let ignore = prefix_rules::CODEX_RULES_IGNORE;
    fs::write(edited.join(ignore), "personal.rules\n").unwrap();
    crate::review::open(&edited).unwrap();
    assert_eq!(read(&edited, ignore), "personal.rules\n");
    assert!(!edited.join(PREFIX_RULES).exists());

    bind(&visible);
    fs::remove_file(main.join(".gitignore")).unwrap();
    crate::review::open(&visible).unwrap();
    assert!(!visible.join(PREFIX_RULES).exists());
    fs::write(main.join(".gitignore"), ".codex/\n").unwrap();

    bind(&stale);
    fs::write(
        main.join(PREFIX_RULES),
        format!("{}# edited\n", read(&main, PREFIX_RULES)),
    )
    .unwrap();
    crate::review::open(&stale).unwrap();
    assert!(!stale.join(PREFIX_RULES).exists());

    bind(&pending);
    fs::write(main.join(PREFIX_RULES), expected_prefix_rules(&main)).unwrap();
    stage_pending_setup(&main);
    crate::review::open(&pending).unwrap();
    assert!(!pending.join(PREFIX_RULES).exists());
}

/// Gate's repository entry is a link to a folder holding the gitfile.
#[test]
fn gate_workspace_reproduces_published_rules_before_the_first_agent() {
    if !isolated(concat!(
        module_path!(),
        "::gate_workspace_reproduces_published_rules_before_the_first_agent"
    )) {
        return;
    }
    let folder = assert_fs::TempDir::new().unwrap();
    let base = folder.canonicalize().unwrap();
    let main = base.join("main");
    let checkout = base.join("feature");
    fs::create_dir(&main).unwrap();
    fs::create_dir(&checkout).unwrap();
    published_project(&main);
    fresh_worktree(&main, &checkout);
    let mut entry = fixtures::checkout(&main, &checkout);
    let repo = ".gate/repos/acme";
    let gitfile = checkout.join(".gate/worktrees-acme/feature/.git");
    fs::create_dir_all(gitfile.parent().unwrap()).unwrap();
    fs::create_dir_all(checkout.join(".gate/repos")).unwrap();
    std::os::unix::fs::symlink("../worktrees-acme/feature", checkout.join(repo)).unwrap();
    fs::create_dir_all(main.join(repo)).unwrap();
    fs::rename(main.join(".git"), main.join(repo).join(".git")).unwrap();
    assert!(
        crate::test_support::git()
            .current_dir(main.join(repo))
            .args(["init", "--quiet"])
            .status()
            .unwrap()
            .success()
    );
    let admin = main.join(repo).join(".git/worktrees/feature");
    fs::write(admin.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
    fs::write(admin.join("gitdir"), format!("{}\n", gitfile.display())).unwrap();
    fs::remove_file(checkout.join(".git")).unwrap();
    fs::write(&gitfile, format!("gitdir: {}\n", admin.display())).unwrap();
    entry["binding"]["gitfiles"] = json!([".gate/repos/acme/.git"]);
    fixtures::register(&std::env::home_dir().unwrap(), &main, &[&entry]);
    let run = crate::review::operator::integrations::json_setup;
    run(&checkout, &[]).unwrap();
    assert_eq!(read(&checkout, PREFIX_RULES), read(&main, PREFIX_RULES));
    let repeat = run(&checkout, &[]).unwrap();
    assert_eq!(repeat["setup_status"], "unchanged");
    assert!(repeat["advisories"].is_null(), "{repeat}");
}

/// Upkeep never undoes the user's edits to Shield's outputs in `root`, whose
/// registration owns `expected`.
fn user_edits_stay(root: &Path, expected: &Value) {
    // A removed owned entry is the user's edit: upkeep does not restore it.
    let mut settings: Value = serde_json::from_str(&read(root, CLAUDE)).unwrap();
    settings["permissions"]["allow"]
        .as_array_mut()
        .unwrap()
        .retain(|entry| entry != "mcp__acme-images__image_edit");
    let claude = settings.to_string();
    fs::write(root.join(CLAUDE), &claude).unwrap();
    crate::review::open(root).unwrap();
    assert_eq!(read(root, CLAUDE), claude);
    assert_eq!(&owned(root), expected);

    // So is a removed owned Codex setting.
    let mut document: toml_edit::DocumentMut = read(root, CODEX).parse().unwrap();
    let server = document["mcp_servers"]["acme_images"]
        .as_table_like_mut()
        .unwrap();
    assert!(server.remove("tools").is_some() || server.remove("disabled_tools").is_some());
    let codex = document.to_string();
    fs::write(root.join(CODEX), &codex).unwrap();
    crate::review::open(root).unwrap();
    assert_eq!(read(root, CODEX), codex);
    assert_eq!(&owned(root), expected);

    // A stale prefix file is never rewritten unreviewed and still needs repair.
    let outdated = format!("{}# acme stale rule\n", expected_prefix_rules(root));
    fs::create_dir_all(root.join(".codex/rules")).unwrap();
    fs::write(root.join(PREFIX_RULES), &outdated).unwrap();
    crate::review::open(root).unwrap();
    assert_eq!(read(root, PREFIX_RULES), outdated);
    let report = status(root);
    assert_eq!(report["repair_needed"], true, "{report}");
}

#[test]
fn a_registered_folder_with_unpublished_entries_gets_them_on_first_use() {
    if !isolated(concat!(
        module_path!(),
        "::a_registered_folder_with_unpublished_entries_gets_them_on_first_use"
    )) {
        return;
    }
    let (main, worktree) = (
        assert_fs::TempDir::new().unwrap(),
        assert_fs::TempDir::new().unwrap(),
    );
    trust(main.path());
    main_checkout(main.path(), Policy::Explicit);
    let expected = owned(main.path());
    // A worktree an earlier release adopted: registered, with nothing published.
    fresh_worktree(main.path(), worktree.path());
    let adopted = registration(&checkpoint(main.path()).operator)
        .unwrap()
        .unwrap();
    let context = crate::review::open_authorization(worktree.path()).unwrap();
    crate::review::update_operator_fixture(&context, |operator| {
        let mut record = json!(adopted);
        let record_object = record.as_object_mut().unwrap();
        record_object.remove("claude_mcp_permissions");
        record_object.remove("codex_mcp_permissions");
        record_object.remove("codex_write_roots");
        operator["integration"] = record;
    })
    .unwrap();
    fs::copy(
        main.path().join(HUB.local_path),
        worktree.path().join(HUB.local_path),
    )
    .unwrap();
    hub_publications(worktree.path());

    crate::review::open(worktree.path()).unwrap();
    assert_eq!(owned(worktree.path()), expected);
    assert_eq!(
        claude_permissions(worktree.path()),
        claude_permissions(main.path())
    );
    assert_eq!(
        codex_without_workspace_roots(worktree.path()),
        codex_without_workspace_roots(main.path())
    );
}

#[test]
fn legacy_policy_publishes_the_prefix_file_on_first_use() {
    if !isolated(concat!(
        module_path!(),
        "::legacy_policy_publishes_the_prefix_file_on_first_use"
    )) {
        return;
    }
    let (main, worktree) = (
        assert_fs::TempDir::new().unwrap(),
        assert_fs::TempDir::new().unwrap(),
    );
    trust(main.path());
    main_checkout(main.path(), Policy::Legacy);
    fresh_worktree(main.path(), worktree.path());

    crate::review::open(worktree.path()).unwrap();
    // Legacy policy grants these prefixes without a review, so upkeep writes
    // the file.
    assert_eq!(
        read(worktree.path(), PREFIX_RULES),
        expected_prefix_rules(worktree.path())
    );
    assert_eq!(owned(worktree.path()), owned(main.path()));
    let report = status(worktree.path());
    assert_eq!(report["repair_needed"], false, "{report}");
    assert!(report["coverage"]["advisories"].is_null(), "{report}");

    // A repeat run writes nothing.
    let files = |root: &Path| {
        [CLAUDE, CODEX, PREFIX_RULES, ".shield/state/state.json"]
            .map(|path| fs::read(root.join(path)).unwrap())
    };
    let published = files(worktree.path());
    crate::review::open(worktree.path()).unwrap();
    assert_eq!(files(worktree.path()), published);
}

#[test]
fn a_policy_without_native_declarations_writes_nothing() {
    if !isolated(concat!(
        module_path!(),
        "::a_policy_without_native_declarations_writes_nothing"
    )) {
        return;
    }
    let (main, worktree) = (
        assert_fs::TempDir::new().unwrap(),
        assert_fs::TempDir::new().unwrap(),
    );
    trust(main.path());
    main_checkout(main.path(), Policy::Empty);
    fresh_worktree(main.path(), worktree.path());
    let host = [CLAUDE, CODEX].map(|path| read(worktree.path(), path));
    crate::review::open(worktree.path()).unwrap();
    assert!(
        registration(&checkpoint(worktree.path()).operator)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        [CLAUDE, CODEX].map(|path| read(worktree.path(), path)),
        host
    );
    assert_eq!(owned(worktree.path()), json!([null, null]));
}
