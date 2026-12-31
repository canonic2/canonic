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
const HOOKS: &str = ".codex/hooks.json";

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
    let policy = policy_files(worktree.path());
    // The next request's checkpoint read derives the recorded key, so it skips
    // the projection lease and policy loading.
    assert_eq!(
        state.operator[CHECKED],
        json!(key(worktree.path(), &state, &policy).unwrap().unwrap())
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
    review_setup(main);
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

/// A folder beside `main` holding what a new Hub workspace of it carries.
fn workspace(main: &Path, name: &str) -> std::path::PathBuf {
    let path = main.with_file_name(name);
    fs::create_dir(&path).unwrap();
    fresh_worktree(main, &path);
    path
}

/// Give the workspace at `path` the live Git binding Hub recorded for it.
fn bind(main: &Path, path: &Path) {
    let entry = fixtures::checkout(main, path);
    let admin = main.join(".git/worktrees").join(path.file_name().unwrap());
    fs::write(admin.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
    fixtures::register(&std::env::home_dir().unwrap(), main, &[&entry]);
}

fn git_init(root: &Path) {
    assert!(
        crate::test_support::git()
            .current_dir(root)
            .args(["init", "--quiet"])
            .status()
            .unwrap()
            .success()
    );
}

fn edit_config(root: &Path, edit: impl FnOnce(&mut Value)) {
    let mut config = crate::policy::parse(&read(root, ".shield/config.yml")).unwrap();
    edit(&mut config);
    fs::write(root.join(".shield/config.yml"), config.to_string()).unwrap();
}

/// Add a custom rule whose Codex prefix the Acme pack doesn't have.
fn add_prefix(root: &Path) {
    edit_config(root, |config| config["rules"] = json!("rules.yml"));
    fs::write(
        root.join(".shield/rules.yml"),
        json!({"schema_version":1,"kind":"custom",
            "capabilities":["agent-outputs-v1","argument-rules-v1","structured-rules-v1"],
            "rules":[{"id":"acme-deploy","decision":"allow",
                "agents":{"codex":{"prefixes":[["acme-deploy","staging"]]}},
                "conditions":{"domain":"argv","executable":"acme-deploy",
                    "arguments":{"kind":"exact","values":["staging"]}}}]})
        .to_string(),
    )
    .unwrap();
}

fn review_setup(root: &Path) {
    let context = crate::review::open(root).unwrap();
    let setup = crate::review::admin::prepare(&context, "setup", &json!({}), &|| Ok(())).unwrap();
    assert!(setup.needs_review());
    setup.commit(&context, &|| Ok(())).unwrap();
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
    let checkout = |name: &str| workspace(&main, name);
    let worktree = checkout("same");
    let other = checkout("different");
    let no_hooks = checkout("no-hooks");
    let unbound = checkout("unbound");
    let stale = checkout("stale");
    let edited = checkout("edited");
    let visible = checkout("visible");
    let pending = checkout("pending");
    let unreviewed = checkout("unreviewed");
    git_init(&main);
    let bind = |path: &Path| bind(&main, path);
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

    // Policy that differs elsewhere needs the same prefixes, so no new review.
    edit_config(&other, |config| {
        config["access_paths"]["read"] = json!(["/srv/acme"]);
    });
    bind(&other);
    crate::review::open(&other).unwrap();
    assert_eq!(read(&other, PREFIX_RULES), read(&main, PREFIX_RULES));

    // Restoring the hooks that decide the commands is enough.
    bind(&no_hooks);
    let hooks = read(&no_hooks, HOOKS);
    fs::remove_file(no_hooks.join(HOOKS)).unwrap();
    crate::review::open(&no_hooks).unwrap();
    assert!(!no_hooks.join(PREFIX_RULES).exists());
    fs::write(no_hooks.join(HOOKS), hooks).unwrap();
    crate::review::open(&no_hooks).unwrap();
    assert_eq!(read(&no_hooks, PREFIX_RULES), read(&main, PREFIX_RULES));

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

    // Legacy policy writes its rules without a review to reuse.
    bind(&unreviewed);
    let config = read(&main, ".shield/config.yml");
    edit_config(&main, |config| config["schema_version"] = json!(1));
    crate::review::open(&unreviewed).unwrap();
    assert!(!unreviewed.join(PREFIX_RULES).exists());
    fs::write(main.join(".shield/config.yml"), config).unwrap();

    bind(&stale);
    let rules = read(&main, PREFIX_RULES);
    let (without_last, _) = rules.rsplit_once("\n# ").unwrap();
    fs::write(main.join(PREFIX_RULES), without_last).unwrap();
    crate::review::open(&stale).unwrap();
    assert!(!stale.join(PREFIX_RULES).exists());

    bind(&pending);
    fs::write(main.join(PREFIX_RULES), expected_prefix_rules(&main)).unwrap();
    stage_pending_setup(&main);
    crate::review::open(&pending).unwrap();
    assert!(!pending.join(PREFIX_RULES).exists());
}

/// The project's review covers the prefixes it published, whichever policy a
/// workspace's branch has and whenever the project published them.
#[test]
fn workspace_rules_follow_the_prefixes_its_project_published() {
    if !isolated(concat!(
        module_path!(),
        "::workspace_rules_follow_the_prefixes_its_project_published"
    )) {
        return;
    }
    let folder = assert_fs::TempDir::new().unwrap();
    let main = folder.canonicalize().unwrap().join("main");
    fs::create_dir(&main).unwrap();
    published_project(&main);
    let skipped = workspace(&main, "skipped");
    let upgraded = workspace(&main, "upgraded");
    let wider = workspace(&main, "wider");
    let narrower = workspace(&main, "narrower");
    git_init(&main);
    let run = crate::review::operator::integrations::json_setup;

    // A workspace an earlier release left without rules gets them on its first
    // request after the upgrade, which changes the recorded upkeep inputs.
    bind(&main, &skipped);
    let rules = read(&main, PREFIX_RULES);
    fs::remove_file(main.join(PREFIX_RULES)).unwrap();
    let context = crate::review::open(&skipped).unwrap();
    assert!(!skipped.join(PREFIX_RULES).exists());
    fs::write(main.join(PREFIX_RULES), &rules).unwrap();
    crate::review::open(&skipped).unwrap();
    assert!(!skipped.join(PREFIX_RULES).exists());
    crate::review::update_operator_fixture(&context, |operator| {
        operator[CHECKED] = json!("an earlier release");
    })
    .unwrap();
    crate::review::open(&skipped).unwrap();
    assert_eq!(read(&skipped, PREFIX_RULES), rules);

    // Setup looks before it asks for a review, whatever release set it up.
    bind(&main, &upgraded);
    fs::remove_file(main.join(PREFIX_RULES)).unwrap();
    let earlier = crate::review::open(&upgraded).unwrap();
    crate::review::update_operator_fixture(&earlier, |operator| {
        operator["integration"]["version"] = json!("0.1.0");
        operator["integration"]["binary_digest"] = json!("0".repeat(64));
    })
    .unwrap();
    crate::review::open(&upgraded).unwrap();
    assert!(!upgraded.join(PREFIX_RULES).exists());
    fs::write(main.join(PREFIX_RULES), &rules).unwrap();
    let result = run(&upgraded, &[]).unwrap();
    assert_eq!(result["setup_status"], "unchanged", "{result}");
    assert_eq!(read(&upgraded, PREFIX_RULES), rules);

    // A prefix the project never published still needs its own review.
    add_prefix(&wider);
    bind(&main, &wider);
    let waiting = run(&wider, &[]).unwrap();
    assert_eq!(waiting["setup_status"], "unchanged", "{waiting}");
    assert_eq!(waiting["advisories"], json!([prefix_rules::UNPUBLISHED]));
    assert!(!wider.join(PREFIX_RULES).exists());
    // Adding it to the project's file by hand is no review either.
    fs::write(main.join(PREFIX_RULES), expected_prefix_rules(&wider)).unwrap();
    let waiting = run(&wider, &[]).unwrap();
    assert_eq!(waiting["advisories"], json!([prefix_rules::UNPUBLISHED]));
    assert!(!wider.join(PREFIX_RULES).exists());
    fs::write(main.join(PREFIX_RULES), &rules).unwrap();

    // Once the project publishes it, repeating setup is enough.
    add_prefix(&main);
    review_setup(&main);
    assert!(read(&main, PREFIX_RULES).contains("acme-deploy"));
    // Guided setup has nothing left to ask, so it needs no terminal.
    let settled = crate::review::operator::integrations::guided_setup(&wider).unwrap();
    assert_eq!(settled["setup_status"], "unchanged", "{settled}");
    assert!(settled["advisories"].is_null(), "{settled}");
    assert_eq!(read(&wider, PREFIX_RULES), expected_prefix_rules(&wider));

    // A branch that needs fewer prefixes gets only its own.
    bind(&main, &narrower);
    crate::review::open(&narrower).unwrap();
    assert_eq!(
        read(&narrower, PREFIX_RULES),
        expected_prefix_rules(&narrower)
    );
    assert!(!read(&narrower, PREFIX_RULES).contains("acme-deploy"));

    // Its rules follow its policy when the branch takes in the change.
    add_prefix(&narrower);
    crate::review::open(&narrower).unwrap();
    let followed = read(&narrower, PREFIX_RULES);
    assert_eq!(followed, expected_prefix_rules(&narrower));
    assert!(followed.contains("acme-deploy"));

    // Rules a person changed stay as they are, a removed one included.
    let (removed, _) = followed.rsplit_once("\n# ").unwrap();
    for edited in [
        followed.replace("acme-deploy", "acme-other"),
        removed.to_owned(),
        format!("{followed}# reviewed by Acme\n"),
    ] {
        fs::write(narrower.join(PREFIX_RULES), &edited).unwrap();
        crate::review::open(&narrower).unwrap();
        assert_eq!(read(&narrower, PREFIX_RULES), edited);
    }

    // One Shield can't read waits too, without repeating the upkeep.
    fs::write(narrower.join(PREFIX_RULES), [0xff]).unwrap();
    let context = crate::review::open(&narrower).unwrap();
    super::recheck(&context).unwrap();
}

/// A project whose own setup registered Codex's hooks, without Hub.
fn direct_project(main: &Path) {
    trust(main);
    let context = crate::review::mcp::initialize_fixture(main, &policy(Policy::Explicit));
    let before = checkpoint(main).operator;
    let plan = setup::prepare(main, &before, IntegrationChoice::agent("codex"))
        .unwrap()
        .unwrap();
    super::super::apply(&context, &before, &plan).unwrap();
    review_setup(main);
}

/// Give the custom deploy rule this Codex prefix, or none. A new `reason`
/// makes it an edit whose plan nothing has compiled yet.
fn deploy_prefix(root: &Path, reason: &str, prefix: Option<&[&str]>) {
    let mut rule = json!({"id":"acme-deploy","decision":"allow","reason":reason,
        "conditions":{"domain":"argv","executable":"acme-deploy",
            "arguments":{"kind":"prefix","values":["staging"]}}});
    if let Some(prefix) = prefix {
        rule["agents"] = json!({"codex":{"prefixes":[prefix]}});
    }
    edit_config(root, |config| config["rules"] = json!("rules.yml"));
    fs::write(
        root.join(".shield/rules.yml"),
        crate::policy::rules::document(&[rule]).unwrap().to_string(),
    )
    .unwrap();
}

/// Whether a report names rules that differ from the policy, with the command
/// that reviews them.
fn reports_stale_rules(report: &Value) -> bool {
    report["coverage"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row == "agent prefix rules differ from the active policy; run shield mcp setup")
}

/// A policy edit that takes a prefix away reaches the rules on the next
/// request. One that adds or widens a prefix waits for its review, and both
/// status and doctor say so.
#[test]
fn explicit_rules_shrink_with_the_policy_and_grow_only_through_review() {
    if !isolated(concat!(
        module_path!(),
        "::explicit_rules_shrink_with_the_policy_and_grow_only_through_review"
    )) {
        return;
    }
    let folder = assert_fs::TempDir::new().unwrap();
    let doctor = |root: &Path| {
        crate::review::project::doctor(&crate::review::open_diagnostics(root).unwrap()).unwrap()
    };
    let staging: &[&str] = &["acme-deploy", "staging"];
    let canary: &[&str] = &["acme-deploy", "staging", "--canary"];
    let projects = [
        ("hub", published_project as fn(&Path)),
        ("direct", direct_project as fn(&Path)),
    ];
    for (name, publish) in projects {
        let main = folder.canonicalize().unwrap().join(name);
        fs::create_dir(&main).unwrap();
        publish(&main);
        assert!(!reports_stale_rules(&doctor(&main)), "{name}");

        for (edit, prefix, waits) in [
            ("add", Some(canary), true),
            ("widen", Some(staging), true),
            ("narrow", Some(canary), false),
            ("remove", None, false),
        ] {
            let published = read(&main, PREFIX_RULES);
            deploy_prefix(&main, &format!("{name} {edit}"), prefix);
            // Doctor compares the edit before any request compiles it.
            // Status compiles nothing, so it can only say it didn't look.
            let before = status(&main);
            assert_eq!(
                before["coverage"]["policy_inspection"]["availability"], "unchecked",
                "{name} {edit}: {before}"
            );
            let found = doctor(&main);
            assert!(reports_stale_rules(&found), "{name} {edit}: {found}");
            assert_eq!(found["repair_needed"], true, "{name} {edit}");

            crate::review::open(&main).unwrap();
            let expected = expected_prefix_rules(&main);
            assert_ne!(published, expected, "{name} {edit}");
            if waits {
                assert_eq!(read(&main, PREFIX_RULES), published, "{name} {edit}");
                assert!(reports_stale_rules(&status(&main)), "{name} {edit}");
                review_setup(&main);
            }
            assert_eq!(read(&main, PREFIX_RULES), expected, "{name} {edit}");
            assert!(!reports_stale_rules(&status(&main)), "{name} {edit}");
        }

        // Opting out or pausing enforcement takes every prefix away, and
        // turning either back is a new publication to review.
        for (key, off, on) in [
            ("publish_codex_prefixes", json!(false), json!(true)),
            ("enforcement", json!("disabled"), json!("enabled")),
        ] {
            edit_config(&main, |config| config[key] = off);
            crate::review::open(&main).unwrap();
            assert!(!main.join(PREFIX_RULES).exists(), "{name} {key}");
            edit_config(&main, |config| config[key] = on);
            crate::review::open(&main).unwrap();
            assert!(!main.join(PREFIX_RULES).exists(), "{name} {key}");
            review_setup(&main);
            assert!(main.join(PREFIX_RULES).exists(), "{name} {key}");
        }

        // Rules a person changed wait even when the policy only shrank.
        deploy_prefix(&main, "Acme deploys", Some(staging));
        crate::review::open(&main).unwrap();
        review_setup(&main);
        let edited = format!("{}# reviewed by Acme\n", read(&main, PREFIX_RULES));
        fs::write(main.join(PREFIX_RULES), &edited).unwrap();
        deploy_prefix(&main, "Acme deploys", None);
        crate::review::open(&main).unwrap();
        assert_eq!(read(&main, PREFIX_RULES), edited, "{name}");
    }
}

/// Upkeep records the policy it applied, so an edit saved before the record is
/// written still reaches the rules on the next request.
#[test]
fn an_edit_saved_during_upkeep_is_not_recorded_as_applied() {
    if !isolated(concat!(
        module_path!(),
        "::an_edit_saved_during_upkeep_is_not_recorded_as_applied"
    )) {
        return;
    }
    let folder = assert_fs::TempDir::new().unwrap();
    let main = folder.canonicalize().unwrap().join("direct");
    fs::create_dir(&main).unwrap();
    direct_project(&main);
    deploy_prefix(&main, "Acme deploys", Some(&["acme-deploy", "staging"]));
    review_setup(&main);
    let context = crate::review::open(&main).unwrap();
    let applied = policy_files(&main);

    deploy_prefix(&main, "Acme stopped deploying", None);
    record_checked(&context, &Store::open(&main).unwrap(), &applied, true).unwrap();
    crate::review::open(&main).unwrap();
    let rules = read(&main, PREFIX_RULES);
    assert!(!rules.contains("acme-deploy"), "{rules}");
    assert_eq!(rules, expected_prefix_rules(&main));
}

/// The rules let Codex skip its sandbox, so they wait until the workspace's
/// own hooks can run Shield.
#[test]
fn workspace_rules_wait_for_a_launcher_that_can_run() {
    use std::os::unix::fs::PermissionsExt;

    if !isolated(concat!(
        module_path!(),
        "::workspace_rules_wait_for_a_launcher_that_can_run"
    )) {
        return;
    }
    let folder = assert_fs::TempDir::new().unwrap();
    let base = folder.canonicalize().unwrap();
    let main = base.join("main");
    fs::create_dir(&main).unwrap();
    published_project(&main);
    let path = workspace(&main, "moved");
    git_init(&main);
    bind(&main, &path);
    let hooks = read(&path, HOOKS);
    fs::remove_file(path.join(HOOKS)).unwrap();
    let context = crate::review::open(&path).unwrap();

    // Another installation set the workspace up and was removed since.
    let binary = std::env::current_exe().unwrap().canonicalize().unwrap();
    let removed = base.join("removed-shield");
    let moved = |text: &str| text.replace(binary.to_str().unwrap(), removed.to_str().unwrap());
    crate::review::update_operator_fixture(&context, |operator| {
        let integration = moved(&operator["integration"].to_string());
        operator["integration"] = serde_json::from_str(&integration).unwrap();
        operator["integration"]["binary_digest"] = json!("0".repeat(64));
    })
    .unwrap();
    let pin = path.join(HUB.local_path);
    fs::write(&pin, moved(&read(&path, HUB.local_path))).unwrap();
    fs::write(path.join(HOOKS), moved(&hooks)).unwrap();
    let setup = || {
        crate::review::mcp::resume_setup(&context, "setup", &json!({})).unwrap();
        path.join(PREFIX_RULES).exists()
    };
    assert!(!setup());

    // A file nobody can run decides nothing either.
    fs::write(&removed, "").unwrap();
    assert!(!setup());
    fs::set_permissions(&removed, fs::Permissions::from_mode(0o700)).unwrap();

    // Hub refuses a private pin that other users can read.
    fs::set_permissions(&pin, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!setup());
    fs::set_permissions(&pin, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(setup());
    assert_eq!(read(&path, PREFIX_RULES), read(&main, PREFIX_RULES));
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

#[test]
fn opportunistic_resume_defers_while_lease_held_and_explicit_recheck_waits() {
    if !isolated(concat!(
        module_path!(),
        "::opportunistic_resume_defers_while_lease_held_and_explicit_recheck_waits"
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

    // First open adopts the committed Hub definition and publishes outputs.
    let context = crate::review::open(worktree.path()).unwrap();
    let original_rules = read(worktree.path(), PREFIX_RULES);
    // Remove the owned prefix file so upkeep has real work to do.
    fs::remove_file(worktree.path().join(PREFIX_RULES)).unwrap();

    // Hold the publication lease on another thread across both checks.
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let held_root = worktree.path().to_path_buf();
    let holder = std::thread::spawn(move || {
        let lease = ProjectionLease::acquire(&held_root, &|| Ok(())).unwrap();
        locked_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        drop(lease);
    });
    locked_rx.recv().unwrap();

    // Opportunistic resume returns Locked immediately instead of blocking
    // (the holder releases only after this call returns).
    assert!(matches!(resume(&context, None), Err(Error::Locked)));
    assert!(!worktree.path().join(PREFIX_RULES).try_exists().unwrap());

    // Explicit recheck waits on the busy lease and completes upkeep once
    // released; signal the holder only after the waiter hits contention.
    let checks = std::cell::Cell::new(0);
    let released = std::cell::Cell::new(false);
    recheck_checked(&context, &|| {
        checks.set(checks.get() + 1);
        if checks.get() >= 3 && !released.replace(true) {
            release_tx.send(()).unwrap();
        }
        Ok(())
    })
    .unwrap();
    assert!(checks.get() >= 3);
    holder.join().unwrap();
    assert_eq!(read(worktree.path(), PREFIX_RULES), original_rules);
}

#[test]
fn explicit_setup_waits_for_hub_adoption_when_startup_deferred() {
    if !isolated(concat!(
        module_path!(),
        "::explicit_setup_waits_for_hub_adoption_when_startup_deferred"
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

    // Hold the publication lease before the worktree's first open.
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let held_root = worktree.path().to_path_buf();
    let holder = std::thread::spawn(move || {
        let lease = ProjectionLease::acquire(&held_root, &|| Ok(())).unwrap();
        locked_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        drop(lease);
    });
    locked_rx.recv().unwrap();

    // Ordinary open defers adoption silently while the lease is busy.
    let context = crate::review::open(worktree.path()).unwrap();
    assert!(
        registration(&checkpoint(worktree.path()).operator)
            .unwrap()
            .is_none()
    );

    // Explicit setup waits for the lease, adopts the committed Hub definition
    // and publishes its agent outputs.
    let checks = std::cell::Cell::new(0);
    let released = std::cell::Cell::new(false);
    setup::resume_for_checked(&context, true, &|| {
        checks.set(checks.get() + 1);
        if checks.get() >= 3 && !released.replace(true) {
            release_tx.send(()).unwrap();
        }
        Ok(())
    })
    .unwrap();
    assert!(checks.get() >= 3);
    holder.join().unwrap();
    assert!(
        registration(&checkpoint(worktree.path()).operator)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        read(worktree.path(), PREFIX_RULES),
        expected_prefix_rules(worktree.path())
    );
}

#[test]
fn record_checked_does_not_stamp_a_changed_enforcement_mode() {
    if !isolated(concat!(
        module_path!(),
        "::record_checked_does_not_stamp_a_changed_enforcement_mode"
    )) {
        return;
    }
    let folder = assert_fs::TempDir::new().unwrap();
    let main = folder.canonicalize().unwrap().join("direct");
    fs::create_dir(&main).unwrap();
    direct_project(&main);
    deploy_prefix(&main, "Acme deploys", Some(&["acme-deploy", "staging"]));
    review_setup(&main);
    let context = crate::review::open(&main).unwrap();
    assert!(main.join(PREFIX_RULES).is_file());

    // Disable enforcement externally and attempt to stamp the new policy with
    // the stale `enabled = true` mode that ran before the edit.
    fs::write(
        main.join(".shield/config.local.yml"),
        "schema_version: 2\nenforcement: disabled\n",
    )
    .unwrap();
    let disabled_policy = policy_files(&main);
    let before = checkpoint(&main).operator[CHECKED].clone();
    record_checked(
        &context,
        &Store::open(&main).unwrap(),
        &disabled_policy,
        true,
    )
    .unwrap();
    assert_eq!(checkpoint(&main).operator[CHECKED], before);

    // The next open sees upkeep is still due and removes the prefix file.
    crate::review::open(&main).unwrap();
    assert!(!main.join(PREFIX_RULES).try_exists().unwrap());
}
