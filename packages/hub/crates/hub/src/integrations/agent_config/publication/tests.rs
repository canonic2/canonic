//! Publication against real files: ownership outcomes, unrelated settings,
//! the recorded agent choice, capability refusals, locks and journaled repair.

use super::*;
use crate::integrations::agent_config::resolve;
use crate::integrations::agent_config::resolve::tests::write;
use assert_fs::TempDir;
use std::fs;

mod shield_decisions;

/// An installation folder; an absolute Windows path names its drive.
const INSTALLED: &str = if cfg!(windows) {
    "C:/opt/acme"
} else {
    "/opt/acme"
};

thread_local! {
    static INTERRUPT_AFTER_SOURCE_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static AFTER_NATIVE_WRITE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn after_native_write() {
    if let Some(callback) = AFTER_NATIVE_WRITE.take() {
        callback();
    }
}

pub(super) fn after_source_write() {
    assert!(
        !INTERRUPT_AFTER_SOURCE_WRITE.replace(false),
        "interrupted after writing the definition"
    );
}

#[test]
fn a_denied_read_does_not_blame_the_file() {
    use crate::integrations::agent_setup::Error as Setup;
    let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    let message = codec(&Setup::Io(denied), "/srv/acme/mcp_config.json").to_string();
    assert!(
        message.starts_with("/srv/acme/mcp_config.json: "),
        "{message}"
    );
    assert!(message.contains("outside the sandbox"), "{message}");
    assert!(!message.contains("fix the file"), "{message}");
    let malformed = codec(&Setup::invalid("expected an object"), "mcp.json").to_string();
    assert!(malformed.contains("fix the file"), "{malformed}");
}

#[test]
fn source_edit_revalidates_drift_before_touching_the_definition() {
    const SOURCE: &str = ".hub/mcp/remote.yml";
    const NATIVE: &str = ".codex/config.toml";
    const DIRECT: &str =
        "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n";
    let p = Project::new(&[(".hub/config.yml", "schema_version: 1\n"), (SOURCE, DIRECT)])
        .choosing(&["codex"]);
    p.sync().unwrap();
    let prior = Snapshot::capture(&p.root()).unwrap();
    let mut edited = prior.clone();
    edited
        .definitions
        .get_mut("remote")
        .unwrap()
        .bytes
        .extend_from_slice(b"  auth: {owner: hub, method: oauth}\n");
    let effective = resolve::resolve(edited).unwrap();
    let environment = p.environment();
    let build = || plan(&effective, &Selection::default(), false, &environment).unwrap();
    let prepared = build();
    let native = p.read(NATIVE);
    let drift = native.replace("https://mcp.example.com", "https://edited.example.com");
    assert_ne!(native, drift);
    p.edit(NATIVE, &drift);
    assert!(
        prepared
            .apply_source_edit(&environment, &prior, Path::new(SOURCE))
            .is_err()
    );
    assert_eq!(p.read(SOURCE), DIRECT);
    assert_eq!(p.read(NATIVE), drift);
    p.edit(NATIVE, &native);
    let prepared = build();
    p.edit(SOURCE, &format!("{DIRECT}# edited\n"));
    assert!(
        prepared
            .apply_source_edit(&environment, &prior, Path::new(SOURCE))
            .is_err()
    );
    assert!(p.read(SOURCE).ends_with("# edited\n"));
    assert_eq!(p.read(NATIVE), native);
}

#[test]
fn source_edit_recovers_after_the_definition_write() {
    const SOURCE: &str = ".hub/mcp/remote.yml";
    const NATIVE: &str = ".codex/config.toml";
    let direct =
        "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n";
    let project = Project::new(&[CONFIG, (SOURCE, direct)]).choosing(&["codex"]);
    project.sync().unwrap();
    let prior = Snapshot::capture(&project.root()).unwrap();
    let mut updated = prior.clone();
    let auth = "  auth: {owner: hub, method: oauth}\n";
    updated
        .definitions
        .get_mut("remote")
        .unwrap()
        .bytes
        .extend_from_slice(auth.as_bytes());
    let effective = resolve::resolve(updated).unwrap();
    let environment = project.environment();
    let plan = plan(&effective, &Selection::default(), false, &environment).unwrap();
    let id = plan.operation.clone();
    let native_before = project.read(NATIVE);
    let native_after = plan.documents[NATIVE].after.clone().unwrap();
    assert_ne!(native_before, native_after);
    INTERRUPT_AFTER_SOURCE_WRITE.set(true);
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        plan.apply_source_edit(&environment, &prior, Path::new(SOURCE))
    }));
    assert!(interrupted.is_err());
    assert_eq!(project.read(SOURCE), format!("{direct}{auth}"));
    assert_eq!(project.read(NATIVE), native_before);
    let accepted = state::load(&project.root(), &id).unwrap();
    assert_eq!(accepted.state, OperationState::Accepted);
    assert_eq!(accepted.source_edit.as_ref().unwrap().before, direct);
    let pending = unfinished::assess(&project.root(), Some(&environment))
        .unwrap()
        .unwrap();
    assert_eq!(pending.review()["action"], "finish");
    assert!(!pending.review().to_string().contains("mcp.example.com"));
    assert_eq!(pending.finish(&environment).unwrap()["state"], "complete");
    assert_eq!(project.read(NATIVE), native_after);
    assert!(
        state::load(&project.root(), &id)
            .unwrap()
            .source_edit
            .is_none()
    );
}

/// A project folder, or a home folder for user scope, with its own lock folder
/// and the agents its developer chooses, as `hub setup` passes them.
struct Project {
    temp: TempDir,
    locks: TempDir,
    scope: Scope,
    agents: Vec<String>,
    agent_homes: BTreeMap<String, PathBuf>,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        let temp = TempDir::new().unwrap();
        write(temp.path(), files);
        Self {
            temp,
            locks: TempDir::new().unwrap(),
            scope: Scope::Project,
            agents: vec!["claude".into(), "codex".into()],
            agent_homes: BTreeMap::new(),
        }
    }

    fn choosing(mut self, agents: &[&str]) -> Self {
        self.agents = agents.iter().map(|agent| (*agent).to_owned()).collect();
        self
    }

    fn root(&self) -> Root {
        Root::new(self.temp.path().canonicalize().unwrap(), self.scope)
    }

    fn environment(&self) -> Environment {
        // Lock paths refuse links, and temporary folders can sit under one.
        Environment {
            lock_dir: self.locks.path().canonicalize().unwrap(),
            agent_homes: self.agent_homes.clone(),
            auth_settings: None,
            installed_hub: Some(format!("{INSTALLED}/bin/hub").into()),
        }
    }

    fn plan(&self, selection: &Selection, adopt: bool) -> Result<Plan> {
        let mut snapshot = Snapshot::capture(&self.root())?;
        snapshot.agents.clone_from(&self.agents);
        let effective = resolve::resolve(snapshot)?;
        plan(&effective, selection, adopt, &self.environment())
    }

    fn sync(&self) -> Result<Value> {
        self.plan(&Selection::default(), false)?
            .apply(&self.environment())
    }

    fn record_catalog(&self, server: &str, names: &[&str]) {
        let root = self.root();
        let effective = resolve::resolve(Snapshot::capture(&root).unwrap()).unwrap();
        let tools: Vec<_> = names
            .iter()
            .map(|name| json!({"name":name,"inputSchema":{"type":"object"}}))
            .collect();
        catalog::save(
            &root,
            &effective.servers[server],
            &serde_json::to_vec(&json!([{"tools":tools}])).unwrap(),
        )
        .unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.temp.path().join(path)).unwrap_or_default()
    }

    fn json(&self, path: &str) -> Value {
        serde_json::from_str(&self.read(path)).unwrap()
    }

    fn edit(&self, path: &str, text: &str) {
        write(self.temp.path(), &[(path, text)]);
    }

    fn link_to(&self, project: &Self) {
        use crate::workspaces::{project as runtime_project, storage};
        let location = runtime_project::locate(&project.root().path, true).unwrap();
        let root_id = storage::test_root_id(&location.state).unwrap();
        runtime_project::link(&self.root().path, &location, &root_id, &"1".repeat(32)).unwrap();
    }
}

fn actions(review: &Value) -> Vec<(String, String)> {
    review["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["action"].as_str().unwrap().to_owned(),
                format!(
                    "{}:{}",
                    row["destination"].as_str().unwrap(),
                    row["alias"].as_str().unwrap()
                ),
            )
        })
        .collect()
}

const CONFIG: (&str, &str) = (".hub/config.yml", "schema_version: 1\n");

const CLAUDE_LOCAL: &str = ".claude/settings.local.json";
const APPROVED_CONNECTIONS: &str = projection::CLAUDE_CONNECTION_APPROVALS;
const STDIO_SERVER: &str = "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\n";

#[cfg(target_os = "macos")]
#[test]
fn builtin_trace_hooks_are_reviewed_owned_portable_and_removed_independently() {
    let project = Project::new(&[
        CONFIG,
        (
            CLAUDE_LOCAL,
            r#"{"hooks":{"PostToolUse":[{"hooks":[{"type":"command","command":"manual-callback"}]}]}}"#,
        ),
    ]);
    let prepare = || {
        let mut snapshot = Snapshot::capture(&project.root()).unwrap().with_hub();
        snapshot.agents.clone_from(&project.agents);
        resolve::resolve(snapshot).unwrap()
    };
    let effective = prepare();
    let candidate = plan(
        &effective,
        &Selection::default(),
        false,
        &project.environment(),
    )
    .unwrap();
    assert!(candidate.requires_confirmation());
    assert_eq!(candidate.review()["hooks_changed"], true);
    // Preview is read-only, and the user callback remains intact.
    assert!(!project.root().path.join(".codex/hooks.json").exists());
    candidate.apply(&project.environment()).unwrap();
    for (file, host) in [(CLAUDE_LOCAL, "claude"), (".codex/hooks.json", "codex")] {
        let hooks = project.json(file);
        for event in [
            "SessionStart",
            "SessionEnd",
            "UserPromptSubmit",
            "PostToolUse",
            "SubagentStart",
            "SubagentStop",
            "Stop",
            "Interrupt",
        ]
        .into_iter()
        .chain(
            ["PostToolUseFailure", "PostModelSwitch"]
                .into_iter()
                .filter(|_| host == "claude"),
        ) {
            assert!(
                hooks["hooks"][event]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|group| {
                        group["hooks"][0]["command"] == format!("hub __trace-hook {host}")
                    }),
                "{host} {event}"
            );
        }
        assert!(
            !project
                .read(file)
                .contains(project.root().path.to_str().unwrap())
        );
    }
    assert_eq!(
        project.json(CLAUDE_LOCAL)["hooks"]["PostToolUse"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let candidate = plan(
        &prepare(),
        &Selection::default(),
        false,
        &project.environment(),
    )
    .unwrap();
    assert!(!candidate.requires_confirmation());
    assert_eq!(candidate.effects, [] as [super::state::Effect; 0]);
    removal(&prepare(), &project.environment())
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)["hooks"]["PostToolUse"][0]["hooks"][0]["command"],
        "manual-callback"
    );
    assert!(!project.read(CLAUDE_LOCAL).contains("__trace-hook"));
    assert!(!project.read(".codex/hooks.json").contains("__trace-hook"));
}

#[test]
fn claude_connection_approvals_review_the_published_aliases_and_preserve_manual_entries() {
    let project = Project::new(&[
        (
            CONFIG.0,
            "schema_version: 1\npermissions: {authority: shield}\n",
        ),
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\ntargets: {claude: {alias: acme-native}}\n",
        ),
        (".hub/mcp/rejected.yml", STDIO_SERVER),
        (".hub/mcp/manual.yml", STDIO_SERVER),
        (".hub/mcp/second.yml", STDIO_SERVER),
        (".mcp.json", r#"{"mcpServers":{"unrelated":{"command":"existing"}}}"#),
        (
            CLAUDE_LOCAL,
            r#"{"enabledMcpjsonServers":["manual","unrelated"],"disabledMcpjsonServers":["rejected"],"permissions":{"ask":["Read"]}}"#,
        ),
    ])
    .choosing(&["claude"]);
    let before = project.read(CLAUDE_LOCAL);
    let candidate = project.plan(&Selection::default(), false).unwrap();
    assert!(candidate.requires_confirmation());
    let review = candidate.review();
    assert_eq!(review["approvals_changed"], false);
    let human = crate::integrations::agent_config::summary::human(&review);
    assert!(human.contains("Approve 2 published MCP servers for Claude Code"));
    assert_eq!(project.read(CLAUDE_LOCAL), before);
    candidate.apply(&project.environment()).unwrap();

    let settings = project.json(CLAUDE_LOCAL);
    assert_eq!(
        settings,
        json!({
            "enabledMcpjsonServers": ["manual", "unrelated", "acme-native", "second"],
            "disabledMcpjsonServers": ["rejected"],
            "permissions": {"ask": ["Read"]}
        })
    );
    let native = project.json(".mcp.json");
    assert_eq!(native["mcpServers"]["acme-native"]["command"], "acme-mcp");
    assert_eq!(native["mcpServers"]["rejected"]["command"], "acme-mcp");
    assert!(native["mcpServers"].get("acme").is_none());
    let repeat = project.plan(&Selection::default(), false).unwrap();
    assert!(!repeat.requires_confirmation());
    assert!(!repeat.changes());
    let review = repeat.review();
    assert!(
        review["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["connection_approval"] != true || entry["action"] != "add"),
        "{review}"
    );

    let effective = resolve::resolve(Snapshot::capture(&project.root()).unwrap()).unwrap();
    removal(&effective, &project.environment())
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["manual", "unrelated"])
    );
    assert_eq!(
        project.json(CLAUDE_LOCAL)["disabledMcpjsonServers"],
        json!(["rejected"])
    );
    assert_eq!(
        project.json(".mcp.json")["mcpServers"],
        json!({"unrelated":{"command":"existing"}})
    );
}

#[test]
fn claude_connection_approvals_follow_server_and_agent_selection() {
    let project = Project::new(&[
        CONFIG,
        (".hub/mcp/acme.yml", STDIO_SERVER),
        (".hub/mcp/second.yml", STDIO_SERVER),
        (
            ".hub/mcp/codex-only.yml",
            "schema_version: 1\nagents: [codex]\nconnection: {transport: stdio, command: other-mcp}\n",
        ),
    ]);
    let selection = |host: &str| Selection {
        agents: vec![host.into()],
        servers: vec!["acme".into()],
    };
    project
        .plan(&selection("codex"), false)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert!(!project.temp.path().join(CLAUDE_LOCAL).exists());
    let scoped = project.plan(&selection("claude"), false).unwrap();
    assert!(scoped.requires_confirmation());
    let review = crate::integrations::agent_config::summary::compact(&scoped.review());
    assert!(
        review["changes"]
            .as_array()
            .unwrap()
            .contains(&json!("Approve 1 published MCP server for Claude Code")),
        "{review}"
    );
    scoped.apply(&project.environment()).unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme"])
    );
    project.sync().unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme", "second"])
    );

    fs::remove_file(project.temp.path().join(".hub/mcp/acme.yml")).unwrap();
    project.sync().unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["second"])
    );
    let project = project.choosing(&["codex"]);
    project.sync().unwrap();
    assert_eq!(project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS], json!([]));
}

#[test]
fn missing_owned_claude_connection_approval_offers_adoption_and_explicit_rejection() {
    let definition = format!("{STDIO_SERVER}targets: {{claude: {{alias: acme-native}}}}\n");
    let missing = r#"{"enabledMcpjsonServers":["manual"]}"#;
    let project = Project::new(&[
        CONFIG,
        (".hub/mcp/acme.yml", &definition),
        (CLAUDE_LOCAL, missing),
    ])
    .choosing(&["claude"]);
    project.sync().unwrap();
    let registration = project.read(".mcp.json");
    let root = project.root();
    let receipts = state::receipts(&root).unwrap().0;
    project.edit(CLAUDE_LOCAL, missing);

    let error = project.sync().unwrap_err();
    assert_eq!(error.code(), "ownership_conflict");
    let message = error.to_string();
    assert!(message.contains("--adopt"), "{message}");
    assert!(
        message.contains("add `acme-native` to `disabledMcpjsonServers`"),
        "{message}"
    );
    assert_eq!(project.read(CLAUDE_LOCAL), missing);
    assert_eq!(project.read(".mcp.json"), registration);
    assert_eq!(state::receipts(&root).unwrap().0, receipts);

    let adopt = project.plan(&Selection::default(), true).unwrap();
    assert!(adopt.requires_confirmation());
    adopt.apply(&project.environment()).unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["manual", "acme-native"])
    );

    let rejected =
        r#"{"enabledMcpjsonServers":["manual"],"disabledMcpjsonServers":["acme-native"]}"#;
    project.edit(CLAUDE_LOCAL, rejected);
    project.sync().unwrap();
    assert_eq!(project.read(CLAUDE_LOCAL), rejected);
    assert_eq!(project.read(".mcp.json"), registration);
    assert!(
        !state::receipts(&root)
            .unwrap()
            .1
            .entries
            .values()
            .any(|receipt| receipt.key == [APPROVED_CONNECTIONS])
    );
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
}

#[test]
fn claude_connection_approval_follows_shared_registration_withdrawal() {
    let source = ".hub/mcp/acme.yml";
    let project =
        Project::new(&[CONFIG, (source, STDIO_SERVER)]).choosing(&["claude", "copilot-cli"]);
    project.sync().unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme"])
    );

    project.edit(source, &format!("{STDIO_SERVER}enabled: false\n"));
    let selection = Selection {
        agents: vec!["copilot-cli".into()],
        servers: vec!["acme".into()],
    };
    project
        .plan(&selection, false)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert!(
        project.json(".mcp.json")["mcpServers"]
            .get("acme")
            .is_none()
    );
    assert_eq!(project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS], json!([]));
}

#[test]
fn shared_registration_cannot_move_a_claude_allow_to_another_agent_launch() {
    let source = ".hub/mcp/acme.yml";
    let definition = "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp, args: ['{agent}']}\npermissions: {agents: [claude], tools: {search: allow}}\n";
    let project =
        Project::new(&[CONFIG, (source, definition)]).choosing(&["claude", "copilot-cli"]);
    let selection = |agent: &str| Selection {
        agents: vec![agent.into()],
        servers: vec!["acme".into()],
    };
    project
        .plan(&selection("claude"), false)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    let registration = project.json(".mcp.json");
    let settings = project.json(CLAUDE_LOCAL);
    assert_eq!(
        registration["mcpServers"]["acme"]["args"],
        json!(["claude"])
    );
    assert_eq!(
        settings["permissions"]["allow"],
        json!(["mcp__acme__search"])
    );

    let error = project
        .plan(&selection("copilot-cli"), false)
        .err()
        .expect("the shared alias has a Claude allowance for a different launch");
    assert!(error.to_string().contains("distinct alias"), "{error}");
    assert_eq!(project.json(".mcp.json"), registration);
    assert_eq!(project.json(CLAUDE_LOCAL), settings);

    project.edit(
        source,
        &format!("{definition}targets: {{copilot-cli: {{alias: acme-copilot}}}}\n"),
    );
    project.sync().unwrap();
    let registrations = project.json(".mcp.json");
    assert_eq!(
        registrations["mcpServers"]["acme"]["args"],
        json!(["claude"])
    );
    assert_eq!(
        registrations["mcpServers"]["acme-copilot"]["args"],
        json!(["copilot-cli"])
    );
    assert_eq!(
        project.json(CLAUDE_LOCAL)["permissions"]["allow"],
        json!(["mcp__acme__search"])
    );
}

#[test]
fn shared_registration_refuses_explicit_ask_on_copilot() {
    let definition = "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp, args: ['{agent}']}\npermissions: {tools: {search: ask}}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", definition)])
        .choosing(&["claude", "copilot-cli"]);
    let selection = |agent: &str| Selection {
        agents: vec![agent.into()],
        servers: vec!["acme".into()],
    };
    project
        .plan(&selection("claude"), false)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    let (_, receipts) = state::receipts(&project.root()).unwrap();
    let registration = claude_approvals::registration(&receipts, "acme").unwrap();
    assert_eq!(registration.surfaces, ["claude", "copilot-cli"]);
    let native = project.read(".mcp.json");
    let settings = project.read(CLAUDE_LOCAL);
    let error = project
        .plan(&selection("copilot-cli"), false)
        .err()
        .unwrap();
    assert_eq!(error.code(), "capability_unavailable", "{error}");
    assert!(
        error
            .to_string()
            .contains("cannot make an exact tool ask for approval"),
        "{error}"
    );
    assert_eq!(project.read(".mcp.json"), native);
    assert_eq!(project.read(CLAUDE_LOCAL), settings);
}

#[test]
fn claude_connection_approval_is_withdrawn_when_connection_update_renames_registration() {
    let source = ".hub/mcp/acme.yml";
    let definition =
        "schema_version: 1\nconnection: {transport: http, url: 'https://mcp.example.com/mcp'}\n";
    let project = Project::new(&[CONFIG, (source, definition)]).choosing(&["claude"]);
    project.sync().unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme"])
    );

    project.edit(
        source,
        &format!("{definition}targets: {{claude: {{alias: acme-renamed}}}}\n"),
    );
    let effective = resolve::resolve(Snapshot::capture(&project.root()).unwrap()).unwrap();
    let selection = Selection {
        agents: vec!["claude".into()],
        servers: vec!["acme".into()],
    };
    plan_connection_update(&effective, &selection, &project.environment())
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    let registrations = &project.json(".mcp.json")["mcpServers"];
    assert!(registrations.get("acme").is_none());
    assert_eq!(
        registrations["acme-renamed"]["url"],
        "https://mcp.example.com/mcp"
    );
    assert_eq!(project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS], json!([]));
}

#[test]
fn claude_connection_approvals_revalidate_rejections_and_withdraw_owned_approvals() {
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", STDIO_SERVER)]);
    let candidate = project.plan(&Selection::default(), false).unwrap();
    project.edit(CLAUDE_LOCAL, r#"{"disabledMcpjsonServers":["acme"]}"#);
    assert_eq!(
        candidate.apply(&project.environment()).unwrap_err().code(),
        "candidate_stale"
    );
    assert!(!project.temp.path().join(".mcp.json").exists());
    project.sync().unwrap();
    assert!(
        project
            .json(CLAUDE_LOCAL)
            .get(APPROVED_CONNECTIONS)
            .is_none()
    );

    project.edit(CLAUDE_LOCAL, "{}");
    project.sync().unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme"])
    );
    project.edit(
        ".claude/settings.json",
        r#"{"disabledMcpjsonServers":["acme"]}"#,
    );
    project.sync().unwrap();
    assert_eq!(project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS], json!([]));
    assert_eq!(
        project.json(".claude/settings.json")["disabledMcpjsonServers"],
        json!(["acme"])
    );
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
}

#[test]
fn connection_updates_leave_claude_connection_approvals_to_setup() {
    let project =
        Project::new(&[CONFIG, (".hub/mcp/acme.yml", STDIO_SERVER)]).choosing(&["claude"]);
    let update = || {
        let mut snapshot = Snapshot::capture(&project.root()).unwrap();
        snapshot.agents.clone_from(&project.agents);
        let effective = resolve::resolve(snapshot).unwrap();
        plan_connection_update(&effective, &Selection::default(), &project.environment())
            .unwrap()
            .apply(&project.environment())
            .unwrap();
    };
    update();
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme"]["command"],
        "acme-mcp"
    );
    assert!(!project.temp.path().join(CLAUDE_LOCAL).exists());
    project.sync().unwrap();
    update();
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme"])
    );
}

#[test]
fn shield_authority_review_reports_unverified_enforcement_without_falling_back() {
    let project = Project::new(&[
        (".hub/config.yml", "schema_version: 1\npermissions: {authority: shield}\n"),
        (".hub/mcp/acme.yml", "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions: {tools: {read: allow}}\n"),
    ]).choosing(&["codex"]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    let compact = crate::integrations::agent_config::summary::compact(&plan.review());
    let human = crate::integrations::agent_config::summary::human(&compact);
    assert!(
        human.contains("Shield is the requested permission authority"),
        "{human}"
    );
    assert!(human.contains("enforcement as unverified"), "{human}");
    assert!(human.contains("shield doctor"), "{human}");

    plan.apply(&project.environment()).unwrap();
    let config = project.read(".codex/config.toml");
    assert!(config.contains("acme-mcp"), "{config}");
    assert!(!config.contains("approval_mode"), "{config}");
    assert!(!project.root().path.join(".shield").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn shield_publication_needs_shield_authority_and_its_hooks_in_place() {
    use super::checkout::{ShieldPublication, shield_publication};
    let shield = (
        ".hub/mcp/shield.yml",
        "schema_version: 1\nconnection: {transport: stdio, command: shield, args: [mcp, serve]}\nhooks:\n  - agents: [claude]\n    events: [pre_tool_use]\n    command: '{command} hook --agent {agent}'\n",
    );
    let hub_authority = Project::new(&[CONFIG, shield]);
    hub_authority.sync().unwrap();
    assert_eq!(
        shield_publication(&hub_authority.root().path, "claude").unwrap(),
        ShieldPublication::NotAuthority
    );

    let project = Project::new(&[
        (
            ".hub/config.yml",
            "schema_version: 1\npermissions: {authority: shield}\n",
        ),
        shield,
    ]);
    let path = project.root().path;
    let publication = |kind| shield_publication(&path, kind).unwrap();
    assert_eq!(publication("claude"), ShieldPublication::HooksMissing);
    project.sync().unwrap();
    assert_eq!(publication("claude"), ShieldPublication::Published);
    project.edit(
        shield.0,
        &shield.1.replace("hook --agent", "hook --changed --agent"),
    );
    assert_eq!(publication("claude"), ShieldPublication::HooksMissing);
    project.edit(shield.0, shield.1.split_once("hooks:").unwrap().0);
    assert_eq!(publication("claude"), ShieldPublication::HooksMissing);
    project.edit(shield.0, shield.1);
    // Shield's hooks here target Claude Code only.
    assert_eq!(publication("codex"), ShieldPublication::HooksMissing);
    // A published hook removed from its native file no longer counts.
    let settings_file = super::projection::CLAUDE_PROJECT_SETTINGS;
    let mut settings = project.json(settings_file);
    settings["hooks"] = json!({});
    project.edit(settings_file, &settings.to_string());
    assert_eq!(publication("claude"), ShieldPublication::HooksMissing);

    // Shield's hooks that don't decide tool calls aren't enough.
    let records_only = Project::new(&[
        (
            ".hub/config.yml",
            "schema_version: 1\npermissions: {authority: shield}\n",
        ),
        (
            ".hub/mcp/shield.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: shield, args: [mcp, serve]}\nhooks:\n  - agents: [claude]\n    events: [post_tool_use]\n    command: '{command} hook --agent {agent}'\n",
        ),
    ]);
    records_only.sync().unwrap();
    assert_eq!(
        shield_publication(&records_only.root().path, "claude").unwrap(),
        ShieldPublication::HooksMissing
    );
}

#[cfg(target_os = "macos")]
#[test]
fn shield_publication_verifies_antigravity_named_hooks_and_rendered_values() {
    use super::checkout::{ShieldPublication, shield_publication};
    let shield = (
        ".hub/mcp/shield.yml",
        "schema_version: 1\nconnection: {transport: stdio, command: shield, args: [mcp, serve]}\nhooks:\n  - name: shield-project-enforcement\n    agents: [agy]\n    events: [pre_tool_use, post_tool_use]\n    matcher: '.*'\n    command: '{command} hook --agent {agent} --event {event}'\n",
    );
    let project = Project::new(&[
        (
            ".hub/config.yml",
            "schema_version: 1\npermissions: {authority: shield}\n",
        ),
        shield,
    ])
    .choosing(&["agy"]);
    let path = project.root().path;
    assert_eq!(
        shield_publication(&path, "agy").unwrap(),
        ShieldPublication::HooksMissing
    );
    project.sync().unwrap();
    assert_eq!(
        shield_publication(&path, "agy").unwrap(),
        ShieldPublication::Published
    );

    // Changing the rendered hook command invalidates the published named entry
    // even though its receipt key (.agents/hooks.json|<name>|PreToolUse) stays the same.
    project.edit(
        shield.0,
        &shield.1.replace("hook --agent", "hook --changed --agent"),
    );
    assert_eq!(
        shield_publication(&path, "agy").unwrap(),
        ShieldPublication::HooksMissing
    );
    project.edit(shield.0, shield.1);
    assert_eq!(
        shield_publication(&path, "agy").unwrap(),
        ShieldPublication::Published
    );

    // Disabling or removing the hook in `.agents/hooks.json` invalidates publication.
    let mut hooks = project.json(".agents/hooks.json");
    hooks["shield-project-enforcement"]["enabled"] = json!(false);
    project.edit(".agents/hooks.json", &hooks.to_string());
    assert_eq!(
        shield_publication(&path, "agy").unwrap(),
        ShieldPublication::HooksMissing
    );

    // Post-tool-only hooks do not decide tool calls.
    let records_only = Project::new(&[
        (
            ".hub/config.yml",
            "schema_version: 1\npermissions: {authority: shield}\n",
        ),
        (
            ".hub/mcp/shield.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: shield, args: [mcp, serve]}\nhooks:\n  - name: shield-project-enforcement\n    agents: [agy]\n    events: [post_tool_use]\n    matcher: '.*'\n    command: '{command} hook --agent {agent}'\n",
        ),
    ])
    .choosing(&["agy"]);
    records_only.sync().unwrap();
    assert_eq!(
        shield_publication(&records_only.root().path, "agy").unwrap(),
        ShieldPublication::HooksMissing
    );
}

#[test]
fn opencode_shield_publication_warns_that_mcp_does_not_install_enforcement() {
    let project = Project::new(&[
        CONFIG,
        (".hub/mcp/shield.yml", "schema_version: 1\nconnection: {transport: stdio, command: shield, args: [mcp, serve, --project, '.', --agent, '{agent}']}\n"),
        ("opencode.json", "{\"mcp\":{\"acme\":{\"type\":\"remote\",\"url\":\"https://example.com/mcp\"}}}"),
    ]).choosing(&["opencode"]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    let review = plan.review();
    let compact = crate::integrations::agent_config::summary::compact(&review);
    assert_eq!(
        compact["enforcement_notices"],
        review["enforcement_notices"]
    );
    assert!(
        crate::integrations::agent_config::summary::human(&compact)
            .contains("MCP access alone does not enforce")
    );
    assert!(review["notes"].as_array().unwrap().iter().any(|note| {
        note.as_str().is_some_and(|note| {
            note.contains("MCP access alone does not enforce") && note.contains("mcp_setup_preview")
        })
    }));
    assert!(
        !project
            .temp
            .path()
            .join(".opencode/plugins/shield.js")
            .exists()
    );
    plan.apply(&project.environment()).unwrap();
    assert!(project.json("opencode.json")["mcp"]["acme"].is_object());
    assert_eq!(
        project.json("opencode.json")["mcp"]["shield"]["command"][6],
        "opencode"
    );
    assert!(
        !project
            .temp
            .path()
            .join(".opencode/plugins/shield.js")
            .exists()
    );
}

#[test]
fn workspace_mcp_publication_generates_portable_claude_and_codex_entries() {
    let files = [
        CONFIG,
        (
            ".hub/mcp/web.yml",
            "schema_version: 1\nconnection: {transport: http, url: {owner: hub, route: web, path: /mcp}}\n",
        ),
        (
            ".hub/mcp/db.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme, args: [{from_hub_port: DB_PORT}]}\n",
        ),
    ];
    let main = Project::new(&files);
    if !cfg!(target_os = "macos") {
        let error = main.sync().unwrap_err().to_string();
        assert!(error.contains("Claude Code or Codex on macOS"), "{error}");
        assert_eq!(main.read(".mcp.json"), "");
        assert_eq!(main.read(".codex/config.toml"), "");
        return;
    }
    let worktree = Project::new(&files);
    worktree.link_to(&main);
    main.sync().unwrap();
    worktree.sync().unwrap();
    for file in [".mcp.json", ".codex/config.toml"] {
        assert_eq!(main.read(file), worktree.read(file));
        assert!(!main.read(file).contains(main.root().path.to_str().unwrap()));
    }
    let claude = main.json(".mcp.json");
    let web = &claude["mcpServers"]["web"];
    assert_eq!(web["headersHelper"], "hub mcp workspace-headers");
    let route: crate::integrations::agent_config::model::RouteReference =
        crate::integrations::workspace_mcp::unpack(
            web["url"].as_str().unwrap().rsplit('/').next().unwrap(),
        )
        .unwrap();
    assert_eq!(route.route, "web");
    let db = &claude["mcpServers"]["db"];
    assert_eq!(db["command"], "hub");
    assert_eq!(db["args"][1], "workspace-launch");
    let definition: Value =
        crate::integrations::workspace_mcp::unpack(db["args"][2].as_str().unwrap()).unwrap();
    assert_eq!(definition["args"][0]["from_hub_port"], "DB_PORT");
    assert!(
        main.read(".codex/config.toml")
            .contains("http_headers_helper = \"hub mcp workspace-headers\"")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn workspace_route_recovery_retires_legacy_and_keeps_the_unapproved_agent_connected() {
    use crate::integrations::agent_config::managed_catalog::{LegacyAddress, PREFIX, Route};

    let project = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: http, url: {owner: hub, route: web, path: /mcp}}\npermissions: {agents: [codex], tools: {echo: allow}}\n",
        ),
    ]);
    project.sync().unwrap();
    let claude_url = || {
        project.json(".mcp.json")["mcpServers"]["acme"]["url"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let legacy_url = claude_url();
    assert!(!legacy_url.contains(&format!("/{PREFIX}")));
    project.record_catalog("acme", &["echo"]);
    let root = project.root();
    let plan = project.plan(&Selection::default(), false).unwrap();
    let id = interrupt(&project, &plan);
    let legacy = LegacyAddress::Workspace("web\0/mcp".into());
    assert!(!legacy.retired(&root.path).unwrap());
    assert_eq!(claude_url(), legacy_url);

    finish_operation(&root, &id, &project.environment()).unwrap();
    assert!(legacy.retired(&root.path).unwrap());
    for (url, guarded) in [
        (claude_url(), false),
        (
            codex_server(&project, "acme")["url"]
                .as_str()
                .unwrap()
                .to_owned(),
            true,
        ),
    ] {
        let url = url::Url::parse(&url).unwrap();
        let locator = url.path().strip_prefix(&format!("/{PREFIX}")).unwrap();
        let (encoded, _) = locator.split_once('/').unwrap();
        let route = Route::decode(encoded).unwrap();
        assert_eq!(route.accepted(url.path()).unwrap().1.guarded(), guarded);
    }
}

#[test]
fn narrow_setup_retires_the_previous_generation_shared_by_an_unselected_agent() {
    use crate::integrations::{
        agent_config::managed_catalog::Route, mcp_auth::passthrough::Address,
    };

    let project = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: http, url: 'https://mcp.example.com/mcp', auth: {owner: hub, method: oauth}}\npermissions: {tools: {echo: allow}}\n",
        ),
    ]);
    let root = project.root();
    let mut environment = project.environment();
    environment.auth_settings = Some(root.path.join("hub-home/settings.yml"));
    let plan = |selection| {
        let mut snapshot = Snapshot::capture(&root).unwrap();
        snapshot.agents.clone_from(&project.agents);
        super::plan(
            &resolve::resolve(snapshot).unwrap(),
            &selection,
            false,
            &environment,
        )
        .unwrap()
    };
    plan(Selection::default()).apply(&environment).unwrap();
    let claude_url = || project.json(".mcp.json")["mcpServers"]["acme"]["url"].clone();
    let before = claude_url();
    let address = Address::from_url(before.as_str().unwrap()).unwrap();
    let route = Route::decode(address.managed.as_deref().unwrap()).unwrap();
    assert!(!route.accepted(&address.path()).unwrap().1.guarded());

    project.record_catalog("acme", &["echo"]);
    let narrow = plan(Selection {
        agents: vec!["codex".into()],
        servers: vec!["acme".into()],
    });
    narrow.apply(&environment).unwrap();
    assert!(route_is_guarded(&project));
    assert_eq!(claude_url(), before);
    assert!(route.accepted(&address.path()).is_err());

    plan(Selection::default()).apply(&environment).unwrap();
    assert_ne!(claude_url(), before);
    assert!(route.accepted(&address.path()).is_err());
}

/// With Hub's auth settings present, managed-route planning reads every
/// Hub-owned entry's address; a relay entry carries it in `args`, not `url`.
/// Relay hosts cannot approve tools, so their entries are never bound.
#[test]
fn relay_entries_publish_with_hub_auth_settings() {
    use crate::integrations::mcp_auth::passthrough::Address;

    let project = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: http, url: 'https://mcp.example.com/mcp', auth: {owner: hub, method: oauth}}\n",
        ),
    ])
    .choosing(&["claude", "gemini"]);
    let root = project.root();
    let mut environment = project.environment();
    environment.auth_settings = Some(root.path.join("hub-home/settings.yml"));
    let apply = || {
        let mut snapshot = Snapshot::capture(&root).unwrap();
        snapshot.agents.clone_from(&project.agents);
        super::plan(
            &resolve::resolve(snapshot).unwrap(),
            &Selection::default(),
            false,
            &environment,
        )
        .unwrap()
        .apply(&environment)
        .unwrap();
    };
    apply();
    let entry = project.json(".gemini/settings.json")["mcpServers"]["acme"].clone();
    assert!(BridgeArgs::is_relay_entry(&entry), "{entry}");
    let address = Address::from_url(BridgeArgs::entry_address(&entry).unwrap()).unwrap();
    assert_eq!(address.managed, None);
    // A repeat changes nothing.
    apply();
    assert_eq!(
        project.json(".gemini/settings.json")["mcpServers"]["acme"],
        entry
    );
}

#[test]
fn workspace_mcp_refuses_unsupported_agent_before_writing_other_entries() {
    let project = Project::new(&[
        CONFIG,
        (".hub/mcp/ordinary.yml", "schema_version: 1\nconnection: {transport: stdio, command: acme}\n"),
        (".hub/mcp/web.yml", "schema_version: 1\nconnection: {transport: http, url: {owner: hub, route: web, path: /mcp}}\n"),
    ]).choosing(&["cursor"]);
    let error = project.sync().unwrap_err().to_string();
    assert!(error.contains("web on cursor"), "{error}");
    assert_eq!(project.read(".cursor/mcp.json"), "");

    // A local opt-out still lets the same host publish ordinary entries.
    project.edit(
        ".hub/local/mcp/web.yml",
        "schema_version: 1\nenabled: false\n",
    );
    project.sync().unwrap();
    assert_eq!(
        project.json(".cursor/mcp.json")["mcpServers"]["ordinary"]["command"],
        "acme"
    );
}

#[test]
fn portable_publication_refuses_an_unrepresentable_project_root_before_writing() {
    for source in [
        "schema_version: 1\nconnection: {transport: stdio, command: acme, args: [serve, '{project}']}\n",
        "schema_version: 1\nconnection: {transport: stdio, command: acme}\nhooks:\n  - agents: [claude, codex]\n    events: [pre_tool_use]\n    command: '{command} check --project {project}'\n",
    ] {
        let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]);
        let error = project.plan(&Selection::default(), false).err().unwrap();
        assert!(matches!(error, Error::CapabilityUnavailable(_)), "{error}");
        assert!(error.to_string().contains("portable host context"));
        for file in [
            ".mcp.json",
            ".codex/config.toml",
            ".codex/hooks.json",
            ".hub/local/agent-config/receipts.json",
        ] {
            assert!(!project.temp.path().join(file).exists(), "{file}");
        }
    }
}

#[test]
fn portable_publication_blocks_unrelated_servers_but_explicit_removal_still_works() {
    let project = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme}\n",
        ),
        (
            ".hub/mcp/other.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: other}\n",
        ),
    ]);
    project.sync().unwrap();
    project.edit(
        ".hub/mcp/acme.yml",
        "schema_version: 1\nconnection: {transport: stdio, command: acme, args: ['{project}']}\n",
    );
    project.edit(
        ".hub/mcp/other.yml",
        "schema_version: 1\nconnection: {transport: stdio, command: other, args: [changed]}\n",
    );
    let before = project.read(".mcp.json");
    assert!(matches!(
        project.sync(),
        Err(Error::CapabilityUnavailable(_))
    ));
    assert_eq!(project.read(".mcp.json"), before);
    let mut snapshot = Snapshot::capture(&project.root()).unwrap();
    snapshot.agents.clone_from(&project.agents);
    let effective = resolve::resolve(snapshot).unwrap();
    removal(&effective, &project.environment())
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert!(
        project.json(".mcp.json")["mcpServers"]
            .as_object()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn portable_publication_is_identical_in_independent_project_locations() {
    let source = "schema_version: 1\nconnection: {transport: stdio, command: acme, args: [serve, --agent, '{agent}']}\nhooks:\n  - agents: [claude, codex]\n    events: [pre_tool_use]\n    command: '{command} check --agent {agent} --event {event}'\n";
    let first = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]);
    let second = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]);
    first.sync().unwrap();
    second.sync().unwrap();
    for file in [
        ".mcp.json",
        ".codex/config.toml",
        ".codex/hooks.json",
        ".claude/settings.local.json",
    ] {
        let output = first.read(file);
        assert_eq!(output, second.read(file));
        assert!(!output.contains(first.root().path.to_str().unwrap()));
        assert!(!output.contains(second.root().path.to_str().unwrap()));
    }
}

#[test]
fn inherited_hook_repair_keeps_two_current_callbacks_and_is_unchanged_on_repeat() {
    let p = inherited_hooks_project(&json!({"type":"command","command":"lint"}));
    p.edit(".hub/mcp/acme.yml", STDIO_SERVER);
    let mut snapshot = Snapshot::capture(&p.root()).unwrap();
    snapshot.agents.clone_from(&p.agents);
    let effective = resolve::resolve(snapshot).unwrap();
    let before: BTreeMap<_, _> = [".codex/hooks.json", ".claude/settings.local.json"]
        .into_iter()
        .map(|file| (file, p.json(file)["hooks"]["PreToolUse"].clone()))
        .collect();
    let repair =
        plan_repair_hooks(&effective, &Selection::default(), false, &p.environment()).unwrap();
    assert!(repair.requires_confirmation());
    let review = crate::integrations::agent_config::summary::compact(&repair.review());
    assert!(
        review["changes"]
            .as_array()
            .unwrap()
            .contains(&json!("Approve 1 published MCP server for Claude Code")),
        "{review}"
    );
    repair.apply(&p.environment()).unwrap();
    assert_eq!(
        p.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme-guard", "acme"])
    );
    for (file, original) in before {
        let groups = p.json(file)["hooks"]["PreToolUse"].clone();
        assert_eq!(groups[0], original[0]);
        assert_eq!(groups[4], original[4]);
    }
    let receipts = p.read(".hub/local/agent-config/receipts.json");
    let files = [
        p.read(".codex/hooks.json"),
        p.read(".claude/settings.local.json"),
    ];
    let repeated =
        plan_repair_hooks(&effective, &Selection::default(), false, &p.environment()).unwrap();
    assert!(!repeated.changes());
    repeated.apply(&p.environment()).unwrap();
    assert_eq!(p.read(".hub/local/agent-config/receipts.json"), receipts);
    assert_eq!(
        [
            p.read(".codex/hooks.json"),
            p.read(".claude/settings.local.json")
        ],
        files
    );
}

#[test]
fn inherited_hook_repair_requires_one_template_to_match_event_matcher_and_metadata() {
    for (event, matcher, timeout) in [
        ("post_tool_use", "Read", 10),
        ("pre_tool_use", "Write", 10),
        ("pre_tool_use", "Read", 20),
    ] {
        let first = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-guard\nhooks:\n  - agents: [claude, codex]\n    events: [pre_tool_use]\n    matcher: Read\n    command: '{command} check --context'\n    timeout: 10\n";
        let second = format!(
            "  - agents: [claude, codex]\n    events: [{event}]\n    matcher: {matcher}\n    timeout: {timeout}\n    command: '{{command}} audit'\n"
        );
        let p = Project::new(&[
            CONFIG,
            (".hub/mcp/acme-guard.yml", &format!("{first}{second}")),
        ]);
        p.sync().unwrap();
        let mut snapshot = Snapshot::capture(&p.root()).unwrap();
        snapshot.agents.clone_from(&p.agents);
        let effective = resolve::resolve(snapshot).unwrap();
        for file in [".codex/hooks.json", ".claude/settings.local.json"] {
            let mut document = p.json(file);
            let groups = document["hooks"]["PreToolUse"].as_array_mut().unwrap();
            let mut unrelated = groups
                .iter()
                .find(|group| {
                    group["hooks"][0]["command"]
                        .as_str()
                        .unwrap()
                        .contains(" check ")
                })
                .unwrap()
                .clone();
            // The second template's command with the first template's event,
            // matcher and metadata is not a configured callback.
            unrelated["hooks"][0]["command"] = json!(format!("'{INSTALLED}/acme-guard' audit"));
            groups.push(unrelated);
            p.edit(file, &document.to_string());
        }
        assert_eq!(
            hooks::status(&effective, &p.environment()).unwrap(),
            [] as [serde_json::Value; 0],
        );
        let repair =
            plan_repair_hooks(&effective, &Selection::default(), false, &p.environment()).unwrap();
        assert!(
            !repair.changes(),
            "{event}/{matcher}/{timeout}: {}",
            repair.review()
        );
    }
}

#[test]
fn inherited_hook_repair_preserves_unrelated_handlers_and_records_only_current_ownership() {
    check_inherited_hook_repair(false);
}

#[test]
fn inherited_hook_repair_recovers_after_one_destination_was_written() {
    check_inherited_hook_repair(true);
}

fn inherited_hooks_project(foreign: &Value) -> Project {
    let source = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-guard\nhooks:\n  - agents: [claude, codex]\n    events: [pre_tool_use]\n    matcher: '.*'\n    command: '{command} check --agent {agent} --event {event} || exit 2'\n    timeout: 10\n";
    let p = Project::new(&[CONFIG, (".hub/mcp/acme-guard.yml", source)]);
    let second = "  - agents: [claude, codex]\n    events: [pre_tool_use]\n    matcher: '.*'\n    command: '{command} audit --agent {agent} --event {event} || exit 2'\n    timeout: 10\n";
    p.edit(".hub/mcp/acme-guard.yml", &format!("{source}{second}"));
    p.sync().unwrap();
    for (file, host) in [
        (".codex/hooks.json", "codex"),
        (".claude/settings.local.json", "claude"),
    ] {
        let mut document = p.json(file);
        let mut inherited = document["hooks"]["PreToolUse"][0].clone();
        inherited["hooks"][0]["command"] = json!(format!(
            "'{INSTALLED}/acme-guard' check --agent {host} --event PreToolUse || exit 2"
        ));
        inherited["hooks"]
            .as_array_mut()
            .unwrap()
            .push(foreign.clone());
        let current = document["hooks"]["PreToolUse"].as_array().unwrap().clone();
        assert_eq!(current.len(), 2);
        document["hooks"]["PreToolUse"] = json!([
            current[0], inherited, {"matcher":".*","hooks":[{"type":"command","command":"neighbor"}]},
            inherited, current[1]
        ]);
        p.edit(file, &document.to_string());
    }
    p
}

fn check_inherited_hook_repair(recover: bool) {
    let foreign = json!({"type":"command","command":"lint --token acme-private-value"});
    let p = inherited_hooks_project(&foreign);
    let mut snapshot = Snapshot::capture(&p.root()).unwrap();
    snapshot.agents.clone_from(&p.agents);
    let effective = resolve::resolve(snapshot).unwrap();
    let conflicts = hooks::status(&effective, &p.environment()).unwrap();
    assert_eq!(conflicts.len(), 2);
    for conflict in &conflicts {
        assert_eq!(conflict["conflicting_groups"], 2);
        assert!(
            conflict["repair"]["cli"]
                .as_str()
                .unwrap()
                .contains("--repair-hooks")
        );
        assert_eq!(conflict["repair"]["arguments"]["repair_hooks"], true);
    }
    let ordinary = p.plan(&Selection::default(), false).unwrap();
    assert!(!ordinary.changes());
    assert_eq!(ordinary.review()["hook_reconciliation_required"], true);
    assert!(
        ordinary.review()["notes"]
            .to_string()
            .contains("inherited hooks")
    );
    let compact = crate::integrations::agent_config::summary::compact(&ordinary.review());
    assert_eq!(compact["hook_reconciliation_required"], true);
    assert!(!crate::integrations::agent_config::summary::quiet(&compact));
    let normal = plan_review(&effective, &Selection::default(), &p.environment()).unwrap();
    assert!(normal.requires_confirmation());
    assert_eq!(normal.review()["repairing_hooks"], true);
    assert!(
        !crate::integrations::agent_config::summary::human(&normal.review())
            .contains("acme-private-value")
    );
    let repair =
        || plan_repair_hooks(&effective, &Selection::default(), false, &p.environment()).unwrap();
    let reviewed_repair = repair();
    assert!(reviewed_repair.changes());
    let full_repair = reviewed_repair.review();
    assert!(!full_repair.to_string().contains("acme-private-value"));
    assert_eq!(full_repair["hook_reconciliation_required"], false);
    let compact = crate::integrations::agent_config::summary::compact(&full_repair);
    assert!(!compact.to_string().contains("acme-private-value"));
    let native = p.read(".codex/hooks.json");
    assert!(native.contains(&format!("{INSTALLED}/acme-guard")));
    let stale = repair();
    p.edit(".codex/hooks.json", &format!("{native}\n"));
    assert_eq!(
        stale.apply(&p.environment()).unwrap_err().code(),
        "candidate_stale"
    );
    // Resume an accepted repair from its durable effects, including one native
    // destination already written before interruption.
    let pending = repair();
    if recover {
        let operation = pending.accepted();
        let id = operation.id.clone();
        state::save(&p.root(), &operation).unwrap();
        p.edit(
            ".codex/hooks.json",
            pending.documents[".codex/hooks.json"]
                .after
                .as_deref()
                .unwrap(),
        );
        super::finish_operation(&p.root(), &id, &p.environment()).unwrap();
    } else {
        pending.apply(&p.environment()).unwrap();
    }
    assert_eq!(
        hooks::status(&effective, &p.environment()).unwrap(),
        [] as [serde_json::Value; 0],
    );
    for file in [".codex/hooks.json", ".claude/settings.local.json"] {
        let document = p.json(file);
        let groups = document["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(groups.len(), 5);
        assert_eq!(groups[1]["hooks"], json!([foreign]));
        assert_eq!(groups[2]["hooks"][0]["command"], "neighbor");
        assert_eq!(groups[3]["hooks"], json!([foreign]));
        assert!(!p.read(file).contains("/projects/old"));
        assert!(p.read(file).contains("lint"));
    }
    assert!(!repair().changes());
    // Withdrawal removes only Hub's current callbacks, preserving the foreign remainder.
    removal(&effective, &p.environment())
        .unwrap()
        .apply(&p.environment())
        .unwrap();
    for file in [".codex/hooks.json", ".claude/settings.local.json"] {
        assert_eq!(
            p.json(file)["hooks"]["PreToolUse"],
            json!([
                {"matcher":".*","hooks":[foreign]},
                {"matcher":".*","hooks":[{"type":"command","command":"neighbor"}]},
                {"matcher":".*","hooks":[foreign]}
            ])
        );
    }
}

#[test]
fn an_empty_render_cannot_replace_owned_instructions_but_can_be_disabled() {
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/skill.yml",
            "schema_version: 1\nname: review\ndescription: Review code.\nvariables:\n  instructions:\n    type: boolean\n    default: true\narguments:\n  mode: context\n  items:\n    - name: issue\n      description: Issue to investigate.\nfiles:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\n",
        ),
        (
            ".hub/skills/review/SKILL.md.tftpl",
            "%{ if values.instructions }Review these changes.%{ endif }",
        ),
    ]);
    p.sync().unwrap();
    let before_claude = p.read(".claude/skills/review/SKILL.md");
    let before_codex = p.read(".agents/skills/review/SKILL.md");
    let receipts = state::receipts(&p.root()).unwrap().0;
    p.edit(
        ".hub/local/config.yml",
        "schema_version: 1\nskills:\n  review:\n    values:\n      instructions: false\n",
    );
    let error = p
        .plan(&Selection::default(), false)
        .err()
        .expect("an empty render must refuse");
    assert!(error.to_string().contains("effective entry body is empty"));
    assert_eq!(p.read(".claude/skills/review/SKILL.md"), before_claude);
    assert_eq!(p.read(".agents/skills/review/SKILL.md"), before_codex);
    assert_eq!(state::receipts(&p.root()).unwrap().0, receipts);
    p.edit(".hub/local/config.yml","schema_version: 1\nskills:\n  review:\n    enabled: false\n    values:\n      instructions: false\n");
    p.sync().unwrap();
    assert!(!p.temp.path().join(".agents/skills/review").exists());
    assert!(!p.temp.path().join(".claude/skills/review").exists());
}

const SKILL: (&str, &str) = (
    ".hub/skills/review/SKILL.md",
    "---\nname: review\ndescription: Review code changes.\n---\nRead [the checklist](references/checklist.md).\n",
);

#[test]
fn case_only_skill_resource_renames_refuse_before_withdrawing_the_owned_file() {
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/SKILL.md",
            "---\nname: review\ndescription: Review code.\n---\nReview changes.\n",
        ),
        (".hub/skills/review/notes.md", "Keep these notes.\n"),
    ]);
    p.sync().unwrap();
    let receipts = state::receipts(&p.root()).unwrap().0;
    fs::rename(
        p.temp.path().join(".hub/skills/review/notes.md"),
        p.temp.path().join(".hub/skills/review/Notes.md"),
    )
    .unwrap();
    for adopt in [false, true] {
        let error = p
            .plan(&Selection::default(), adopt)
            .err()
            .expect("case-only rename must refuse");
        assert!(matches!(error, Error::OwnershipConflict(_)));
        assert!(error.to_string().contains("notes.md"));
        assert!(error.to_string().contains("Notes.md"));
    }
    assert_eq!(
        p.read(".agents/skills/review/notes.md"),
        "Keep these notes.\n"
    );
    assert_eq!(
        p.read(".claude/skills/review/notes.md"),
        "Keep these notes.\n"
    );
    assert_eq!(state::receipts(&p.root()).unwrap().0, receipts);
    assert_eq!(
        state::operations(&p.root()).unwrap(),
        [] as [state::Operation; 0]
    );
    // An explicit withdrawal makes the later spelling unambiguous.
    p.edit(
        ".hub/local/config.yml",
        "schema_version: 1\nskills:\n  review:\n    enabled: false\n",
    );
    p.sync().unwrap();
    p.edit(".hub/local/config.yml", "schema_version: 1\n");
    p.sync().unwrap();
    assert_eq!(
        p.read(".agents/skills/review/Notes.md"),
        "Keep these notes.\n"
    );
    fs::rename(
        p.temp.path().join(".hub/skills/review/Notes.md"),
        p.temp.path().join(".hub/skills/review/draft.md"),
    )
    .unwrap();
    p.sync().unwrap();
    assert_eq!(
        p.read(".agents/skills/review/draft.md"),
        "Keep these notes.\n"
    );
    assert!(
        !p.temp
            .path()
            .join(".agents/skills/review/Notes.md")
            .exists()
    );
}

#[test]
fn normalization_only_skill_resource_renames_preserve_the_retained_output() {
    let manifest = "schema_version: 1\nname: review\ndescription: Review code.\nfiles:\n  copy:\n    - source: resource.txt\n      destination: café.md\n";
    let p = Project::new(&[
        CONFIG,
        (".hub/skills/review/SKILL.md", "Review changes.\n"),
        (".hub/skills/review/skill.yml", manifest),
        (".hub/skills/review/resource.txt", "Keep these notes.\n"),
    ]);
    p.sync().unwrap();
    let receipts = state::receipts(&p.root()).unwrap().0;
    p.edit(
        ".hub/skills/review/skill.yml",
        &manifest.replace("café.md", "cafe\u{301}.md"),
    );
    assert!(matches!(
        p.plan(&Selection::default(), false),
        Err(Error::OwnershipConflict(_))
    ));
    assert_eq!(
        p.read(".agents/skills/review/café.md"),
        "Keep these notes.\n"
    );
    assert_eq!(state::receipts(&p.root()).unwrap().0, receipts);
}

#[test]
fn os_metadata_and_hidden_resources_do_not_block_skill_or_mcp_publication() {
    let p = Project::new(&[
        CONFIG,
        NATIVE,
        SKILL,
        (".hub/skills/.DS_Store", "finder"),
        (".hub/skills/._review", "appledouble"),
        (".hub/skills/Thumbs.db", "explorer"),
        (".hub/skills/desktop.ini", "explorer"),
        (".hub/skills/review/.DS_Store", "finder"),
        (".hub/skills/review/Thumbs.db", "explorer"),
        (".hub/skills/review/._SKILL.md", "appledouble"),
        (".hub/skills/review/references/desktop.ini", "explorer"),
        (".hub/skills/review/.notes", "private notes"),
        (".hub/skills/review/.hidden/resource.txt", "hidden resource"),
        (
            ".hub/skills/review/references/checklist.md",
            "Check tests.\n",
        ),
    ]);
    let mcp_only = Selection {
        servers: vec!["acme-docs".into()],
        ..Selection::default()
    };
    p.plan(&mcp_only, false)
        .unwrap()
        .apply(&p.environment())
        .unwrap();
    assert!(
        !p.temp
            .path()
            .join(".agents/skills/review/SKILL.md")
            .exists()
    );
    let plan = p.plan(&Selection::default(), false).unwrap();
    // Finder updates after review do not invalidate the reviewed source set.
    p.edit(".hub/skills/review/.DS_Store", "new finder metadata");
    plan.apply(&p.environment()).unwrap();
    assert_eq!(
        p.read(".agents/skills/review/references/checklist.md"),
        "Check tests.\n"
    );
    for path in [
        ".DS_Store",
        "Thumbs.db",
        "._SKILL.md",
        "references/desktop.ini",
        ".notes",
        ".hidden/resource.txt",
    ] {
        assert!(
            !p.temp
                .path()
                .join(".agents/skills/review")
                .join(path)
                .exists()
        );
    }
}

#[test]
fn unicode_resources_and_encoded_relative_links_use_the_selected_manifest() {
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/SKILL.md",
            "---\nname: review\ndescription: Review code.\n---\nRead [notes](references/caf%C3%A9%20notes.md).\n",
        ),
        (
            ".hub/skills/review/references/café notes.md",
            "Check tests.\n",
        ),
    ]);
    p.sync().unwrap();
    assert_eq!(
        p.read(".agents/skills/review/references/café notes.md"),
        "Check tests.\n"
    );
    p.edit(
        ".hub/skills/review/SKILL.md",
        "---\nname: review\ndescription: Review code.\n---\nRead [outside](%2e%2e/secret.md).\n",
    );
    assert!(p.plan(&Selection::default(), false).is_err());
}

#[test]
fn disabled_manifest_skill_with_a_broken_entry_can_still_be_withdrawn() {
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/skill.yml",
            "schema_version: 1\nname: review\ndescription: Review code.\nfiles:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\n",
        ),
        (".hub/skills/review/SKILL.md.tftpl", "Review this code.\n"),
    ]);
    p.sync().unwrap();
    fs::remove_file(p.temp.path().join(".hub/skills/review/SKILL.md.tftpl")).unwrap();
    p.edit(
        ".hub/local/config.yml",
        "schema_version: 1\nskills:\n  review:\n    enabled: false\n",
    );
    p.sync().unwrap();
    assert!(
        !p.temp
            .path()
            .join(".agents/skills/review/SKILL.md")
            .exists()
    );
}

#[test]
fn skill_agent_restrictions_cannot_isolate_shared_discovery_directories() {
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/skill.yml",
            "schema_version: 1\nname: review\ndescription: Review code.\nagents: [codex]\n",
        ),
        (".hub/skills/review/SKILL.md", "Review this code.\n"),
    ])
    .choosing(&["codex", "gemini"]);
    let error = p.plan(&Selection::default(), false).err().unwrap();
    assert!(matches!(error, Error::CapabilityUnavailable(_)));
    assert!(error.to_string().contains("skills.review.enabled: false"));
    assert!(error.to_string().contains("`hub setup --agent`"));
    assert!(
        !p.temp
            .path()
            .join(".agents/skills/review/SKILL.md")
            .exists()
    );
}

#[test]
fn a_missing_skill_adapter_explains_local_disablement_and_leaves_mcp_sync_available() {
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/search.yml",
            "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-search\n",
        ),
        (
            ".hub/skills/review/SKILL.md",
            "---\nname: review\ndescription: Review code.\n---\nReview changes.\n",
        ),
    ])
    .choosing(&["claude", "qwen"]);
    let error = p.plan(&Selection::default(), false).err().unwrap();
    assert!(matches!(error, Error::CapabilityUnavailable(_)));
    assert!(error.to_string().contains("skill review on qwen"));
    assert!(error.to_string().contains("skills.review.enabled: false"));
    assert!(!p.temp.path().join(".mcp.json").exists());
    let selection = Selection {
        servers: vec!["search".into()],
        ..Selection::default()
    };
    p.plan(&selection, false)
        .unwrap()
        .apply(&p.environment())
        .unwrap();
    assert!(p.temp.path().join(".qwen/settings.json").exists());
    p.edit(
        ".hub/local/config.yml",
        "schema_version: 1\nskills:\n  review:\n    enabled: false\n",
    );
    p.sync().unwrap();
}

#[test]
fn core_six_and_cursor_skills_publish_deduplicate_shared_roots_and_withdraw() {
    let all_hosts = [
        "claude",
        "codex",
        "gemini",
        "agy",
        "copilot-cli",
        "opencode",
        "cursor",
    ];
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/skill.yml",
            "schema_version: 1\nname: review\ndescription: Review code.\nextensions:\n  copilot-cli:\n    metadata:\n      argument-hint: <target>\n  cursor:\n    metadata:\n      paths: src/**/*.rs\n",
        ),
        (".hub/skills/review/SKILL.md", "Review changes.\n"),
    ])
    .choosing(&all_hosts);

    let chosen_hosts: Vec<String> = all_hosts.iter().map(|h| (*h).to_owned()).collect();
    let chosen = crate::integrations::agent_config::commands::choose(
        &p.root(),
        None,
        Some(&chosen_hosts),
        Vec::new,
    )
    .unwrap();
    let show = crate::integrations::agent_config::commands::effective_review(&chosen.effective);
    let targets = show["skill_outcomes"][0]["targets"].as_array().unwrap();
    assert_eq!(targets.len(), all_hosts.len());
    for target in targets {
        assert_eq!(target["status"], "rendered", "{target}");
        assert_eq!(target["files"], 1, "{target}");
    }

    p.sync().unwrap();
    for path in [
        ".claude/skills/review/SKILL.md",
        ".agents/skills/review/SKILL.md",
        ".github/skills/review/SKILL.md",
        ".opencode/skills/review/SKILL.md",
        ".cursor/skills/review/SKILL.md",
    ] {
        assert!(p.read(path).contains("Review changes."), "{path}");
    }
    assert!(
        p.read(".github/skills/review/SKILL.md")
            .contains("argument-hint: <target>")
    );
    assert!(
        p.read(".cursor/skills/review/SKILL.md")
            .contains("paths: src/**/*.rs")
    );
    assert!(
        !p.read(".agents/skills/review/SKILL.md")
            .contains("argument-hint")
    );
    assert!(
        !p.read(".opencode/skills/review/SKILL.md")
            .contains("paths:")
    );
    assert!(!p.temp.path().join(".gemini/skills").exists());

    // Disabling withdraws all five skill folders cleanly.
    p.edit(
        ".hub/local/config.yml",
        "schema_version: 1\nskills:\n  review:\n    enabled: false\n",
    );
    p.sync().unwrap();
    for dir in [
        ".claude/skills/review",
        ".agents/skills/review",
        ".github/skills/review",
        ".opencode/skills/review",
        ".cursor/skills/review",
    ] {
        assert!(!p.temp.path().join(dir).exists(), "{dir}");
    }
}

#[test]
fn shared_skill_roots_refuse_differing_file_plans_and_mixed_outcomes_stay_per_host() {
    // Incompatible per-host templates targeting the shared .agents/skills root must refuse.
    let conflict = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/skill.yml",
            "schema_version: 1\nname: review\ndescription: Review code.\nfiles:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\n",
        ),
        (".hub/skills/review/SKILL.md.tftpl", "Host: ${host.id}\n"),
    ])
    .choosing(&["codex", "gemini"]);
    let error = conflict.plan(&Selection::default(), false).err().unwrap();
    assert!(matches!(error, Error::OwnershipConflict(_)), "{error}");
    assert!(error.to_string().contains(".agents/skills/review/SKILL.md"));

    // Differing file sets sharing .agents/skills/<id> must refuse instead of unioning.
    let extra_file = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/skill.yml",
            "schema_version: 1\nname: review\ndescription: Review code.\nfiles:\n  copy:\n    - source: references/codex.md\n      when: host.id == \"codex\"\n",
        ),
        (".hub/skills/review/SKILL.md", "Review code.\n"),
        (".hub/skills/review/references/codex.md", "Codex note.\n"),
    ])
    .choosing(&["codex", "gemini"]);
    let error = extra_file.plan(&Selection::default(), false).err().unwrap();
    assert!(matches!(error, Error::OwnershipConflict(_)), "{error}");
    assert!(error.to_string().contains(".agents/skills/review"));

    // Mixed-capability outcomes and Choice::Installed keep capable hosts when another host is unsupported.
    let mixed = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/SKILL.md",
            "---\nname: review\ndescription: Review code.\ndisable-model-invocation: true\n---\nReview changes.\n",
        ),
    ]);
    let mixed_hosts = vec!["codex".into(), "gemini".into(), "cursor".into()];
    let chosen_mixed = crate::integrations::agent_config::commands::choose(
        &mixed.root(),
        None,
        Some(&mixed_hosts),
        Vec::new,
    )
    .unwrap();
    let mixed_show =
        crate::integrations::agent_config::commands::effective_review(&chosen_mixed.effective);
    let statuses: BTreeMap<_, _> = mixed_show["skill_outcomes"][0]["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["host"].as_str().unwrap(), t["status"].as_str().unwrap()))
        .collect();
    assert_eq!(statuses["codex"], "rendered");
    assert_eq!(statuses["cursor"], "rendered");
    assert_eq!(statuses["gemini"], "unsupported");

    let auto =
        crate::integrations::agent_config::commands::choose(&mixed.root(), None, None, || {
            vec!["codex".into(), "gemini".into(), "cursor".into()]
        })
        .unwrap();
    assert_eq!(auto.effective.snapshot.agents, ["codex", "cursor"]);
    assert!(auto.skipped.iter().any(|(host, _)| host == "gemini"));
}

#[test]
fn personal_skills_honor_agent_homes_and_isolate_overridden_readers() {
    let mut home = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/skill.yml",
            "schema_version: 1\nname: review\ndescription: Review code.\nagents: [gemini, copilot-cli, opencode, agy, cursor]\n",
        ),
        (".hub/skills/review/SKILL.md", "Review personal code.\n"),
    ])
    .choosing(&["codex", "gemini", "copilot-cli", "opencode", "agy", "cursor"]);
    home.scope = Scope::User;
    let gemini_home = TempDir::new().unwrap();
    let copilot_home = TempDir::new().unwrap();
    let xdg_home = TempDir::new().unwrap();
    let gemini_dir = gemini_home.path().canonicalize().unwrap();
    let copilot_dir = copilot_home.path().canonicalize().unwrap();
    let xdg_dir = xdg_home.path().canonicalize().unwrap();
    home.agent_homes.insert("gemini".into(), gemini_dir.clone());
    home.agent_homes
        .insert("copilot-cli".into(), copilot_dir.clone());
    home.agent_homes.insert("xdg".into(), xdg_dir.clone());

    // Because GEMINI_CLI_HOME moves Gemini out of ~/.agents/skills, excluding codex succeeds.
    home.sync().unwrap();
    assert!(
        fs::read_to_string(gemini_dir.join(".agents/skills/review/SKILL.md"))
            .unwrap()
            .contains("Review personal code.")
    );
    assert!(
        fs::read_to_string(copilot_dir.join("skills/review/SKILL.md"))
            .unwrap()
            .contains("Review personal code.")
    );
    assert!(
        fs::read_to_string(xdg_dir.join("opencode/skills/review/SKILL.md"))
            .unwrap()
            .contains("Review personal code.")
    );
    assert!(
        home.read(".gemini/antigravity-cli/skills/review/SKILL.md")
            .contains("Review personal code.")
    );
    assert!(
        home.read(".cursor/skills/review/SKILL.md")
            .contains("Review personal code.")
    );
    assert!(!home.temp.path().join(".agents/skills/review").exists());

    // Disabling withdraws all five user-scope bundles (including overridden homes).
    home.edit(
        ".hub/skills/review/skill.yml",
        "schema_version: 1\nname: review\ndescription: Review code.\nenabled: false\n",
    );
    home.sync().unwrap();
    assert!(!gemini_dir.join(".agents/skills/review").exists());
    assert!(!copilot_dir.join("skills/review").exists());
    assert!(!xdg_dir.join("opencode/skills/review").exists());
    assert!(
        !home
            .temp
            .path()
            .join(".gemini/antigravity-cli/skills/review")
            .exists()
    );
    assert!(!home.temp.path().join(".cursor/skills/review").exists());

    // Symmetric isolation: with GEMINI_CLI_HOME overridden, agents: [codex] succeeds
    // when only codex and gemini are chosen.
    let mut isolated = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/skill.yml",
            "schema_version: 1\nname: review\ndescription: Review code.\nagents: [codex]\n",
        ),
        (".hub/skills/review/SKILL.md", "Review codex personal.\n"),
    ])
    .choosing(&["codex", "gemini"]);
    isolated.scope = Scope::User;
    isolated
        .agent_homes
        .insert("gemini".into(), gemini_dir.clone());
    isolated.sync().unwrap();
    assert!(
        isolated
            .read(".agents/skills/review/SKILL.md")
            .contains("Review codex personal.")
    );
    assert!(!gemini_dir.join(".agents/skills/review").exists());
}

#[test]
fn skill_state_keeps_digest_receipts_and_refuses_oversized_recovery_before_review() {
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/SKILL.md",
            "---\nname: review\ndescription: Review code.\n---\nReview changes.\n",
        ),
    ]);
    let resource = "x".repeat(10 * 1024 * 1024);
    for name in ["a.bin", "b.bin"] {
        p.edit(&format!(".hub/skills/review/{name}"), &resource);
    }
    let plan = p.plan(&Selection::default(), false).unwrap();
    let receipts = serde_json::to_vec(&plan.receipts_after).unwrap();
    assert!(receipts.len() < 16 * 1024);
    for receipt in plan.receipts_after.entries.values() {
        assert!(receipt.value.get("bytes").is_none());
        assert!(receipt.value.get("sha256").is_some());
    }
    assert!(
        plan.effects
            .iter()
            .all(|effect| effect.desired.as_ref().unwrap().get("bytes").is_some())
    );
    drop(plan);
    p.edit(".hub/skills/review/c.bin", &resource);
    let error = p.sync().unwrap_err();
    assert!(matches!(error, Error::Invalid { .. }), "{error}");
    assert!(error.to_string().contains("recovery state"));
    assert!(!p.temp.path().join(".agents/skills/review").exists());
    assert!(!p.temp.path().join(".claude/skills/review").exists());
    assert!(
        !p.temp
            .path()
            .join(".hub/local/agent-config/receipts.json")
            .exists()
    );
    assert_eq!(
        state::operations(&p.root()).unwrap(),
        [] as [state::Operation; 0]
    );
}

#[test]
fn skill_inspection_gives_each_target_its_own_render_budget() {
    fn installed() -> Vec<String> {
        vec!["claude".into(), "codex".into()]
    }
    let p = Project::new(&[CONFIG]);
    p.edit(".hub/skills/review/skill.yml", "schema_version: 1\nname: review\ndescription: Review code.\nfiles:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\n");
    p.edit(
        ".hub/skills/review/SKILL.md.tftpl",
        &"${\"x\"}".repeat(16_000),
    );
    // Nothing is recorded yet, so setup takes the installed agents.
    let chosen =
        crate::integrations::agent_config::commands::choose(&p.root(), None, None, installed)
            .unwrap();
    assert_eq!(
        chosen.choice,
        crate::integrations::agent_config::commands::Choice::Installed
    );
    let show = crate::integrations::agent_config::commands::effective_review(&chosen.effective);
    let plan = p.plan(&Selection::default(), false).unwrap();
    assert_eq!(plan.receipts_after.agents, ["claude", "codex"]);
    let applied = plan.apply(&p.environment()).unwrap();
    assert_eq!(applied["applied"], true);
    for path in [
        ".claude/skills/review/SKILL.md",
        ".agents/skills/review/SKILL.md",
    ] {
        assert!(p.read(path).contains(&"x".repeat(16_000)), "{path}");
    }
    for target in show["skill_outcomes"][0]["targets"].as_array().unwrap() {
        assert_eq!(target["status"], "rendered", "{target}");
        let selection = Selection {
            agents: vec![target["host"].as_str().unwrap().into()],
            servers: Vec::new(),
        };
        p.plan(&selection, false).unwrap();
    }
}

#[test]
#[cfg(unix)]
fn skill_destination_parent_symlinks_refuse_at_review_and_after_confirmation() {
    use std::os::unix::fs::symlink;
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/SKILL.md",
            "---\nname: review\ndescription: Review code.\n---\nReview changes.\n",
        ),
    ])
    .choosing(&["claude"]);
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("sentinel"), "untouched").unwrap();
    let parent = p.temp.path().join(".claude/skills");
    fs::create_dir_all(parent.parent().unwrap()).unwrap();
    symlink(outside.path(), &parent).unwrap();
    let error = p.plan(&Selection::default(), false).err().unwrap();
    assert!(
        error
            .to_string()
            .contains("Linked configuration path refused"),
        "{error}"
    );
    fs::remove_file(&parent).unwrap();
    let plan = p.plan(&Selection::default(), false).unwrap();
    symlink(outside.path(), &parent).unwrap();
    let error = plan.apply(&p.environment()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Linked configuration path refused"),
        "{error}"
    );
    assert!(!outside.path().join("review").exists());
    assert_eq!(
        fs::read_to_string(outside.path().join("sentinel")).unwrap(),
        "untouched"
    );
    assert_eq!(
        state::operations(&p.root()).unwrap(),
        [] as [state::Operation; 0]
    );
    assert!(
        !p.temp
            .path()
            .join(".hub/local/agent-config/receipts.json")
            .exists()
    );
}

#[test]
fn skill_records_require_execute_masks_and_bundle_boundaries() {
    for field in ["execute_bits", "bundle_root"] {
        let p = Project::new(&[
            CONFIG,
            SKILL,
            (
                ".hub/skills/review/references/checklist.md",
                "Check tests.\n",
            ),
        ]);
        let plan = p.plan(&Selection::default(), false).unwrap();
        let id = interrupt(&p, &plan);
        let mut operation = state::load(&p.root(), &id).unwrap();
        let effect = &mut operation.effects[0];
        if field == "bundle_root" {
            effect.bundle_root = None;
        } else {
            effect
                .desired
                .as_mut()
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(field);
        }
        state::save(&p.root(), &operation).unwrap();
        assert!(matches!(
            state::load(&p.root(), &id),
            Err(Error::RecoveryRequired(_))
        ));
        let mut receipts = plan.receipts_after.clone();
        let receipt = receipts.entries.values_mut().next().unwrap();
        if field == "bundle_root" {
            receipt.bundle_root = None;
        } else {
            receipt.value.as_object_mut().unwrap().remove(field);
        }
        state::save_receipts(&p.root(), &receipts).unwrap();
        assert!(matches!(
            state::receipts(&p.root()),
            Err(Error::RecoveryRequired(_))
        ));
    }
}

#[test]
fn skill_inspection_reports_render_admission_without_exposing_private_output() {
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/SKILL.md",
            "---\nname: review\ndescription: Review code.\n---\nReview changes.\n",
        ),
    ]);
    p.sync().unwrap();
    p.edit(".hub/skills/review/skill.yml","schema_version: 1\nname: review\ndescription: Review code.\nvariables:\n  command:\n    type: string\nfiles:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\n");
    fs::remove_file(p.temp.path().join(".hub/skills/review/SKILL.md")).unwrap();
    p.edit(
        ".hub/skills/review/SKILL.md.tftpl",
        "Run ${values.command}.\n",
    );
    let show = || {
        let chosen =
            crate::integrations::agent_config::commands::choose(&p.root(), None, None, Vec::new)
                .unwrap();
        crate::integrations::agent_config::commands::effective_review(&chosen.effective)
    };
    let shown = show();
    assert_eq!(
        shown["skill_outcomes"][0]["targets"][0]["status"],
        "invalid"
    );
    p.edit(
        ".hub/local/config.yml",
        "schema_version: 1\nskills:\n  review:\n    values:\n      command: private-review-check\n",
    );
    let shown = show();
    assert_eq!(
        shown["skill_outcomes"][0]["targets"][0]["status"],
        "rendered"
    );
    assert!(!shown.to_string().contains("private-review-check"));
}

#[test]
fn skill_repair_replays_frozen_files_and_withdrawals_without_rendering() {
    let p = Project::new(&[
        CONFIG,
        SKILL,
        (
            ".hub/skills/review/references/checklist.md",
            "Check tests.\n",
        ),
    ]);
    let plan = p.plan(&Selection::default(), false).unwrap();
    let first = plan.documents.values().next().unwrap();
    files::write(
        &first.path,
        true,
        first.after.as_deref(),
        first.before.as_deref(),
        false,
    )
    .unwrap();
    let id = interrupt(&p, &plan);
    p.edit(".hub/skills/review/SKILL.md", "Broken upstream source");
    finish_operation(&p.root(), &id, &p.environment()).unwrap();
    assert!(
        p.read(".agents/skills/review/SKILL.md")
            .contains("Review code changes.")
    );
    // With no sources left, the receipt set still owns every withdrawal.
    fs::remove_dir_all(p.temp.path().join(".hub/skills")).unwrap();
    let plan = p.plan(&Selection::default(), false).unwrap();
    let id = interrupt(&p, &plan);
    finish_operation(&p.root(), &id, &p.environment()).unwrap();
    assert!(
        !p.temp
            .path()
            .join(".agents/skills/review/SKILL.md")
            .exists()
    );
    assert!(state::receipts(&p.root()).unwrap().1.entries.is_empty());
    assert!(!p.temp.path().join(".agents/skills/review").exists());
    assert!(p.temp.path().join(".agents/skills").is_dir());
}

#[test]
fn personal_skills_accept_private_replacements_without_modifying_shared_content() {
    let mut p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/SKILL.md",
            "---\nname: review\ndescription: Shared review.\n---\nShared body.\n",
        ),
        (
            ".hub/local/skills/review/SKILL.md",
            "---\nname: review\ndescription: Private review.\n---\nPrivate body.\n",
        ),
    ]);
    p.scope = Scope::User;
    let plan = p.plan(&Selection::default(), false).unwrap();
    assert!(!plan.review().to_string().contains("Private body"));
    plan.apply(&p.environment()).unwrap();
    assert!(
        p.read(".agents/skills/review/SKILL.md")
            .contains("Private body")
    );
    assert!(
        p.read(".hub/skills/review/SKILL.md")
            .contains("Shared body")
    );
    fs::remove_dir_all(p.temp.path().join(".hub/local/skills/review")).unwrap();
    p.sync().unwrap();
    assert!(
        p.read(".agents/skills/review/SKILL.md")
            .contains("Shared body")
    );
}

#[test]
fn skill_package_instances_render_their_binding_and_native_sidecars() {
    let p = Project::new(&[
        (
            ".hub/config.yml",
            "schema_version: 1\npackages:\n  - name: web\n    path: packages/web\n  - name: api\n    path: packages/api\n",
        ),
        (
            ".hub/skills/review/skill.yml",
            "schema_version: 1\nname: review\ndescription: Review code.\npackages: [web, api]\ninvocation:\n  automatic: false\nfiles:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\nextensions:\n  codex:\n    metadata:\n      interface:\n        display_name: Review changes\n",
        ),
        (
            ".hub/skills/review/SKILL.md.tftpl",
            "Review ${package.name} at ${package.path} for ${host.id}.\n",
        ),
    ]);
    p.sync().unwrap();
    assert!(
        p.read("packages/web/.agents/skills/review/SKILL.md")
            .contains("Review web at packages/web for codex.")
    );
    assert!(
        p.read("packages/api/.claude/skills/review/SKILL.md")
            .contains("Review api at packages/api for claude.")
    );
    let sidecar: Value =
        serde_saphyr::from_str(&p.read("packages/web/.agents/skills/review/agents/openai.yaml"))
            .unwrap();
    assert_eq!(sidecar["policy"]["allow_implicit_invocation"], false);
    assert_eq!(sidecar["interface"]["display_name"], "Review changes");
    assert!(
        !p.temp
            .path()
            .join(".agents/skills/review/SKILL.md")
            .exists()
    );
    p.edit(
        ".hub/local/config.yml",
        "schema_version: 1\nskills:\n  review:\n    enabled: false\n",
    );
    p.sync().unwrap();
    for package in ["web", "api"] {
        for host in [".agents", ".claude"] {
            let directory = p
                .temp
                .path()
                .join(format!("packages/{package}/{host}/skills"));
            assert!(directory.is_dir());
            assert!(!directory.join("review").exists());
        }
    }
}

#[test]
fn withdrawal_prunes_nested_skill_folders_but_preserves_unowned_files_and_other_skills() {
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/SKILL.md",
            "---\nname: review\ndescription: Review code.\n---\nReview changes.\n",
        ),
        (
            ".hub/skills/review/references/skills/review/deep/check.txt",
            "Check tests.",
        ),
    ]);
    p.sync().unwrap();
    p.edit(
        ".agents/skills/review/private.txt",
        "Developer-owned notes.",
    );
    p.edit(".agents/skills/other/SKILL.md", "Unmanaged skill.");
    p.edit(
        ".hub/local/config.yml",
        "schema_version: 1\nskills:\n  review:\n    enabled: false\n",
    );
    p.sync().unwrap();
    assert_eq!(
        p.read(".agents/skills/review/private.txt"),
        "Developer-owned notes."
    );
    assert_eq!(p.read(".agents/skills/other/SKILL.md"), "Unmanaged skill.");
    assert!(
        !p.temp
            .path()
            .join(".agents/skills/review/references")
            .exists()
    );
    assert!(!p.temp.path().join(".claude/skills/review").exists());
    assert!(p.temp.path().join(".claude/skills").is_dir());
}

#[test]
fn native_tokens_cannot_assemble_across_fragments_or_argument_boundaries() {
    let manifest = "schema_version: 1\nname: review\ndescription: Review code.\narguments:\n  items:\n    - name: issue\n      description: Issue number.\nfiles:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\n";
    let p = Project::new(&[
        CONFIG,
        (".hub/skills/review/skill.yml", manifest),
        (
            ".hub/skills/review/SKILL.md.tftpl",
            "${\"$\"}${include(\"custom/token.tftpl\")}",
        ),
        (".hub/skills/review/custom/token.tftpl", "ARGUMENTS"),
    ])
    .choosing(&["claude"]);
    p.sync().unwrap();
    assert!(
        p.read(".claude/skills/review/SKILL.md")
            .contains("\\$ARGUMENTS")
    );
    p.edit(
        ".hub/skills/review/SKILL.md.tftpl",
        "${arguments.issue}suffix",
    );
    assert!(p.plan(&Selection::default(), false).is_err());
}

#[test]
fn skill_files_publish_update_conflict_and_withdraw_with_receipts() {
    let p = Project::new(&[
        CONFIG,
        SKILL,
        (
            ".hub/skills/review/references/checklist.md",
            "Check tests.\n",
        ),
    ]);
    p.sync().unwrap();
    for entry in [
        ".claude/skills/review/SKILL.md",
        ".agents/skills/review/SKILL.md",
    ] {
        assert!(p.read(entry).contains("Review code changes."));
    }
    assert_eq!(
        p.read(".agents/skills/review/references/checklist.md"),
        "Check tests.\n"
    );
    assert_eq!(owned_entries(&p.root()).unwrap(), [] as [String; 0]);
    p.edit(
        ".hub/skills/review/references/checklist.md",
        "Check regression tests.\n",
    );
    p.sync().unwrap();
    assert_eq!(
        p.read(".agents/skills/review/references/checklist.md"),
        "Check regression tests.\n"
    );
    p.edit(
        ".agents/skills/review/references/checklist.md",
        "Developer edit.\n",
    );
    assert!(matches!(p.sync(), Err(Error::OwnershipConflict(_))));
    p.edit(
        ".agents/skills/review/references/checklist.md",
        "Check regression tests.\n",
    );
    p.edit(
        ".hub/local/config.yml",
        "schema_version: 1\nskills:\n  review:\n    enabled: false\n",
    );
    p.sync().unwrap();
    assert!(
        !p.temp
            .path()
            .join(".agents/skills/review/SKILL.md")
            .exists()
    );
    assert!(
        !p.temp
            .path()
            .join(".claude/skills/review/references/checklist.md")
            .exists()
    );
    assert!(state::receipts(&p.root()).unwrap().1.entries.is_empty());
}

#[test]
#[cfg(unix)]
fn private_skill_repair_keeps_frozen_output_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/SKILL.md",
            "---\nname: review\ndescription: Review code.\n---\nReview changes.\n",
        ),
        (".hub/skills/review/scripts/check", "Check tests.\n"),
        (
            ".hub/local/config.yml",
            "schema_version: 1\nskills:\n  review:\n    description: Private review.\n",
        ),
    ]);
    fs::set_permissions(
        p.temp.path().join(".hub/skills/review/scripts/check"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let plan = p.plan(&Selection::default(), false).unwrap();
    let first = plan.documents.values().next().unwrap();
    files::write(
        &first.path,
        true,
        first.after.as_deref(),
        first.before.as_deref(),
        false,
    )
    .unwrap();
    fs::set_permissions(&first.path, fs::Permissions::from_mode(0o644)).unwrap();
    let id = interrupt(&p, &plan);
    finish_operation(&p.root(), &id, &p.environment()).unwrap();
    for host in [".claude", ".agents"] {
        let bundle = p.temp.path().join(host).join("skills/review");
        assert_eq!(
            fs::metadata(bundle.join("SKILL.md"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(bundle.join("scripts/check"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    p.sync().unwrap();
}

#[test]
fn skill_review_redacts_private_values_and_detects_source_changes() {
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/skill.yml",
            "schema_version: 1\nname: review\ndescription: Review code.\nvariables:\n  command:\n    type: string\nfiles:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\n",
        ),
        (
            ".hub/skills/review/SKILL.md.tftpl",
            "Run ${values.command}.\n",
        ),
        (
            ".hub/local/config.yml",
            "schema_version: 1\nskills:\n  review:\n    values:\n      command: private-check\n",
        ),
    ]);
    let plan = p.plan(&Selection::default(), false).unwrap();
    assert!(!plan.review().to_string().contains("private-check"));
    p.edit(
        ".hub/local/config.yml",
        "schema_version: 1\nskills:\n  review:\n    values:\n      command: changed-check\n",
    );
    assert!(matches!(plan.apply(&p.environment()), Err(Error::Stale(_))));
    p.sync().unwrap();
    assert!(
        p.read(".agents/skills/review/SKILL.md")
            .contains("changed-check")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for host in [".agents", ".claude"] {
            let path = p.temp.path().join(host).join("skills/review/SKILL.md");
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        p.sync().unwrap();
        assert_eq!(
            fs::metadata(p.temp.path().join(".agents/skills/review/SKILL.md"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    assert_eq!(
        status(&p.root()).unwrap()["owned_entries"][0]["drift"],
        "in_sync"
    );
}

#[test]
fn skill_arguments_are_host_adapted_or_explicitly_refused() {
    let manifest = "schema_version: 1\nname: review\ndescription: Review code.\narguments:\n  items:\n    - name: issue\n      description: Issue number.\n      required: true\nfiles:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\n";
    let p = Project::new(&[
        CONFIG,
        (".hub/skills/review/skill.yml", manifest),
        (
            ".hub/skills/review/SKILL.md.tftpl",
            "Investigate ${arguments.issue}.\n",
        ),
    ])
    .choosing(&["claude"]);
    p.sync().unwrap();
    assert!(
        p.read(".claude/skills/review/SKILL.md")
            .contains("Investigate $issue.")
    );
    let p = p.choosing(&["codex"]);
    assert!(matches!(
        p.plan(&Selection::default(), false),
        Err(Error::CapabilityUnavailable(_))
    ));
    p.edit(
        ".hub/skills/review/skill.yml",
        &manifest.replace("arguments:\n", "arguments:\n  mode: context\n"),
    );
    p.edit(
        ".hub/skills/review/SKILL.md.tftpl",
        "Investigate the supplied issue.\n",
    );
    p.sync().unwrap();
    assert!(
        p.read(".agents/skills/review/SKILL.md")
            .contains("prompt-level handling")
    );
    assert!(
        !p.temp
            .path()
            .join(".claude/skills/review/SKILL.md")
            .exists()
    );
}

#[test]
fn skill_omitted_resources_and_literal_runtime_tokens_refuse_before_writes() {
    let p = Project::new(&[
        CONFIG,
        SKILL,
        (
            ".hub/skills/review/references/checklist.md",
            "Check tests.\n",
        ),
        (
            ".hub/skills/review/skill.yml",
            "schema_version: 1\nname: review\ndescription: Review code changes.\nfiles:\n  copy:\n    - source: references/checklist.md\n      when: 'false'\n",
        ),
    ]);
    assert!(p.plan(&Selection::default(), false).is_err());
    assert!(
        !p.temp
            .path()
            .join(".agents/skills/review/SKILL.md")
            .exists()
    );
    p.edit(".hub/skills/review/SKILL.md","---\nname: review\ndescription: Review code changes.\n---\nLiteral $ARGUMENTS must remain literal.\n");
    p.sync().unwrap();
    assert!(
        p.read(".claude/skills/review/SKILL.md")
            .contains("\\$ARGUMENTS")
    );
}

#[cfg(unix)]
#[test]
fn binary_skill_resources_preserve_bytes_and_executable_state() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::new(&[
        CONFIG,
        (
            ".hub/skills/review/SKILL.md",
            "---\nname: review\ndescription: Review code.\n---\nRun scripts/check.\n",
        ),
        (".hub/skills/review/scripts/check", "script"),
    ]);
    let source = p.temp.path().join(".hub/skills/review/scripts/check");
    fs::write(&source, [0, 255, 7, 10]).unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
    p.sync().unwrap();
    let native = p.temp.path().join(".agents/skills/review/scripts/check");
    assert_eq!(fs::read(&native).unwrap(), [0, 255, 7, 10]);
    assert_eq!(
        fs::metadata(&native).unwrap().permissions().mode() & 0o111,
        0o111
    );
    // Read/write permission edits are preserved, while execute-bit drift is
    // tracked independently even if the file remains executable.
    fs::set_permissions(&native, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o750)).unwrap();
    p.sync().unwrap();
    assert_eq!(
        fs::metadata(&native).unwrap().permissions().mode() & 0o777,
        0o754
    );
    fs::set_permissions(&native, fs::Permissions::from_mode(0o744)).unwrap();
    assert!(matches!(p.sync(), Err(Error::OwnershipConflict(_))));
    fs::set_permissions(&native, fs::Permissions::from_mode(0o754)).unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).unwrap();
    p.sync().unwrap();
    assert_eq!(
        fs::metadata(&native).unwrap().permissions().mode() & 0o111,
        0
    );
}

const NATIVE: (&str, &str) = (
    ".hub/mcp/acme-docs.yml",
    "schema_version: 1\nconnection:\n  transport: http\n  url: https://docs.example.com/mcp\n  auth:\n    owner: native\n    method: oauth\n    client_id: acme-public-client\n    callback_url: http://localhost:3118/callback\n    callback_port: 3118\n",
);
const BRIDGED: (&str, &str) = (
    ".hub/mcp/acme-tracker.yml",
    "schema_version: 1\nagents: [claude]\nconnection:\n  transport: http\n  url: https://tracker.example.com/mcp\n  auth:\n    owner: hub\n    method: oauth\n",
);

#[test]
fn the_agent_choice_is_recorded_on_apply_and_reused_by_later_publications() {
    let project = Project::new(&[CONFIG, NATIVE]).choosing(&["claude"]);
    // A review records nothing.
    project.plan(&Selection::default(), false).unwrap();
    let none: [String; 0] = [];
    assert_eq!(Snapshot::capture(&project.root()).unwrap().agents, none);
    project.sync().unwrap();
    assert_eq!(
        Snapshot::capture(&project.root()).unwrap().agents,
        ["claude"]
    );
    // Records that hold entries but no choice refuse rather than withdraw them.
    let root = project.root();
    let (_, mut receipts) = state::receipts(&root).unwrap();
    assert!(!receipts.entries.is_empty());
    receipts.agents.clear();
    state::save_receipts(&root, &receipts).unwrap();
    let older = project.choosing(&[]);
    let error = older.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "selection_empty");
    assert!(error.to_string().contains("hub setup"), "{error}");
    // A checkout with no recorded choice says how to make one.
    let fresh = Project::new(&[CONFIG, NATIVE]).choosing(&[]);
    let error = fresh.plan(&Selection::default(), false).err().unwrap();
    assert!(error.to_string().contains("hub setup"), "{error}");
    // Choosing only agents a server excludes still records the choice, and the
    // review says the server is not published here.
    let limited = Project::new(&[CONFIG, BRIDGED]).choosing(&["codex"]);
    let plan = limited.plan(&Selection::default(), false).unwrap();
    assert!(plan.changes());
    assert!(
        plan.review()["notes"]
            .to_string()
            .contains("acme-tracker (claude)")
    );
}

#[test]
fn removal_withdraws_every_owned_entry_and_forgets_the_choice() {
    let project = Project::new(&[CONFIG, NATIVE]);
    project.sync().unwrap();
    // Unrelated settings in a destination stay.
    let mut claude = project.json(".mcp.json");
    claude["mcpServers"]["acme-other"] = json!({"command": "acme-other"});
    project.edit(".mcp.json", &claude.to_string());
    // Removal also works where records hold entries but no choice.
    let root = project.root();
    let (_, mut receipts) = state::receipts(&root).unwrap();
    receipts.agents.clear();
    state::save_receipts(&root, &receipts).unwrap();
    let remove_all = |project: &Project| {
        let snapshot = Snapshot::capture(&project.root())?;
        removal(&resolve::resolve(snapshot)?, &project.environment())
    };
    let plan = remove_all(&project).unwrap();
    assert_eq!(
        actions(&plan.review()),
        [
            (
                "remove".to_owned(),
                ".codex/config.toml:acme-docs".to_owned()
            ),
            ("remove".to_owned(), ".mcp.json:acme-docs".to_owned()),
            ("remove".to_owned(), format!("{CLAUDE_LOCAL}:acme-docs")),
        ]
    );
    plan.apply(&project.environment()).unwrap();
    let claude = project.json(".mcp.json");
    assert!(claude["mcpServers"].get("acme-docs").is_none());
    assert_eq!(claude["mcpServers"]["acme-other"]["command"], "acme-other");
    assert!(!project.read(".codex/config.toml").contains("acme-docs"));
    let (_, receipts) = state::receipts(&root).unwrap();
    assert!(receipts.entries.is_empty() && receipts.agents.is_empty());
    // With nothing left to withdraw, removal refuses.
    let error = remove_all(&project).err().unwrap();
    assert_eq!(error.code(), "selection_empty");
}

#[test]
fn inherited_codex_permissions_do_not_silently_broaden_tool_access() {
    let mut project = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\n",
        ),
    ])
    .choosing(&["codex"]);
    let user = TempDir::new().unwrap();
    project
        .agent_homes
        .insert("codex".into(), user.path().canonicalize().unwrap());
    let config = user.path().join("config.toml");
    fs::write(
        &config,
        "[mcp_servers.acme.tools.lookup]\napproval_mode = 'approve'\n",
    )
    .unwrap();
    let error = project.plan(&Selection::default(), false).err().unwrap();
    assert!(
        error
            .to_string()
            .contains("approve `lookup` despite the project Ask default"),
        "{error}"
    );

    project.edit(".hub/mcp/acme.yml", "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions: {tools: {lookup: ask}}\n");
    project.sync().unwrap();
    fs::write(&config, "[mcp_servers.acme]\ndisabled_tools = ['delete']\n").unwrap();
    project.edit(".hub/mcp/acme.yml", "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions: {tools: {drop: deny}}\n");
    let error = project.plan(&Selection::default(), false).err().unwrap();
    assert!(
        error
            .to_string()
            .contains("project deny list would replace a user denial"),
        "{error}"
    );
}

fn codex_server(project: &Project, server: &str) -> toml_edit::Item {
    let codex: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
    codex["mcp_servers"][server].clone()
}

#[test]
fn fresh_setup_publishes_allowances_as_written_without_a_catalog() {
    let source = "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions:\n  tools: {search: allow, delete: deny}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    // The new allowance still goes through the ordinary review.
    assert!(plan.requires_confirmation());
    let review = plan.review();
    assert!(review.get("deferred_allowances").is_none(), "{review}");
    assert!(
        review["permission_notices"]
            .to_string()
            .contains("acme: confirm Allow for 1 named tool"),
        "{review}"
    );
    plan.apply(&project.environment()).unwrap();
    let claude = &project.json(CLAUDE_LOCAL)["permissions"];
    assert_eq!(claude["allow"], json!(["mcp__acme__search"]));
    assert_eq!(claude["deny"], json!(["mcp__acme__delete"]));
    assert!(claude.get("ask").is_none(), "{claude}");
    let codex = codex_server(&project, "acme");
    assert_eq!(
        codex["tools"]["search"]["approval_mode"].as_str(),
        Some("approve")
    );
    assert_eq!(
        codex["disabled_tools"]
            .as_array()
            .and_then(|tools| tools.get(0))
            .and_then(toml_edit::Value::as_str),
        Some("delete")
    );
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
    assert_eq!(project.read(".hub/mcp/acme.yml"), source);
}

#[test]
fn default_ask_tools_still_ask_without_a_catalog() {
    let source = "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions:\n  tools: {search: allow, delete: ask}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]);
    project.sync().unwrap();
    // Only the tool the definition asks about gets an explicit Ask rule;
    // unlisted tools are left to the host's own prompting.
    let claude = &project.json(CLAUDE_LOCAL)["permissions"];
    assert_eq!(claude["allow"], json!(["mcp__acme__search"]));
    assert_eq!(claude["ask"], json!(["mcp__acme__delete"]));
    let codex = codex_server(&project, "acme");
    assert_eq!(
        codex["default_tools_approval_mode"].as_str(),
        Some("prompt")
    );
    assert_eq!(
        codex["tools"]["delete"]["approval_mode"].as_str(),
        Some("prompt")
    );
}

#[test]
fn default_allow_publishes_whole_server_approval_without_a_catalog() {
    let source = "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions:\n  default: allow\n  tools: {delete: ask}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(plan.requires_confirmation());
    assert!(
        plan.review()["notes"]
            .to_string()
            .contains("acme: claude, codex default to Allow with exact tool exceptions")
    );
    plan.apply(&project.environment()).unwrap();
    let claude = &project.json(CLAUDE_LOCAL)["permissions"];
    assert_eq!(claude["allow"], json!(["mcp__acme"]));
    assert_eq!(claude["ask"], json!(["mcp__acme__delete"]));
    let codex = codex_server(&project, "acme");
    assert_eq!(
        codex["default_tools_approval_mode"].as_str(),
        Some("approve")
    );
    assert_eq!(
        codex["tools"]["delete"]["approval_mode"].as_str(),
        Some("prompt")
    );
}

/// A definition that launches with `{agent}`, as Shield's does, publishes its
/// allowances as written without a catalog for any agent.
#[test]
fn agent_launch_definitions_publish_their_allowances() {
    let source = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-guard\n  args: [mcp, serve, --agent, \"{agent}\"]\npermissions:\n  tools: {status: allow, request_approve: ask}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme-guard.yml", source)]);
    project.sync().unwrap();
    let claude = &project.json(CLAUDE_LOCAL)["permissions"];
    assert_eq!(claude["allow"], json!(["mcp__acme-guard__status"]));
    assert_eq!(claude["ask"], json!(["mcp__acme-guard__request_approve"]));
    let codex = codex_server(&project, "acme-guard");
    assert_eq!(
        codex["tools"]["status"]["approval_mode"].as_str(),
        Some("approve")
    );
    assert_eq!(
        codex["args"]
            .as_array()
            .and_then(|args| args.get(3))
            .and_then(toml_edit::Value::as_str),
        Some("codex")
    );
}

/// An unscoped catalog recorded for a templated launch before Hub kept one
/// per agent neither gates nor blocks publication, and stays in place.
#[test]
fn legacy_unscoped_catalog_does_not_block_a_templated_launch() {
    let project = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp, args: ['{agent}']}\npermissions: {tools: {search: allow}}\n",
        ),
    ]);
    let root = project.root();
    project.record_catalog("acme", &["search"]);
    let legacy_path = root.path.join(catalog::path(&root, "acme"));
    let legacy = fs::read(&legacy_path).unwrap();
    let review = project.sync().unwrap();
    assert!(review.get("deferred_allowances").is_none(), "{review}");
    assert_eq!(
        project.json(CLAUDE_LOCAL)["permissions"]["allow"],
        json!(["mcp__acme__search"])
    );
    assert_eq!(
        codex_server(&project, "acme")["tools"]["search"]["approval_mode"].as_str(),
        Some("approve")
    );
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
    assert_eq!(fs::read(legacy_path).unwrap(), legacy);
}

/// The first setup after an upgrade, for a templated launch whose Claude and
/// Codex grants an earlier version published over a reviewed catalog that
/// only survives as the unscoped file, keeps the grants without asking.
#[test]
fn an_upgraded_templated_launch_keeps_its_reviewed_grants_with_a_legacy_catalog() {
    let project = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp, args: ['{agent}']}\npermissions: {tools: {search: allow}}\n",
        ),
    ]);
    project.sync().unwrap();
    let root = project.root();
    let receipts_path = root.path.join(root.state()).join("receipts.json");
    let mut receipts: Value = serde_json::from_slice(&fs::read(&receipts_path).unwrap()).unwrap();
    for entry in receipts["entries"].as_object_mut().unwrap().values_mut() {
        entry["tool_review"] = json!("a".repeat(64));
    }
    let earlier: state::Receipts = serde_json::from_value(receipts.clone()).unwrap();
    receipts["workspace_approval"] = json!(earlier.workspace_digest().unwrap());
    let receipt_bytes = serde_json::to_vec(&receipts).unwrap();
    fs::write(&receipts_path, &receipt_bytes).unwrap();
    project.record_catalog("acme", &["search"]);
    let legacy_path = root.path.join(catalog::path(&root, "acme"));
    let legacy = fs::read(&legacy_path).unwrap();
    let native = [CLAUDE_LOCAL, ".codex/config.toml"].map(|file| project.read(file));

    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(!plan.changes() && !plan.requires_confirmation());
    project.sync().unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)["permissions"]["allow"],
        json!(["mcp__acme__search"])
    );
    assert_eq!(
        codex_server(&project, "acme")["tools"]["search"]["approval_mode"].as_str(),
        Some("approve")
    );
    assert_eq!(
        [CLAUDE_LOCAL, ".codex/config.toml"].map(|file| project.read(file)),
        native
    );
    assert_eq!(fs::read(&receipts_path).unwrap(), receipt_bytes);
    assert_eq!(fs::read(&legacy_path).unwrap(), legacy);
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
}

#[test]
fn inherited_permission_rules_preserve_ask_and_report_stronger_rules() {
    let source = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\npermissions:\n  tools:\n    search: allow\n    delete: ask\n";
    let settings = ".claude/settings.json";
    let broad = r#"{"permissions":{"allow":["mcp__acme-search__*"]}}"#;
    let project = Project::new(&[
        CONFIG,
        (".hub/mcp/acme-search.yml", source),
        (settings, broad),
    ]);
    project.record_catalog("acme-search", &["search", "delete"]);
    // A broad allow would silently approve other tools that should Ask.
    let error = project.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(error.to_string().contains("mcp__acme-search__*"), "{error}");
    assert_eq!(project.read(settings), broad);
    assert!(!project.root().path.join(".mcp.json").exists());

    // The exact Ask rule takes precedence over an inherited exact Allow.
    // A user-owned Deny still takes precedence over Hub's Allow.
    let inherited = r#"{"permissions":{"allow":["mcp__acme-search__delete"],"deny":["mcp__acme-search__search"]}}"#;
    project.edit(settings, inherited);
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(
        plan.review()["permission_notices"]
            .to_string()
            .contains("takes precedence over Hub Allow")
    );
    project.edit(settings, "{}");
    assert_eq!(
        plan.apply(&project.environment()).unwrap_err().code(),
        "candidate_stale"
    );
    project.edit(settings, inherited);
    project.sync().unwrap();
    assert_eq!(project.read(settings), inherited);
    assert_eq!(
        project.json(".claude/settings.local.json")["permissions"]["ask"],
        json!(["mcp__acme-search__delete"])
    );

    project.edit(
        ".hub/mcp/tracker.yml",
        "schema_version: 1\nconnection: {transport: stdio, command: tracker}\n",
    );
    let review = project.plan(&Selection::default(), false).unwrap().review();
    assert!(
        review["permission_notices"]
            .to_string()
            .contains("takes precedence")
    );
    assert_eq!(
        super::super::summary::compact(&review)["permission_notices_total"],
        0
    );
}

#[test]
fn project_processes_publish_as_written_on_every_agent() {
    let project = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme-search.yml",
            "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n  args: [serve, --mode, project]\n",
        ),
    ]);
    project.sync().unwrap();
    let args = json!(["serve", "--mode", "project"]);
    let claude = &project.json(".mcp.json")["mcpServers"]["acme-search"];
    assert_eq!(claude["command"], "acme-mcp");
    assert_eq!(claude["args"], args);
    // No working folder is written: the agent starts the server in its own.
    let codex: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
    let codex = &codex["mcp_servers"]["acme-search"];
    assert_eq!(codex["command"].as_str(), Some("acme-mcp"));
    let written: Vec<&str> = codex["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    assert_eq!(json!(written), args);
    assert!(codex.get("cwd").is_none());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Both native hosts are checked through the same grant and withdrawal"
)]
fn tool_approvals_reach_each_agent_and_are_withdrawn_with_their_decision() {
    let source = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\npermissions:\n  tools:\n    search: allow\n    delete: ask\n";
    let project = Project::new(&[
        CONFIG,
        (".hub/mcp/acme-search.yml", source),
        (
            ".claude/settings.local.json",
            "{\n  \"permissions\": {\n    \"allow\": [\"Bash(ls)\"]\n  }\n}\n",
        ),
    ]);
    project.record_catalog("acme-search", &["search", "delete"]);
    let review = project.sync().unwrap();
    assert!(
        actions(&review).contains(&(
            "add".into(),
            ".claude/settings.local.json:mcp__acme-search__search".into()
        )),
        "{review}"
    );
    // Codex asks by default and lists each decided tool in its entry.
    let codex: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
    let codex = &codex["mcp_servers"]["acme-search"];
    assert_eq!(
        codex["default_tools_approval_mode"].as_str(),
        Some("prompt")
    );
    assert_eq!(
        codex["tools"]["search"]["approval_mode"].as_str(),
        Some("approve")
    );
    assert_eq!(
        codex["tools"]["delete"]["approval_mode"].as_str(),
        Some("prompt")
    );
    // Claude Code allows only the approved tool, beside rules Hub did not write.
    assert_eq!(
        project.json(".claude/settings.local.json")["permissions"]["allow"],
        json!(["Bash(ls)", "mcp__acme-search__search"])
    );
    assert!(!project.read(".mcp.json").contains("approval"));

    // Dropping the decision withdraws Hub's rule and keeps the other one.
    project.edit(
        ".hub/mcp/acme-search.yml",
        &source.replace("    search: allow\n", ""),
    );
    project.sync().unwrap();
    assert_eq!(
        project.json(".claude/settings.local.json")["permissions"]["allow"],
        json!(["Bash(ls)"])
    );

    // Deny writes exact native rules beside the independent Allow and Ask.
    let denied = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme-search.yml",
            &source.replace("delete: ask", "delete: deny"),
        ),
    ]);
    denied.record_catalog("acme-search", &["search", "delete"]);
    denied.sync().unwrap();
    assert_eq!(
        denied.json(".claude/settings.local.json")["permissions"]["deny"],
        json!(["mcp__acme-search__delete"])
    );
    let codex: toml_edit::DocumentMut = denied.read(".codex/config.toml").parse().unwrap();
    let disabled = codex["mcp_servers"]["acme-search"]["disabled_tools"]
        .as_array()
        .unwrap();
    assert_eq!(
        disabled.get(0).and_then(toml_edit::Value::as_str),
        Some("delete")
    );
    let unsupported = denied.choosing(&["cursor"]);
    let error = unsupported
        .plan(&Selection::default(), false)
        .err()
        .unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(error.to_string().contains("delete"), "{error}");
    let cursor =
        Project::new(&[CONFIG, (".hub/mcp/acme-search.yml", source)]).choosing(&["cursor"]);
    let error = cursor.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    // A tool name Claude Code would read as a pattern is never approved there,
    // so it cannot widen into every current and future tool.
    for name in ["\"*\"", "\"search*\"", "\"search(x)\""] {
        let pattern = Project::new(&[
            CONFIG,
            (
                ".hub/mcp/acme-search.yml",
                &source.replace("    search: allow", &format!("    {name}: allow")),
            ),
        ]);
        let error = pattern.plan(&Selection::default(), false).err().unwrap();
        assert_eq!(error.code(), "capability_unavailable", "{name}: {error}");
        assert!(error.to_string().contains("on claude"), "{error}");
    }

    // Under Shield authority Hub writes no tool approvals.
    let delegated = Project::new(&[
        (
            ".hub/config.yml",
            "schema_version: 1\npermissions:\n  authority: shield\n",
        ),
        (".hub/mcp/acme-search.yml", source),
    ]);
    delegated.sync().unwrap();
    assert!(!delegated.read(".codex/config.toml").contains("approval"));
    assert_eq!(
        delegated.json(CLAUDE_LOCAL),
        json!({"enabledMcpjsonServers": ["acme-search"]})
    );
}

#[test]
fn shield_authority_keeps_the_codex_tool_approvals_shield_writes() {
    const CODEX: &str = ".codex/config.toml";
    const SOURCE: &str = ".hub/mcp/acme-search.yml";
    let hub = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\npermissions:\n  tools:\n    search: allow\n";
    let shield_config = "schema_version: 1\npermissions:\n  authority: shield\n";
    let project = Project::new(&[(".hub/config.yml", "schema_version: 1\n"), (SOURCE, hub)])
        .choosing(&["codex"]);
    project.sync().unwrap();
    assert!(project.read(CODEX).contains("approval_mode"));

    // Handing approvals to Shield withdraws the ones Hub wrote.
    project.edit(".hub/config.yml", shield_config);
    project.sync().unwrap();
    let published = project.read(CODEX);
    assert!(!published.contains("approval"), "{published}");

    // Shield then writes its own per-tool settings into the table Hub owns.
    let mut codex: toml_edit::DocumentMut = published.parse().unwrap();
    let server = &mut codex["mcp_servers"]["acme-search"];
    server["default_tools_approval_mode"] = toml_edit::value("prompt");
    server["disabled_tools"] = toml_edit::value(toml_edit::Array::from_iter(["delete"]));
    server["tools"]["search"]["approval_mode"] = toml_edit::value("approve");
    let shield = codex.to_string();
    project.edit(CODEX, &shield);

    // Repeating setup neither reports a conflict nor touches them.
    project.sync().unwrap();
    assert_eq!(project.read(CODEX), shield);
    let report = status(&project.root()).unwrap();
    assert_eq!(report["owned_entries"][0]["drift"], "in_sync", "{report}");

    // A change Hub publishes to the server keeps Shield's settings.
    project.edit(SOURCE, &hub.replace("acme-mcp", "acme-mcp-next"));
    project.sync().unwrap();
    let codex: toml_edit::DocumentMut = project.read(CODEX).parse().unwrap();
    let server = &codex["mcp_servers"]["acme-search"];
    assert_eq!(server["command"].as_str(), Some("acme-mcp-next"));
    assert_eq!(
        server["default_tools_approval_mode"].as_str(),
        Some("prompt")
    );
    assert_eq!(server["disabled_tools"][0].as_str(), Some("delete"));
    assert_eq!(
        server["tools"]["search"]["approval_mode"].as_str(),
        Some("approve")
    );

    // Under Hub authority the same settings are Hub's again to compare.
    project.edit(".hub/config.yml", "schema_version: 1\n");
    let error = project.sync().err().unwrap();
    assert_eq!(error.code(), "ownership_conflict", "{error}");
}

#[test]
fn dotted_tool_names_reach_codex_exactly_and_refuse_claude_rules() {
    let source = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\npermissions:\n  tools:\n    ios.act: allow\n    ios.observe: ask\n";
    // Claude Code rewrites such names, so an exact rule could never match.
    let both = Project::new(&[CONFIG, (".hub/mcp/acme-search.yml", source)]);
    let error = both.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(
        error.to_string().contains("on claude: tool ios.act"),
        "{error}"
    );
    // The implicit default leaves unlisted tools to normal Claude prompting.
    let asked = source.replace(
        "permissions:\n  tools:\n    ios.act: allow\n    ios.observe: ask\n",
        "",
    );
    Project::new(&[CONFIG, (".hub/mcp/acme-search.yml", asked.as_str())])
        .sync()
        .unwrap();
    // Approving the whole server needs no tool name in Claude Code's rule.
    let whole = source
        .replace("ios.observe: ask", "ios.observe: allow")
        .replace("permissions:\n", "permissions:\n  default: allow\n");
    let project = Project::new(&[CONFIG, (".hub/mcp/acme-search.yml", whole.as_str())]);
    project.record_catalog("acme-search", &["ios.act", "ios.observe"]);
    project.sync().unwrap();
    assert_eq!(
        project.json(".claude/settings.local.json")["permissions"]["allow"],
        json!(["mcp__acme-search"])
    );

    let project =
        Project::new(&[CONFIG, (".hub/mcp/acme-search.yml", source)]).choosing(&["codex"]);
    project.record_catalog("acme-search", &["ios.act", "ios.observe"]);
    project.sync().unwrap();
    let codex: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
    let tools = &codex["mcp_servers"]["acme-search"]["tools"];
    assert_eq!(tools["ios.act"]["approval_mode"].as_str(), Some("approve"));
    assert_eq!(
        tools["ios.observe"]["approval_mode"].as_str(),
        Some("prompt")
    );
    // A second run finds Hub's own entries unchanged.
    let review = project.sync().unwrap();
    assert!(
        actions(&review)
            .iter()
            .all(|(action, _)| action == "unchanged"),
        "{review}"
    );
}

#[test]
fn deny_default_and_exposure_limit_keep_only_the_named_codex_exceptions() {
    let source = "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions:\n  default: deny\n  tools: {safe: ask, forbidden: deny, outside: allow}\nexposure: {tools: [safe, forbidden]}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]).choosing(&["codex"]);
    project.record_catalog("acme", &["safe", "forbidden", "outside"]);
    project.sync().unwrap();
    let codex: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
    let server = &codex["mcp_servers"]["acme"];
    let names = |key: &str| {
        server[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(names("enabled_tools"), ["safe"]);
    assert_eq!(names("disabled_tools"), ["forbidden"]);
    assert_eq!(
        server["tools"]["safe"]["approval_mode"].as_str(),
        Some("prompt")
    );
    let project = project.choosing(&["claude"]);
    let error = project.plan(&Selection::default(), false).err().unwrap();
    assert!(error.to_string().contains("limit tool exposure"), "{error}");
}

#[test]
fn catalog_changes_do_not_require_a_new_review() {
    let source = "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions:\n  tools: {read: allow}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]).choosing(&["codex"]);
    let root = project.root();
    let effective = resolve::resolve(Snapshot::capture(&root).unwrap()).unwrap();
    let capture = |description: &str, extra: bool| {
        let mut tools =
            vec![json!({"name":"read","description":description,"inputSchema":{"type":"object"}})];
        if extra {
            tools.push(json!({"name":"write","inputSchema":{"type":"object"}}));
        }
        catalog::save(
            &root,
            &effective.servers["acme"],
            &serde_json::to_vec(&json!([{"tools":tools}])).unwrap(),
        )
        .unwrap();
    };
    capture("Read a record", false);
    project.sync().unwrap();
    let original = project.read(".codex/config.toml");
    // The definition is the policy: new or changed advertised tools change
    // nothing Hub publishes and need no new review.
    for (description, extra) in [
        ("Read a record", true),
        ("Read a different kind of record", true),
    ] {
        capture(description, extra);
        let plan = project.plan(&Selection::default(), false).unwrap();
        assert!(!plan.requires_confirmation() && !plan.changes());
        assert!(
            !plan.review()["permission_notices"]
                .to_string()
                .contains("catalog")
        );
    }
    project.sync().unwrap();
    assert_eq!(project.read(".codex/config.toml"), original);
}

#[test]
fn managed_catalog_drift_requires_fresh_evidence_and_retires_the_old_route() {
    use crate::integrations::{
        agent_config::managed_catalog::Route, mcp_auth::passthrough::Address,
    };

    let source = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\npermissions:\n  tools: {echo: allow}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]).choosing(&["codex"]);
    let selection = Selection::default();
    let address = || {
        let doc: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
        Address::from_url(doc["mcp_servers"]["acme"]["url"].as_str().unwrap()).unwrap()
    };
    project.record_catalog("acme", &["echo"]);
    project.sync().unwrap();
    let old = address();
    let route = Route::decode(old.managed.as_deref().unwrap()).unwrap();
    assert!(route.accepted(&old.path()).is_ok());
    assert!(!project.plan(&selection, false).unwrap().changes());

    // Even the same advertised definitions require a fresh capture and a new
    // review after the live generation was paused.
    let stale = project.plan(&selection, false).unwrap();
    route.revoke("acme").unwrap();
    assert_eq!(stale.validate(None).unwrap_err().code(), "candidate_stale");
    let paused = project.plan(&selection, false).unwrap();
    assert!(!paused.changes());
    assert!(
        paused.review()["permission_notices"]
            .to_string()
            .contains("approvals are paused")
    );
    project.record_catalog("acme", &["echo"]);
    let refreshed = project.plan(&selection, false).unwrap();
    assert!(refreshed.requires_confirmation());
    assert!(
        !refreshed
            .review()
            .to_string()
            .contains(old.managed.as_deref().unwrap())
    );
    refreshed.apply(&project.environment()).unwrap();
    let new = address();
    assert_eq!(
        old.key(),
        new.key(),
        "catalog review preserves the OAuth login"
    );
    assert_ne!(old.managed, new.managed);
    assert!(route.accepted(&old.path()).is_err());
    let new_route = Route::decode(new.managed.as_deref().unwrap()).unwrap();
    assert!(new_route.accepted(&new.path()).is_ok());
    assert!(!new_route.revoked().unwrap());
}

#[test]
fn a_paused_managed_route_publishes_a_changed_grant_without_resuming() {
    use crate::integrations::{
        agent_config::managed_catalog::Route, mcp_auth::passthrough::Address,
    };

    let source = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\npermissions:\n  tools: {echo: allow}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]).choosing(&["codex"]);
    let address =
        || Address::from_url(codex_server(&project, "acme")["url"].as_str().unwrap()).unwrap();
    let route = || Route::decode(address().managed.as_deref().unwrap()).unwrap();
    project.record_catalog("acme", &["echo", "list"]);
    project.sync().unwrap();
    let paused = route();
    paused.revoke("acme").unwrap();

    // A changed grant is published under a new generation that starts
    // paused, until a fresh catalog is reviewed.
    project.edit(
        ".hub/mcp/acme.yml",
        &source.replace("{echo: allow}", "{echo: allow, list: allow}"),
    );
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(plan.requires_confirmation());
    assert!(
        plan.review()["permission_notices"]
            .to_string()
            .contains("approvals are paused")
    );
    let old_path = address().path();
    plan.apply(&project.environment()).unwrap();
    assert_eq!(
        codex_server(&project, "acme")["tools"]["list"]["approval_mode"].as_str(),
        Some("approve")
    );
    let widened = route();
    assert_ne!(widened, paused);
    assert!(paused.accepted(&old_path).is_err());
    assert!(widened.revoked().unwrap());
    let (_, grant) = widened.accepted(&address().path()).unwrap();
    assert!(grant.covers("list"));

    // Narrowing the grant must not let an agent still using the earlier
    // settings call the tool it no longer allows: the relay refuses the
    // earlier generation, and the new one is paused as well.
    project.edit(
        ".hub/mcp/acme.yml",
        &source.replace("{echo: allow}", "{echo: allow, list: ask}"),
    );
    let old_path = address().path();
    project
        .plan(&Selection::default(), false)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert!(widened.accepted(&old_path).is_err());
    let narrowed = route();
    assert!(narrowed.revoked().unwrap());
    let (_, grant) = narrowed.accepted(&address().path()).unwrap();
    assert!(grant.covers("echo") && !grant.covers("list"));

    // With nothing changed, setup keeps the paused generation.
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
}

#[test]
fn a_catalog_without_the_allowed_tools_drops_the_guard_through_review() {
    use crate::integrations::mcp_auth::passthrough::Address;

    let source = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\npermissions:\n  tools: {echo: allow}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]).choosing(&["codex"]);
    let managed = || {
        Address::from_url(codex_server(&project, "acme")["url"].as_str().unwrap())
            .unwrap()
            .managed
    };
    project.record_catalog("acme", &["echo"]);
    project.sync().unwrap();
    let route = crate::integrations::agent_config::managed_catalog::Route::decode(
        managed().as_deref().unwrap(),
    )
    .unwrap();
    route.revoke("acme").unwrap();

    // A fresh capture no longer lists the only allowed tool. The YAML is
    // unchanged, so only the review can stop the guard from silently going.
    project.record_catalog("acme", &["other"]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(plan.requires_confirmation());
    let notices = plan.review()["permission_notices"].to_string();
    assert!(
        notices.contains("acme: managed MCP approvals lose their catalog drift guard"),
        "{notices}"
    );
    plan.apply(&project.environment()).unwrap();
    assert!(!route_is_guarded(&project));
}

#[test]
fn a_catalog_that_drops_some_allowed_tools_shrinks_the_guard_through_review() {
    use crate::integrations::{
        agent_config::managed_catalog::Route, mcp_auth::passthrough::Address,
    };

    let source = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\npermissions:\n  tools: {echo: allow, list: allow}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]).choosing(&["codex"]);
    let address =
        || Address::from_url(codex_server(&project, "acme")["url"].as_str().unwrap()).unwrap();
    project.record_catalog("acme", &["echo", "list"]);
    project.sync().unwrap();

    // A fresh capture lists only one of the two allowed tools. The YAML and
    // native permissions are unchanged, so only the review can stop `list`
    // from silently losing its drift guard.
    project.record_catalog("acme", &["echo"]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(plan.requires_confirmation());
    let notices = plan.review()["permission_notices"].to_string();
    assert!(
        notices.contains("acme: 1 allowed tool loses its catalog drift guard"),
        "{notices}"
    );
    plan.apply(&project.environment()).unwrap();
    let route = Route::decode(address().managed.as_deref().unwrap()).unwrap();
    let (_, grant) = route.accepted(&address().path()).unwrap();
    assert!(grant.covers("echo") && !grant.covers("list"));
    // The permission is still published as written.
    assert_eq!(
        codex_server(&project, "acme")["tools"]["list"]["approval_mode"].as_str(),
        Some("approve")
    );
    // Repeating setup asks nothing more.
    let repeat = project.plan(&Selection::default(), false).unwrap();
    assert!(!repeat.changes() && !repeat.requires_confirmation());
}

#[test]
fn a_catalog_made_unsafe_after_review_refuses_as_stale() {
    let source = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\npermissions:\n  tools: {echo: allow}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]).choosing(&["codex"]);
    project.record_catalog("acme", &["echo"]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    let root = project.root();
    let oversized = vec![b' '; usize::try_from(catalog::MAX_BYTES).unwrap() + 1];
    fs::write(root.path.join(catalog::path(&root, "acme")), oversized).unwrap();
    let error = plan.apply(&project.environment()).unwrap_err();
    assert_eq!(error.code(), "candidate_stale");
    assert!(
        error
            .to_string()
            .contains("The MCP tool catalog changed after review"),
        "{error}"
    );
}

#[test]
fn an_unsafe_catalog_is_unavailable_evidence_rather_than_a_refusal() {
    let source = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\npermissions:\n  tools: {echo: allow}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]).choosing(&["codex"]);
    let managed = || route_is_guarded(&project);
    project.record_catalog("acme", &["echo"]);
    project.sync().unwrap();
    assert!(managed());

    // An oversized catalog is never read, and the guard it held is dropped
    // only through the review.
    let root = project.root();
    let oversized = vec![b' '; usize::try_from(catalog::MAX_BYTES).unwrap() + 1];
    fs::write(root.path.join(catalog::path(&root, "acme")), oversized).unwrap();
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(plan.requires_confirmation());
    let notices = plan.review()["permission_notices"].to_string();
    assert!(
        notices.contains("acme: managed MCP approvals lose their catalog drift guard"),
        "{notices}"
    );
    plan.apply(&project.environment()).unwrap();
    assert!(!managed());
    assert_eq!(
        codex_server(&project, "acme")["tools"]["echo"]["approval_mode"].as_str(),
        Some("approve")
    );
    // Repeating setup with the same unusable catalog changes nothing.
    let repeat = project.plan(&Selection::default(), false).unwrap();
    assert!(!repeat.changes() && !repeat.requires_confirmation());
}

#[test]
fn a_stale_catalog_leaves_a_managed_route_unguarded_rather_than_refusing() {
    let source = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\npermissions:\n  tools: {echo: allow, absent: allow}\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]).choosing(&["codex"]);
    // A tool missing from the catalog is only left out of the drift guard.
    project.record_catalog("acme", &["echo"]);
    project.sync().unwrap();
    let managed = || route_is_guarded(&project);
    assert!(managed());

    // Evidence for another connection is ignored with a notice. Dropping the
    // existing guard goes through the review.
    project.edit(
        ".hub/mcp/acme.yml",
        &source.replace("mcp.example.com/mcp", "mcp.example.com/v2/mcp"),
    );
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(plan.requires_confirmation());
    let notices = plan.review()["permission_notices"].to_string();
    assert!(
        notices.contains("acme: managed MCP approvals are not guarded against catalog drift"),
        "{notices}"
    );
    assert!(
        notices.contains("acme: managed MCP approvals lose their catalog drift guard"),
        "{notices}"
    );
    plan.apply(&project.environment()).unwrap();
    assert!(!managed());
    assert_eq!(
        codex_server(&project, "acme")["tools"]["echo"]["approval_mode"].as_str(),
        Some("approve")
    );
}

fn route_is_guarded(project: &Project) -> bool {
    use crate::integrations::{
        agent_config::managed_catalog::Route, mcp_auth::passthrough::Address,
    };

    let server = codex_server(project, "acme");
    let address = Address::from_url(server["url"].as_str().unwrap()).unwrap();
    let route = Route::decode(address.managed.as_deref().unwrap()).unwrap();
    route.accepted(&address.path()).unwrap().1.guarded()
}

#[test]
fn a_lost_catalog_does_not_block_republication() {
    let project = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions: {tools: {lookup: allow}}\n",
        ),
    ]);
    project.record_catalog("acme", &["lookup"]);
    project.sync().unwrap();
    let root = project.root();
    let before = [
        ".mcp.json",
        ".claude/settings.local.json",
        ".codex/config.toml",
    ]
    .map(|file| project.read(file));
    fs::remove_file(root.path.join(catalog::path(&root, "acme"))).unwrap();

    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(!plan.changes() && !plan.requires_confirmation());
    project.sync().unwrap();
    assert_eq!(
        [
            ".mcp.json",
            ".claude/settings.local.json",
            ".codex/config.toml"
        ]
        .map(|file| project.read(file)),
        before
    );
}

/// Receipts from earlier versions carry the digest of a reviewed catalog.
/// They still load, compare equal to current ones and are not rewritten.
#[test]
fn earlier_receipts_with_a_tool_review_still_load() {
    let project = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions: {tools: {lookup: allow}}\n",
        ),
    ]);
    project.sync().unwrap();
    let root = project.root();
    let path = root.path.join(root.state()).join("receipts.json");
    let mut receipts: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for entry in receipts["entries"].as_object_mut().unwrap().values_mut() {
        entry["tool_review"] = json!("a".repeat(64));
    }
    // The workspace approval an earlier version recorded over those receipts,
    // in the current digest form and in the form used through Hub 0.68.0.
    let earlier: state::Receipts = serde_json::from_value(receipts.clone()).unwrap();
    let full = serde_json::to_vec(&(&earlier.agents, &earlier.entries)).unwrap();
    for approval in [
        earlier.workspace_digest().unwrap(),
        crate::interface::hash::digest(&full),
    ] {
        receipts["workspace_approval"] = json!(approval);
        let bytes = serde_json::to_vec(&receipts).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert!(
            state::receipts(&root)
                .unwrap()
                .1
                .approves_workspaces()
                .unwrap()
        );

        let plan = project.plan(&Selection::default(), false).unwrap();
        assert!(!plan.changes() && !plan.requires_confirmation());
        project.sync().unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    // A later publication never adds the field to the entries it writes.
    project.edit(
        ".hub/mcp/acme.yml",
        "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions: {tools: {lookup: allow, find: allow}}\n",
    );
    project.sync().unwrap();
    let written: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let find = written["entries"]
        .as_object()
        .unwrap()
        .values()
        .find(|entry| entry["alias"] == "mcp__acme__find")
        .unwrap();
    assert!(find.get("tool_review").is_none(), "{find}");
}

#[test]
fn local_targets_follow_each_agents_shared_alias_independently() {
    let shared = ".hub/mcp/acme.yml";
    let local = ".hub/local/mcp/acme.yml";
    let source = "schema_version: 1\nconnection: {transport: stdio, command: acme}\ntargets:\n  codex: {alias: acme-main}\n  claude: {alias: acme-shared}\n";
    let project = Project::new(&[
        CONFIG,
        (shared, source),
        (
            local,
            "schema_version: 1\ntargets: {codex: {alias: acme-personal}}\n",
        ),
    ]);
    let check = |claude: &str, codex: &str| {
        project.sync().unwrap();
        assert!(project.json(".mcp.json")["mcpServers"][claude].is_object());
        assert_eq!(
            project.json(CLAUDE_LOCAL)["enabledMcpjsonServers"],
            json!([claude])
        );
        let settings: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
        assert!(settings["mcp_servers"].get(codex).is_some());
    };
    let effective = resolve::resolve(Snapshot::capture(&project.root()).unwrap()).unwrap();
    let shown = super::super::privacy::server(&effective.servers["acme"]);
    assert_eq!(shown["targets"]["codex"]["from"]["file"], local);
    assert_eq!(
        shown["targets"]["codex"]["supersedes"]["value"]["alias"],
        "acme-main"
    );
    assert_eq!(shown["targets"]["claude"]["from"]["file"], shared);
    check("acme-shared", "acme-personal");
    project.edit(shared, &source.replace("acme-shared", "acme-new"));
    check("acme-new", "acme-personal");
    project.edit(local, "schema_version: 1\ntargets: {codex: {}}\n");
    check("acme-new", "acme");
    project.edit(local, "schema_version: 1\n");
    check("acme-new", "acme-main");
}

#[test]
fn shared_and_local_servers_publish_the_same_reviewed_named_rules() {
    let definition = "schema_version: 1\nconnection: {transport: stdio, command: acme}\nagents: [codex]\npermissions: {agents: [codex], tools: {status: allow}}\n";
    for path in [".hub/mcp/acme.yml", ".hub/local/mcp/acme.yml"] {
        let project = Project::new(&[CONFIG, (path, definition)]);
        let plan = project.plan(&Selection::default(), false).unwrap();
        assert!(plan.requires_confirmation());
        assert_eq!(project.read(".codex/config.toml"), "");
        plan.apply(&project.environment()).unwrap();
        let settings: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
        assert_eq!(
            settings["mcp_servers"]["acme"]["tools"]["status"]["approval_mode"].as_str(),
            Some("approve")
        );
        assert_eq!(project.read(".mcp.json"), "");
    }
}

#[test]
fn local_permission_reset_distinguishes_inheritance_from_the_connection_default() {
    let project = Project::new(&[CONFIG, (
        ".hub/mcp/acme.yml",
        "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions: {tools: {delete: deny}}\n",
    )]).choosing(&["codex"]);
    let disabled = || {
        project
            .read(".codex/config.toml")
            .contains("disabled_tools = [\"delete\"]")
    };
    project.sync().unwrap();
    assert!(disabled());
    let local = ".hub/local/mcp/acme.yml";
    project.edit(
        local,
        "schema_version: 1\npermissions: {use_default_tools: [delete]}\n",
    );
    let reset = project.plan(&Selection::default(), false).unwrap();
    assert!(reset.requires_confirmation());
    reset.apply(&project.environment()).unwrap();
    assert!(!disabled());
    project.edit(local, "schema_version: 1\n");
    project.sync().unwrap();
    assert!(disabled());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "The test compares both native hosts and preserves their independent permission rules"
)]
fn default_allow_approves_the_whole_server_on_each_agent() {
    let source = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\npermissions:\n  default: allow\n  tools:\n    search: allow\n";
    let project = Project::new(&[
        CONFIG,
        (".hub/mcp/acme-search.yml", source),
        (
            ".claude/settings.json",
            "{\"permissions\": {\"allow\": [\"mcp__acme-search\"]}}\n",
        ),
    ]);
    project.record_catalog("acme-search", &["search"]);
    let review = project
        .plan(&Selection::default(), false)
        .unwrap()
        .review()
        .clone();
    let notes = review["notes"].to_string();
    assert!(
        notes.contains("acme-search: claude, codex run every tool without asking"),
        "{notes}"
    );
    // A user's own whole-server rule matches the default, so it is not flagged.
    assert!(!notes.contains("will not ask"), "{notes}");
    project.sync().unwrap();
    let codex: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
    let codex = &codex["mcp_servers"]["acme-search"];
    assert_eq!(
        codex["default_tools_approval_mode"].as_str(),
        Some("approve")
    );
    assert_eq!(
        codex["tools"]["search"]["approval_mode"].as_str(),
        Some("approve")
    );
    // Claude Code gets one server rule rather than a rule per tool.
    assert_eq!(
        project.json(".claude/settings.local.json")["permissions"]["allow"],
        json!(["mcp__acme-search"])
    );

    // Back to the default ask, both agents ask again by default.
    project.edit(
        ".hub/mcp/acme-search.yml",
        &source.replace("  default: allow\n", ""),
    );
    let error = project.plan(&Selection::default(), false).err().unwrap();
    assert!(
        error.to_string().contains("settings.json allows"),
        "{error}"
    );
    project.edit(".claude/settings.json", "{}");
    project.sync().unwrap();
    assert_eq!(
        project.json(".claude/settings.local.json")["permissions"]["allow"],
        json!(["mcp__acme-search__search"])
    );
    let codex: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
    assert_eq!(
        codex["mcp_servers"]["acme-search"]["default_tools_approval_mode"].as_str(),
        Some("prompt")
    );

    // Under Shield authority Hub hands the same decisions to Shield, so the
    // review states the same scope.
    let delegated = Project::new(&[
        (
            ".hub/config.yml",
            "schema_version: 1\npermissions:\n  authority: shield\n",
        ),
        (".hub/mcp/acme-search.yml", source),
    ]);
    let review = delegated
        .plan(&Selection::default(), false)
        .unwrap()
        .review()
        .clone();
    assert!(
        review["notes"]
            .to_string()
            .contains("acme-search: Hub allows all current and future tools for claude, codex"),
        "{review}"
    );

    // Both hosts can ask about one tool while defaulting to Allow.
    let asked = source.replace("search: allow", "search: ask");
    let mixed = Project::new(&[CONFIG, (".hub/mcp/acme-search.yml", asked.as_str())]);
    mixed.record_catalog("acme-search", &["search"]);
    mixed.sync().unwrap();
    assert_eq!(
        mixed.json(".claude/settings.local.json")["permissions"]["ask"],
        json!(["mcp__acme-search__search"])
    );
    let codex_only = mixed.choosing(&["codex"]);
    codex_only.sync().unwrap();
    let codex: toml_edit::DocumentMut = codex_only.read(".codex/config.toml").parse().unwrap();
    let codex = &codex["mcp_servers"]["acme-search"];
    assert_eq!(
        codex["default_tools_approval_mode"].as_str(),
        Some("approve")
    );
    assert_eq!(
        codex["tools"]["search"]["approval_mode"].as_str(),
        Some("prompt")
    );

    // A Claude alias that a permission rule cannot match refuses, for the
    // server rule and for per-tool rules alike.
    for permissions in [source, &source.replace("  default: allow\n", "")] {
        let aliased = format!("{permissions}targets:\n  claude:\n    alias: \"acme(search)\"\n");
        let project = Project::new(&[CONFIG, (".hub/mcp/acme-search.yml", aliased.as_str())]);
        let error = project.plan(&Selection::default(), false).err().unwrap();
        assert_eq!(error.code(), "capability_unavailable");
        assert!(error.to_string().contains("alias acme(search)"), "{error}");
    }

    // A host without verified approvals refuses rather than asking.
    let cursor =
        Project::new(&[CONFIG, (".hub/mcp/acme-search.yml", source)]).choosing(&["cursor"]);
    let error = cursor.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
}

#[test]
fn copilot_hooks_publish_and_withdraw_in_project_and_user_scope() {
    for (scope, home, hooks, mcp) in [
        (Scope::Project, None, COPILOT_HOOKS, ".mcp.json"),
        (
            Scope::User,
            None,
            ".copilot/hooks/acme-guard.json",
            ".copilot/mcp-config.json",
        ),
        (
            Scope::User,
            Some("acme-profile"),
            "acme-profile/hooks/acme-guard.json",
            "acme-profile/mcp-config.json",
        ),
    ] {
        let mut p = copilot_project(COPILOT_SOURCE);
        p.scope = scope;
        if let Some(home) = home {
            p.agent_homes
                .insert("copilot-cli".into(), p.root().path.join(home));
        }
        let neighbor = json!({"type":"command","command":"acme-lint"});
        p.edit(
            hooks,
            &json!({"hooks":{"preToolUse":[neighbor]},"settings":{"keep":true}}).to_string(),
        );
        p.sync().unwrap();
        let native = p.json(hooks);
        assert_eq!(native["version"], 1);
        assert_eq!(
            native["hooks"]["preToolUse"],
            json!([neighbor, {
                "type":"command","command":"'acme-guard' check --agent copilot-cli --event preToolUse","timeoutSec":10
            }])
        );
        assert_eq!(
            native["hooks"]["postToolUseFailure"],
            json!([{
                "type":"command","command":"'acme-guard' check --agent copilot-cli --event postToolUseFailure","timeoutSec":10
            }])
        );
        assert_eq!(
            native["hooks"]["postToolUse"],
            json!([{
                "type":"command","command":"acme-audit"
            }])
        );
        assert_eq!(
            p.json(mcp)["mcpServers"]["acme-guard"]["command"],
            "acme-guard"
        );
        p.edit(
            COPILOT_SOURCE_PATH,
            &COPILOT_SOURCE.replace("timeout: 10", "timeout: 20"),
        );
        p.sync().unwrap();
        assert_eq!(p.json(hooks)["hooks"]["preToolUse"][1]["timeoutSec"], 20);
        assert_eq!(p.json(hooks)["version"], 1);
        fs::remove_file(p.root().path.join(COPILOT_SOURCE_PATH)).unwrap();
        p.sync().unwrap();
        let withdrawn = p.json(hooks);
        assert_eq!(withdrawn["version"], 1);
        assert_eq!(withdrawn["settings"]["keep"], true);
        assert_eq!(withdrawn["hooks"]["preToolUse"], json!([neighbor]));
        assert!(!p.read(hooks).contains("acme-guard"));
    }
}

const COPILOT_SOURCE_PATH: &str = ".hub/mcp/acme-guard.yml";
const COPILOT_HOOKS: &str = ".github/hooks/acme-guard.json";
const COPILOT_SOURCE: &str = "schema_version: 1
connection: {transport: stdio, command: acme-guard}
hooks:
  - agents: [copilot-cli]
    events: [pre_tool_use, post_tool_use_failure]
    command: '{command} check --agent {agent} --event {event}'
    timeout: 10
  - agents: [copilot-cli]
    events: [post_tool_use]
    command: acme-audit
";

fn copilot_project(source: &str) -> Project {
    Project::new(&[CONFIG, (COPILOT_SOURCE_PATH, source)]).choosing(&["copilot-cli"])
}

#[test]
fn copilot_hooks_refuse_unsupported_events_and_metadata() {
    for event in [
        "permission_request",
        "session_start",
        "stop",
        "session_end",
        "interrupt",
    ] {
        let p = copilot_project(&COPILOT_SOURCE.replace("pre_tool_use", event));
        let error = p.sync().unwrap_err();
        assert_eq!(error.code(), "capability_unavailable", "{event}: {error}");
        assert!(error.to_string().contains("hook event"), "{error}");
        assert_eq!(p.read(COPILOT_HOOKS), "");
    }
    for field in ["matcher", "status_message", "name", "description"] {
        let p = copilot_project(
            &COPILOT_SOURCE.replace("    timeout: 10", &format!("    {field}: acme")),
        );
        let error = p.sync().unwrap_err();
        assert_eq!(error.code(), "capability_unavailable", "{field}: {error}");
        assert_eq!(p.read(COPILOT_HOOKS), "");
    }
}

#[test]
fn user_prompt_submit_hooks_publish_and_withdraw_on_gemini_and_copilot_cli() {
    let source = "\
schema_version: 1
connection:
  transport: stdio
  command: acme
  args: [mcp, serve]
hooks:
  - agents: [gemini]
    events: [user_prompt_submit]
    name: acme-user-prompt
    description: Load Acme context
    command: acme hook user-prompt
    timeout: 5
  - agents: [copilot-cli]
    events: [user_prompt_submit]
    command: acme hook user-prompt
    timeout: 5
";
    let p =
        Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)]).choosing(&["gemini", "copilot-cli"]);
    p.sync().unwrap();
    let gemini = p.json(".gemini/settings.json");
    assert_eq!(
        gemini["hooks"]["BeforeAgent"],
        json!([{
            "hooks": [{
                "type": "command",
                "command": "acme hook user-prompt",
                "timeout": 5000,
                "name": "acme-user-prompt",
                "description": "Load Acme context"
            }]
        }])
    );
    let copilot = p.json(".github/hooks/acme.json");
    assert_eq!(copilot["version"], 1);
    assert_eq!(
        copilot["hooks"]["userPromptSubmitted"],
        json!([{
            "type": "command",
            "command": "acme hook user-prompt",
            "timeoutSec": 5
        }])
    );
    fs::remove_file(p.temp.path().join(".hub/mcp/acme.yml")).unwrap();
    p.sync().unwrap();
    assert_eq!(
        p.json(".gemini/settings.json")["hooks"]["BeforeAgent"],
        json!([])
    );
    assert_eq!(
        p.json(".github/hooks/acme.json")["hooks"]["userPromptSubmitted"],
        json!([])
    );
}

#[test]
fn copilot_hooks_refuse_foreign_versions_before_any_native_write() {
    let p = copilot_project(COPILOT_SOURCE);
    for version in [json!(2), json!("1"), Value::Null] {
        let original = json!({"version":version,"hooks":{}}).to_string();
        p.edit(COPILOT_HOOKS, &original);
        let error = p.sync().unwrap_err();
        assert!(matches!(error, Error::OwnershipConflict(_)), "{error}");
        assert_eq!(p.read(COPILOT_HOOKS), original);
        assert_eq!(p.read(".mcp.json"), "");
    }
}

#[test]
fn copilot_hooks_validate_even_events_hub_does_not_publish() {
    let p = copilot_project(COPILOT_SOURCE);
    for invalid in [json!({"sessionStart":{}}), json!([]), Value::Null] {
        let original = json!({"version":1,"hooks":invalid}).to_string();
        p.edit(COPILOT_HOOKS, &original);
        let error = p.sync().unwrap_err();
        assert!(matches!(error, Error::OwnershipConflict(_)), "{error}");
        assert_eq!(p.read(COPILOT_HOOKS), original);
        assert_eq!(p.read(".mcp.json"), "");
    }
    let other = json!([{"type":"command","command":"acme-session"}]);
    p.edit(
        COPILOT_HOOKS,
        &json!({"version":1,"hooks":{"sessionStart":other},"custom":true}).to_string(),
    );
    p.sync().unwrap();
    assert_eq!(p.json(COPILOT_HOOKS)["hooks"]["sessionStart"], other);
    assert_eq!(p.json(COPILOT_HOOKS)["custom"], true);
}

#[test]
fn copilot_hook_version_drift_is_restored_by_sync_adoption_and_recovery() {
    let p = copilot_project(COPILOT_SOURCE);
    p.sync().unwrap();
    let original = p.json(COPILOT_HOOKS);
    let mut versionless = original.clone();
    versionless.as_object_mut().unwrap().remove("version");
    for recover in [false, true] {
        p.edit(COPILOT_HOOKS, &versionless.to_string());
        let report = status(&p.root()).unwrap();
        let entries = report["owned_entries"].as_array().unwrap();
        assert!(
            entries
                .iter()
                .any(|entry| entry["destination"] == COPILOT_HOOKS)
        );
        for entry in entries
            .iter()
            .filter(|entry| entry["destination"] == COPILOT_HOOKS)
        {
            assert_eq!(entry["drift"], "changed", "{entry}");
        }
        let plan = p.plan(&Selection::default(), false).unwrap();
        assert!(actions(&plan.review()).iter().any(|(action, destination)| {
            action == "update" && destination.starts_with(COPILOT_HOOKS)
        }));
        if recover {
            let id = interrupt(&p, &plan);
            assert_eq!(
                finish_operation(&p.root(), &id, &p.environment()).unwrap()["state"],
                "complete"
            );
        } else {
            plan.apply(&p.environment()).unwrap();
        }
        assert_eq!(p.json(COPILOT_HOOKS), original);
    }

    let unowned = copilot_project(COPILOT_SOURCE);
    unowned.edit(COPILOT_HOOKS, &versionless.to_string());
    unowned
        .plan(&Selection::default(), true)
        .unwrap()
        .apply(&unowned.environment())
        .unwrap();
    assert_eq!(unowned.json(COPILOT_HOOKS), original);

    p.edit(COPILOT_HOOKS, &versionless.to_string());
    let effective = resolve::resolve(Snapshot::capture(&p.root()).unwrap()).unwrap();
    removal(&effective, &p.environment())
        .unwrap()
        .apply(&p.environment())
        .unwrap();
    assert!(p.json(COPILOT_HOOKS)["version"].is_null());
    assert!(!p.read(COPILOT_HOOKS).contains("acme-guard"));
}

#[test]
fn copilot_hook_journal_refuses_older_readers() {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OlderOperation {
        #[serde(rename = "schema_version")]
        _schema_version: u32,
        #[serde(rename = "id")]
        _id: String,
        #[serde(rename = "sequence")]
        _sequence: u64,
        #[serde(rename = "state")]
        _state: OperationState,
        #[serde(rename = "catalog")]
        _catalog: String,
        #[serde(rename = "sources")]
        _sources: String,
        #[serde(rename = "effects")]
        _effects: Vec<Effect>,
        #[serde(rename = "receipts", default)]
        _receipts: Receipts,
    }
    let project = copilot_project(COPILOT_SOURCE);
    let operation = project
        .plan(&Selection::default(), false)
        .unwrap()
        .accepted();
    assert_eq!(operation.catalog, hosts::REVISION);
    let serialized = serde_json::to_value(&operation).unwrap();
    assert_eq!(serialized["copilot_hooks"], true);
    let Err(error) = serde_json::from_value::<OlderOperation>(serialized.clone()) else {
        panic!("an older reader accepted a Copilot hook journal");
    };
    assert!(
        error.to_string().contains("unknown field `copilot_hooks`"),
        "{error}"
    );
    assert_eq!(
        serde_json::from_value::<Operation>(serialized).unwrap(),
        operation
    );

    let codex = Project::new(&[CONFIG, (".hub/mcp/acme.yml", STDIO_SERVER)]).choosing(&["codex"]);
    let operation = codex.plan(&Selection::default(), false).unwrap().accepted();
    let serialized = serde_json::to_value(&operation).unwrap();
    assert!(serialized.get("copilot_hooks").is_none());
    assert!(serde_json::from_value::<OlderOperation>(serialized.clone()).is_ok());
    assert_eq!(
        serde_json::from_value::<Operation>(serialized).unwrap(),
        operation
    );
}

#[test]
fn copilot_hook_status_refuses_relative_user_home() {
    let mut p = copilot_project(COPILOT_SOURCE);
    p.scope = Scope::User;
    p.agent_homes
        .insert("copilot-cli".into(), PathBuf::from("relative-home"));
    let mut snapshot = Snapshot::capture(&p.root()).unwrap();
    snapshot.agents.clone_from(&p.agents);
    let effective = resolve::resolve(snapshot).unwrap();
    for (error, message) in [
        (
            hooks::status(&effective, &p.environment()).unwrap_err(),
            "COPILOT_HOME must be an absolute path",
        ),
        (
            p.sync().unwrap_err(),
            "Agent home override must be absolute",
        ),
    ] {
        assert_eq!(error.code(), "capability_unavailable", "{error}");
        assert!(error.to_string().contains(message), "{error}");
    }
    assert!(!p.root().path.join("relative-home").exists());
}

#[test]
fn copilot_hook_repair_removes_inherited_flat_handlers_and_recovers_in_order() {
    let p = copilot_project(COPILOT_SOURCE);
    let before = json!({"hooks":{"preToolUse":[
        {"type":"command","command":"acme-first"},
        {"type":"command","command":format!("'{INSTALLED}/acme-guard' check --agent copilot-cli --event preToolUse"),"timeoutSec":10},
        {"type":"command","command":"acme-last"}
    ]}});
    p.edit(COPILOT_HOOKS, &before.to_string());
    let mut snapshot = Snapshot::capture(&p.root()).unwrap();
    snapshot.agents.clone_from(&p.agents);
    let effective = resolve::resolve(snapshot).unwrap();
    let environment = p.environment();
    assert_eq!(
        hooks::status(&effective, &environment).unwrap()[0]["conflicting_groups"],
        1
    );
    let ordinary = p.plan(&Selection::default(), false).unwrap();
    assert_eq!(ordinary.review()["hook_reconciliation_required"], true);
    let repair = plan_repair_hooks(&effective, &Selection::default(), false, &environment).unwrap();
    let expected = repair.documents[COPILOT_HOOKS].after.clone().unwrap();
    let operation = repair.accepted();
    state::save(&p.root(), &operation).unwrap();
    let pending = unfinished::assess(&p.root(), Some(&environment))
        .unwrap()
        .unwrap();
    assert_eq!(pending.review()["action"], "finish");
    pending.finish(&environment).unwrap();
    assert_eq!(p.read(COPILOT_HOOKS), expected);
    let after = p.json(COPILOT_HOOKS);
    assert_eq!(after["version"], 1);
    assert_eq!(
        after["hooks"]["preToolUse"],
        json!([
            before["hooks"]["preToolUse"][0], before["hooks"]["preToolUse"][2],
            {"type":"command","command":"'acme-guard' check --agent copilot-cli --event preToolUse","timeoutSec":10}
        ])
    );
    assert_eq!(
        hooks::status(&effective, &environment).unwrap(),
        Vec::<Value>::new()
    );
}

const CLAUDE_SOURCE: &str = ".hub/mcp/acme-claude.yml";
const CLAUDE_HOOK: &str = "schema_version: 1
connection: {transport: stdio, command: acme-claude}
hooks:
  - agents: [claude]
    events: [pre_tool_use]
    command: acme-check
";
const CLAUDE_SHARED: &str = ".claude/settings.json";
const OTHER_COPILOT_HOOKS: &str = ".github/hooks/other.json";
const FOREIGN_COPILOT_HOOK: &str =
    r#"{"version":1,"hooks":{"sessionStart":[{"type":"command","command":"acme-session"}]}}"#;
const FOREIGN_CLAUDE_HOOK: &str =
    r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"acme-lint"}]}]}}"#;

fn switching_project(host: &str) -> Project {
    let p = copilot_project(COPILOT_SOURCE).choosing(&[host]);
    p.edit(CLAUDE_SOURCE, CLAUDE_HOOK);
    // Leave ownership of the MCP approvals with the user so the first native
    // write in the switch exercises hook withdrawal rather than approval removal.
    p.edit(
        CLAUDE_LOCAL,
        r#"{"enabledMcpjsonServers":["acme-claude","acme-guard"]}"#,
    );
    p.sync().unwrap();
    p
}

fn assert_hook_coexistence_conflict(result: Result<Value>) {
    let error = result.unwrap_err();
    assert!(matches!(error, Error::OwnershipConflict(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("imports repository Claude Code hooks"),
        "{error}"
    );
}

#[test]
fn copilot_unowned_hook_files_block_claude_publication_and_are_rescanned() {
    let p = copilot_project(COPILOT_SOURCE).choosing(&["claude"]);
    p.edit(CLAUDE_SOURCE, CLAUDE_HOOK);
    let plan = p.plan(&Selection::default(), false).unwrap();
    p.edit(OTHER_COPILOT_HOOKS, FOREIGN_COPILOT_HOOK);
    assert_hook_coexistence_conflict(plan.apply(&p.environment()));
    assert_hook_coexistence_conflict(p.sync());
    assert_eq!(p.read(CLAUDE_LOCAL), "");
    assert_eq!(p.read(".mcp.json"), "");
    assert_eq!(p.read(OTHER_COPILOT_HOOKS), FOREIGN_COPILOT_HOOK);

    let invalid = r#"{"version":1,"hooks":{"sessionStart":{}}}"#;
    p.edit(OTHER_COPILOT_HOOKS, invalid);
    assert!(
        matches!(p.sync(), Err(Error::OwnershipConflict(message)) if message.contains(OTHER_COPILOT_HOOKS))
    );
    assert_eq!(p.read(OTHER_COPILOT_HOOKS), invalid);
    assert_eq!(p.read(CLAUDE_LOCAL), "");

    let empty = r#"{"version":1,"hooks":{"sessionStart":[]}}"#;
    p.edit(OTHER_COPILOT_HOOKS, empty);
    let reviewed = p.plan(&Selection::default(), false).unwrap();
    let id = interrupt(&p, &reviewed);
    let added = ".github/hooks/added.json";
    p.edit(added, FOREIGN_COPILOT_HOOK);
    assert_hook_coexistence_conflict(finish_operation(&p.root(), &id, &p.environment()));
    assert_eq!(p.read(CLAUDE_LOCAL), "");
    assert_eq!(p.read(OTHER_COPILOT_HOOKS), empty);
    assert_eq!(p.read(added), FOREIGN_COPILOT_HOOK);
    fs::remove_file(p.root().path.join(added)).unwrap();
    finish_operation(&p.root(), &id, &p.environment()).unwrap();
    assert!(p.read(CLAUDE_LOCAL).contains("acme-check"));
}

#[test]
fn copilot_discovery_checks_the_bound_when_existing_claude_hooks_stay_active() {
    let p = Project::new(&[CONFIG, (".hub/mcp/acme.yml", STDIO_SERVER)]).choosing(&["codex"]);
    p.edit(CLAUDE_SHARED, FOREIGN_CLAUDE_HOOK);
    for index in 0..128 {
        p.edit(
            &format!(".github/hooks/{index}.json"),
            r#"{"version":1,"hooks":{}}"#,
        );
    }
    p.plan(&Selection::default(), false).unwrap();
    p.edit(OTHER_COPILOT_HOOKS, FOREIGN_COPILOT_HOOK);
    let error = p.sync().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("more than 128 Copilot CLI hook files"),
        "{error}"
    );
    assert_eq!(p.read(".codex/config.toml"), "");
}

#[test]
fn copilot_exact_match_without_ownership_blocks_claude() {
    let mut p = copilot_project(COPILOT_SOURCE);
    p.edit(CLAUDE_SOURCE, CLAUDE_HOOK);
    let plan = p.plan(&Selection::default(), false).unwrap();
    let exact = plan.documents[COPILOT_HOOKS].after.as_deref().unwrap();
    p.edit(COPILOT_HOOKS, exact);
    let review = p.sync().unwrap();
    assert!(actions(&review).iter().any(|(action, destination)| {
        action == "exact_match_unowned" && destination.starts_with(COPILOT_HOOKS)
    }));
    p.agents = vec!["claude".into()];
    assert_hook_coexistence_conflict(p.sync());
    assert_eq!(p.read(CLAUDE_LOCAL), "");
    assert_eq!(p.read(COPILOT_HOOKS), exact);
}

#[test]
fn copilot_switch_refuses_to_leave_foreign_handlers_in_a_withdrawn_file() {
    let mut p = switching_project("copilot-cli");
    let claude_before = p.read(CLAUDE_LOCAL);
    let mut config = p.json(COPILOT_HOOKS);
    config["hooks"]["preToolUse"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"command","command":"acme-foreign"}));
    let before = config.to_string();
    p.edit(COPILOT_HOOKS, &before);
    p.agents = vec!["claude".into()];
    assert_hook_coexistence_conflict(p.sync());
    assert_eq!(p.read(COPILOT_HOOKS), before);
    assert_eq!(p.read(CLAUDE_LOCAL), claude_before);
}

#[test]
fn copilot_and_claude_switches_withdraw_hooks_before_the_first_activation() {
    for (from, to, old_file, old_command, new_file, new_command) in [
        (
            "claude",
            "copilot-cli",
            CLAUDE_LOCAL,
            "acme-check",
            COPILOT_HOOKS,
            "acme-guard",
        ),
        (
            "copilot-cli",
            "claude",
            COPILOT_HOOKS,
            "acme-guard",
            CLAUDE_LOCAL,
            "acme-check",
        ),
    ] {
        let mut p = switching_project(from);
        p.agents = vec![to.into()];
        let plan = p.plan(&Selection::default(), false).unwrap();
        let id = plan.operation.clone();
        AFTER_NATIVE_WRITE.replace(Some(Box::new(|| {
            panic!("interrupted after the first native write")
        })));
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            plan.apply(&p.environment())
        }));
        assert!(stopped.is_err(), "{from} to {to}");
        assert!(!p.read(old_file).contains(old_command), "{from} to {to}");
        assert!(!p.read(new_file).contains(new_command), "{from} to {to}");
        assert_eq!(
            finish_operation(&p.root(), &id, &p.environment()).unwrap()["state"],
            "complete"
        );
        assert!(!p.read(old_file).contains(old_command), "{from} to {to}");
        assert!(p.read(new_file).contains(new_command), "{from} to {to}");
    }
}

#[test]
fn copilot_recovery_rechecks_claude_hooks_after_withdrawal_before_native_writes() {
    let mut p = switching_project("claude");
    p.agents = vec!["copilot-cli".into()];
    let plan = p.plan(&Selection::default(), false).unwrap();
    let id = interrupt(&p, &plan);
    let root = p.root();
    p.edit(CLAUDE_SHARED, r#"{"hooks":{"PreToolUse":[]}}"#);
    AFTER_NATIVE_WRITE.replace(Some(Box::new(move || {
        write(&root.path, &[(CLAUDE_SHARED, FOREIGN_CLAUDE_HOOK)]);
    })));
    let error = finish_operation(&p.root(), &id, &p.environment()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("imports repository Claude Code hooks"),
        "{error}"
    );
    assert_eq!(p.read(CLAUDE_SHARED), FOREIGN_CLAUDE_HOOK);
    assert!(!p.read(CLAUDE_LOCAL).contains("acme-check"));
    assert_eq!(p.read(COPILOT_HOOKS), "");
    fs::remove_file(p.root().path.join(CLAUDE_SHARED)).unwrap();
    finish_operation(&p.root(), &id, &p.environment()).unwrap();
    assert!(p.read(COPILOT_HOOKS).contains("acme-guard"));
}

#[test]
fn copilot_final_verification_rechecks_coexistence_and_version_before_receipts() {
    for delete_version in [false, true] {
        let p = copilot_project(COPILOT_SOURCE);
        let root = p.root();
        AFTER_NATIVE_WRITE.replace(Some(Box::new(move || {
            if delete_version {
                let path = root.path.join(COPILOT_HOOKS);
                let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                config.as_object_mut().unwrap().remove("version");
                fs::write(path, config.to_string()).unwrap();
            } else {
                write(&root.path, &[(CLAUDE_SHARED, FOREIGN_CLAUDE_HOOK)]);
            }
        })));
        let error = p.sync().unwrap_err();
        let expected = if delete_version {
            "missing Copilot CLI hook version 1"
        } else {
            "imports repository Claude Code hooks"
        };
        assert!(error.to_string().contains(expected), "{error}");
        assert!(state::receipts(&p.root()).unwrap().1.entries.is_empty());
    }
}

#[test]
fn copilot_and_claude_hooks_refuse_new_and_selectively_retained_hooks() {
    let mut p = copilot_project(COPILOT_SOURCE).choosing(&["claude", "copilot-cli"]);
    p.edit(CLAUDE_SOURCE, CLAUDE_HOOK);
    assert_hook_coexistence_conflict(p.sync());
    assert_eq!(p.read(".mcp.json"), "");
    assert_eq!(p.read(CLAUDE_LOCAL), "");
    assert_eq!(p.read(COPILOT_HOOKS), "");
    for (retained, added, existing, absent) in [
        ("claude", "copilot-cli", CLAUDE_LOCAL, COPILOT_HOOKS),
        ("copilot-cli", "claude", COPILOT_HOOKS, CLAUDE_LOCAL),
    ] {
        p.agents = vec![retained.into()];
        p.sync().unwrap();
        let before = p.read(existing);
        let other = p.read(absent);
        let server = p.read(".mcp.json");
        p.agents = vec![added.into()];
        let selected = Selection {
            agents: vec![added.into()],
            servers: vec![],
        };
        assert_hook_coexistence_conflict(
            p.plan(&selected, false)
                .and_then(|plan| plan.apply(&p.environment())),
        );
        assert_eq!(p.read(existing), before);
        assert_eq!(p.read(".mcp.json"), server);
        assert_eq!(p.read(absent), other);
    }
}

#[test]
fn copilot_hooks_check_both_claude_files_and_revalidate_before_apply() {
    let p = copilot_project(COPILOT_SOURCE);
    let hooks =
        r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"acme-lint"}]}]}}"#;
    for file in [CLAUDE_SHARED, CLAUDE_LOCAL] {
        p.edit(file, r#"{"hooks":{"PreToolUse":[]}}"#);
        let reviewed = p.plan(&Selection::default(), false).unwrap();
        p.edit(file, hooks);
        assert_eq!(
            reviewed.apply(&p.environment()).unwrap_err().code(),
            "candidate_stale"
        );
        assert_hook_coexistence_conflict(p.sync());
        assert_eq!(p.read(file), hooks);
        assert_eq!(p.read(COPILOT_HOOKS), "");
        fs::remove_file(p.root().path.join(file)).unwrap();
    }
}

#[test]
fn copilot_and_claude_hooks_can_switch_fully_and_remove_despite_external_hooks() {
    let mut p = copilot_project(COPILOT_SOURCE).choosing(&["claude"]);
    p.edit(CLAUDE_SOURCE, CLAUDE_HOOK);
    p.sync().unwrap();
    let hooks = r#"{"hooks":{"Other":[{"hooks":[{"command":"acme-lint"}]}]}}"#;
    p.edit(CLAUDE_SHARED, hooks);
    p.agents = vec!["copilot-cli".into()];
    assert_hook_coexistence_conflict(p.sync());
    assert_eq!(p.read(CLAUDE_SHARED), hooks);
    assert_eq!(
        p.json(CLAUDE_LOCAL)["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "acme-check"
    );
    fs::remove_file(p.root().path.join(CLAUDE_SHARED)).unwrap();
    let operation = p.plan(&Selection::default(), false).unwrap().accepted();
    state::save(&p.root(), &operation).unwrap();
    p.edit(CLAUDE_SHARED, hooks);
    let environment = p.environment();
    let pending = unfinished::assess(&p.root(), Some(&environment))
        .unwrap()
        .unwrap();
    assert_eq!(pending.review()["action"], "discard");
    assert_hook_coexistence_conflict(pending.finish(&environment));
    assert_eq!(p.read(COPILOT_HOOKS), "");
    assert!(p.read(CLAUDE_LOCAL).contains("acme-check"));
    fs::remove_file(p.root().path.join(CLAUDE_SHARED)).unwrap();
    let pending = unfinished::assess(&p.root(), Some(&environment))
        .unwrap()
        .unwrap();
    assert_eq!(pending.review()["action"], "finish");
    pending.finish(&environment).unwrap();
    assert!(!p.read(CLAUDE_LOCAL).contains("acme-check"));
    assert_eq!(p.json(COPILOT_HOOKS)["version"], 1);
    p.agents = vec!["claude".into()];
    p.sync().unwrap();
    assert!(!p.read(COPILOT_HOOKS).contains("acme-guard"));
    assert!(p.read(CLAUDE_LOCAL).contains("acme-check"));
    p.agents = vec!["copilot-cli".into()];
    p.sync().unwrap();
    p.edit(CLAUDE_SHARED, hooks);
    let effective = resolve::resolve(Snapshot::capture(&p.root()).unwrap()).unwrap();
    removal(&effective, &p.environment())
        .unwrap()
        .apply(&p.environment())
        .unwrap();
    assert_eq!(p.read(CLAUDE_SHARED), hooks);
    assert_eq!(p.json(COPILOT_HOOKS)["version"], 1);
    assert!(!p.read(COPILOT_HOOKS).contains("acme-guard"));
}

#[test]
fn google_hooks_preserve_native_shapes_ownership_and_permission_selection() {
    let source = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-guard\n  args: [serve, --agent, \"{agent}\"]\npermissions:\n  agents: [claude, codex]\n  tools:\n    inspect: allow\nhooks:\n  - agents: [gemini]\n    name: acme-enforcement\n    description: Acme guard\n    events: [pre_tool_use, post_tool_use]\n    matcher: \".*\"\n    command: \"{command} check --agent {agent} --event {event}\"\n    timeout: 10\n  - agents: [agy]\n    name: acme-enforcement\n    events: [pre_tool_use, post_tool_use]\n    matcher: \"*\"\n    command: \"{command} check --agent {agent} --event {event}\"\n    timeout: 10\n";
    let user_hook = json!({"matcher":"read_file","hooks":[{"command":"acme-lint"}]});
    let project = Project::new(&[
        CONFIG,
        (".hub/mcp/acme-guard.yml", source),
        (
            ".gemini/settings.json",
            &json!({"ui":{"theme":"acme"},"hooks":{"BeforeTool":[user_hook]}}).to_string(),
        ),
        (".agents/hooks.json", "{\"acme-lint\":{\"enabled\":false}}"),
    ])
    .choosing(&["gemini", "agy"]);
    project.sync().unwrap();
    let gemini = project.json(".gemini/settings.json");
    let group = &gemini["hooks"]["BeforeTool"][1];
    assert_eq!(
        group["hooks"][0],
        json!({"name":"acme-enforcement","description":"Acme guard","type":"command",
        "command":"'acme-guard' check --agent gemini --event BeforeTool","timeout":10000})
    );
    assert_eq!(
        gemini["mcpServers"]["acme-guard"],
        json!({"command":"acme-guard","args":["serve","--agent","gemini"]})
    );
    let agy = project.json(".agents/hooks.json");
    assert_eq!(agy["acme-enforcement"]["enabled"], true);
    assert_eq!(
        agy["acme-enforcement"]["PostToolUse"][0]["hooks"][0],
        json!({"type":"command","command":"'acme-guard' check --agent agy --event PostToolUse","timeout":10})
    );
    assert_eq!(agy["acme-lint"]["enabled"], false);
    assert_eq!(
        project.json(".agents/mcp_config.json")["mcpServers"]["acme-guard"]["args"],
        json!(["serve", "--agent", "agy"])
    );
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
    // An edit to owned output is a conflict, never overwritten or removed.
    project.edit(
        ".agents/hooks.json",
        &agy.to_string().replace("timeout\":10", "timeout\":20"),
    );
    assert!(project.plan(&Selection::default(), false).is_err());
    project.edit(".agents/hooks.json", &agy.to_string());
    fs::remove_file(project.temp.path().join(".hub/mcp/acme-guard.yml")).unwrap();
    project.sync().unwrap();
    assert_eq!(
        project.json(".agents/hooks.json"),
        json!({"acme-lint":{"enabled":false},"acme-enforcement":{}})
    );
    let gemini = project.json(".gemini/settings.json");
    assert_eq!(gemini["hooks"]["BeforeTool"], json!([user_hook]));
    assert_eq!(gemini["ui"]["theme"], "acme");
    // Omitting the explicit host selection must still refuse unsupported approvals.
    let unsupported = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme-guard.yml",
            &source.replace("  agents: [claude, codex]\n", ""),
        ),
    ])
    .choosing(&["gemini"]);
    assert!(unsupported.plan(&Selection::default(), false).is_err());
}

#[test]
fn hooks_reach_each_agent_and_are_withdrawn_with_their_server() {
    let source = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-guard\n  args: [serve, --agent, \"{agent}\"]\nhooks:\n  - agents: [claude]\n    events: [pre_tool_use, post_tool_use_failure]\n    matcher: \".*\"\n    command: \"acme-guard check --agent {agent} --event {event} || exit 2\"\n    timeout: 10\n    status_message: Acme guard\n  - agents: [codex]\n    events: [permission_request]\n    command: \"acme-guard check --event {event} {literal}\"\n";
    // A user's hook and settings in the same files are kept.
    let user_hook = json!({"matcher": "Bash", "hooks": [{"type": "command", "command": "lint"}]});
    let project = Project::new(&[
        CONFIG,
        (".hub/mcp/acme-guard.yml", source),
        (
            ".claude/settings.local.json",
            &json!({"model": "acme", "hooks": {"PreToolUse": [user_hook]}}).to_string(),
        ),
    ]);
    project.sync().unwrap();
    // Portable placeholders preserve the agent without embedding a root.
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme-guard"]["args"],
        json!(["serve", "--agent", "claude"])
    );
    let codex: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
    assert_eq!(
        codex["mcp_servers"]["acme-guard"]["args"][2].as_str(),
        Some("codex")
    );

    // Claude Code gets one group per event, after the user's own.
    let claude = project.json(".claude/settings.local.json");
    assert_eq!(claude["model"], "acme");
    let group = |event: &str| {
        json!({"matcher": ".*", "hooks": [{
            "type": "command",
            "command": format!("acme-guard check --agent claude --event {event} || exit 2"),
            "timeout": 10,
            "statusMessage": "Acme guard",
        }]})
    };
    assert_eq!(
        claude["hooks"]["PreToolUse"],
        json!([user_hook, group("PreToolUse")])
    );
    assert_eq!(
        claude["hooks"]["PostToolUseFailure"],
        json!([group("PostToolUseFailure")])
    );
    assert!(claude["hooks"].get("PermissionRequest").is_none());
    // Codex gets only its hook, in hooks.json; unknown braces stay literal.
    assert_eq!(
        project.json(".codex/hooks.json"),
        json!({"hooks": {"PermissionRequest": [{"hooks": [{
            "type": "command",
            "command": "acme-guard check --event PermissionRequest {literal}",
        }]}]}})
    );

    // Republishing changes nothing.
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(!plan.changes(), "{}", plan.review());

    // A changed hook replaces Hub's group; removing the server withdraws all
    // of them and keeps the user's.
    project.edit(
        ".hub/mcp/acme-guard.yml",
        &source.replace("timeout: 10", "timeout: 20"),
    );
    project.sync().unwrap();
    let claude = project.json(".claude/settings.local.json");
    assert_eq!(claude["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);
    assert_eq!(claude["hooks"]["PreToolUse"][1]["hooks"][0]["timeout"], 20);
    fs::remove_file(project.temp.path().join(".hub/mcp/acme-guard.yml")).unwrap();
    project.sync().unwrap();
    let claude = project.json(".claude/settings.local.json");
    assert_eq!(claude["hooks"]["PreToolUse"], json!([user_hook]));
    assert_eq!(claude["hooks"]["PostToolUseFailure"], json!([]));
    assert_eq!(
        project.json(".codex/hooks.json")["hooks"]["PermissionRequest"],
        json!([])
    );

    // An event the agent lacks, or an agent without hooks, refuses.
    let unsupported = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme-guard.yml",
            &source.replace("agents: [claude]\n", "agents: [codex]\n"),
        ),
    ]);
    let error = unsupported
        .plan(&Selection::default(), false)
        .err()
        .unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(error.to_string().contains("PostToolUseFailure"), "{error}");
    let everywhere = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-guard\nhooks:\n  - events: [pre_tool_use]\n    command: acme-guard check\n";
    let cursor =
        Project::new(&[CONFIG, (".hub/mcp/acme-guard.yml", everywhere)]).choosing(&["cursor"]);
    let error = cursor.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
}

#[test]
fn hooks_run_the_command_a_local_connection_pins() {
    let shared = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-guard\n  args: [serve]\nhooks:\n  - agents: [codex]\n    events: [pre_tool_use]\n    command: \"{command} check --event {event}\"\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme-guard.yml", shared)]).choosing(&["codex"]);
    project.sync().unwrap();
    let command = |project: &Project| {
        project.json(".codex/hooks.json")["hooks"]["PreToolUse"][0]["hooks"][0]["command"].clone()
    };
    // The shared definition names the command for PATH lookup.
    assert_eq!(command(&project), "'acme-guard' check --event PreToolUse");
    // A private connection replacement pins the binary for the server and its hooks.
    project.edit(
        ".hub/local/mcp/acme-guard.yml",
        "schema_version: 1\nconnection: {command: /opt/acme/bin/acme-guard}\n",
    );
    let plan = project.plan(&Selection::default(), false).unwrap();
    let preview = plan.review();
    let applied = plan.apply(&project.environment()).unwrap();
    let repeat = project.plan(&Selection::default(), false).unwrap();
    for report in [
        preview,
        applied,
        repeat.review(),
        status(&project.root()).unwrap(),
    ] {
        assert!(!report.to_string().contains("/opt/acme"), "{report}");
    }
    assert_eq!(
        command(&project),
        "'/opt/acme/bin/acme-guard' check --event PreToolUse"
    );
    let codex: toml_edit::DocumentMut = project.read(".codex/config.toml").parse().unwrap();
    assert_eq!(
        codex["mcp_servers"]["acme-guard"]["command"].as_str(),
        Some("/opt/acme/bin/acme-guard")
    );
    // A remote server has no command for its hooks to name.
    let remote = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme-guard.yml",
            "schema_version: 1\nconnection:\n  transport: http\n  url: https://guard.example.com/mcp\nhooks:\n  - events: [pre_tool_use]\n    command: \"{command} check\"\n",
        ),
    ])
    .choosing(&["codex"]);
    let error = remote.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
}

#[test]
fn lifecycle_hooks_publish_and_withdraw_without_dropping_unsupported_events() {
    let source = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-guard\nhooks:\n  - agents: [claude, codex]\n    events: [session_end]\n    command: \"{command} check --event {event}\"\n  - agents: [codex]\n    events: [interrupt]\n    command: \"{command} check --event {event}\"\n";
    let project = Project::new(&[CONFIG, (".hub/mcp/acme-guard.yml", source)]);
    project.sync().unwrap();
    for file in [".claude/settings.local.json", ".codex/hooks.json"] {
        let native = project.json(file);
        assert_eq!(
            native["hooks"]["SessionEnd"][0]["hooks"][0]["command"],
            "'acme-guard' check --event SessionEnd"
        );
    }
    assert!(
        project.json(".claude/settings.local.json")["hooks"]
            .get("Interrupt")
            .is_none()
    );
    assert_eq!(
        project.json(".codex/hooks.json")["hooks"]["Interrupt"][0]["hooks"][0]["command"],
        "'acme-guard' check --event Interrupt"
    );
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
    fs::remove_file(project.temp.path().join(".hub/mcp/acme-guard.yml")).unwrap();
    project.sync().unwrap();
    for file in [".claude/settings.local.json", ".codex/hooks.json"] {
        assert_eq!(project.json(file)["hooks"]["SessionEnd"], json!([]));
    }
    assert_eq!(
        project.json(".codex/hooks.json")["hooks"]["Interrupt"],
        json!([])
    );
    let unsupported = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme-guard.yml",
            &source.replace("agents: [codex]\n", "agents: [claude]\n"),
        ),
    ]);
    let error = unsupported
        .plan(&Selection::default(), false)
        .err()
        .unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(error.to_string().contains("Interrupt"), "{error}");
}

#[test]
fn remote_sources_publish_native_and_bridge_entries() {
    let project = Project::new(&[
        CONFIG,
        NATIVE,
        BRIDGED,
        (
            ".mcp.json",
            "{\n  \"mcpServers\": {\n    \"other\": {\"command\": \"other\"}\n  }\n}\n",
        ),
        (
            ".codex/config.toml",
            "# keep this comment\nmodel = \"acme\"\n",
        ),
    ]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    let review = plan.review();
    assert_eq!(review["local_layer"], "absent");
    assert_eq!(
        actions(&review),
        [
            ("add".into(), ".codex/config.toml:acme-docs".into()),
            ("add".into(), ".mcp.json:acme-docs".into()),
            ("add".into(), ".mcp.json:acme-tracker".into()),
            ("add".into(), format!("{CLAUDE_LOCAL}:acme-docs")),
            ("add".into(), format!("{CLAUDE_LOCAL}:acme-tracker")),
        ]
    );
    // A review writes nothing.
    assert!(!project.temp.path().join(".hub/local").exists());
    plan.apply(&project.environment()).unwrap();

    let claude = project.json(".mcp.json");
    assert_eq!(claude["mcpServers"]["other"], json!({"command":"other"}));
    assert_eq!(
        claude["mcpServers"]["acme-docs"],
        json!({"type":"http","url":"https://docs.example.com/mcp","oauth":{"clientId":"acme-public-client","callbackUrl":"http://localhost:3118/callback","callbackPort":3118}})
    );
    let tracker = &claude["mcpServers"]["acme-tracker"];
    let bridge = BridgeArgs::from_entry(tracker).unwrap();
    assert_eq!(bridge.url, "https://tracker.example.com/mcp");
    assert_eq!(bridge.client_id, None);
    assert!(bridge.project_id.is_some());
    assert_eq!(tracker["type"], "http");
    assert_eq!(tracker["headersHelper"], "hub mcp auth headers");
    let codex = project.read(".codex/config.toml");
    assert!(
        codex.starts_with("# keep this comment\nmodel = \"acme\"\n"),
        "{codex}"
    );
    assert!(codex.contains("[mcp_servers.acme-docs]"));
    // Ownership is private and machine-local.
    let receipts = project.read(".hub/local/agent-config/receipts.json");
    assert!(receipts.contains("acme-tracker"));
    assert_eq!(project.read(".hub/local/.gitignore"), "*\n");

    // Publishing again changes nothing.
    let again = project.plan(&Selection::default(), false).unwrap();
    assert!(!again.changes());
    assert!(
        actions(&again.review())
            .iter()
            .all(|(action, _)| action == "unchanged")
    );
}

#[test]
fn setup_review_reports_added_and_removed_integrations_separately() {
    let project = Project::new(&[CONFIG, NATIVE]);
    project.sync().unwrap();
    project.edit(NATIVE.0, &format!("{}enabled: false\n", NATIVE.1));
    project.edit(BRIDGED.0, BRIDGED.1);
    let review = project.plan(&Selection::default(), false).unwrap().review();
    let changes = crate::integrations::agent_config::summary::compact(&review);
    assert_eq!(
        changes["changes"],
        json!([
            "Configure 1 integration: acme-tracker",
            "Remove 1 integration: acme-docs",
            "Approve 1 published MCP server for Claude Code",
            "Withdraw 1 MCP connection approval for Claude Code",
        ])
    );
    let human = crate::integrations::agent_config::summary::human(&review);
    assert!(human.contains("Remove 1 integration: acme-docs"), "{human}");
    assert!(
        human.contains("Configure 1 integration: acme-tracker"),
        "{human}"
    );
}

#[test]
fn setup_review_reports_mixed_integration_actions_across_targets() {
    let project = Project::new(&[CONFIG, NATIVE]).choosing(&["claude", "codex"]);
    project.edit(NATIVE.0, &format!("{}agents: [codex]\n", NATIVE.1));
    project.sync().unwrap();
    project.edit(NATIVE.0, &format!("{}agents: [claude]\n", NATIVE.1));
    let review = project.plan(&Selection::default(), false).unwrap().review();
    assert_eq!(
        actions(&review),
        [
            ("remove".into(), ".codex/config.toml:acme-docs".into()),
            ("add".into(), ".mcp.json:acme-docs".into()),
            ("add".into(), format!("{CLAUDE_LOCAL}:acme-docs")),
        ]
    );

    let mixed = "Configure acme-docs in .mcp.json and remove from .codex/config.toml";
    let changes = crate::integrations::agent_config::summary::compact(&review);
    assert_eq!(
        changes["changes"],
        json!([mixed, "Approve 1 published MCP server for Claude Code"])
    );
    let human = crate::integrations::agent_config::summary::human(&review);
    assert!(human.contains(mixed), "{human}");

    // When the old entry is already absent, publication only drops its receipt.
    project.edit(".codex/config.toml", "");
    let review = project.plan(&Selection::default(), false).unwrap().review();
    assert!(actions(&review).contains(&("forget".into(), ".codex/config.toml:acme-docs".into())));
    let changes = crate::integrations::agent_config::summary::compact(&review);
    assert_eq!(
        changes["changes"],
        json!([
            "Configure acme-docs in .mcp.json and forget ownership in .codex/config.toml",
            "Approve 1 published MCP server for Claude Code"
        ])
    );
}

#[test]
fn edits_disablement_and_external_changes_follow_the_ownership_table() {
    let project = Project::new(&[CONFIG, NATIVE]);
    project.sync().unwrap();
    // A source change updates the owned entry.
    project.edit(
        NATIVE.0,
        &NATIVE.1.replace("docs.example.com", "docs2.example.com"),
    );
    let review = project.sync().unwrap();
    assert_eq!(
        actions(&review),
        [
            ("update".into(), ".codex/config.toml:acme-docs".into()),
            ("update".into(), ".mcp.json:acme-docs".into()),
            ("unchanged".into(), format!("{CLAUDE_LOCAL}:acme-docs")),
        ]
    );
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme-docs"]["url"],
        "https://docs2.example.com/mcp"
    );

    // An entry edited outside Hub is preserved and stops publication.
    let mut claude = project.json(".mcp.json");
    claude["mcpServers"]["acme-docs"]["url"] = json!("https://edited.example.com/mcp");
    project.edit(".mcp.json", &claude.to_string());
    project.edit(NATIVE.0, NATIVE.1);
    assert_eq!(project.sync().unwrap_err().code(), "ownership_conflict");
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme-docs"]["url"],
        "https://edited.example.com/mcp"
    );

    // Restoring Hub's value lets disablement withdraw the owned entries.
    claude["mcpServers"]["acme-docs"]["url"] = json!("https://docs2.example.com/mcp");
    project.edit(".mcp.json", &claude.to_string());
    project.edit(
        NATIVE.0,
        &format!(
            "{}enabled: false\n",
            NATIVE.1.replace("docs.example.com", "docs2.example.com")
        ),
    );
    let review = project.sync().unwrap();
    assert!(
        actions(&review)
            .iter()
            .all(|(action, _)| action == "remove")
    );
    assert!(
        project.json(".mcp.json")["mcpServers"]
            .get("acme-docs")
            .is_none()
    );
    assert!(!project.read(".codex/config.toml").contains("acme-docs"));
    assert!(
        !project
            .read(".hub/local/agent-config/receipts.json")
            .contains("acme-docs")
    );
}

#[test]
fn setup_repair_reviews_lost_agent_settings_and_hooks_together() {
    let server = format!(
        "{STDIO_SERVER}hooks:
  - agents: [claude, codex]
    events: [pre_tool_use, post_tool_use]
    command: '{{command}} check'
  - agents: [agy]
    name: acme-enforcement
    events: [pre_tool_use, post_tool_use]
    matcher: '*'
    command: '{{command}} check'
    timeout: 10
"
    );
    let project = Project::new(&[NO_ATTRIBUTION, (".hub/mcp/acme.yml", &server)])
        .choosing(&["claude", "codex", "agy"]);
    project.sync().unwrap();
    let files = [
        ".agents/hooks.json",
        ".agents/mcp_config.json",
        CLAUDE_LOCAL,
        ".codex/config.toml",
        ".codex/hooks.json",
        ".mcp.json",
    ];
    let before = files.map(|file| project.read(file));
    assert_eq!(project.json(CLAUDE_LOCAL)["attribution"]["commit"], "");
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme"])
    );
    for file in files {
        fs::remove_file(project.root().path.join(file)).unwrap();
    }
    let repair = project.plan(&Selection::default(), false).unwrap();
    assert!(repair.requires_confirmation());
    assert_eq!(repair.review()["restored_files"], json!(files));
    assert!(
        files
            .iter()
            .all(|file| !project.root().path.join(file).exists())
    );
    repair.apply(&project.environment()).unwrap();
    assert_eq!(files.map(|file| project.read(file)), before);
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
}

#[test]
fn setup_repair_reviews_missing_project_files_and_preserves_intentional_removals() {
    use crate::integrations::agent_config::summary;
    let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", STDIO_SERVER)]);
    for index in 0..10 {
        project.edit(&format!(".hub/mcp/service-{index}.yml"), STDIO_SERVER);
    }
    project.sync().unwrap();
    let files = [".codex/config.toml", ".mcp.json"];
    for file in files {
        fs::remove_file(project.root().path.join(file)).unwrap();
    }
    let repair = project.plan(&Selection::default(), false).unwrap();
    assert!(repair.requires_confirmation());
    assert_eq!(repair.review()["restored_files"], json!(files));
    let preview = summary::human(&repair.review());
    for file in files {
        assert_eq!(preview.matches(file).count(), 1, "{preview}");
        assert!(!project.root().path.join(file).exists());
    }
    assert!(!preview.contains("--adopt"));
    // A file brought back between preview and confirmation is a new input.
    project.edit(
        ".mcp.json",
        r#"{"mcpServers":{"manual":{"command":"manual"}}}"#,
    );
    assert!(repair.apply(&project.environment()).is_err());
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["manual"]["command"],
        "manual"
    );
    assert!(!project.root().path.join(".codex/config.toml").exists());
    fs::remove_file(project.root().path.join(".mcp.json")).unwrap();
    let repair = project.plan(&Selection::default(), false).unwrap();
    repair.apply(&project.environment()).unwrap();
    for file in files {
        assert!(project.read(file).contains("service-9"));
    }
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
    project.edit(".mcp.json", r#"{"mcpServers":{}}"#);
    let error = project.sync().unwrap_err().to_string();
    assert_eq!(error.matches("--adopt").count(), 1, "{error}");
    assert!(error.contains("8 more"), "{error}");
    assert_eq!(project.json(".mcp.json"), json!({"mcpServers":{}}));
}

#[test]
fn unowned_entries_are_matched_adopted_or_preserved() {
    let entry = json!({"type":"http","url":"https://docs.example.com/mcp","oauth":{"clientId":"acme-public-client","callbackUrl":"http://localhost:3118/callback","callbackPort":3118}});
    let existing = json!({"mcpServers":{"acme-docs":entry}}).to_string();
    let project =
        Project::new(&[CONFIG, NATIVE, (".mcp.json", existing.as_str())]).choosing(&["claude"]);
    let review = project.sync().unwrap();
    assert_eq!(actions(&review)[0].0, "exact_match_unowned");
    assert!(!project.temp.path().join(CLAUDE_LOCAL).exists());
    assert!(
        !project
            .read(".hub/local/agent-config/receipts.json")
            .contains("acme-docs")
    );
    let review = project
        .plan(&Selection::default(), true)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert_eq!(actions(&review)[0].0, "adopt");
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme-docs"])
    );
    assert!(
        project
            .read(".hub/local/agent-config/receipts.json")
            .contains("acme-docs")
    );

    // An owned entry deleted outside Hub is not silently recreated.
    project.edit(".mcp.json", "{\"mcpServers\":{}}");
    assert_eq!(project.sync().unwrap_err().code(), "ownership_conflict");
    let review = project
        .plan(&Selection::default(), true)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert_eq!(actions(&review)[0].0, "add");

    // A different unowned entry under the same key is a conflict.
    let other = Project::new(&[
        CONFIG,
        NATIVE,
        (
            ".mcp.json",
            "{\"mcpServers\":{\"acme-docs\":{\"command\":\"someone-else\"}}}",
        ),
    ])
    .choosing(&["claude"]);
    assert_eq!(other.sync().unwrap_err().code(), "ownership_conflict");
}

fn mcp_action(review: &Value) -> String {
    actions(review)
        .into_iter()
        .find(|(_, entry)| entry == ".mcp.json:acme-docs")
        .expect("the .mcp.json entry is reviewed")
        .0
}

#[test]
fn a_differing_entry_hub_did_not_write_is_resolved_by_deleting_it() {
    let foreign = "{\"mcpServers\":{\"acme-docs\":{\"command\":\"someone-else\"}}}";
    let project = Project::new(&[CONFIG, NATIVE, (".mcp.json", foreign)]).choosing(&["claude"]);
    for adopt in [false, true] {
        let Err(Error::OwnershipConflict(message)) = project.plan(&Selection::default(), adopt)
        else {
            panic!("expected an ownership conflict");
        };
        assert!(message.contains("acme-docs in .mcp.json"), "{message}");
        assert!(message.contains("Hub did not write"), "{message}");
        assert!(message.contains("Delete it and rerun setup"), "{message}");
        assert!(!message.contains("--adopt"), "{message}");
    }
    assert_eq!(project.read(".mcp.json"), foreign);

    project.edit(".mcp.json", "{\"mcpServers\":{}}");
    assert_eq!(mcp_action(&project.sync().unwrap()), "add");
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme-docs"]["url"],
        "https://docs.example.com/mcp"
    );
}

#[test]
fn an_owned_entry_edited_outside_hub_is_restored_by_deleting_it_and_adopting() {
    let project = Project::new(&[CONFIG, NATIVE]).choosing(&["claude"]);
    project.sync().unwrap();
    let mut claude = project.json(".mcp.json");
    claude["mcpServers"]["acme-docs"]["url"] = json!("https://edited.example.com/mcp");
    project.edit(".mcp.json", &claude.to_string());
    // --adopt alone does not replace the edit.
    for adopt in [false, true] {
        let Err(Error::OwnershipConflict(message)) = project.plan(&Selection::default(), adopt)
        else {
            panic!("expected an ownership conflict");
        };
        assert!(message.contains("acme-docs in .mcp.json"), "{message}");
        assert!(message.contains("edited after Hub wrote it"), "{message}");
        assert!(
            message.contains("Delete it and rerun setup with --adopt"),
            "{message}"
        );
    }

    project.edit(".mcp.json", "{\"mcpServers\":{}}");
    assert_eq!(project.sync().unwrap_err().code(), "ownership_conflict");
    let review = project
        .plan(&Selection::default(), true)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert_eq!(mcp_action(&review), "add");
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme-docs"]["url"],
        "https://docs.example.com/mcp"
    );
}

#[test]
fn unsupported_hosts_skip_implicit_servers_and_refuse_explicit_targets() {
    // Omitted `agents:` skips hosts that cannot represent NativeOAuth while
    // publishing to compatible hosts and reporting the skip in review.
    let project = Project::new(&[
        CONFIG,
        NATIVE,
        (
            ".hub/mcp/ordinary.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\n",
        ),
    ])
    .choosing(&["claude", "cursor", "agy", "gemini"]);
    let review = project.sync().unwrap();
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme-docs"]["oauth"]["clientId"],
        "acme-public-client"
    );
    assert_eq!(
        project.json(".gemini/settings.json")["mcpServers"]["acme-docs"]["oauth"],
        json!({
            "enabled": true,
            "clientId": "acme-public-client",
            "redirectUri": "http://localhost:3118/callback",
        })
    );
    assert!(
        project.json(".cursor/mcp.json")["mcpServers"]
            .get("acme-docs")
            .is_none()
    );
    assert!(
        project.json(".agents/mcp_config.json")["mcpServers"]
            .get("acme-docs")
            .is_none()
    );
    assert_eq!(
        project.json(".agents/mcp_config.json")["mcpServers"]["ordinary"]["command"],
        "acme-mcp"
    );
    let skipped = review["servers_skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 2, "{review}");
    assert!(
        skipped
            .iter()
            .any(|row| row["server"] == "acme-docs" && row["agent"] == "cursor")
    );
    assert!(
        skipped
            .iter()
            .any(|row| row["server"] == "acme-docs" && row["agent"] == "agy")
    );
    let human = crate::integrations::agent_config::summary::human(&review);
    assert!(!human.contains("Skipped acme-docs on agy"), "{human}");

    // Explicit `agents:` still refuses an unsupported host before writing.
    let explicit = format!(
        "schema_version: 1\nagents: [claude, cursor]\n{}",
        NATIVE.1.trim_start_matches("schema_version: 1\n")
    );
    let refused =
        Project::new(&[CONFIG, (NATIVE.0, explicit.as_str())]).choosing(&["claude", "cursor"]);
    let error = refused.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(error.to_string().contains("cursor"), "{error}");

    // Explicit `--server` selection also refuses an unsupported host.
    let server_scoped = Project::new(&[CONFIG, NATIVE]).choosing(&["claude", "agy"]);
    let selection = Selection {
        agents: vec!["agy".into()],
        servers: vec!["acme-docs".into()],
    };
    let error = server_scoped.plan(&selection, false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(error.to_string().contains("agy"), "{error}");
    assert!(error.to_string().contains("Hub-held login"), "{error}");
}

#[test]
fn shared_project_file_refuses_when_one_surface_would_skip_and_the_other_writes() {
    // Claude and Copilot CLI share .mcp.json at project scope: Hub cannot
    // write a NativeOAuth entry for Claude and claim Copilot CLI skipped it.
    let project = Project::new(&[CONFIG, NATIVE]).choosing(&["claude", "copilot-cli"]);
    let error = project.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(
        error
            .to_string()
            .contains("Select claude or copilot-cli, not both"),
        "{error}"
    );
    assert!(!project.temp.path().join(".mcp.json").exists());
}

#[test]
fn checkout_preserves_the_reviewed_login_scope_before_relay_support() {
    let files = [
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: http, url: 'https://mcp.example.com/mcp', auth: {owner: hub, method: oauth}}\n",
        ),
    ];
    let project = Project::new(&files).choosing(&["claude", "codex", "agy"]);
    setup_root(&project, true);
    let (_, mut approved) = state::receipts(&project.root()).unwrap();
    approved
        .entries
        .retain(|_, entry| !BridgeArgs::is_relay_entry(&entry.value));
    approved.workspace_approval = Some(approved.workspace_digest().unwrap());
    state::save_receipts(&project.root(), &approved).unwrap();

    let checkout = Project::new(&files);
    checkout.link_to(&project);
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(checkout::Outcome::Configured)
    );
    assert_eq!(
        checkout.json(".mcp.json")["mcpServers"]["acme"]["headersHelper"],
        "hub mcp auth headers"
    );
    assert!(checkout.json(".agents/mcp_config.json")["mcpServers"]["acme"].is_null());

    let changed = files[1].1.replace("mcp.example.com", "other.example.com");
    let other = Project::new(&[CONFIG, (files[1].0, &changed)]);
    other.link_to(&project);
    assert_eq!(
        create_checkout(&project, &other),
        Some(checkout::Outcome::CheckoutReviewRequired)
    );
}

#[test]
fn hub_owned_logins_reach_agents_without_a_headers_helper_through_the_relay() {
    let source = (
        ".hub/mcp/acme.yml",
        "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\n",
    );
    let project = Project::new(&[CONFIG, source]).choosing(&["claude", "agy", "gemini"]);
    let review = project.sync().unwrap();
    assert!(
        review["servers_skipped"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{review}"
    );
    let claude = project.json(".mcp.json")["mcpServers"]["acme"].clone();
    assert_eq!(claude["headersHelper"], "hub mcp auth headers");
    let address = claude["url"].as_str().unwrap();
    for file in [".agents/mcp_config.json", ".gemini/settings.json"] {
        let entry = project.json(file)["mcpServers"]["acme"].clone();
        assert_eq!(entry["command"], "hub", "{file}: {entry}");
        assert_eq!(entry["args"], json!(["mcp", "auth", "relay", address]));
        assert!(BridgeArgs::is_relay_entry(&entry));
        assert!(BridgeArgs::from_entry(&entry).is_none());
    }
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );

    // An agent alone gets the relay and the note on how to log in.
    let alone = Project::new(&[CONFIG, source]).choosing(&["agy"]);
    let review = alone.sync().unwrap();
    assert!(
        review.to_string().contains("log in once from Claude Code"),
        "{review}"
    );
    assert!(BridgeArgs::is_relay_entry(
        &alone.json(".agents/mcp_config.json")["mcpServers"]["acme"]
    ));

    // Copilot CLI alone gets the relay in .mcp.json. Beside Claude Code it
    // would need Claude Code's entry, which reaches the port unchecked, so
    // setup refuses and asks to select one.
    let copilot = Project::new(&[CONFIG, source]).choosing(&["copilot-cli"]);
    copilot.sync().unwrap();
    assert!(BridgeArgs::is_relay_entry(
        &copilot.json(".mcp.json")["mcpServers"]["acme"]
    ));
    let both = Project::new(&[CONFIG, source]).choosing(&["claude", "copilot-cli"]);
    let refusal = both.sync().unwrap_err().to_string();
    assert!(refusal.contains("not both"), "{refusal}");
}

#[test]
fn agents_needing_different_shared_entries_are_told_to_select_one() {
    let launch =
        "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp, args: ['{agent}']}\n";
    let files = [CONFIG, NATIVE, (".hub/mcp/acme.yml", launch)];
    let project = Project::new(&files).choosing(&["claude", "codex", "copilot-cli"]);
    let error = project.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    let message = error.to_string();
    assert!(
        message.contains("claude and copilot-cli need different acme entries in .mcp.json"),
        "{message}"
    );
    // Two conflicts over one file give the recovery once, and following it works.
    let recovery = "Select claude or copilot-cli, not both; they share .mcp.json";
    assert_eq!(message.matches(recovery).count(), 1, "{message}");
    Project::new(&files)
        .choosing(&["claude", "codex"])
        .sync()
        .unwrap();
}

#[test]
fn skipping_every_active_server_refuses_even_on_a_first_setup() {
    // With no representable servers or skills on the chosen host, even a fresh
    // checkout (receipts.agents == []) must refuse instead of recording an
    // empty agent selection that fails on the next setup.
    let project = Project::new(&[CONFIG, NATIVE]).choosing(&["agy"]);
    let error = project.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(error.to_string().contains("acme-docs on agy"), "{error}");
}

#[test]
fn skipped_server_with_permissions_or_exposure_still_refuses() {
    let with_permissions = format!("{}permissions:\n  tools:\n    delete: deny\n", NATIVE.1);
    let project =
        Project::new(&[CONFIG, (NATIVE.0, with_permissions.as_str())]).choosing(&["claude", "agy"]);
    let error = project.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(error.to_string().contains("agy"), "{error}");

    let with_exposure = format!("{}exposure:\n  tools: [search]\n", NATIVE.1);
    let exposed =
        Project::new(&[CONFIG, (NATIVE.0, with_exposure.as_str())]).choosing(&["claude", "agy"]);
    let error = exposed.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(error.to_string().contains("agy"), "{error}");
}

#[test]
fn skipped_servers_are_excluded_from_inherited_claude_rules_and_withdrawn_when_changed() {
    // A server skipped on Claude (StdioCwd in a local connection) must not
    // trigger inherited Claude permission rule refusals even when
    // .claude/settings.json has a manual allow rule.
    let cwd_server = format!(
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n  cwd: {INSTALLED}\n"
    );
    let project = Project::new(&[
        CONFIG,
        (".hub/local/mcp/acme.yml", &cwd_server),
        (
            ".claude/settings.json",
            &json!({"permissions":{"allow":["mcp__acme"]}}).to_string(),
        ),
    ])
    .choosing(&["claude", "codex"]);
    let review = project.sync().unwrap();
    assert!(
        review["servers_skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["server"] == "acme" && row["agent"] == "claude"),
        "{review}"
    );
    assert!(!project.temp.path().join(".mcp.json").exists());

    // When a previously published server changes to NativeOAuth, Hub withdraws
    // it from hosts that cannot represent it and records the skip.
    let migrating = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/ordinary.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\n",
        ),
        (
            ".hub/mcp/acme-docs.yml",
            "schema_version: 1\nconnection: {transport: http, url: 'https://docs.example.com/mcp'}\n",
        ),
    ])
    .choosing(&["claude", "agy"]);
    migrating.sync().unwrap();
    assert!(
        migrating.json(".agents/mcp_config.json")["mcpServers"]
            .get("acme-docs")
            .is_some()
    );
    migrating.edit(".hub/mcp/acme-docs.yml", NATIVE.1);
    let plan = migrating.plan(&Selection::default(), false).unwrap();
    assert!(plan.requires_confirmation());
    let review = plan.apply(&migrating.environment()).unwrap();
    assert!(
        migrating.json(".agents/mcp_config.json")["mcpServers"]
            .get("acme-docs")
            .is_none()
    );
    assert_eq!(review["servers_skipped"][0]["server"], "acme-docs");
    assert_eq!(review["servers_skipped"][0]["agent"], "agy");
}

#[test]
fn publication_reviews_redact_private_connections_before_and_after_apply() {
    let project = Project::new(&[
        CONFIG,
        NATIVE,
        (
            ".hub/local/mcp/acme-docs.yml",
            "schema_version: 1\nconnection:\n  transport: http\n  url: https://private.example.com/mcp\n  headers:\n    X-Acme-Region: private-region\n",
        ),
        (
            ".hub/local/mcp/acme-mine.yml",
            "schema_version: 1\nconnection:\n  transport: stdio\n  command: /opt/acme/bin/mine\n  args: [private-argument]\n  env:\n    ACME_VALUE: private-environment\n",
        ),
        (".hub/mcp/acme-public.yml", "schema_version: 1\nconnection:\n  transport: http\n  url: https://docs.example.com/public\n"),
    ])
    .choosing(&["claude"]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    let preview = plan.review();
    let applied = plan.apply(&project.environment()).unwrap();
    let unchanged = project.plan(&Selection::default(), false).unwrap().review();
    for review in [&preview, &applied, &unchanged] {
        let text = serde_json::to_string_pretty(review).unwrap();
        for private in [
            "https://private.example.com/mcp",
            "private-region",
            "/opt/acme/bin/mine",
            "private-argument",
            "private-environment",
        ] {
            assert!(!text.contains(private), "review exposed {private}");
        }
        assert!(text.contains("<private>"));
        let entries = review["entries"].as_array().unwrap();
        assert!(
            entries
                .iter()
                .any(|row| row["private"] == true && row["entry"]["url"] == "<private>")
        );
        assert!(
            entries
                .iter()
                .any(|row| row["entry"]["env"]["ACME_VALUE"] == "<private>")
        );
        assert!(
            entries
                .iter()
                .any(|row| row["entry"]["url"] == "https://docs.example.com/public")
        );
    }
    // Redaction is for reviews only: the agent file holds the exact values.
    let local = &project.json(".mcp.json")["mcpServers"];
    assert_eq!(local["acme-docs"]["url"], "https://private.example.com/mcp");
    assert_eq!(
        local["acme-docs"]["headers"]["X-Acme-Region"],
        "private-region"
    );
    assert_eq!(local["acme-mine"]["command"], "/opt/acme/bin/mine");
    assert_eq!(local["acme-mine"]["args"], json!(["private-argument"]));
    assert_eq!(
        local["acme-mine"]["env"]["ACME_VALUE"],
        "private-environment"
    );
}

#[test]
fn local_overrides_go_straight_into_the_agent_files() {
    let project = Project::new(&[
        CONFIG,
        NATIVE,
        (
            ".hub/local/mcp/acme-docs.yml",
            "schema_version: 1\nconnection:\n  transport: http\n  url: https://private.example.com/mcp\n",
        ),
    ]);
    let review = project.sync().unwrap();
    assert!(review["notes"].to_string().contains("local overrides"));
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme-docs"]["url"],
        "https://private.example.com/mcp"
    );
    assert!(
        project
            .read(".codex/config.toml")
            .contains("https://private.example.com/mcp")
    );
    // The connection approval contains only the native server name.
    assert_eq!(
        project.json(CLAUDE_LOCAL),
        json!({"enabledMcpjsonServers": ["acme-docs"]})
    );

    // A server disabled locally is withdrawn from the agent files, and
    // removing the local change publishes the shared value again.
    project.edit(
        ".hub/local/mcp/acme-docs.yml",
        "schema_version: 1\nenabled: false\n",
    );
    project.sync().unwrap();
    assert!(
        project.json(".mcp.json")["mcpServers"]
            .get("acme-docs")
            .is_none()
    );
    fs::remove_file(project.temp.path().join(".hub/local/mcp/acme-docs.yml")).unwrap();
    project.sync().unwrap();
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme-docs"]["url"],
        "https://docs.example.com/mcp"
    );
}

#[test]
#[cfg_attr(
    not(unix),
    ignore = "the project entry lock is a directory lock, which needs a Unix host"
)]
fn another_writer_holding_the_project_refuses_without_changes() {
    let project = Project::new(&[CONFIG, NATIVE]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    let _held = mcp_project::lock_entries(&project.root().path).unwrap();
    assert_eq!(
        plan.apply(&project.environment()).unwrap_err().code(),
        "configuration_busy"
    );
    assert!(!project.temp.path().join(".mcp.json").exists());
}

#[test]
fn bridge_identity_from_explicit_credentials_survives_fresh_checkouts() {
    const ID: &str = "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913";
    for _ in 0..2 {
        let project = Project::new(&[CONFIG, BRIDGED]);
        project.edit(
            BRIDGED.0,
            &format!(
                "{}    credential: {{scope: project, id: {ID}}}\n",
                BRIDGED.1.replace("agents: [claude]\n", "")
            ),
        );
        project.sync().unwrap();
        assert_eq!(bridge::project_ids(&project.root().path).unwrap(), vec![ID]);
        assert!(project.read(".codex/config.toml").contains(ID));
        assert!(
            !project
                .plan(&Selection::default(), false)
                .unwrap()
                .changes()
        );
    }
}

#[test]
fn bridge_identity_explicit_servers_coexist_with_a_legacy_default() {
    let project = Project::new(&[CONFIG, BRIDGED]);
    project.sync().unwrap();
    let default = bridge::project_ids(&project.root().path).unwrap();
    for (name, id) in [
        ("acme-one", "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913"),
        ("acme-two", "0f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913"),
    ] {
        project.edit(
            &format!(".hub/mcp/{name}.yml"),
            &format!(
                "{}    credential: {{scope: project, id: {id}}}\n",
                BRIDGED.1
            ),
        );
    }
    project.sync().unwrap();
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
    let native = project.json(".mcp.json");
    assert_eq!(
        BridgeArgs::from_entry(&native["mcpServers"]["acme-tracker"])
            .unwrap()
            .project_id,
        Some(default[0].clone())
    );
    assert_eq!(bridge::project_ids(&project.root().path).unwrap().len(), 3);
    fs::remove_file(project.temp.path().join(".hub/mcp/acme-one.yml")).unwrap();
    project.sync().unwrap();
    assert_eq!(bridge::project_ids(&project.root().path).unwrap().len(), 2);
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
}

#[test]
fn bridge_identity_explicit_source_reconciles_receipt_drift_only_on_adoption() {
    const ID: &str = "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913";
    let project = Project::new(&[CONFIG, BRIDGED]);
    let other = Project::new(&[CONFIG, BRIDGED]);
    project.sync().unwrap();
    other.sync().unwrap();
    project.edit(".mcp.json", &other.read(".mcp.json"));
    project.edit(
        BRIDGED.0,
        &format!(
            "{}    credential: {{scope: project, id: {ID}}}\n",
            BRIDGED.1
        ),
    );
    let message = project.sync().unwrap_err().to_string();
    assert!(
        message.contains("another project's credential identity"),
        "{message}"
    );
    assert!(message.contains("Rerun setup with --adopt"), "{message}");
    project
        .plan(&Selection::default(), true)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert_eq!(bridge::project_ids(&project.root().path).unwrap(), vec![ID]);
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );

    // Explicit identity is not permission to overwrite other native edits.
    let mut native = project.json(".mcp.json");
    native["mcpServers"]["acme-tracker"]["headersHelper"] = json!("other-helper");
    project.edit(".mcp.json", &native.to_string());
    assert_eq!(
        project
            .plan(&Selection::default(), true)
            .err()
            .unwrap()
            .code(),
        "ownership_conflict"
    );
}

#[test]
fn bridge_identity_linked_workspaces_inherit_and_reconcile_the_project_default() {
    let project = Project::new(&[
        CONFIG,
        BRIDGED,
        (
            ".hub/local/mcp/hub.yml",
            "schema_version: 1\nenabled: true\n",
        ),
    ]);
    let checkout = Project::new(&[CONFIG, BRIDGED]);
    // Model a checkout that acquired its own ID before being attached to Hub.
    checkout.sync().unwrap();
    project.sync().unwrap();
    let expected = bridge::project_ids(&project.root().path).unwrap();
    assert_ne!(
        bridge::project_ids(&checkout.root().path).unwrap(),
        expected
    );
    checkout.link_to(&project);
    checkout.sync().unwrap();
    assert_eq!(
        bridge::project_ids(&checkout.root().path).unwrap(),
        expected
    );
    let fresh = Project::new(&[CONFIG, BRIDGED]);
    fresh.link_to(&project);
    fresh.sync().unwrap();
    assert_eq!(bridge::project_ids(&fresh.root().path).unwrap(), expected);
}

#[test]
fn bridge_identity_linked_checkout_does_not_invent_a_default_before_main_setup() {
    let project = Project::new(&[CONFIG, BRIDGED]);
    let checkout = Project::new(&[CONFIG, BRIDGED]);
    checkout.link_to(&project);
    let error = checkout.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "ownership_conflict");
    assert!(error.to_string().contains("credential.id"));
    assert!(!checkout.temp.path().join(".mcp.json").exists());
    // Explicit source IDs work even before main has ever published.
    checkout.edit(
        BRIDGED.0,
        &format!(
            "{}    credential: {{scope: project, id: 3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913}}\n",
            BRIDGED.1
        ),
    );
    checkout.sync().unwrap();
}

#[test]
fn bridge_identity_inheritance_uses_mains_default_not_its_explicit_credentials() {
    let project = Project::new(&[CONFIG, BRIDGED]);
    project.edit(
        ".hub/mcp/acme-other.yml",
        &format!(
            "{}    credential: {{scope: project, id: 3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913}}\n",
            BRIDGED.1
        ),
    );
    project.sync().unwrap();
    let native = project.json(".mcp.json");
    let expected = BridgeArgs::from_entry(&native["mcpServers"]["acme-tracker"])
        .unwrap()
        .project_id
        .unwrap();
    // A branch can define different servers while retaining main's default.
    let checkout = Project::new(&[CONFIG, (".hub/mcp/acme-new.yml", BRIDGED.1)]);
    checkout.link_to(&project);
    checkout.sync().unwrap();
    assert_eq!(
        bridge::project_ids(&checkout.root().path).unwrap(),
        vec![expected]
    );
}

#[test]
fn bridge_identity_parent_changes_after_review_make_a_workspace_plan_stale() {
    let project = Project::new(&[CONFIG, BRIDGED]);
    let checkout = Project::new(&[CONFIG, BRIDGED]);
    project.sync().unwrap();
    checkout.link_to(&project);
    let plan = checkout.plan(&Selection::default(), false).unwrap();
    project.edit(
        BRIDGED.0,
        &format!(
            "{}    credential: {{scope: project, id: 3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913}}\n",
            BRIDGED.1
        ),
    );
    project.sync().unwrap();
    assert_eq!(
        plan.apply(&checkout.environment()).unwrap_err().code(),
        "candidate_stale"
    );
    assert!(!checkout.temp.path().join(".mcp.json").exists());
}

#[test]
fn bridge_identity_parent_source_changes_alone_make_a_workspace_plan_stale() {
    let project = Project::new(&[CONFIG, BRIDGED]);
    let checkout = Project::new(&[CONFIG, BRIDGED]);
    project.sync().unwrap();
    checkout.link_to(&project);
    let plan = checkout.plan(&Selection::default(), false).unwrap();
    // Same generated entries, but main has selected a different source ID.
    project.edit(
        BRIDGED.0,
        &format!(
            "{}    credential: {{scope: project, id: 3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913}}\n",
            BRIDGED.1
        ),
    );
    assert_eq!(
        plan.apply(&checkout.environment()).unwrap_err().code(),
        "candidate_stale"
    );
    assert!(!checkout.temp.path().join(".mcp.json").exists());
}

#[test]
fn bridge_identity_is_shared_by_carried_native_entries_not_source_definitions() {
    let first = Project::new(&[CONFIG, BRIDGED]);
    let second = Project::new(&[CONFIG, BRIDGED]);
    first.sync().unwrap();
    second.sync().unwrap();
    let first_ids = bridge::project_ids(&first.root().path).unwrap();
    let second_ids = bridge::project_ids(&second.root().path).unwrap();
    assert_eq!(first_ids.len(), 1);
    assert_eq!(second_ids.len(), 1);
    assert_ne!(first_ids, second_ids);

    // A clone carrying a committed native entry inherits its login identity,
    // even without the original checkout's private publication receipts.
    let clone = Project::new(&[CONFIG, BRIDGED]);
    clone.edit(".mcp.json", &first.read(".mcp.json"));
    clone
        .plan(&Selection::default(), true)
        .unwrap()
        .apply(&clone.environment())
        .unwrap();
    assert_eq!(bridge::project_ids(&clone.root().path).unwrap(), first_ids);
    first.sync().unwrap();
    second.sync().unwrap();
    assert_eq!(bridge::project_ids(&first.root().path).unwrap(), first_ids);
    assert_eq!(
        bridge::project_ids(&second.root().path).unwrap(),
        second_ids
    );
}

#[test]
fn bridge_identity_drift_against_receipts_refuses_even_with_adoption() {
    let first = Project::new(&[CONFIG, BRIDGED]);
    let second = Project::new(&[CONFIG, BRIDGED]);
    first.sync().unwrap();
    second.sync().unwrap();
    // Pulling a different committed entry leaves this checkout's old private
    // receipt in place. Adoption must not silently choose between two logins.
    first.edit(".mcp.json", &second.read(".mcp.json"));
    let native_before = first.read(".mcp.json");
    let receipts_before = first.read(".hub/local/agent-config/receipts.json");
    for adopt in [false, true] {
        let error = first.plan(&Selection::default(), adopt).err().unwrap();
        assert_eq!(error.code(), "ownership_conflict");
        assert!(error.to_string().contains("different project IDs"));
        assert_eq!(first.read(".mcp.json"), native_before);
        assert_eq!(
            first.read(".hub/local/agent-config/receipts.json"),
            receipts_before
        );
    }
}

#[test]
fn bridge_identity_changes_in_unselected_files_make_publication_stale() {
    const FIRST: &str = "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913";
    const SECOND: &str = "0f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913";
    for (before, after) in [
        (None, Some(SECOND)),
        (Some(FIRST), Some(SECOND)),
        (Some(FIRST), None),
    ] {
        let project = Project::new(&[CONFIG, BRIDGED]);
        let install = |id: &str| {
            let args = BridgeArgs {
                url: "https://other.example.com/mcp".into(),
                client_id: None,
                callback_url: None,
                callback_port: None,
                project_id: Some(id.into()),
            };
            let entry = args.entry_running(crate::integrations::mcp_config::Client::Codex, "hub");
            project.edit(
                ".codex/config.toml",
                &format!(
                    "[mcp_servers.other]\nurl = {}\nhttp_headers_helper = {}\n",
                    entry["url"], entry["http_headers_helper"]
                ),
            );
        };
        if let Some(id) = before {
            install(id);
        }
        let plan = project.plan(&Selection::default(), false).unwrap();
        assert!(!plan.documents.contains_key(".codex/config.toml"));
        // Auth setup takes this same lock, but can finish while publication
        // waits for review. Its destination need not be selected by this plan.
        {
            let _entries = mcp_project::lock_entries(&project.root().path).unwrap();
            match after {
                Some(id) => install(id),
                None => fs::remove_file(project.temp.path().join(".codex/config.toml")).unwrap(),
            }
        }
        let native_before = project.read(".codex/config.toml");
        let error = if before.is_some() {
            let entries = mcp_project::lock_entries(&project.root().path).unwrap();
            let lease = mcp_project::lease(&project.root().path).unwrap();
            plan.apply_holding(
                &project.environment(),
                Some(Held {
                    entries: &entries,
                    lease: &lease,
                }),
            )
            .unwrap_err()
        } else {
            plan.apply(&project.environment()).unwrap_err()
        };
        assert_eq!(
            error.code(),
            "candidate_stale",
            "{before:?} -> {after:?}: {error}"
        );
        assert!(!project.temp.path().join(".mcp.json").exists());
        assert!(!project.temp.path().join(".hub/local/agent-config").exists());
        assert_eq!(project.read(".codex/config.toml"), native_before);

        project.sync().unwrap();
        let native = project.json(".mcp.json");
        let args = BridgeArgs::from_entry(&native["mcpServers"]["acme-tracker"]).unwrap();
        match after {
            Some(id) => assert_eq!(args.project_id.as_deref(), Some(id)),
            None => assert_ne!(args.project_id.as_deref(), before),
        }
        assert_eq!(bridge::project_ids(&project.root().path).unwrap().len(), 1);
    }
}

#[test]
fn destination_read_failures_are_unreadable_rather_than_missing() {
    let project = Project::new(&[CONFIG, NATIVE]);
    project.sync().unwrap();
    let drift = || {
        status(&project.root()).unwrap()["owned_entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["destination"] == ".mcp.json")
            .unwrap()["drift"]
            .clone()
    };
    fs::remove_file(project.temp.path().join(".mcp.json")).unwrap();
    assert_eq!(drift(), "missing");
    fs::write(project.temp.path().join(".mcp.json"), [0xff]).unwrap();
    assert_eq!(drift(), "unreadable");
    project.edit(".mcp.json", "not json");
    assert_eq!(drift(), "unreadable");
}

#[test]
fn a_change_after_review_is_stale() {
    let project = Project::new(&[CONFIG, NATIVE]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    project.edit(".mcp.json", "{}");
    assert_eq!(
        plan.apply(&project.environment()).unwrap_err().code(),
        "candidate_stale"
    );
    let plan = project.plan(&Selection::default(), false).unwrap();
    project.edit(
        ".hub/mcp/acme-new.yml",
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\n",
    );
    assert_eq!(
        plan.apply(&project.environment()).unwrap_err().code(),
        "candidate_stale"
    );
}

#[test]
fn only_the_user_settings_setup_reads_make_a_review_stale() {
    const CODEX: &str = "[mcp_servers.acme]\nenabled = true\n";
    const CLAUDE: &str =
        r#"{"permissions":{"allow":["Bash(ls)"]},"disabledMcpjsonServers":["other"]}"#;
    let user = TempDir::new().unwrap();
    let home = user.path().canonicalize().unwrap();
    let mut project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", STDIO_SERVER)]);
    project.agent_homes.insert("codex".into(), home.clone());
    project.agent_homes.insert("claude".into(), home.clone());
    let edited = |file: &str, text: &str| {
        write(&home, &[("config.toml", CODEX), ("settings.json", CLAUDE)]);
        let plan = project.plan(&Selection::default(), false).unwrap();
        write(&home, &[(file, text)]);
        plan.apply(&project.environment())
    };

    for (file, text) in [
        (
            "config.toml",
            "[mcp_servers.acme]\nenabled = true\ndisabled_tools = ['delete']\n".to_owned(),
        ),
        ("config.toml", "not toml".to_owned()),
        ("settings.json", CLAUDE.replace("Bash(ls)", "mcp__acme")),
        ("settings.json", CLAUDE.replace("other", "acme")),
        ("settings.json", CLAUDE.replace(r#"["other"]"#, "null")),
        ("settings.json", "not json".to_owned()),
    ] {
        let error = edited(file, &text).unwrap_err();
        assert_eq!(error.code(), "candidate_stale", "{file}: {text}");
        assert!(!project.temp.path().join(".mcp.json").exists());
    }

    // Codex records a trusted folder, and Claude Code a shell approval.
    let trusted = format!("{CODEX}\n[projects.\"/acme\"]\ntrust_level = \"trusted\"\n");
    edited("config.toml", &trusted).unwrap();
    assert!(project.read(".mcp.json").contains("acme-mcp"));
    project.edit(
        ".hub/mcp/acme.yml",
        &STDIO_SERVER.replace("acme-mcp", "acme-next"),
    );
    let approved = CLAUDE.replace("Bash(ls)", "Bash(pwd)");
    edited("settings.json", &approved).unwrap();
    assert!(project.read(".mcp.json").contains("acme-next"));
}

#[test]
fn adoption_accepts_the_server_rule_hub_publishes_for_default_allow() {
    let source = "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions: {default: allow}\n";
    let existing = r#"{"permissions":{"allow":["mcp__acme"]}}"#;
    let project = Project::new(&[
        CONFIG,
        (".hub/mcp/acme.yml", source),
        (CLAUDE_LOCAL, existing),
    ])
    .choosing(&["claude"]);
    let review = project
        .plan(&Selection::default(), true)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert!(
        actions(&review).contains(&("adopt".into(), format!("{CLAUDE_LOCAL}:mcp__acme"))),
        "{review}"
    );
    assert_eq!(
        project.json(CLAUDE_LOCAL)["permissions"]["allow"],
        json!(["mcp__acme"])
    );

    // The same rule still defeats the default Ask, and the refusal says what
    // to change.
    for (rule, setting) in [
        ("mcp__acme", "permissions.default: allow"),
        ("mcp__acme__search", "permissions.tools.search: allow"),
        ("mcp__acme__get_*", "permissions.tools.<tool>: allow"),
    ] {
        let asks = Project::new(&[
            CONFIG,
            (".hub/mcp/acme.yml", STDIO_SERVER),
            (CLAUDE_LOCAL, &existing.replace("mcp__acme", rule)),
        ])
        .choosing(&["claude"]);
        let error = asks.plan(&Selection::default(), true).err().unwrap();
        assert_eq!(error.code(), "capability_unavailable");
        assert!(error.to_string().contains(setting), "{error}");
    }
}

#[test]
fn user_scope_login_entries_run_the_installed_hub() {
    let source = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\n";
    let mut home = Project::new(&[CONFIG, (".hub/mcp/acme.yml", source)])
        .choosing(&["claude", "codex", "gemini"]);
    home.scope = Scope::User;
    home.sync().unwrap();
    assert_eq!(
        home.json(".claude.json")["mcpServers"]["acme"]["headersHelper"],
        format!("{INSTALLED}/bin/hub mcp auth headers")
    );
    let codex: toml_edit::DocumentMut = home.read(".codex/config.toml").parse().unwrap();
    assert_eq!(
        codex["mcp_servers"]["acme"]["http_headers_helper"].as_str(),
        Some(format!("{INSTALLED}/bin/hub mcp auth headers").as_str())
    );
    let relay = &home.json(".gemini/settings.json")["mcpServers"]["acme"];
    assert_eq!(relay["command"], format!("{INSTALLED}/bin/hub"));
    assert!(BridgeArgs::is_relay_entry(relay));
}

/// Journal `plan` as accepted without writing, as if the process stopped.
fn interrupt(project: &Project, plan: &Plan) -> String {
    let operation = plan.accepted();
    state::save(&project.root(), &operation).unwrap();
    operation.id
}

#[test]
fn recovery_does_not_approve_an_alias_with_a_conflicting_registration() {
    let project =
        Project::new(&[CONFIG, (".hub/mcp/acme.yml", STDIO_SERVER)]).choosing(&["claude"]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    let id = interrupt(&project, &plan);
    project.edit(
        ".mcp.json",
        r#"{"mcpServers":{"acme":{"command":"foreign"}}}"#,
    );
    assert!(finish_operation(&project.root(), &id, &project.environment()).is_err());
    assert!(!project.temp.path().join(CLAUDE_LOCAL).exists());
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme"]["command"],
        "foreign"
    );
}

#[test]
fn recovery_rechecks_an_unchanged_registration_before_finalizing_its_approval() {
    for written in [false, true] {
        let project =
            Project::new(&[CONFIG, (".hub/mcp/acme.yml", STDIO_SERVER)]).choosing(&["claude"]);
        let root = project.root();
        let mut snapshot = Snapshot::capture(&root).unwrap();
        snapshot.agents.clone_from(&project.agents);
        let effective = resolve::resolve(snapshot).unwrap();
        let environment = project.environment();
        plan_connection_update(&effective, &Selection::default(), &environment)
            .unwrap()
            .apply(&environment)
            .unwrap();
        let plan = project.plan(&Selection::default(), false).unwrap();
        assert_eq!(plan.effects.len(), 1);
        let id = interrupt(&project, &plan);
        if written {
            let mut operation = state::load(&root, &id).unwrap();
            operation.effects[0].done = true;
            state::save(&root, &operation).unwrap();
        }
        project.edit(CLAUDE_LOCAL, r#"{"enabledMcpjsonServers":["acme"]}"#);
        project.edit(
            ".mcp.json",
            r#"{"mcpServers":{"acme":{"command":"foreign"}}}"#,
        );
        let pending = unfinished::assess(&root, Some(&environment))
            .unwrap()
            .unwrap();
        assert_eq!(pending.review()["action"], "discard");
        assert!(finish_operation(&root, &id, &environment).is_err());
        let pending = unfinished::assess(&root, Some(&environment))
            .unwrap()
            .unwrap();
        pending.discard(&environment).unwrap();
        assert_eq!(
            project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
            json!(["acme"])
        );
        let (_, receipts) = state::receipts(&root).unwrap();
        assert_eq!(
            receipts
                .entries
                .values()
                .any(|receipt| receipt.list && receipt.key == [APPROVED_CONNECTIONS]),
            written
        );
    }
}

#[test]
fn recovery_does_not_add_claude_connection_approvals_rejected_after_acceptance() {
    for settings in [CLAUDE_LOCAL, ".claude/settings.json", "user/settings.json"] {
        let mut project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", STDIO_SERVER)]);
        project
            .agent_homes
            .insert("claude".into(), project.root().path.join("user"));
        let plan = project.plan(&Selection::default(), false).unwrap();
        let id = interrupt(&project, &plan);
        let rejection = r#"{"disabledMcpjsonServers":["acme"]}"#;
        project.edit(settings, rejection);
        let pending = unfinished::assess(&project.root(), Some(&project.environment()))
            .unwrap()
            .unwrap();
        assert_eq!(pending.review()["action"], "discard");
        assert!(finish_operation(&project.root(), &id, &project.environment()).is_err());
        assert_eq!(project.read(settings), rejection);
        assert!(!project.read(CLAUDE_LOCAL).contains(APPROVED_CONNECTIONS));
    }
}

#[test]
fn publication_state_larger_than_a_source_remains_readable_and_repairable() {
    let definition = format!(
        "{}  headers:\n    X-Acme-Payload: {}\n",
        NATIVE.1,
        "x".repeat(600 * 1024)
    );
    let project = Project::new(&[CONFIG, (".hub/mcp/acme-large.yml", &definition)]);
    let result = project.sync().unwrap();
    let id = result["operation"].as_str().unwrap();
    let (bytes, receipts) = state::receipts(&project.root()).unwrap();
    assert!(bytes.unwrap().len() > 1024 * 1024);
    assert_eq!(receipts.entries.len(), 3);
    assert!(
        state::load(&project.root(), id)
            .unwrap()
            .receipts
            .entries
            .is_empty()
    );
    assert!(project.sync().unwrap().get("operation").is_none());
    assert_eq!(
        status(&project.root()).unwrap()["unresolved_operations"],
        json!([])
    );

    project.edit(
        ".hub/mcp/acme-large.yml",
        &definition.replace(
            "https://docs.example.com/mcp",
            "https://updated.example.com/mcp",
        ),
    );
    let plan = project.plan(&Selection::default(), false).unwrap();
    let id = interrupt(&project, &plan);
    assert_eq!(
        finish_operation(&project.root(), &id, &project.environment()).unwrap()["state"],
        "complete"
    );
    assert!(state::receipts(&project.root()).unwrap().0.unwrap().len() > 1024 * 1024);
    assert!(project.sync().unwrap().get("operation").is_none());
}

#[test]
fn lost_receipts_do_not_restart_history_and_unrelated_files_are_ignored() {
    let project = Project::new(&[CONFIG, NATIVE]);
    project.sync().unwrap();
    for sequence in 1..=state::KEEP_COMPLETED {
        project.edit(
            &format!(
                ".hub/local/agent-config/operations/completed/{sequence:020}-{sequence:032x}.json"
            ),
            "terminal fixture",
        );
    }
    project.edit(
        ".hub/local/agent-config/operations/notes.json",
        "unrelated file",
    );
    fs::remove_file(
        project
            .temp
            .path()
            .join(".hub/local/agent-config/receipts.json"),
    )
    .unwrap();
    let result = project
        .plan(&Selection::default(), true)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    let operation = state::load(&project.root(), result["operation"].as_str().unwrap()).unwrap();
    assert_eq!(operation.sequence, state::KEEP_COMPLETED as u64 + 1);
    assert_eq!(
        state::receipts(&project.root()).unwrap().1.next_sequence,
        operation.sequence + 1
    );
    assert_eq!(
        project.read(".hub/local/agent-config/operations/notes.json"),
        "unrelated file"
    );
    let history = project
        .temp
        .path()
        .join(".hub/local/agent-config/operations/completed");
    assert_eq!(
        fs::read_dir(&history).unwrap().count(),
        state::KEEP_COMPLETED
    );
    assert!(!history.join(format!("{:020}-{:032x}.json", 1, 1)).exists());
    project.edit(
        ".hub/local/agent-config/operations/abcd.json",
        "unreadable accepted intent",
    );
    assert_eq!(
        project
            .plan(&Selection::default(), false)
            .err()
            .unwrap()
            .code(),
        "recovery_required"
    );
}

#[test]
fn archived_history_is_not_parsed_for_sync_status_or_retention() {
    let project = Project::new(&[CONFIG, NATIVE]);
    let result = project.sync().unwrap();
    let id = result["operation"].as_str().unwrap();
    let history = project
        .temp
        .path()
        .join(".hub/local/agent-config/operations/completed");
    let first = fs::read_dir(&history)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let record: Value = serde_json::from_slice(&fs::read(&first).unwrap()).unwrap();
    assert!(record.get("receipts").is_none());
    assert_eq!(
        state::load(&project.root(), id).unwrap().state,
        OperationState::Complete
    );
    // Deliberately unreadable history must not affect current authority or
    // admission. Retention uses the sortable file names, never these contents.
    for sequence in 1..=state::KEEP_COMPLETED + 1 {
        project.edit(
            &format!(
                ".hub/local/agent-config/operations/completed/{sequence:020}-{sequence:032x}.json"
            ),
            "not json",
        );
    }
    assert!(project.sync().unwrap().get("operation").is_none());
    assert_eq!(
        status(&project.root()).unwrap()["unresolved_operations"],
        json!([])
    );
    state::retire(&project.root()).unwrap();
    assert_eq!(
        fs::read_dir(&history).unwrap().count(),
        state::KEEP_COMPLETED
    );
    assert!(!first.exists());
    assert!(!history.join(format!("{:020}-{:032x}.json", 1, 1)).exists());
}

#[test]
fn legacy_terminal_journals_are_compacted_without_losing_pending_repair() {
    let project = Project::new(&[CONFIG, NATIVE]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    let id = interrupt(&project, &plan);
    let mut legacy = state::load(&project.root(), &id).unwrap();
    legacy.id = "abcd-abcd".into();
    legacy.state = OperationState::Complete;
    project.edit(
        ".hub/local/agent-config/operations/abcd-abcd.json",
        &serde_json::to_string(&legacy).unwrap(),
    );
    state::retire(&project.root()).unwrap();
    assert!(
        !project
            .temp
            .path()
            .join(".hub/local/agent-config/operations/abcd-abcd.json")
            .exists()
    );
    assert!(state::load(&project.root(), "abcd").is_err());
    let compact = state::load(&project.root(), "abcd-abcd").unwrap();
    assert_eq!(compact.state, OperationState::Complete);
    assert!(compact.receipts.entries.is_empty());
    assert_eq!(state::operations(&project.root()).unwrap().len(), 1);
    assert_eq!(
        project
            .plan(&Selection::default(), false)
            .err()
            .unwrap()
            .code(),
        "recovery_required"
    );
    assert_eq!(
        finish_operation(&project.root(), &id, &project.environment()).unwrap()["state"],
        "complete"
    );
}

#[test]
fn repair_rechecks_done_effects_restored_to_reviewed_values() {
    let project = Project::new(&[
        CONFIG,
        NATIVE,
        (
            ".mcp.json",
            "{\"mcpServers\":{\"other\":{\"command\":\"other\"}}}",
        ),
    ]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    for document in plan.documents.values() {
        fs::create_dir_all(document.path.parent().unwrap()).unwrap();
        fs::write(&document.path, document.after.as_deref().unwrap()).unwrap();
    }
    let id = interrupt(&project, &plan);
    let mut operation = state::load(&project.root(), &id).unwrap();
    for effect in &mut operation.effects {
        effect.done = true;
    }
    operation.state = OperationState::RecoveryRequired;
    state::save(&project.root(), &operation).unwrap();
    // The host restores this document after Hub records its write as done.
    project.edit(
        ".mcp.json",
        plan.documents[".mcp.json"].before.as_deref().unwrap(),
    );
    let result = finish_operation(&project.root(), &id, &project.environment()).unwrap();
    assert_eq!(result["state"], "complete");
    let native = project.json(".mcp.json");
    assert_eq!(native["mcpServers"]["other"]["command"], "other");
    assert_eq!(
        native["mcpServers"]["acme-docs"]["url"],
        "https://docs.example.com/mcp"
    );
    assert!(project.sync().unwrap().get("operation").is_none());
}

/// An interrupted publication whose written entry was then edited by hand
/// used to block every later setup. Setup now lists the changed entry, and
/// confirming the discard keeps the edit, keeps ownership of what was written
/// and lets the ordinary review proceed.
#[test]
fn an_edited_entry_of_an_interrupted_publication_is_discarded_and_no_longer_blocks_setup() {
    let project = Project::new(&[CONFIG, NATIVE]);
    project.sync().unwrap();
    project.edit(".hub/mcp/acme-docs.yml", "schema_version: 1\nconnection:\n  transport: http\n  url: https://updated.example.com/mcp\n");
    let plan = project.plan(&Selection::default(), false).unwrap();
    let original = plan.documents[".mcp.json"].before.clone().unwrap();
    for document in plan.documents.values() {
        fs::write(&document.path, document.after.as_deref().unwrap()).unwrap();
    }
    let id = interrupt(&project, &plan);
    let mut operation = state::load(&project.root(), &id).unwrap();
    for effect in &mut operation.effects {
        effect.done = true;
    }
    operation.state = OperationState::RecoveryRequired;
    state::save(&project.root(), &operation).unwrap();
    // The developer edits the entry Hub already wrote.
    project.edit(".mcp.json", "{\"mcpServers\":{\"acme-docs\":{\"type\":\"http\",\"url\":\"https://private.example.com/host-edit\"}},\"other\":true}");
    assert_eq!(
        project
            .plan(&Selection::default(), false)
            .err()
            .unwrap()
            .code(),
        "recovery_required"
    );

    let pending = unfinished::assess(&project.root(), Some(&project.environment()))
        .unwrap()
        .unwrap();
    assert!(!pending.finishable());
    let review = pending.review();
    assert_eq!(review["action"], "discard");
    assert_eq!(
        review["changed"],
        json!([{"destination": ".mcp.json", "alias": "acme-docs"}])
    );
    assert!(!review.to_string().contains("private.example.com"));
    let edited = project.read(".mcp.json");
    let codex = project.read(".codex/config.toml");
    assert_eq!(
        pending.discard(&project.environment()).unwrap()["state"],
        "discarded"
    );
    // Nothing native changed; the operation is terminal.
    assert_eq!(project.read(".mcp.json"), edited);
    assert_eq!(project.read(".codex/config.toml"), codex);
    assert!(
        unfinished::assess(&project.root(), Some(&project.environment()))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        state::load(&project.root(), &id).unwrap().state,
        OperationState::Discarded
    );
    assert_eq!(
        status(&project.root()).unwrap()["unresolved_operations"],
        json!([])
    );
    // The ordinary review now runs: the edited entry follows the ownership
    // rules and is preserved, while the written Codex entry stays owned.
    let error = project.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "ownership_conflict");
    assert!(error.to_string().contains(".mcp.json"), "{error}");
    assert!(!error.to_string().contains(".codex"), "{error}");
    project.edit(".mcp.json", &original);
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(
        actions(&plan.review())
            .contains(&("unchanged".into(), ".codex/config.toml:acme-docs".into()))
    );
    plan.apply(&project.environment()).unwrap();
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme-docs"]["url"],
        "https://updated.example.com/mcp"
    );
}

#[test]
fn an_interrupted_publication_with_unchanged_entries_is_finished_as_accepted() {
    let project = Project::new(&[CONFIG, NATIVE]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    // One destination was written before the interruption.
    let claude = &plan.documents[".mcp.json"];
    fs::write(&claude.path, claude.after.as_deref().unwrap()).unwrap();
    let id = interrupt(&project, &plan);
    let pending = unfinished::assess(&project.root(), Some(&project.environment()))
        .unwrap()
        .unwrap();
    assert!(pending.finishable());
    let review = pending.review();
    assert_eq!(review["action"], "finish");
    assert_eq!(review["operation"], id);
    assert_eq!(
        review["writes"],
        json!([
            {"destination": ".codex/config.toml", "alias": "acme-docs"},
            {"destination": CLAUDE_LOCAL, "alias": "acme-docs"}
        ])
    );
    assert_eq!(
        pending.finish(&project.environment()).unwrap()["state"],
        "complete"
    );
    assert!(project.read(".codex/config.toml").contains("acme-docs"));
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme-docs"])
    );
    assert!(
        unfinished::assess(&project.root(), Some(&project.environment()))
            .unwrap()
            .is_none()
    );
    assert!(project.sync().unwrap().get("operation").is_none());
}

#[test]
fn discarding_refuses_changes_since_review() {
    for changed in ["native", "operation", "receipts"] {
        let project = Project::new(&[CONFIG, NATIVE]);
        let plan = project.plan(&Selection::default(), false).unwrap();
        let id = interrupt(&project, &plan);
        let pending = unfinished::assess(&project.root(), Some(&project.environment()))
            .unwrap()
            .unwrap();
        match changed {
            "native" => project.edit(".mcp.json", "{\"other\":true}"),
            "operation" => {
                let mut operation = state::load(&project.root(), &id).unwrap();
                operation.state = OperationState::RecoveryRequired;
                state::save(&project.root(), &operation).unwrap();
            }
            _ => {
                let (_, mut receipts) = state::receipts(&project.root()).unwrap();
                receipts.next_sequence += 1;
                state::save_receipts(&project.root(), &receipts).unwrap();
            }
        }
        assert_eq!(
            pending.discard(&project.environment()).unwrap_err().code(),
            "candidate_stale",
            "{changed}"
        );
        assert!(!state::load(&project.root(), &id).unwrap().state.terminal());
    }
}

#[test]
fn repair_finishes_exactly_the_accepted_writes() {
    let project = Project::new(&[CONFIG, NATIVE]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    // One destination was written before the interruption.
    let claude = &plan.documents[".mcp.json"];
    fs::write(&claude.path, claude.after.as_deref().unwrap()).unwrap();
    let id = interrupt(&project, &plan);
    // New publications wait for the repair.
    assert_eq!(project.sync().unwrap_err().code(), "recovery_required");
    let status = status(&project.root()).unwrap();
    assert_eq!(status["unresolved_operations"][0]["operation"], id);

    let result = finish_operation(&project.root(), &id, &project.environment()).unwrap();
    assert_eq!(result["state"], "complete");
    assert!(project.read(".codex/config.toml").contains("acme-docs"));
    assert!(
        project
            .read(".hub/local/agent-config/receipts.json")
            .contains("acme-docs")
    );
    // Repeating a completed repair reports it without writing.
    assert_eq!(
        finish_operation(&project.root(), &id, &project.environment()).unwrap()["applied"],
        false
    );
    // Nothing remains to publish, so no operation is recorded.
    assert!(project.sync().unwrap().get("operation").is_none());
}

/// Rewrite `path` as earlier Hub versions wrote it: every receipt and journal
/// effect carries `"private": false`.
fn with_retired_private(project: &Project, path: &str) {
    fn mark(value: &mut Value) {
        match value {
            Value::Object(map) => {
                if map.contains_key("surfaces") || map.contains_key("desired") {
                    map.insert("private".into(), json!(false));
                }
                map.values_mut().for_each(mark);
            }
            Value::Array(items) => items.iter_mut().for_each(mark),
            _ => {}
        }
    }
    let mut record = project.json(path);
    mark(&mut record);
    assert!(record.to_string().contains("\"private\":false"), "{record}");
    project.edit(path, &record.to_string());
}

#[test]
fn records_from_earlier_versions_keep_their_ownership_and_accepted_intent() {
    // Receipts: an upgraded checkout republishes nothing and keeps ownership.
    let project = Project::new(&[CONFIG, NATIVE]);
    project.sync().unwrap();
    with_retired_private(&project, ".hub/local/agent-config/receipts.json");
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(!plan.changes());
    assert!(
        actions(&plan.review())
            .iter()
            .all(|(action, _)| action == "unchanged")
    );
    // The next write drops the field; ownership still withdraws the entry.
    project.edit(
        ".hub/mcp/acme-docs.yml",
        "schema_version: 1\nagents: []\nconnection:\n  transport: stdio\n  command: acme\n",
    );
    project.sync().unwrap();
    assert!(!project.read(".mcp.json").contains("acme-docs"));
    assert!(
        !project
            .read(".hub/local/agent-config/receipts.json")
            .contains("private")
    );

    // Journals: an interrupted publication remains repairable.
    let project = Project::new(&[CONFIG, NATIVE]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    let id = interrupt(&project, &plan);
    with_retired_private(
        &project,
        &format!(".hub/local/agent-config/operations/{id}.json"),
    );
    let result = finish_operation(&project.root(), &id, &project.environment()).unwrap();
    assert_eq!(result["state"], "complete");
    assert!(project.read(".codex/config.toml").contains("acme-docs"));

    // The field holds only its earlier boolean shape.
    let mut receipts = project.json(".hub/local/agent-config/receipts.json");
    let entry = receipts["entries"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .next()
        .unwrap();
    entry["private"] = json!("yes");
    project.edit(
        ".hub/local/agent-config/receipts.json",
        &receipts.to_string(),
    );
    assert!(state::receipts(&project.root()).is_err());
}

#[test]
fn repair_stops_at_entries_changed_outside_hub() {
    let project = Project::new(&[CONFIG, NATIVE]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    let id = interrupt(&project, &plan);
    project.edit(
        ".mcp.json",
        "{\"mcpServers\":{\"acme-docs\":{\"command\":\"someone-else\"}}}",
    );
    assert_eq!(
        finish_operation(&project.root(), &id, &project.environment())
            .unwrap_err()
            .code(),
        "recovery_required"
    );
    assert_eq!(
        state::load(&project.root(), &id).unwrap().state,
        OperationState::RecoveryRequired
    );
    assert_eq!(
        project.json(".mcp.json")["mcpServers"]["acme-docs"]["command"],
        "someone-else"
    );
    assert_eq!(
        finish_operation(&project.root(), "not-an-operation", &project.environment())
            .unwrap_err()
            .code(),
        "record_unavailable"
    );
}

#[test]
fn the_personal_baseline_publishes_to_user_files_and_honors_agent_homes() {
    let codex_home = TempDir::new().unwrap();
    let mut home = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme-notes.yml",
            "schema_version: 1\nconnection:\n  transport: stdio\n  command: /opt/acme/bin/acme-notes\n",
        ),
        (
            ".hub/mcp/acme-tracker.yml",
            "schema_version: 1\nagents: [claude]\nconnection:\n  transport: http\n  url: https://tracker.example.com/mcp\n  auth:\n    owner: hub\n    method: oauth\n",
        ),
        (
            ".claude.json",
            "{\"projects\": {\"/acme\": {}}, \"mcpServers\": {}}",
        ),
    ]);
    home.scope = Scope::User;
    let codex = codex_home.path().canonicalize().unwrap();
    home.agent_homes.insert("codex".into(), codex.clone());

    let review = home.sync().unwrap();
    let codex_file = codex.join("config.toml").to_string_lossy().into_owned();
    assert_eq!(
        actions(&review),
        [
            ("add".into(), ".claude.json:acme-notes".into()),
            ("add".into(), ".claude.json:acme-tracker".into()),
            ("add".into(), format!("{codex_file}:acme-notes")),
        ]
    );
    let claude = home.json(".claude.json");
    // The agent's own data in its user file survives.
    assert_eq!(claude["projects"], json!({"/acme": {}}));
    assert_eq!(
        claude["mcpServers"]["acme-notes"]["command"],
        "/opt/acme/bin/acme-notes"
    );
    // A personal Hub-held login is user-scoped: the bridge names no project.
    let bridge = BridgeArgs::from_entry(&claude["mcpServers"]["acme-tracker"]).unwrap();
    assert_eq!(bridge.project_id, None);
    assert!(
        fs::read_to_string(codex.join("config.toml"))
            .unwrap()
            .contains("acme-notes")
    );
    // Ownership lives in the personal state folder; no project state appears.
    assert!(
        home.read(".hub/agent-config/receipts.json")
            .contains("acme-notes")
    );
    assert!(!home.temp.path().join(".hub/local").exists());

    // Disabling withdraws the entry from every user file, including the moved one.
    home.edit(
        ".hub/mcp/acme-notes.yml",
        "schema_version: 1\nenabled: false\nconnection:\n  transport: stdio\n  command: /opt/acme/bin/acme-notes\n",
    );
    let review = home.sync().unwrap();
    for (action, entry) in actions(&review) {
        let expected = if entry.ends_with("acme-notes") {
            "remove"
        } else {
            "unchanged"
        };
        assert_eq!(action, expected, "{entry}");
    }
    assert!(
        !fs::read_to_string(codex.join("config.toml"))
            .unwrap()
            .contains("acme-notes")
    );
    assert!(
        home.json(".claude.json")["mcpServers"]
            .get("acme-notes")
            .is_none()
    );
}

/// Readiness reads the current publication: the checkout's own selection when
/// it has one, else the project's, and native entries that went missing.
#[test]
fn agent_readiness_follows_the_current_checkout_publication() {
    use checkout::{Outcome, readiness};
    let source = [
        (".hub/config.yml", "schema_version: 1\n"),
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme-guard}\n",
        ),
    ];
    let project = Project::new(&source).choosing(&["codex"]);
    let checkout = Project::new(&source).choosing(&["claude"]);
    let ready = |kind| readiness(&project.root().path, &checkout.root().path, kind);
    assert_eq!(ready("claude"), Some(Outcome::ProjectReviewRequired));

    // The project's selection without workspace approval decides an
    // unconfigured checkout; kinds it leaves out start without publication.
    project.sync().unwrap();
    assert_eq!(ready("codex"), Some(Outcome::ProjectReviewRequired));
    assert_eq!(ready("claude"), None);

    // Once the checkout is set up, its own selection decides.
    checkout.sync().unwrap();
    assert_eq!(ready("claude"), None);
    assert_eq!(ready("codex"), None);
    fs::remove_file(checkout.temp.path().join(".mcp.json")).unwrap();
    assert_eq!(ready("claude"), Some(Outcome::PublicationFailed));

    // Hub publishes nothing where the project or the checkout has no agent
    // configuration, such as a branch older than the project's `.hub/`.
    let bare = TempDir::new().unwrap();
    assert_eq!(
        readiness(bare.path(), &checkout.root().path, "claude"),
        None
    );
    assert_eq!(readiness(&project.root().path, bare.path(), "codex"), None);
}

/// `hub setup` at the project root, with Hub's built-in server as setup adds
/// it; `approve` also approves future managed checkouts, as a full setup does.
fn setup_root(project: &Project, approve: bool) {
    let mut plan = root_plan(project);
    if approve {
        plan.approve_workspaces().unwrap();
    }
    plan.apply(&project.environment()).unwrap();
}

/// The review `setup_root` applies, without approving checkouts.
fn root_plan(project: &Project) -> Plan {
    let mut snapshot = Snapshot::capture(&project.root()).unwrap().with_hub();
    snapshot.agents.clone_from(&project.agents);
    let effective = resolve::resolve(snapshot).unwrap();
    plan(
        &effective,
        &Selection::default(),
        false,
        &project.environment(),
    )
    .unwrap()
}

/// Publication at the creation of `checkout`, after creation seeded it.
fn create_checkout(project: &Project, checkout: &Project) -> Option<checkout::Outcome> {
    create_checkout_setup(project, checkout).map(|setup| setup.outcome)
}

/// [`create_checkout`] with the recorded reason.
fn create_checkout_setup(project: &Project, checkout: &Project) -> Option<checkout::Setup> {
    let (project, checkout_root) = (project.root().path, checkout.root().path);
    crate::integrations::agent_config::sources::seed_checkout(&project, &checkout_root).unwrap();
    checkout::configure_with(&project, &checkout_root, checkout::Coverage::Full, || {
        Ok(checkout.environment())
    })
}

/// An attached worktree gets the Shield integration the project approved, not
/// the project's other servers, and only where that changes no existing file.
#[test]
fn an_attached_worktree_receives_only_the_approved_shield_integration() {
    const SHIELD: (&str, &str) = (
        ".hub/mcp/shield.yml",
        "schema_version: 1\nconnection: {transport: stdio, command: shield, args: [mcp, serve]}\nhooks:\n  - agents: [claude]\n    events: [pre_tool_use]\n    command: '{command} hook --agent {agent}'\n",
    );
    // Shield's setup pins its executable in the private layer, which Git
    // doesn't carry into a worktree.
    const PIN: (&str, &str) = (
        ".hub/local/mcp/shield.yml",
        "schema_version: 1\nconnection: {transport: stdio, command: /opt/acme/shield, args: [mcp, serve]}\n",
    );
    let sources = [CONFIG, GUARD, SHIELD];
    let project = Project::new(&[CONFIG, GUARD, SHIELD, PIN]).choosing(&["claude"]);
    let configure = |worktree: &Project| {
        checkout::configure_with(
            &project.root().path,
            &worktree.root().path,
            checkout::Coverage::Shield,
            || Ok(worktree.environment()),
        )
        .unwrap()
        .outcome
    };

    // A project that approved nothing for new workspaces shares nothing.
    setup_root(&project, false);
    let worktree = Project::new(&sources);
    assert_eq!(
        configure(&worktree),
        checkout::Outcome::ProjectReviewRequired
    );
    assert!(!worktree.root().path.join(".mcp.json").exists());

    setup_root(&project, true);
    assert_eq!(configure(&worktree), checkout::Outcome::Configured);
    let servers = worktree.json(".mcp.json")["mcpServers"].clone();
    assert_eq!(
        servers.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["shield"]
    );
    assert!(
        worktree
            .read(CLAUDE_LOCAL)
            .contains("'/opt/acme/shield' hook --agent claude")
    );

    // Its own setup is now recorded, so attaching it again changes nothing.
    fs::remove_file(worktree.root().path.join(".mcp.json")).unwrap();
    assert_eq!(
        configure(&worktree),
        checkout::Outcome::CheckoutReviewRequired
    );
    assert!(!worktree.root().path.join(".mcp.json").exists());

    // A native file the user already has there is never edited.
    let edited = Project::new(&sources);
    edited.edit(CLAUDE_LOCAL, r#"{"model":"opus"}"#);
    assert_eq!(
        configure(&edited),
        checkout::Outcome::CheckoutReviewRequired
    );
    assert_eq!(edited.read(CLAUDE_LOCAL), r#"{"model":"opus"}"#);
    assert!(!edited.root().path.join(".mcp.json").exists());
}

#[test]
fn configure_for_agent_adds_newly_project_approved_agy_without_overwriting_choices() {
    const SHIELD: (&str, &str) = (
        ".hub/mcp/shield.yml",
        "schema_version: 1\nconnection: {transport: stdio, command: shield, args: [mcp, serve]}\nhooks:\n  - agents: [claude]\n    events: [pre_tool_use]\n    matcher: '.*'\n    command: '{command} hook --agent {agent}'\n  - name: shield-project-enforcement\n    agents: [agy]\n    events: [pre_tool_use]\n    matcher: '*'\n    command: '{command} hook --agent {agent}'\n",
    );
    let config = (
        ".hub/config.yml",
        "schema_version: 1\npermissions: {authority: shield}\n",
    );
    let project = Project::new(&[config, SHIELD]).choosing(&["claude", "codex"]);
    setup_root(&project, true);
    let checkout = Project::new(&[config, SHIELD]);
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(checkout::Outcome::Configured)
    );
    assert!(!checkout.root().path.join(".agents/hooks.json").exists());
    assert_eq!(
        checkout::readiness(&project.root().path, &checkout.root().path, "agy"),
        None
    );

    // Later, the main project approves `agy` for workspaces too.
    let project = project.choosing(&["claude", "codex", "agy"]);
    setup_root(&project, true);
    assert_eq!(
        checkout::readiness(&project.root().path, &checkout.root().path, "agy"),
        Some(checkout::Outcome::CheckoutReviewRequired)
    );
    let claude_before = checkout.read(".mcp.json");
    let codex_before = checkout.read(".codex/config.toml");
    let added = checkout::configure_with(
        &project.root().path,
        &checkout.root().path,
        checkout::Coverage::Agent("agy"),
        || Ok(checkout.environment()),
    )
    .unwrap();
    assert_eq!(added.outcome, checkout::Outcome::Configured);
    assert!(checkout.root().path.join(".agents/hooks.json").exists());
    assert!(
        checkout
            .root()
            .path
            .join(".agents/mcp_config.json")
            .exists()
    );
    assert_eq!(checkout.read(".mcp.json"), claude_before);
    assert_eq!(checkout.read(".codex/config.toml"), codex_before);
    assert_eq!(
        checkout::readiness(&project.root().path, &checkout.root().path, "agy"),
        None
    );
    #[cfg(target_os = "macos")]
    assert_eq!(
        checkout::shield_publication(&checkout.root().path, "agy").unwrap(),
        checkout::ShieldPublication::Published
    );

    // A checkout with an existing unowned `.agents/hooks.json` is never overwritten.
    let guarded = Project::new(&[config, SHIELD]);
    let old_project = Project::new(&[config, SHIELD]).choosing(&["claude"]);
    setup_root(&old_project, true);
    assert_eq!(
        create_checkout(&old_project, &guarded),
        Some(checkout::Outcome::Configured)
    );
    guarded.edit(".agents/hooks.json", "{\"custom\": true}\n");
    let refused = checkout::configure_with(
        &project.root().path,
        &guarded.root().path,
        checkout::Coverage::Agent("agy"),
        || Ok(guarded.environment()),
    )
    .unwrap();
    assert_eq!(refused.outcome, checkout::Outcome::CheckoutReviewRequired);
    assert_eq!(guarded.read(".agents/hooks.json"), "{\"custom\": true}\n");
    assert!(!guarded.root().path.join(".agents/mcp_config.json").exists());

    // An explicit empty agent selection (deliberate opt-out) is preserved.
    let opted_out = Project::new(&[config, SHIELD]);
    let receipts = state::Receipts {
        schema_version: 1,
        next_sequence: 1,
        ..state::Receipts::default()
    };
    state::save_receipts(&opted_out.root(), &receipts).unwrap();
    assert_eq!(
        checkout::readiness(&project.root().path, &opted_out.root().path, "agy"),
        None
    );
    let skipped = checkout::configure_with(
        &project.root().path,
        &opted_out.root().path,
        checkout::Coverage::Agent("agy"),
        || Ok(opted_out.environment()),
    )
    .unwrap();
    assert_eq!(skipped.outcome, checkout::Outcome::CheckoutReviewRequired);
    assert!(!opted_out.root().path.join(".agents/hooks.json").exists());
}

#[cfg(target_os = "macos")]
fn before_builtin_trace_hooks(project: &Project) {
    let (_, mut receipts) = state::receipts(&project.root()).unwrap();
    let before = receipts.entries.len();
    receipts
        .entries
        .retain(|_, receipt| !projection::is_builtin_trace_hook(receipt));
    assert!(receipts.entries.len() < before);
    receipts.workspace_approval = Some(receipts.workspace_digest().unwrap());
    state::save_receipts(&project.root(), &receipts).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn an_approved_project_before_trace_hooks_still_configures_new_checkouts() {
    let project = Project::new(&[CONFIG, GUARD]).choosing(&["claude", "codex"]);
    setup_root(&project, true);
    before_builtin_trace_hooks(&project);
    let approved = state::receipts(&project.root()).unwrap().0;
    let checkout = Project::new(&[CONFIG, GUARD]);
    assert_eq!(
        create_checkout_setup(&project, &checkout),
        Some(checkout::Outcome::Configured.into())
    );
    assert_eq!(
        state::receipts(&project.root()).unwrap().0,
        approved,
        "checkout creation must not rewrite the project's review"
    );
    let (_, receipts) = state::receipts(&checkout.root()).unwrap();
    assert_eq!(
        receipts
            .entries
            .values()
            .filter(|receipt| projection::is_builtin_trace_hook(receipt))
            .count(),
        18
    );
}

#[cfg(target_os = "macos")]
#[test]
fn trace_hook_upkeep_does_not_approve_a_changed_hub_connection() {
    let project = Project::new(&[CONFIG]).choosing(&["claude", "codex"]);
    setup_root(&project, true);
    before_builtin_trace_hooks(&project);
    let checkout = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/hub.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme-other}\n",
        ),
    ]);
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(checkout::Outcome::CheckoutReviewRequired)
    );
    assert!(!checkout.root().path.join(".mcp.json").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn trace_hook_upkeep_does_not_approve_definition_supplied_hooks() {
    let project = Project::new(&[CONFIG, GUARD]).choosing(&["claude"]);
    setup_root(&project, true);
    before_builtin_trace_hooks(&project);
    let checkout = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection: {transport: stdio, command: acme-guard}\nhooks:\n  - agents: [claude]\n    events: [user_prompt_submit]\n    command: acme-new-hook\n",
        ),
    ]);
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(checkout::Outcome::CheckoutReviewRequired)
    );
    let servers = checkout.json(".mcp.json");
    assert_eq!(servers["mcpServers"]["hub"]["command"], "hub");
    assert!(servers["mcpServers"].get("acme").is_none());
    assert!(!checkout.read(CLAUDE_LOCAL).contains("acme-new-hook"));
}

const GUARD: (&str, &str) = (
    ".hub/mcp/acme.yml",
    "schema_version: 1\nconnection: {transport: stdio, command: acme-guard}\n",
);
const NOTES: (&str, &str) = (
    ".hub/mcp/acme-notes.yml",
    "schema_version: 1\nconnection: {transport: stdio, command: acme-notes}\n",
);

/// The receipt ID of the Claude connection approval for `alias`.
fn approval_id(alias: &str) -> String {
    format!("{CLAUDE_LOCAL}|{APPROVED_CONNECTIONS}|{alias}|list")
}

/// A project whose developer approved `acme` in Claude Code before setup,
/// with an unrelated native approval Hub registers nothing for.
fn manually_approved_project() -> Project {
    let project = Project::new(&[CONFIG, GUARD, NOTES]).choosing(&["claude"]);
    project.edit(
        CLAUDE_LOCAL,
        r#"{"enabledMcpjsonServers":["acme","unrelated"]}"#,
    );
    project
}

#[test]
fn fresh_checkout_receives_a_reviewed_approval_a_manual_item_already_satisfied() {
    let project = manually_approved_project();
    setup_root(&project, true);
    let (_, receipts) = state::receipts(&project.root()).unwrap();
    assert!(receipts.entries[&approval_id("acme")].preexisting);
    assert!(!receipts.entries[&approval_id("acme-notes")].preexisting);
    assert!(!receipts.entries.contains_key(&approval_id("unrelated")));
    // Status lists only what Hub owns: the registration, not the approval.
    let status = status(&project.root()).unwrap();
    let listed = |destination: &str| {
        status["owned_entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["alias"] == "acme" && entry["destination"] == destination)
    };
    assert!(listed(".mcp.json"));
    assert!(!listed(CLAUDE_LOCAL));
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme", "unrelated", "acme-notes", "hub"])
    );
    // Setup again changes nothing and keeps the record.
    let repeat = root_plan(&project);
    assert!(!repeat.changes());
    assert!(!repeat.requires_confirmation());

    let checkout = Project::new(&[CONFIG, GUARD, NOTES]);
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(checkout::Outcome::Configured)
    );
    assert!(checkout.json(".mcp.json")["mcpServers"]["acme"].is_object());
    // Only aliases Hub registers, and the checkout owns them.
    assert_eq!(
        checkout.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme", "acme-notes", "hub"])
    );
    let (_, published) = state::receipts(&checkout.root()).unwrap();
    assert!(!published.entries[&approval_id("acme")].preexisting);
}

#[test]
fn withdrawal_leaves_the_manual_item_a_preexisting_approval_records() {
    let project = manually_approved_project();
    setup_root(&project, true);

    // Withdrawing the registration forgets the record; the item stays.
    project.edit(
        GUARD.0,
        "schema_version: 1\nenabled: false\nconnection: {transport: stdio, command: acme-guard}\n",
    );
    setup_root(&project, false);
    assert!(
        project.json(".mcp.json")["mcpServers"]
            .get("acme")
            .is_none()
    );
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme", "unrelated", "acme-notes", "hub"])
    );
    let (_, receipts) = state::receipts(&project.root()).unwrap();
    assert!(!receipts.entries.contains_key(&approval_id("acme")));

    // Publishing it again records it again; removing all setup still
    // withdraws only what Hub wrote.
    project.edit(GUARD.0, GUARD.1);
    setup_root(&project, false);
    let (_, receipts) = state::receipts(&project.root()).unwrap();
    assert!(receipts.entries[&approval_id("acme")].preexisting);
    let effective = resolve::resolve(Snapshot::capture(&project.root()).unwrap()).unwrap();
    removal(&effective, &project.environment())
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme", "unrelated"])
    );
}

#[test]
fn a_removed_manual_item_is_not_restored_without_review() {
    let project = manually_approved_project();
    setup_root(&project, true);
    let mut settings = project.json(CLAUDE_LOCAL);
    let hooks = settings["hooks"].clone();
    settings[APPROVED_CONNECTIONS] = json!(["unrelated", "acme-notes", "hub"]);
    project.edit(CLAUDE_LOCAL, &settings.to_string());
    // Hub doesn't own the item, so its absence is no conflict: adding it is
    // a new approval for the developer to review.
    let candidate = root_plan(&project);
    assert!(candidate.requires_confirmation());
    assert_eq!(candidate.review()["hooks_changed"], false);
    assert!(
        actions(&candidate.review()).contains(&("add".into(), format!("{CLAUDE_LOCAL}:acme"))),
        "{}",
        candidate.review()
    );
    candidate.apply(&project.environment()).unwrap();
    assert_eq!(project.json(CLAUDE_LOCAL)["hooks"], hooks);
    let (_, receipts) = state::receipts(&project.root()).unwrap();
    assert!(!receipts.entries[&approval_id("acme")].preexisting);
}

#[test]
fn a_rejection_still_suppresses_a_preexisting_approval_in_checkouts() {
    let project = manually_approved_project();
    setup_root(&project, true);

    // The developer's Claude user settings reject the alias.
    let home = TempDir::new().unwrap();
    write(
        home.path(),
        &[("settings.json", r#"{"disabledMcpjsonServers":["acme"]}"#)],
    );
    let mut checkout = Project::new(&[CONFIG, GUARD, NOTES]);
    checkout
        .agent_homes
        .insert("claude".into(), home.path().canonicalize().unwrap());
    // The checkout leaves out the approval it rejects, recorded or derived.
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(checkout::Outcome::Configured)
    );
    assert_eq!(
        checkout.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme-notes", "hub"])
    );

    // A rejection in the project records no preexisting approval at all.
    let rejected = manually_approved_project();
    rejected.edit(
        ".claude/settings.json",
        r#"{"disabledMcpjsonServers":["acme"]}"#,
    );
    setup_root(&rejected, true);
    let (_, receipts) = state::receipts(&rejected.root()).unwrap();
    assert!(!receipts.entries.contains_key(&approval_id("acme")));
    let checkout = Project::new(&[CONFIG, GUARD, NOTES]);
    assert_eq!(
        create_checkout(&rejected, &checkout),
        Some(checkout::Outcome::Configured)
    );
    assert_eq!(
        checkout.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme-notes", "hub"])
    );
}

/// A preexisting approval stands for the developer's own item: once they
/// remove or reject it in the project, new checkouts no longer receive it,
/// before setup runs again.
#[test]
fn a_revoked_manual_item_stops_authorizing_new_checkouts() {
    for settings in [
        r#"{"enabledMcpjsonServers":["unrelated","acme-notes","hub"]}"#,
        r#"{"enabledMcpjsonServers":["acme","unrelated","acme-notes","hub"],"disabledMcpjsonServers":["acme"]}"#,
    ] {
        let project = manually_approved_project();
        setup_root(&project, true);
        project.edit(CLAUDE_LOCAL, settings);
        let checkout = Project::new(&[CONFIG, GUARD, NOTES]);
        assert_eq!(
            create_checkout(&project, &checkout),
            Some(checkout::Outcome::Configured)
        );
        assert_eq!(
            checkout.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
            json!(["acme-notes", "hub"]),
            "{settings}"
        );
    }
}

/// Receipts written before Hub recorded preexisting approvals hold no record
/// for them. Workspace creation derives it without writing the project, and
/// the next setup records it without another review.
#[test]
fn receipts_without_preexisting_approvals_upgrade_on_the_next_publication() {
    use checkout::Outcome;
    const PATH: &str = ".hub/local/agent-config/receipts.json";
    let project = manually_approved_project();
    setup_root(&project, true);
    let mut stored = project.json(PATH);
    let entries = stored["entries"].as_object_mut().unwrap();
    assert_eq!(entries[&approval_id("acme")]["preexisting"], true);
    entries.remove(&approval_id("acme"));
    project.edit(PATH, &serde_json::to_string_pretty(&stored).unwrap());
    let legacy = project.read(PATH);
    assert!(!legacy.contains("preexisting"));

    let checkout = Project::new(&[CONFIG, GUARD, NOTES]);
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(Outcome::Configured)
    );
    assert_eq!(
        checkout.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme", "acme-notes", "hub"])
    );
    assert_eq!(project.read(PATH), legacy);

    // A publication outside the root review records it and keeps the
    // project's approval for new checkouts.
    let candidate = root_plan(&project);
    assert!(!candidate.requires_confirmation());
    candidate.apply(&project.environment()).unwrap();
    let (_, receipts) = state::receipts(&project.root()).unwrap();
    assert!(receipts.entries[&approval_id("acme")].preexisting);
    assert!(receipts.approves_workspaces().unwrap());
    let checkout = Project::new(&[CONFIG, GUARD, NOTES]);
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(Outcome::Configured)
    );
    assert_eq!(
        checkout.json(CLAUDE_LOCAL)[APPROVED_CONNECTIONS],
        json!(["acme", "acme-notes", "hub"])
    );
}

/// A publication outside the root review that leaves the reviewed content as
/// it was keeps the approval; a material change still needs the root review.
#[test]
fn bookkeeping_only_republication_keeps_the_workspace_approval() {
    use checkout::Outcome;
    let project = Project::new(&[CONFIG, GUARD, NOTES]);
    setup_root(&project, true);
    assert_eq!(
        create_checkout(&project, &Project::new(&[CONFIG, GUARD, NOTES])),
        Some(Outcome::Configured)
    );

    // Withdrawing a server and publishing it again rewrites its receipt under
    // a new operation; nothing a person reviews changed.
    project.edit(
        NOTES.0,
        "schema_version: 1\nenabled: false\nconnection: {transport: stdio, command: acme-notes}\n",
    );
    setup_root(&project, false);
    project.edit(NOTES.0, NOTES.1);
    setup_root(&project, false);
    assert_eq!(
        create_checkout(&project, &Project::new(&[CONFIG, GUARD, NOTES])),
        Some(Outcome::Configured)
    );

    let changed = (
        GUARD.0,
        "schema_version: 1\nconnection: {transport: stdio, command: other-guard}\n",
    );
    project.edit(changed.0, changed.1);
    setup_root(&project, false);
    assert_eq!(
        create_checkout(&project, &Project::new(&[CONFIG, changed, NOTES])),
        Some(Outcome::ProjectReviewRequired)
    );
}

/// Records the project's approval as Hub 0.68.0 did: the digest of the
/// complete receipts, bookkeeping included.
fn with_legacy_approval(project: &Project) {
    const PATH: &str = ".hub/local/agent-config/receipts.json";
    let (_, receipts) = state::receipts(&project.root()).unwrap();
    let complete = serde_json::to_vec(&(&receipts.agents, &receipts.entries)).unwrap();
    let mut stored = project.json(PATH);
    stored["workspace_approval"] = json!(crate::interface::hash::digest(&complete));
    project.edit(PATH, &stored.to_string());
}

/// An approval in the earlier form keeps working, and the next root
/// publication converts it to the content it approved, so withdrawing a
/// server and publishing it again unchanged keeps new checkouts set up.
#[test]
fn a_legacy_workspace_approval_converts_on_the_next_publication() {
    use checkout::Outcome;
    let files = [CONFIG, GUARD, NOTES];
    let project = Project::new(&files);
    setup_root(&project, true);
    with_legacy_approval(&project);
    assert_eq!(
        create_checkout(&project, &Project::new(&files)),
        Some(Outcome::Configured)
    );

    project.edit(
        NOTES.0,
        "schema_version: 1\nenabled: false\nconnection: {transport: stdio, command: acme-notes}\n",
    );
    setup_root(&project, false);
    assert_eq!(
        create_checkout(&project, &Project::new(&[CONFIG, GUARD])),
        Some(Outcome::ProjectReviewRequired)
    );
    project.edit(NOTES.0, NOTES.1);
    setup_root(&project, false);
    assert_eq!(
        create_checkout(&project, &Project::new(&files)),
        Some(Outcome::Configured)
    );

    // A changed connection still needs the root review.
    let changed = (
        GUARD.0,
        "schema_version: 1\nconnection: {transport: stdio, command: other-guard}\n",
    );
    project.edit(changed.0, changed.1);
    setup_root(&project, false);
    assert_eq!(
        create_checkout(&project, &Project::new(&[CONFIG, changed, NOTES])),
        Some(Outcome::ProjectReviewRequired)
    );
}

/// A Hub-held login with an approved tool routes through a grant locator
/// naming the checkout's own receipts; the project's review covers it.
#[test]
fn a_checkout_publishes_the_projects_reviewed_hub_login_grant() {
    use checkout::Outcome;
    let files = [
        CONFIG,
        (
            ".hub/mcp/acme.yml",
            "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\npermissions:\n  tools: {echo: allow}\n",
        ),
    ];
    let project = Project::new(&files).choosing(&["codex"]);
    project.record_catalog("acme", &["echo"]);
    setup_root(&project, true);
    let checkout = Project::new(&files);
    checkout.link_to(&project);
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(Outcome::Configured)
    );
    assert!(
        checkout
            .read(".codex/config.toml")
            .contains("[mcp_servers.acme]")
    );

    // A checkout whose own definition decides its tools differently needs
    // its own review.
    let other = (
        files[1].0,
        "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\npermissions:\n  tools: {echo: ask}\n",
    );
    let checkout = Project::new(&[CONFIG, other]);
    checkout.link_to(&project);
    let setup = create_checkout_setup(&project, &checkout).unwrap();
    assert_eq!(setup.outcome, Outcome::CheckoutReviewRequired);
    // The reason names the integration, agent, tool and both modes, and
    // nothing about the connection.
    let reason = setup.reason.unwrap();
    assert_eq!(
        reason,
        checkout::Reason::EntryDiffers {
            integration: "acme".into(),
            agents: vec!["codex".into()],
            path: ".codex/config.toml".into(),
            tool: Some("echo".into()),
            approved_mode: Some("allow".into()),
            proposed_mode: Some("ask".into()),
        }
    );
    let shown = format!("{} {}", json!(reason), reason.message());
    assert!(!shown.contains("example.com"), "{shown}");
    assert!(!shown.contains("oauth"), "{shown}");
}

/// A project that asks before a Claude Code tool and a checkout whose own
/// definition allows it: the reason pairs the two permission rules.
#[test]
fn a_claude_permission_mode_difference_names_the_tool_and_both_modes() {
    use checkout::{Outcome, Reason};
    let definition = |mode: &str| {
        format!(
            "schema_version: 1\nconnection: {{transport: stdio, command: acme-guard}}\npermissions:\n  tools: {{echo: {mode}}}\n"
        )
    };
    let (ask, allow) = (definition("ask"), definition("allow"));
    let project = Project::new(&[CONFIG, (GUARD.0, &ask)]).choosing(&["claude"]);
    setup_root(&project, true);
    let checkout = Project::new(&[CONFIG, (GUARD.0, &allow)]);
    let setup = create_checkout_setup(&project, &checkout).unwrap();
    assert_eq!(setup.outcome, Outcome::CheckoutReviewRequired);
    let reason = setup.reason.unwrap();
    let Reason::EntryDiffers {
        integration,
        agents,
        path,
        tool,
        approved_mode,
        proposed_mode,
    } = &reason
    else {
        panic!("{reason:?}");
    };
    assert_eq!(integration, "acme");
    assert_eq!(agents, &["claude"]);
    assert!(path.starts_with(".claude/"), "{path}");
    assert!(tool.as_deref().is_some_and(|tool| tool.contains("echo")));
    assert_eq!(approved_mode.as_deref(), Some("ask"));
    assert_eq!(proposed_mode.as_deref(), Some("allow"));
    let shown = format!("{} {}", json!(reason), reason.message());
    assert!(!shown.contains("acme-guard"), "{shown}");
    // Keep Hub, never the widened tool permission.
    let (_, receipts) = state::receipts(&checkout.root()).unwrap();
    assert!(!receipts.entries.is_empty());
    assert!(receipts.entries.values().all(|entry| entry.server == "hub"));
}

/// Each project-side refusal records why, pointing at the project root.
#[test]
fn project_review_reasons_say_whether_approval_is_missing_or_stale() {
    use checkout::{Outcome, Reason, Setup};
    let files = [CONFIG, GUARD];
    let project = Project::new(&files);
    setup_root(&project, false);
    assert_eq!(
        create_checkout_setup(&project, &Project::new(&files)),
        Some(Setup {
            outcome: Outcome::ProjectReviewRequired,
            reason: Some(Reason::ProjectNotApproved),
        })
    );
    setup_root(&project, true);
    assert_eq!(
        create_checkout_setup(&project, &Project::new(&files)),
        Some(Setup {
            outcome: Outcome::Configured,
            reason: None,
        })
    );
}

/// A new checkout of `files` whose native agent files already hold what
/// `project` published, as when those files are tracked in the repository.
fn prepopulated_checkout(project: &Project, files: &[(&str, &str)]) -> Project {
    let checkout = Project::new(files);
    let (_, receipts) = state::receipts(&project.root()).unwrap();
    let destinations: BTreeSet<_> = receipts
        .entries
        .values()
        .map(|receipt| receipt.destination.as_str())
        .collect();
    for destination in destinations {
        checkout.edit(destination, &project.read(destination));
    }
    checkout
}

#[test]
fn a_checkout_already_holding_the_approved_values_is_configured_and_owns_them() {
    use checkout::Outcome;
    let files = [CONFIG, GUARD, NOTES];
    let project = Project::new(&files);
    setup_root(&project, true);
    let checkout = prepopulated_checkout(&project, &files);
    let native =
        [".mcp.json", CLAUDE_LOCAL, ".codex/config.toml"].map(|path| (path, checkout.read(path)));
    assert!(native.iter().all(|(_, text)| !text.is_empty()));

    // Ordinary setup (`Purpose::Setup`, here in a standalone root holding the
    // same files) still asks before taking ownership.
    let main = prepopulated_checkout(&project, &files);
    let review = root_plan(&main).review();
    assert!(
        actions(&review)
            .iter()
            .any(|(action, _)| action == "exact_match_unowned"),
        "{review}"
    );

    assert_eq!(
        create_checkout(&project, &checkout),
        Some(Outcome::Configured)
    );
    for (path, text) in &native {
        assert_eq!(&checkout.read(path), text, "{path}");
    }
    // The checkout owns each entry as its own publication would have.
    let (_, approved) = state::receipts(&project.root()).unwrap();
    let (_, published) = state::receipts(&checkout.root()).unwrap();
    assert!(approved.matches_checkout(&published));
    assert!(
        published
            .entries
            .values()
            .all(|receipt| !receipt.preexisting)
    );
    let fresh = Project::new(&files);
    assert_eq!(create_checkout(&project, &fresh), Some(Outcome::Configured));
    let (_, expected) = state::receipts(&fresh.root()).unwrap();
    assert!(expected.matches_checkout(&published));
    assert_eq!(
        checkout::readiness(&project.root().path, &checkout.root().path, "claude"),
        None
    );
    assert_eq!(
        checkout::readiness(&project.root().path, &checkout.root().path, "codex"),
        None
    );

    // Setup there afterwards has nothing to change.
    let repeat = root_plan(&checkout);
    assert!(!repeat.changes(), "{}", repeat.review());
    assert!(!repeat.requires_confirmation());
}

#[test]
fn a_checkout_holding_a_different_value_still_needs_review() {
    use checkout::Outcome;
    let files = [CONFIG, GUARD, NOTES];
    let project = Project::new(&files);
    setup_root(&project, true);
    let checkout = prepopulated_checkout(&project, &files);
    let mut servers = checkout.json(".mcp.json");
    servers["mcpServers"]["acme"]["command"] = json!("other-guard");
    checkout.edit(".mcp.json", &servers.to_string());
    let before =
        [".mcp.json", CLAUDE_LOCAL, ".codex/config.toml"].map(|path| (path, checkout.read(path)));

    assert_eq!(
        create_checkout(&project, &checkout),
        Some(Outcome::CheckoutReviewRequired)
    );
    for (path, text) in &before {
        assert_eq!(&checkout.read(path), text, "{path}");
    }
    let (_, receipts) = state::receipts(&checkout.root()).unwrap();
    assert!(
        !receipts
            .entries
            .values()
            .any(|entry| entry.server == "acme")
    );
}

/// An approval the project found already present stays the author's in the
/// checkout too: the checkout records it as preexisting, as before.
#[test]
fn a_checkout_does_not_take_ownership_of_a_preexisting_approval() {
    use checkout::Outcome;
    let project = manually_approved_project();
    setup_root(&project, true);
    let checkout = prepopulated_checkout(&project, &[CONFIG, GUARD, NOTES]);
    checkout.edit(
        CLAUDE_LOCAL,
        r#"{"enabledMcpjsonServers":["acme","acme-notes","hub"]}"#,
    );
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(Outcome::Configured)
    );
    let (_, published) = state::receipts(&checkout.root()).unwrap();
    assert!(published.entries[&approval_id("acme")].preexisting);
    assert!(!published.entries[&approval_id("acme-notes")].preexisting);
    assert!(
        published
            .owned()
            .any(|receipt| receipt.alias == "acme" && receipt.destination == ".mcp.json")
    );
}

const NO_ATTRIBUTION: (&str, &str) = (
    ".hub/config.yml",
    "schema_version: 1\nattribution: {commit: false, pr: false}\n",
);

/// The review's action for Claude Code's `attribution.<kind>`, if listed.
fn attribution_action(review: &Value, kind: &str) -> Option<String> {
    actions(review)
        .into_iter()
        .find(|(_, entry)| *entry == format!("{CLAUDE_LOCAL}:{kind}"))
        .map(|(action, _)| action)
}

#[test]
fn disabled_attribution_publishes_empty_claude_settings_and_repeats_quietly() {
    let project = Project::new(&[
        NO_ATTRIBUTION,
        (".hub/mcp/acme.yml", STDIO_SERVER),
        (CLAUDE_LOCAL, r#"{"permissions":{"ask":["Read"]}}"#),
    ]);
    let candidate = project.plan(&Selection::default(), false).unwrap();
    let review = candidate.review();
    for kind in ["commit", "pr"] {
        assert_eq!(attribution_action(&review, kind).as_deref(), Some("add"));
    }
    assert!(
        review["files"]
            .as_array()
            .unwrap()
            .contains(&json!(CLAUDE_LOCAL)),
        "{review}"
    );
    candidate.apply(&project.environment()).unwrap();
    let settings = project.json(CLAUDE_LOCAL);
    assert_eq!(settings["attribution"], json!({"commit": "", "pr": ""}));
    assert_eq!(settings["permissions"], json!({"ask": ["Read"]}));
    // Codex has no such setting.
    assert!(!project.read(".codex/config.toml").contains("attribution"));

    let repeat = project.plan(&Selection::default(), false).unwrap();
    assert!(!repeat.changes(), "{}", repeat.review());
    assert!(!repeat.requires_confirmation());
    for kind in ["commit", "pr"] {
        assert_eq!(
            attribution_action(&repeat.review(), kind).as_deref(),
            Some("unchanged")
        );
    }
}

#[test]
fn enabling_attribution_withdraws_only_hubs_empty_value_and_keeps_custom_text() {
    let project =
        Project::new(&[NO_ATTRIBUTION, (".hub/mcp/acme.yml", STDIO_SERVER)]).choosing(&["claude"]);
    project.sync().unwrap();
    // The developer writes their own pull request footer over Hub's value.
    let mut settings = project.json(CLAUDE_LOCAL);
    settings["attribution"]["pr"] = json!("Reviewed by Acme");
    project.edit(CLAUDE_LOCAL, &settings.to_string());
    project.edit(CONFIG.0, "schema_version: 1\nattribution: {pr: false}\n");

    let candidate = project.plan(&Selection::default(), false).unwrap();
    let review = candidate.review();
    assert_eq!(
        attribution_action(&review, "commit").as_deref(),
        Some("remove")
    );
    assert_eq!(attribution_action(&review, "pr").as_deref(), Some("forget"));
    assert!(
        review["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("attribution.pr")),
        "{review}"
    );
    candidate.apply(&project.environment()).unwrap();
    assert_eq!(
        project.json(CLAUDE_LOCAL)["attribution"],
        json!({"pr": "Reviewed by Acme"})
    );
    let (_, receipts) = state::receipts(&project.root()).unwrap();
    assert!(
        receipts
            .entries
            .values()
            .all(|receipt| receipt.server != projection::ATTRIBUTION)
    );

    // Custom text stays without a receipt, a conflict or a change.
    let repeat = project.plan(&Selection::default(), false).unwrap();
    assert!(!repeat.changes(), "{}", repeat.review());
    assert_eq!(attribution_action(&repeat.review(), "pr"), None);
    assert_eq!(
        project.json(CLAUDE_LOCAL)["attribution"],
        json!({"pr": "Reviewed by Acme"})
    );
}

#[test]
fn custom_attribution_text_is_never_replaced_and_codex_only_setup_writes_none() {
    let project = Project::new(&[
        NO_ATTRIBUTION,
        (".hub/mcp/acme.yml", STDIO_SERVER),
        (
            CLAUDE_LOCAL,
            r#"{"attribution":{"commit":"Acme bot"},"model":"acme"}"#,
        ),
    ])
    .choosing(&["claude"]);
    let review = project.plan(&Selection::default(), false).unwrap().review();
    assert_eq!(attribution_action(&review, "commit"), None);
    assert_eq!(attribution_action(&review, "pr").as_deref(), Some("add"));
    project.sync().unwrap();
    let settings = project.json(CLAUDE_LOCAL);
    assert_eq!(
        settings["attribution"],
        json!({"commit": "Acme bot", "pr": ""})
    );
    assert_eq!(settings["model"], "acme");

    let codex =
        Project::new(&[NO_ATTRIBUTION, (".hub/mcp/acme.yml", STDIO_SERVER)]).choosing(&["codex"]);
    codex.sync().unwrap();
    assert!(!codex.temp.path().join(CLAUDE_LOCAL).exists());
}

#[test]
fn a_new_checkout_receives_the_projects_attribution_setting() {
    let files = [NO_ATTRIBUTION, GUARD];
    let project = Project::new(&files).choosing(&["claude"]);
    setup_root(&project, true);
    assert_eq!(
        project.json(CLAUDE_LOCAL)["attribution"],
        json!({"commit": "", "pr": ""})
    );
    let checkout = Project::new(&files);
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(checkout::Outcome::Configured)
    );
    assert_eq!(
        checkout.json(CLAUDE_LOCAL)["attribution"],
        json!({"commit": "", "pr": ""})
    );
}

#[test]
fn a_new_checkout_receives_attribution_the_project_holds_unowned_or_customized() {
    let files = [NO_ATTRIBUTION, GUARD];
    for root_settings in [
        r#"{"attribution":{"commit":""}}"#,
        r#"{"attribution":{"commit":"Acme bot","pr":"Acme bot"}}"#,
    ] {
        let project = Project::new(&files).choosing(&["claude"]);
        project.edit(CLAUDE_LOCAL, root_settings);
        setup_root(&project, true);
        let checkout = Project::new(&files);
        assert_eq!(
            create_checkout(&project, &checkout),
            Some(checkout::Outcome::Configured),
            "{root_settings}"
        );
        assert_eq!(
            checkout.json(CLAUDE_LOCAL)["attribution"],
            json!({"commit": "", "pr": ""})
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn claude_keeps_reviewed_servers_when_one_connection_changes() {
    let project = Project::new(&[CONFIG, GUARD, NOTES]).choosing(&["claude"]);
    setup_root(&project, true);
    let checkout = Project::new(&[CONFIG, GUARD, NOTES]).choosing(&["claude"]);
    create_checkout(&project, &checkout);
    checkout.edit(GUARD.0, &GUARD.1.replace("acme-guard", "other"));
    root_plan(&checkout).apply(&checkout.environment()).unwrap();
    let servers =
        checkout::claude_reviewed_servers(&project.root().path, &checkout.root().path).unwrap();
    assert!(servers.approved.contains("hub"));
    assert!(servers.approved.contains("acme-notes"));
    assert_eq!(servers.withheld, BTreeSet::from(["acme".to_owned()]));
}

#[cfg(target_os = "macos")]
#[test]
fn claude_keeps_reviewed_servers_when_the_project_approves_a_changed_connection() {
    let project = Project::new(&[CONFIG, GUARD, NOTES]).choosing(&["claude"]);
    setup_root(&project, true);
    let checkout = Project::new(&[CONFIG, GUARD, NOTES]).choosing(&["claude"]);
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(checkout::Outcome::Configured)
    );
    // The project moves one server to a new connection and approves it again,
    // as a later `hub setup` does after the checkout's branch was cut.
    project.edit(GUARD.0, &GUARD.1.replace("acme-guard", "acme-guard-v2"));
    setup_root(&project, true);
    let servers =
        checkout::claude_reviewed_servers(&project.root().path, &checkout.root().path).unwrap();
    assert!(servers.approved.contains("hub"));
    assert!(servers.approved.contains("acme-notes"));
    assert_eq!(servers.withheld, BTreeSet::from(["acme".to_owned()]));
}

#[cfg(target_os = "macos")]
#[test]
fn custom_attribution_in_a_checkout_does_not_withhold_its_claude_servers() {
    let files = [NO_ATTRIBUTION, GUARD];
    let project = Project::new(&files).choosing(&["claude"]);
    setup_root(&project, true);
    let checkout = Project::new(&files).choosing(&["claude"]);
    assert_eq!(
        create_checkout(&project, &checkout),
        Some(checkout::Outcome::Configured)
    );
    let reviewed = || {
        checkout::claude_reviewed_servers(&project.root().path, &checkout.root().path)
            .map(|servers| servers.approved)
    };
    let approved = reviewed().unwrap();
    assert!(approved.contains("acme"));
    let mut settings = checkout.json(CLAUDE_LOCAL);
    settings["attribution"]["pr"] = json!("Reviewed by Acme");
    checkout.edit(CLAUDE_LOCAL, &settings.to_string());
    assert_eq!(reviewed().unwrap(), approved);
    // Setup in the checkout forgets Hub's value there; launches still pass.
    root_plan(&checkout).apply(&checkout.environment()).unwrap();
    assert_eq!(reviewed().unwrap(), approved);
    assert_eq!(
        checkout.json(CLAUDE_LOCAL)["attribution"]["pr"],
        "Reviewed by Acme"
    );
}

#[test]
fn attribution_names_no_server_and_follows_the_selection() {
    let project = Project::new(&[NO_ATTRIBUTION, (".hub/mcp/acme.yml", STDIO_SERVER)]);
    project.sync().unwrap();
    let owned = owned_entries(&project.root()).unwrap();
    assert!(owned.contains(&"claude:acme".to_owned()), "{owned:?}");
    assert!(
        !owned
            .iter()
            .any(|entry| entry == "claude:commit" || entry == "claude:pr"),
        "{owned:?}"
    );

    // Setup narrowed to a server, or to other agents, leaves it alone.
    for selection in [
        Selection {
            agents: Vec::new(),
            servers: vec!["acme".into()],
        },
        Selection {
            agents: vec!["codex".into()],
            servers: Vec::new(),
        },
    ] {
        let review = project.plan(&selection, false).unwrap().review();
        assert_eq!(attribution_action(&review, "commit"), None, "{review}");
    }
    // Dropping Claude Code from the chosen agents withdraws it.
    let project = project.choosing(&["codex"]);
    let review = project.plan(&Selection::default(), false).unwrap().review();
    assert_eq!(
        attribution_action(&review, "commit").as_deref(),
        Some("remove")
    );
}

#[test]
fn a_removed_owned_attribution_value_names_both_ways_forward() {
    let project =
        Project::new(&[NO_ATTRIBUTION, (".hub/mcp/acme.yml", STDIO_SERVER)]).choosing(&["claude"]);
    project.sync().unwrap();
    let mut settings = project.json(CLAUDE_LOCAL);
    settings["attribution"]
        .as_object_mut()
        .unwrap()
        .remove("commit");
    project.edit(CLAUDE_LOCAL, &settings.to_string());
    let Err(Error::OwnershipConflict(message)) = project.plan(&Selection::default(), false) else {
        panic!("expected an ownership conflict");
    };
    assert!(message.contains("attribution.commit"), "{message}");
    assert!(message.contains("--adopt"), "{message}");
    assert!(message.contains("to true"), "{message}");
}

#[test]
fn the_personal_baseline_publishes_attribution_to_claude_user_settings() {
    let mut home =
        Project::new(&[NO_ATTRIBUTION, (".hub/mcp/acme.yml", STDIO_SERVER)]).choosing(&["claude"]);
    home.scope = Scope::User;
    home.sync().unwrap();
    assert_eq!(
        home.json(".claude/settings.json")["attribution"],
        json!({"commit": "", "pr": ""})
    );
}

fn opencode_shield_source(events: &str, plugin: &str) -> String {
    format!(
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: shield\n  args: [mcp, serve, --project, '.', --agent, '{{agent}}']\nhooks:\n  - agents: [opencode]\n    events: [{events}]\n    plugin: {plugin:?}\n"
    )
}

#[test]
fn opencode_v1_plugin_hooks_publish_adopt_and_withdraw() {
    let plugin = "// Acme OpenCode V1 plugin.\nexport default async function acmePlugin() {\n  return {};\n}\n";
    let shield_yml = opencode_shield_source("pre_tool_use, post_tool_use", plugin);
    let user_plugin = "export default async function userPlugin() { return {}; }\n";
    let project = Project::new(&[
        (
            ".hub/config.yml",
            "schema_version: 1\npermissions:\n  authority: shield\n",
        ),
        (".hub/mcp/shield.yml", &shield_yml),
        (
            "opencode.json",
            "{\"mcp\":{\"acme\":{\"type\":\"remote\",\"url\":\"https://example.com/mcp\"}}}",
        ),
        (".opencode/plugins/user.js", user_plugin),
    ])
    .choosing(&["opencode"]);

    // Adding an OpenCode plugin requires confirmation and suppresses the MCP-only warning.
    let plan = project.plan(&Selection::default(), false).unwrap();
    let review = plan.review();
    assert_eq!(review["hooks_changed"], true, "{review}");
    assert!(plan.requires_confirmation(), "{review}");
    assert!(
        !review["enforcement_notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|notice| notice
                .as_str()
                .is_some_and(|text| text.contains("MCP access alone"))),
        "{review}"
    );
    plan.apply(&project.environment()).unwrap();
    assert_eq!(project.read(".opencode/plugins/shield.js"), plugin);
    assert_eq!(project.read(".opencode/plugins/user.js"), user_plugin);
    assert_eq!(
        project.json("opencode.json")["mcp"]["shield"]["command"][6],
        "opencode"
    );
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );

    // External edit is an ownership conflict; external deletion is OwnedHooksRemoved.
    project.edit(".opencode/plugins/shield.js", "// edited\n");
    assert!(matches!(
        project.plan(&Selection::default(), false),
        Err(Error::OwnershipConflict(_))
    ));
    fs::remove_file(project.temp.path().join(".opencode/plugins/shield.js")).unwrap();
    assert!(matches!(
        project.plan(&Selection::default(), false),
        Err(Error::OwnedHooksRemoved { .. })
    ));
    project
        .plan(&Selection::default(), true)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert_eq!(project.read(".opencode/plugins/shield.js"), plugin);

    // Withdrawal deletes only Hub's plugin and leaves unrelated plugins intact.
    let effective = resolve::resolve(Snapshot::capture(&project.root()).unwrap()).unwrap();
    let remove = removal(&effective, &project.environment()).unwrap();
    assert_eq!(remove.review()["hooks_changed"], true);
    remove.apply(&project.environment()).unwrap();
    assert!(
        !project
            .temp
            .path()
            .join(".opencode/plugins/shield.js")
            .exists()
    );
    assert_eq!(project.read(".opencode/plugins/user.js"), user_plugin);
    assert!(project.json("opencode.json")["mcp"]["acme"].is_object());
    assert!(project.json("opencode.json")["mcp"].get("shield").is_none());

    // Adopting an existing exact-match plugin succeeds with --adopt.
    project.edit(".opencode/plugins/shield.js", plugin);
    let exact = project.plan(&Selection::default(), false).unwrap();
    assert!(
        exact.review()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| {
                e["destination"] == ".opencode/plugins/shield.js"
                    && e["action"] == "exact_match_unowned"
            })
    );
    project
        .plan(&Selection::default(), true)
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert_eq!(project.read(".opencode/plugins/shield.js"), plugin);
}

#[test]
fn opencode_v1_plugin_hooks_update_recover_and_gate_shield_publication() {
    let v1 = "export default async function acmePlugin() { return { v: 1 }; }\n";
    let v2 = "export default async function acmePlugin() { return { v: 2 }; }\n";
    let project = Project::new(&[
        (
            ".hub/config.yml",
            "schema_version: 1\npermissions:\n  authority: shield\n",
        ),
        (
            ".hub/mcp/shield.yml",
            &opencode_shield_source("post_tool_use", v1),
        ),
    ])
    .choosing(&["opencode"]);

    // A post_tool_use-only plugin still keeps the MCP-only enforcement warning.
    let post_only = project.plan(&Selection::default(), false).unwrap();
    assert!(
        post_only.review()["enforcement_notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|notice| notice
                .as_str()
                .is_some_and(|text| text.contains("MCP access alone")))
    );
    post_only.apply(&project.environment()).unwrap();
    #[cfg(target_os = "macos")]
    {
        use super::checkout::{ShieldPublication, shield_publication};
        assert_eq!(
            shield_publication(&project.root().path, "opencode").unwrap(),
            ShieldPublication::HooksMissing
        );
    }

    // Editing shield.yml to add pre_tool_use without applying keeps ShieldPublication::HooksMissing.
    project.edit(
        ".hub/mcp/shield.yml",
        &opencode_shield_source("pre_tool_use, post_tool_use", v2),
    );
    #[cfg(target_os = "macos")]
    {
        use super::checkout::{ShieldPublication, shield_publication};
        assert_eq!(
            shield_publication(&project.root().path, "opencode").unwrap(),
            ShieldPublication::HooksMissing
        );
    }

    // Updating the plugin requires confirmation and updates bytes on disk.
    let update = project.plan(&Selection::default(), false).unwrap();
    assert_eq!(update.review()["hooks_changed"], true);
    assert!(update.requires_confirmation());
    update.apply(&project.environment()).unwrap();
    assert_eq!(project.read(".opencode/plugins/shield.js"), v2);
    #[cfg(target_os = "macos")]
    {
        use super::checkout::{ShieldPublication, shield_publication};
        assert_eq!(
            shield_publication(&project.root().path, "opencode").unwrap(),
            ShieldPublication::Published
        );
    }

    // Interrupted withdrawal journal reloads and finishes cleanly via unfinished recovery.
    let effective = resolve::resolve(Snapshot::capture(&project.root()).unwrap()).unwrap();
    let remove = removal(&effective, &project.environment()).unwrap();
    let op = remove.accepted();
    assert!(
        op.effects
            .iter()
            .any(|e| e.plugin_hook && e.bundle_root.is_none())
    );
    state::save(&project.root(), &op).unwrap();
    let pending = unfinished::assess(&project.root(), Some(&project.environment()))
        .unwrap()
        .unwrap();
    assert_eq!(pending.review()["action"], "finish");
    pending.finish(&project.environment()).unwrap();
    assert!(
        !project
            .temp
            .path()
            .join(".opencode/plugins/shield.js")
            .exists()
    );
}

#[test]
fn opencode_2_server_maps_are_kept_and_taken_names_refused() {
    let v1 = "export default async function shield() {}\n";
    let v2_project = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/shield.yml",
            &opencode_shield_source("pre_tool_use", v1),
        ),
        ("opencode.json", "{\"mcp\":{\"servers\":{\"example\":{}}}}"),
    ])
    .choosing(&["opencode"]);
    v2_project.sync().unwrap();
    let file: Value = serde_json::from_str(&v2_project.read("opencode.json")).unwrap();
    assert_eq!(file["mcp"]["servers"], json!({"example":{}}));
    assert_eq!(file["mcp"]["shield"]["type"], "local");
    assert_eq!(v2_project.read(".opencode/plugins/shield.js"), v1);

    // It would use its own definition of the same name instead of Hub's.
    let taken = Project::new(&[
        CONFIG,
        (
            ".hub/mcp/shield.yml",
            &opencode_shield_source("pre_tool_use", v1),
        ),
        ("opencode.json", "{\"mcp\":{\"servers\":{\"shield\":{}}}}"),
    ])
    .choosing(&["opencode"]);
    assert!(matches!(
        taken.plan(&Selection::default(), false),
        Err(Error::OwnershipConflict(_))
    ));
}

#[test]
fn opencode_v1_plugin_hooks_support_user_scope_and_refuse_invalid_combinations() {
    let plugin = "export default async function acmePlugin() { return {}; }\n";
    let server = format!(
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\nhooks:\n  - agents: [opencode]\n    events: [pre_tool_use, post_tool_use]\n    plugin: {plugin:?}\n"
    );
    let mut home = Project::new(&[CONFIG, (".hub/mcp/acme.yml", &server)]).choosing(&["opencode"]);
    home.scope = Scope::User;
    home.sync().unwrap();
    assert_eq!(home.read(".config/opencode/plugins/acme.js"), plugin);

    // XDG_CONFIG_HOME ending in `skills` still publishes and withdraws cleanly as a plugin.
    let xdg = tempfile::TempDir::new().unwrap();
    let xdg_skills = xdg.path().canonicalize().unwrap().join("skills");
    fs::create_dir_all(&xdg_skills).unwrap();
    let mut xdg_home =
        Project::new(&[CONFIG, (".hub/mcp/acme.yml", &server)]).choosing(&["opencode"]);
    xdg_home.scope = Scope::User;
    xdg_home
        .agent_homes
        .insert("xdg".into(), xdg_skills.clone());
    xdg_home.sync().unwrap();
    assert_eq!(
        fs::read_to_string(xdg_skills.join("opencode/plugins/acme.js")).unwrap(),
        plugin
    );
    let effective = resolve::resolve(Snapshot::capture(&xdg_home.root()).unwrap()).unwrap();
    removal(&effective, &xdg_home.environment())
        .unwrap()
        .apply(&xdg_home.environment())
        .unwrap();
    assert!(!xdg_skills.join("opencode/plugins/acme.js").exists());

    // Command hooks on OpenCode, plugin hooks on non-OpenCode, unsupported events,
    // and duplicate plugins for one server all refuse.
    for (agents, hooks_yaml, expected) in [
        (
            &["opencode"][..],
            "  - agents: [opencode]\n    events: [pre_tool_use]\n    command: \"acme check\"\n",
            "requires a plugin module",
        ),
        (
            &["claude"][..],
            "  - agents: [claude]\n    events: [pre_tool_use]\n    plugin: \"export default async function() {}\\n\"\n",
            "only supported for OpenCode",
        ),
        (
            &["opencode"][..],
            "  - agents: [opencode]\n    events: [permission_request]\n    plugin: \"export default async function() {}\\n\"\n",
            "has no PermissionRequest hook event",
        ),
        (
            &["opencode"][..],
            "  - agents: [opencode]\n    events: [pre_tool_use]\n    plugin: \"export default async function() {}\\n\"\n  - agents: [opencode]\n    events: [post_tool_use]\n    plugin: \"export default async function() {}\\n\"\n",
            "at most one OpenCode plugin hook",
        ),
    ] {
        let bad = format!(
            "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\nhooks:\n{hooks_yaml}"
        );
        let project = Project::new(&[CONFIG, (".hub/mcp/acme.yml", &bad)]).choosing(agents);
        let Err(Error::CapabilityUnavailable(message)) = project.plan(&Selection::default(), false)
        else {
            panic!("expected capability refusal for {hooks_yaml}");
        };
        assert!(message.contains(expected), "{message}");
    }
}
