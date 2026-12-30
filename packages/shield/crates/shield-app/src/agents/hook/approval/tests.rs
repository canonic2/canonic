//! In-session recovery through the native hooks and the MCP tool together:
//! a refused settings change asks the person and the identical retry runs
//! once, while fixed protected state never offers the route.
use super::super::{find, translate_event};
use crate::{agents::Event, configuration::Bundle, review};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn fixture() -> (assert_fs::TempDir, review::Context) {
    let root = assert_fs::TempDir::new().unwrap();
    let bundle = Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    fs::create_dir_all(root.path().join(".codex")).unwrap();
    fs::write(root.path().join(".codex/config.toml"), "# Acme\n").unwrap();
    // Project agent settings follow ordinary policy like any other file.
    fs::write(root.path().join(".codex/hooks.json"), "{}\n").unwrap();
    fs::create_dir_all(root.path().join(".claude")).unwrap();
    fs::write(root.path().join(".claude/settings.json"), "{}").unwrap();
    enroll(root.path());
    (root, context)
}

/// The base fixture with a project rule that denies discarding files with
/// `git checkout`, a refusal the person can override once.
fn discard_deny_fixture() -> (assert_fs::TempDir, review::Context) {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = crate::policy::rules::document(&[json!({"id":"acme-discard-deny",
        "decision":"deny","conditions":{"domain":"argv","executable":"git",
        "arguments":{"kind":"prefix","values":["checkout","--"]}}})])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    fs::create_dir_all(root.path().join(".codex")).unwrap();
    fs::write(root.path().join(".codex/hooks.json"), "{}\n").unwrap();
    fs::create_dir_all(root.path().join(".claude")).unwrap();
    fs::write(root.path().join(".claude/settings.json"), "{}").unwrap();
    enroll(root.path());
    (root, context)
}

/// Record Claude Code and Codex integrations, whose MCP connections can ask
/// the person.
fn enroll(root: &Path) {
    review::operator::integrations::configure_fixture(
        root,
        review::integrations::IntegrationChoice::Agents(
            review::integrations::IntegrationChoice::bits(&["claude", "codex"]).unwrap(),
        ),
        review::integrations::DefaultMode::DenyAsks,
    );
}

/// A policy with explicit Allow, Ask and Deny rules for Acme commands.
fn policy_fixture() -> (assert_fs::TempDir, review::Context) {
    let root = assert_fs::TempDir::new().unwrap();
    let any = json!({"kind":"any"});
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],
        "rules":[
            {"id":"acme-status","decision":"allow","conditions":{"domain":"argv","executable":"acme-status","arguments":any}},
            {"id":"acme-config","decision":"deny","conditions":{"domain":"argv","executable":"just","arguments":{"kind":"prefix","values":["config"]}}},
            {"id":"acme-push","decision":"ask","conditions":{"domain":"argv","executable":"just","arguments":{"kind":"prefix","values":["push"]}}},
            {"id":"acme-publish","decision":"ask","guidance":{"message":"Publishes the Acme sample guide."},"conditions":{"domain":"argv","executable":"acme-publish","arguments":any}}
        ]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    enroll(root.path());
    (root, context)
}

#[test]
fn an_unenrolled_agent_is_routed_to_setup_instead_of_request_approve() {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],
        "rules":[{"id":"acme-config","decision":"deny","conditions":{"domain":"argv","executable":"just","arguments":{"kind":"prefix","values":["config"]}}}]})
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    let root = Path::new(&context.project_root);
    review::operator::integrations::configure_fixture(
        root,
        review::integrations::IntegrationChoice::agent("codex"),
        review::integrations::DefaultMode::DenyAsks,
    );

    // Claude Code has no recorded integration here; Codex does.
    let refused = shell(root, "claude", "just config set claude");
    assert_eq!(refused["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(offered_id(&refused).is_none(), "{refused}");
    assert!(
        !refused.to_string().contains("request_approve"),
        "{refused}"
    );
    assert!(!reason(&refused).contains(super::OFFER), "{refused}");
    assert!(
        reason(&refused).contains("approval connection is not registered"),
        "{refused}"
    );
    assert!(
        agent_context(&refused).contains("shield mcp setup"),
        "{refused}"
    );
    // Nothing is stored that no connection could approve.
    let listed = review::mcp::call_with_confirmation(
        &mcp(root, "codex"),
        &review::mcp::Connection::new("acme-connection".into()),
        "request_list",
        &json!({}),
        &|| Ok(()),
        false,
    );
    assert_eq!(listed["data"]["requests"], json!([]), "{listed}");

    let offered = shell(root, "codex", "just config set codex");
    assert!(offered_id(&offered).is_some(), "{offered}");
}

#[test]
fn invalid_policy_without_registration_names_policy_repair_before_setup() {
    for agent in ["claude", "codex"] {
        let root = assert_fs::TempDir::new().unwrap();
        let bundle = Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
        review::mcp::initialize_fixture(root.path(), &bundle);
        let path = root.path().join(".shield/config.yml");
        fs::write(&path, "packs: [\n").unwrap();
        let refused = shell(root.path(), agent, "node --version");
        assert_eq!(
            refused["hookSpecificOutput"]["permissionDecision"], "deny",
            "{refused}"
        );
        assert!(offered_id(&refused).is_none(), "{refused}");
        assert!(
            reason(&refused).contains("Repair the policy files from your terminal first, then run `shield mcp setup` in this project and restart the agent session."),
            "{refused}"
        );
        assert!(
            agent_context(&refused).contains("user must first repair the policy files"),
            "{refused}"
        );
        assert!(
            agent_context(&refused).contains("Setup also needs valid policy"),
            "{refused}"
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "packs: [\n");
    }
}

#[cfg(not(windows))]
#[test]
fn an_older_hub_definition_restores_approval_in_a_fresh_checkout() {
    let (_folder, context) = policy_fixture();
    let root = Path::new(&context.project_root);
    fs::create_dir_all(root.join(".hub/mcp")).unwrap();
    fs::create_dir_all(root.join(".hub/local/mcp")).unwrap();
    fs::write(root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    let shared = include_str!("../../../../fixtures/hub-shield-definition.yml");
    fs::write(root.join(".hub/mcp/shield.yml"), shared).unwrap();
    let local = json!({"schema_version":1,"connection":{
        "transport":"stdio","command":std::env::current_exe().unwrap(),
        "args":["mcp","serve","--project",".","--agent","{agent}"]}})
    .to_string();
    fs::write(root.join(".hub/local/mcp/shield.yml"), &local).unwrap();
    review::update_operator_fixture(&context, |operator| {
        operator["integration"] = Value::Null;
        // Simulate a negative result cached by the previous implementation.
        let old = json!([
            "hub",
            shared,
            Some(&local),
            std::env::current_exe().unwrap()
        ])
        .to_string();
        operator["box_adoption_checked"] = json!(crate::policy::fingerprint(old.as_bytes()));
    })
    .unwrap();

    let command = "just config set codex";
    let refused = shell(root, "codex", command);
    let id = offered_id(&refused).expect("a fresh checkout keeps Shield's approval route");
    assert!(review::cli::registered(&review::open(root).unwrap(), "codex").unwrap());
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );
    let retry = shell(root, "codex", command);
    assert!(agent_context(&retry).contains("allowed once"), "{retry}");
    assert_eq!(
        fs::read_to_string(root.join(".hub/mcp/shield.yml")).unwrap(),
        shared
    );
    assert_eq!(
        fs::read_to_string(root.join(".hub/local/mcp/shield.yml")).unwrap(),
        local
    );
}

#[test]
fn concurrent_native_hooks_capture_fresh_sessions_without_spurious_refusals() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let rules = crate::policy::rules::document(&[
        json!({"id":"acme-read","decision":"allow","conditions":{
            "domain":"argv","executable":"just","arguments":{"kind":"exact","values":["read"]}}}),
    ])
    .unwrap()
    .to_string();
    fs::write(root.join(".shield/rules.yml"), rules).unwrap();
    fs::write(
        root.join(".shield/config.yml"),
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
    )
    .unwrap();
    // Every batch races to capture a new conversation; no command is executed.
    for batch in 0..8 {
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            let calls: Vec<_> = (0..4)
                .map(|call| {
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        hook(
                            root,
                            "codex",
                            Event::Before,
                            &json!({
                        "hook_event_name":"PreToolUse","tool_name":"Bash",
                        "tool_use_id":format!("acme-{batch}-{call}"),
                        "session_id":format!("acme-fresh-{batch}"),"cwd":root,
                        "tool_input":{"command":"just read"}}),
                        )
                    })
                })
                .collect();
            for call in calls {
                let reply = call.join().unwrap();
                assert!(
                    reply["hookSpecificOutput"]
                        .get("permissionDecision")
                        .is_none(),
                    "{reply}"
                );
            }
        });
    }
}

fn mcp(root: &Path, agent: &str) -> review::Context {
    let mut context = review::open(root).unwrap();
    context.surface = "mcp".into();
    context.agent = Some(agent.into());
    context
}

fn reason(value: &Value) -> &str {
    value["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap_or_default()
}

fn hook(root: &Path, agent: &str, event: Event, host: &Value) -> Value {
    translate_event(
        root,
        find(agent).unwrap(),
        &serde_json::to_vec(host).unwrap(),
        event,
        &crate::diagnostics::Log::disabled(),
    )
}

fn shell(root: &Path, agent: &str, command: &str) -> Value {
    hook(
        root,
        agent,
        Event::Before,
        &json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"acme-call",
            "session_id":"acme-session","cwd":root,"tool_input":{"command":command}}),
    )
}

/// A Claude shell call in auto mode, where Shield review turns Asks into
/// refusals with one-time approval.
#[cfg(not(windows))]
fn claude_auto(root: &Path, command: &str) -> Value {
    hook(
        root,
        "claude",
        Event::Before,
        &json!({"hook_event_name":"PreToolUse","permission_mode":"auto","tool_name":"Bash",
            "tool_use_id":"acme-call","session_id":"acme-session","cwd":root,
            "tool_input":{"command":command}}),
    )
}

fn agent_context(value: &Value) -> &str {
    value["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default()
}

/// The request ID the refusal tells the agent to pass to `request_approve`.
fn offered_id(value: &Value) -> Option<String> {
    let context = agent_context(value);
    let start = context.find("request_id hook-request-")? + "request_id ".len();
    let id = &context[start..];
    Some(id[..id.find(';')?].to_owned())
}

fn request_approve(root: &Path, agent: &str, id: &str, confirmed: bool) -> Value {
    let mut context = review::open(root).unwrap();
    context.surface = "mcp".into();
    context.agent = Some(agent.into());
    review::mcp::call_with_confirmation(
        &context,
        &review::mcp::Connection::new("acme-connection".into()),
        "request_approve",
        &json!({"request_id":id}),
        &|| Ok(()),
        confirmed,
    )
}

fn web_review_ids(value: &Value) -> Value {
    let advice = agent_context(value);
    let start =
        advice.find("Include review_ids ").expect("web review IDs") + "Include review_ids ".len();
    let end = start + advice[start..].find(']').unwrap() + 1;
    serde_json::from_str(&advice[start..end]).unwrap()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one native session from offer through decline to suppressed retries"
)]
fn web_reviews_decline_suppresses_save_offers_in_ten_native_calls() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let first = shell(
        root,
        "claude",
        "curl -q http://grafana.workspace.localhost:51075/api",
    );
    assert_eq!(first["hookSpecificOutput"]["permissionDecision"], "deny");
    let context = mcp(root, "claude");
    let connection = review::mcp::Connection::new("declined-local-site".into());
    let proposed = review::mcp::call(
        &context,
        &connection,
        "policy_propose",
        &json!({
            "change":crate::proposal_draft::web_fetch("http://grafana.workspace.localhost:51075/api").unwrap()
        }),
        &|| Ok(()),
    );
    assert!(proposed["error"].is_null(), "{proposed}");
    let args = &proposed["data"]["apply_arguments"];
    // The agent omitted review_ids. The native session and retained rule scope
    // still let Shield attach the correct domain record before its form opens.
    let before_form = hook(
        root,
        "claude",
        Event::Before,
        &json!({
        "hook_event_name":"PreToolUse","tool_name":"mcp__shield__policy_apply",
        "tool_use_id":"save-local-site","session_id":"acme-session","cwd":root,"tool_input":args}),
    );
    assert_eq!(
        before_form["hookSpecificOutput"]["permissionDecision"], "allow",
        "{before_form}"
    );
    let route = review::mcp::ReviewRoute::Arguments;
    review::mcp::prepare_policy_confirmation(&context, &connection, args, route)
        .unwrap()
        .unwrap()
        .claim_web_offer()
        .unwrap();
    assert_eq!(
        review::mcp::policy_outcome(&context, args, "approval_declined")["error"]["code"],
        "approval_declined"
    );
    for index in 0..10 {
        let source = format!(
            "curl -q 'http://service-{index}.other-workspace.localhost:{}/endpoint?query={index}'",
            3000 + index
        );
        let asked = shell(root, "claude", &source);
        assert_eq!(
            asked["hookSpecificOutput"]["permissionDecision"], "ask",
            "{asked}"
        );
        // Without the save offer, the person still reads why policy asks.
        assert_ne!(
            asked["hookSpecificOutput"]["permissionDecisionReason"],
            "Shield: approval required. Allow this request?",
            "{asked}"
        );
        for instruction in ["policy_propose", "policy_apply", "review_ids"] {
            assert!(!agent_context(&asked).contains(instruction), "{asked}");
        }
    }
    review::claude_auto_mode_review_fixture(&context, true);
    let auto = hook(
        root,
        "claude",
        Event::Before,
        &json!({"hook_event_name":"PreToolUse","permission_mode":"auto","tool_name":"WebFetch",
            "tool_use_id":"auto-site","session_id":"acme-session","cwd":root,
            "tool_input":{"url":"http://service.other-workspace.localhost:3000/","prompt":"Read the title"}}),
    );
    assert_eq!(auto["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(offered_id(&auto).is_some(), "{auto}");
    assert!(!agent_context(&auto).contains("policy_apply"), "{auto}");
    let completed = hook(
        root,
        "claude",
        Event::Completed,
        &json!({
            "hook_event_name":"PostToolUse","tool_name":"Bash","tool_use_id":"acme-call",
            "session_id":"acme-session","cwd":root,
            "tool_input":{"command":"curl -q 'http://service-9.other-workspace.localhost:3009/endpoint?query=9'"},
            "tool_response":{}
        }),
    );
    assert!(
        agent_context(&completed).contains("save")
            && !agent_context(&completed).contains("policy_propose"),
        "{completed}"
    );
    let suggestions = review::mcp::call(
        &context,
        &connection,
        "suggestion_list",
        &json!({"session_id":"acme-session"}),
        &|| Ok(()),
    );
    assert!(
        suggestions["data"]["requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| {
                row["decided_as"] == "web_fetch"
                    && row["review_status"] == "deferred"
                    && row["eligible_for_offer"] == false
            }),
        "{suggestions}"
    );
    let repeated = review::mcp::call(
        &context,
        &connection,
        "policy_propose",
        &json!({
            "change":crate::proposal_draft::web_fetch("http://auth.other-workspace.localhost:3000/").unwrap(),
            "idempotency_key":"another-unlinked-save-attempt"
        }),
        &|| Ok(()),
    );
    assert!(repeated["error"].is_null(), "{repeated}");
    let blocked = hook(
        root,
        "claude",
        Event::Before,
        &json!({
        "hook_event_name":"PreToolUse","tool_name":"mcp__shield__policy_apply",
        "tool_use_id":"save-local-site-again","session_id":"acme-session","cwd":root,
        "tool_input":repeated["data"]["apply_arguments"]}),
    );
    assert_eq!(
        blocked["hookSpecificOutput"]["permissionDecision"], "deny",
        "{blocked}"
    );
}

#[test]
fn claude_auto_asks_reach_auto_mode_unless_the_project_opts_into_shield_review() {
    let (_folder, context) = policy_fixture();
    let root = Path::new(&context.project_root);
    let mut host = json!({"hook_event_name":"PreToolUse","permission_mode":"auto",
        "tool_use_id":"acme-auto","session_id":"acme-session","cwd":root});
    // Absent and false leave policy Asks to auto mode.
    for configured in [None, Some(false)] {
        if let Some(enabled) = configured {
            review::claude_auto_mode_review_fixture(&context, enabled);
        }
        for (tool, input) in [
            ("WebSearch", json!({"query":"Acme sample guide"})),
            ("Bash", json!({"command":"acme-publish"})),
        ] {
            host["tool_name"] = json!(tool);
            host["tool_input"] = input;
            let reply = hook(root, "claude", Event::Before, &host);
            assert_eq!(
                reply["hookSpecificOutput"]["permissionDecision"], "ask",
                "{configured:?} {reply}"
            );
            assert!(offered_id(&reply).is_none(), "{reply}");
            assert!(!reason(&reply).contains("auto mode"), "{reply}");
        }
        host["tool_input"] = json!({"command":"just config"});
        host["tool_name"] = json!("Bash");
        let denied = hook(root, "claude", Event::Before, &host);
        assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny");
    }
}

#[test]
fn explicit_policy_auto_asks_follow_the_setting_and_denies_offer_no_approval() {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],
        "rules":[{"id":"acme-publish","decision":"ask","conditions":{"domain":"argv","executable":"acme-publish","arguments":{"kind":"any"}}},
            {"id":"acme-remove","decision":"deny","conditions":{"domain":"argv","executable":"acme-remove","arguments":{"kind":"any"}}}]})
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 2\npacks: []\nrules: rules.yml\naccess_paths:\n  write: [.]\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    let root = Path::new(&context.project_root);
    enroll(root);
    let mut host = json!({"hook_event_name":"PreToolUse","permission_mode":"auto","tool_name":"Bash",
        "tool_use_id":"acme-explicit","session_id":"acme-session","cwd":root,
        "tool_input":{"command":"acme-remove"}});
    let denied = hook(root, "claude", Event::Before, &host);
    assert_eq!(
        denied["hookSpecificOutput"]["permissionDecision"], "deny",
        "{denied}"
    );
    assert!(offered_id(&denied).is_none(), "{denied}");
    host["tool_input"] = json!({"command":"acme-publish"});
    for (enabled, decision) in [(None, "ask"), (Some(true), "deny"), (Some(false), "ask")] {
        if let Some(enabled) = enabled {
            review::claude_auto_mode_review_fixture(&context, enabled);
        }
        let reply = hook(root, "claude", Event::Before, &host);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], decision,
            "{enabled:?} {reply}"
        );
        assert_eq!(offered_id(&reply).is_some(), decision == "deny", "{reply}");
    }
}

#[test]
fn claude_auto_asks_offer_shield_review_when_enabled_and_keep_other_decisions() {
    let (_folder, context) = policy_fixture();
    let root = Path::new(&context.project_root);
    review::claude_auto_mode_review_fixture(&context, true);
    let mut host = json!({"hook_event_name":"PreToolUse","tool_name":"WebSearch",
        "tool_use_id":"acme-search","session_id":"acme-session","cwd":root,
        "tool_input":{"query":"Acme sample guide"}});
    for mode in [Value::Null, json!("default"), json!("auto")] {
        if !mode.is_null() {
            host["permission_mode"] = mode.clone();
        }
        let reply = hook(root, "claude", Event::Before, &host);
        let auto = mode == "auto";
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"],
            if auto { "deny" } else { "ask" }
        );
        assert_eq!(offered_id(&reply).is_some(), auto, "{reply}");
        assert!(agent_context(&reply).contains("policy_propose"), "{reply}");
        assert!(agent_context(&reply).contains("policy_apply"), "{reply}");
    }
    host["tool_name"] = json!("Bash");
    for (command, decision) in [
        ("acme-status", "allow"),
        ("acme-publish", "deny"),
        ("just config", "deny"),
    ] {
        host["tool_input"] = json!({"command":command});
        let reply = hook(root, "claude", Event::Before, &host);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], decision,
            "{reply}"
        );
        assert_eq!(
            reason(&reply).contains("auto mode"),
            command == "acme-publish",
            "{reply}"
        );
        if command == "acme-publish" {
            assert!(
                reason(&reply).contains("Publishes the Acme sample guide."),
                "{reply}"
            );
        }
    }

    // A read outside the project asks like any external read, also when the
    // file is another folder's agent settings.
    let outside = assert_fs::TempDir::new().unwrap();
    let settings = outside.path().join(".mcp.json");
    fs::write(&settings, "{}").unwrap();
    host["tool_name"] = json!("Read");
    host["tool_use_id"] = json!("acme-settings-read");
    host["tool_input"] = json!({"file_path":settings});
    for (mode, decision) in [("default", "ask"), ("auto", "deny")] {
        host["permission_mode"] = json!(mode);
        let reply = hook(root, "claude", Event::Before, &host);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], decision,
            "{reply}"
        );
        assert!(!reason(&reply).contains("credentials"), "{reply}");
        assert_eq!(offered_id(&reply).is_some(), mode == "auto", "{reply}");
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one native session from domain review through one-time approval"
)]
fn web_domain_review_precedes_execution_and_keeps_one_time_permission_separate() {
    // Bare Codex `Bash` maps to PowerShell on Windows, where `curl` is outside
    // the literal native allowlist; Claude exercises the same POSIX web flow.
    let agents: &[&str] = if cfg!(windows) {
        &["claude"]
    } else {
        &["claude", "codex"]
    };
    for &agent in agents {
        let (_folder, context) = fixture();
        let root = Path::new(&context.project_root);
        let source = "curl -q -s 'http://grafana.workspace.localhost:51075/api?q=one'";
        let refused = shell(root, agent, source);
        assert_eq!(
            refused["hookSpecificOutput"]["permissionDecision"], "deny",
            "{refused}"
        );
        let advice = agent_context(&refused);
        let reviews = web_review_ids(&refused);
        assert!(
            advice.contains("Exact one-time approval is a separate route"),
            "{advice}"
        );
        assert!(!advice.contains("grafana.workspace.localhost"), "{advice}");
        let id = offered_id(&refused).expect("one-time review remains available");
        assert_eq!(
            request_approve(root, agent, &id, true)["data"]["status"],
            "approved"
        );
        let once = shell(root, agent, source);
        assert!(agent_context(&once).contains("allowed once"), "{once}");
        assert_eq!(
            shell(root, agent, source)["hookSpecificOutput"]["permissionDecision"],
            "deny"
        );

        let context = mcp(root, agent);
        let connection = review::mcp::Connection::new("acme-web-review".into());
        let change =
            crate::proposal_draft::web_fetch("http://grafana.workspace.localhost:51075/api?q=one")
                .unwrap();
        let proposed = review::mcp::call(
            &context,
            &connection,
            "policy_propose",
            &json!({"change":change,"review_ids":reviews,"agent_reason":"Save the local development domain allowance."}),
            &|| Ok(()),
        );
        assert!(proposed["error"].is_null(), "{proposed}");
        let arguments = &proposed["data"]["apply_arguments"];
        assert!(arguments.is_object(), "{proposed}");
        // Preparing a reusable rule grants nothing.
        assert_eq!(
            shell(root, agent, source)["hookSpecificOutput"]["permissionDecision"],
            "deny"
        );
        if agent == "claude" {
            let route = review::mcp::ReviewRoute::Arguments;
            review::mcp::prepare_policy_confirmation(&context, &connection, arguments, route)
                .unwrap()
                .unwrap()
                .claim_web_offer()
                .unwrap();
        } else {
            let call = json!({"hook_event_name":"PreToolUse","tool_name":"mcp__shield__policy_apply",
                "tool_use_id":"save-site","session_id":"acme-session","cwd":root,"tool_input":arguments});
            assert_eq!(hook(root, agent, Event::Before, &call), json!({}));
            let duplicate = hook(root, agent, Event::Before, &call);
            assert_eq!(
                duplicate["hookSpecificOutput"]["permissionDecision"], "deny",
                "{duplicate}"
            );
        }
        let applied = review::mcp::call_with_confirmation(
            &context,
            &connection,
            "policy_apply",
            arguments,
            &|| Ok(()),
            true,
        );
        assert_eq!(applied["data"]["status"], "applied", "{applied}");
        if agent == "codex" {
            let replay = hook(
                root,
                agent,
                Event::Before,
                &json!({
                "hook_event_name":"PreToolUse","tool_name":"mcp__shield__policy_apply",
                "tool_use_id":"save-site-retry","session_id":"acme-session","cwd":root,"tool_input":arguments}),
            );
            assert!(
                agent_context(&replay).contains("already applied"),
                "{replay}"
            );
        }
        for source in [
            source,
            "curl -q 'http://auth.another-workspace.localhost:3000/csrf-token?fresh=yes'",
            "curl -q http://graphql.workspace.localhost:51075/openapi.json http://127.0.0.1:51075/__hub/ready",
        ] {
            let allowed = shell(root, agent, source);
            if agent == "claude" {
                assert_eq!(
                    allowed["hookSpecificOutput"]["permissionDecision"], "allow",
                    "{source}: {allowed}"
                );
            } else {
                assert!(
                    allowed["hookSpecificOutput"]
                        .get("permissionDecision")
                        .is_none(),
                    "{source}: {allowed}"
                );
                assert!(!agent_context(&allowed).is_empty(), "{allowed}");
            }
        }
        for source in [
            "curl -q -L http://auth.workspace.localhost:3000/",
            "curl -q https://localhost.evil.test/",
            "curl -q https://example.com/",
        ] {
            assert_eq!(
                shell(root, agent, source)["hookSpecificOutput"]["permissionDecision"],
                if agent == "claude" && source.contains(" -L ") {
                    "ask"
                } else {
                    "deny"
                },
                "{source}"
            );
        }
    }
}

#[test]
fn approved_native_retry_history_keeps_policy_and_records_the_actual_allowance() {
    for (agent, history_enabled) in [
        ("claude", true),
        ("codex", true),
        ("claude", false),
        ("codex", false),
    ] {
        let (_root, context) = policy_fixture();
        let root = Path::new(&context.project_root);
        if !history_enabled {
            let settings =
                review::history_settings(&context, Some(false), None, true, &|| Ok(())).unwrap();
            assert_eq!(settings["enabled"], false, "{settings}");
        }
        let command = "just config set example";
        let id = offered_id(&shell(root, agent, command)).unwrap();
        assert_eq!(
            request_approve(root, agent, &id, true)["data"]["status"],
            "approved"
        );
        let retry = shell(root, agent, command);
        assert!(agent_context(&retry).contains("allowed once"), "{retry}");
        if agent == "codex" {
            let followup = hook(
                root,
                agent,
                Event::Permission,
                &json!({"hook_event_name":"PermissionRequest","session_id":"acme-session","cwd":root,
                    "tool_name":"Bash","tool_input":{"command":command,"workdir":root}}),
            );
            assert_eq!(followup, json!({}), "{followup}");
        }
        // A third identical call is a separate blocked attempt, not covered by
        // the consumed approval or joined by command text.
        assert_eq!(
            shell(root, agent, command)["hookSpecificOutput"]["permissionDecision"],
            "deny"
        );
        let entries = review::mcp::shown_history(&mcp(root, agent), json!({}));
        let history = json!(entries);
        if !history_enabled {
            assert!(entries.is_empty(), "{history}");
            continue;
        }
        let allowed: Vec<_> = entries
            .iter()
            .filter(|entry| entry["approved"] == true)
            .collect();
        assert_eq!(
            allowed.len(),
            if agent == "codex" { 2 } else { 1 },
            "{history}"
        );
        for entry in allowed {
            assert_eq!(entry["disposition"], "allowed", "{entry}");
            assert_eq!(entry["denied"], false, "{entry}");
            assert_eq!(entry["code"], "one-time-approved", "{entry}");
            assert_eq!(entry["approval"]["request_id"], id, "{entry}");
            assert!(entry["approval"]["approval_id"].is_string(), "{entry}");
            assert_eq!(entry["evaluation"]["decision"], "deny", "{entry}");
            assert_eq!(entry["outcome"], "unobserved", "{entry}");
        }
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry["denied"] == true)
                .count(),
            2,
            "{history}"
        );
    }
}

#[test]
fn stale_native_handoff_preserves_an_approved_grant() {
    use crate::enforcement::protocol::{NativeBoundaryPoint, at_native_boundary};

    let (_folder, context) = policy_fixture();
    let root = Path::new(&context.project_root);
    let command = "just config set value";
    let request = offered_id(&shell(root, "codex", command)).unwrap();
    assert_eq!(
        request_approve(root, "codex", &request, true)["data"]["status"],
        "approved"
    );

    // Change the policy once the retry has a source guard but before exact
    // approval checks its grant under the writer lock.
    let path = root.join(".shield/rules.yml");
    let original = fs::read_to_string(&path).unwrap();
    let changed = format!("# Acme policy edit\n{original}");
    let changed_path = path.clone();
    let _boundary = at_native_boundary(NativeBoundaryPoint::BeforeDisposition, move || {
        fs::write(changed_path, changed).unwrap();
    });
    let stale = shell(root, "codex", command);
    assert_eq!(
        stale["hookSpecificOutput"]["permissionDecision"], "deny",
        "{stale}"
    );
    assert!(agent_context(&stale).contains("policy changed"), "{stale}");

    fs::write(path, original).unwrap();
    let current = shell(root, "codex", command);
    assert!(
        agent_context(&current).contains("allowed once"),
        "{current}"
    );
}

#[test]
fn codex_denied_discard_recovers_in_the_session_once() {
    let (_root, context) = discard_deny_fixture();
    let root = Path::new(&context.project_root);
    let command = "git checkout -- .codex/hooks.json";

    let refused = shell(root, "codex", command);
    assert_eq!(refused["hookSpecificOutput"]["permissionDecision"], "deny");
    let id = offered_id(&refused).expect("the refusal names request_approve");
    assert!(
        agent_context(&refused).contains("repeat this exact call once"),
        "{refused}"
    );
    assert!(
        refused["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("The agent can ask you to allow it once."),
        "{refused}"
    );
    assert!(
        !refused.to_string().contains("shield history configure"),
        "{refused}"
    );

    // The agent cannot grant it without the person's answer.
    let unanswered = request_approve(root, "codex", &id, false);
    assert_eq!(unanswered["error"]["code"], "operator_review_required");
    assert_eq!(
        shell(root, "codex", command)["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );

    let approved = request_approve(root, "codex", &id, true);
    assert_eq!(approved["data"]["status"], "approved", "{approved}");

    let retried = shell(root, "codex", command);
    assert!(
        retried["hookSpecificOutput"]
            .get("permissionDecision")
            .is_none(),
        "{retried}"
    );
    assert!(
        agent_context(&retried).contains("allowed once"),
        "{retried}"
    );

    // No reviewed sandbox option. The command grant leaves the prompt to Codex.
    let followup = hook(
        root,
        "codex",
        Event::Permission,
        &json!({"hook_event_name":"PermissionRequest","session_id":"acme-session","cwd":root,
            "tool_name":"Bash","tool_input":{"command":command,"workdir":root,
            "description":"Discard the Acme change"}}),
    );
    assert_eq!(followup, json!({}), "{followup}");

    // The grant is spent: the next identical call asks again.
    let again = shell(root, "codex", command);
    assert_eq!(again["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_ne!(offered_id(&again).unwrap(), id);
}

fn escalated_permission(root: &Path, command: &str) -> Value {
    hook(
        root,
        "codex",
        Event::Permission,
        &json!({"hook_event_name":"PermissionRequest","session_id":"acme-session","cwd":root,
            "tool_name":"Bash","tool_input":{"command":command,"description":"Acme task",
                "sandbox_permissions":"require_escalated"}}),
    )
}

fn assert_escalation_handoff(reply: &Value) {
    let decision = &reply["hookSpecificOutput"]["decision"];
    assert_eq!(decision["behavior"], "deny", "{reply}");
    let message = decision["message"].as_str().unwrap();
    assert!(message.contains("require_escalated"), "{reply}");
    assert!(message.contains("terminal"), "{reply}");
    assert!(!message.contains("request_approve"), "{reply}");
}

#[cfg(not(windows))]
#[test]
fn codex_command_only_ask_cannot_cover_a_late_sandbox_escalation() {
    let (_folder, context) = codex_prefix_fixture();
    let root = Path::new(&context.project_root);
    let command = "just list --all";
    let refused = shell(root, "codex", command);
    let id = offered_id(&refused).unwrap();
    assert!(agent_context(&refused).contains("sandbox"));
    let approved = request_approve(root, "codex", &id, true);
    assert_eq!(approved["data"]["status"], "approved", "{approved}");
    assert_eq!(shell(root, "codex", command), json!({}));
    assert_escalation_handoff(&escalated_permission(root, command));
    assert_ne!(offered_id(&shell(root, "codex", command)).unwrap(), id);
}

#[test]
fn codex_escalation_reviewed_up_front_covers_only_one_exact_followup() {
    let (_folder, context) = discard_deny_fixture();
    let root = Path::new(&context.project_root);
    let command = "git checkout -- report.txt";
    approve_escalated_retry(root, command);
    assert_escalation_handoff(&escalated_permission(root, "git checkout -- notes.txt"));
    let allowed = escalated_permission(root, command);
    assert_eq!(
        allowed["hookSpecificOutput"]["decision"]["behavior"], "allow",
        "{allowed}"
    );
    assert_escalation_handoff(&escalated_permission(root, command));
}

#[cfg(not(windows))]
#[test]
fn codex_reviewed_prefix_ask_leaves_only_the_exact_followup_to_the_host() {
    let (_folder, context) = codex_prefix_fixture();
    let root = Path::new(&context.project_root);
    let command = "just list --all";
    let unapproved = hook(
        root,
        "codex",
        Event::Permission,
        &json!({"hook_event_name":"PermissionRequest","session_id":"acme-session","cwd":root,
            "tool_name":"Bash","tool_input":{"command":command}}),
    );
    assert_eq!(
        unapproved["hookSpecificOutput"]["decision"]["behavior"],
        "deny"
    );
    approve_escalated_retry(root, command);
    assert_eq!(escalated_permission(root, command), json!({}));
    assert_escalation_handoff(&escalated_permission(root, command));
}

fn approve_escalated_retry(root: &Path, command: &str) {
    let before = || {
        hook(
            root,
            "codex",
            Event::Before,
            &json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"call",
                "session_id":"acme-session","cwd":root,
                "tool_input":{"command":command,"sandbox_permissions":"require_escalated"}}),
        )
    };
    let id = offered_id(&before()).unwrap();
    let question =
        review::hook_approval::confirmation(&mcp(root, "codex"), &json!({"request_id":id}))
            .unwrap();
    assert!(question.contains("require_escalated"), "{question}");
    let approved = request_approve(root, "codex", &id, true);
    assert_eq!(approved["data"]["status"], "approved", "{approved}");
    let retry = before();
    assert!(
        retry == json!({}) || agent_context(&retry).contains("allowed once"),
        "{retry}"
    );
}

/// Gate keeps Git metadata in an entry folder and sets core.worktree. The
/// command is evaluated by the hook here; no approved merge is executed.
#[cfg(not(windows))]
#[test]
fn a_gate_fast_forward_that_changes_policy_can_be_approved_once() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let entry = root.join(".gate/repos/private");
    fs::create_dir_all(&entry).unwrap();
    let metadata = entry.join(".git");
    let git = |arguments: &[&str]| {
        let output = crate::test_support::git()
            .current_dir(root)
            .args(["--git-dir", metadata.to_str().unwrap()])
            .args(["-c", "user.name=Acme", "-c", "user.email=acme@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success(), "{arguments:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["config", "core.worktree", root.to_str().unwrap()]);
    git(&["add", "--", ".shield/config.yml"]);
    git(&["commit", "-q", "-m", "Acme base"]);
    let base = git(&["rev-parse", "HEAD"]);
    let config = fs::read_to_string(root.join(".shield/config.yml")).unwrap();
    fs::write(
        root.join(".shield/config.yml"),
        format!("{config}# Acme update\n"),
    )
    .unwrap();
    git(&["commit", "-q", "-am", "Acme policy update"]);
    let incoming = git(&["rev-parse", "HEAD"]);
    git(&["reset", "--hard", &base]);

    let command = format!(
        "git -C .gate/repos/private merge --ff-only {}",
        &incoming[..7]
    );
    let refused = shell(root, "codex", &command);
    let id = offered_id(&refused).expect("Git policy changes offer Shield's approval form");
    assert_eq!(refused["hookSpecificOutput"]["permissionDecision"], "deny");
    let question =
        review::hook_approval::confirmation(&mcp(root, "codex"), &json!({"request_id":id}))
            .unwrap();
    assert!(question.contains(&command), "{question}");
    assert!(
        question.contains("replace Shield's policy files"),
        "{question}"
    );
    assert!(
        question.contains("turn off Shield's protection"),
        "{question}"
    );
    assert!(
        !question.contains("does not change your policy"),
        "{question}"
    );
    assert_eq!(
        request_approve(root, "codex", &id, false)["error"]["code"],
        "operator_review_required"
    );
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );

    // A changed target cannot spend the grant for the reviewed command.
    let other = shell(
        root,
        "codex",
        "git -C .gate/repos/private merge --ff-only acme-other",
    );
    assert_eq!(other["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_ne!(offered_id(&other).unwrap(), id);
    let retry = shell(root, "codex", &command);
    assert!(agent_context(&retry).contains("allowed once"), "{retry}");
    let late = escalated_permission(root, &command);
    assert_escalation_handoff(&late);
    assert!(late.to_string().contains("policy files"), "{late}");
    let again = shell(root, "codex", &command);
    assert_eq!(again["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_ne!(offered_id(&again).unwrap(), id);
    assert_eq!(git(&["rev-parse", "HEAD"]), base);
}

#[test]
fn git_policy_approval_does_not_open_direct_writes_or_fixed_state() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    for command in [
        "git checkout HEAD -- .shield/config.yml",
        "git merge --ff-only acme; touch .shield/state/acme",
        "git merge --ff-only acme; rm -rf .shield",
    ] {
        let refused = shell(root, "codex", command);
        assert_eq!(
            refused["hookSpecificOutput"]["permissionDecision"], "deny",
            "{refused}"
        );
        assert!(offered_id(&refused).is_none(), "{refused}");
    }
    // Unknown Git writes have the same explicit warning and confirmation;
    // approval does not turn their uncertainty into an ordinary policy Allow.
    let command = "git stash pop";
    let id = offered_id(&shell(root, "codex", command)).unwrap();
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );
    assert!(agent_context(&shell(root, "codex", command)).contains("allowed once"));
}

fn restoration_git(root: &Path, arguments: &[&str]) -> std::process::Output {
    crate::test_support::git()
        .current_dir(root)
        .args([
            "-c",
            "user.name=Acme",
            "-c",
            "user.email=acme@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(arguments)
        .output()
        .unwrap()
}

#[test]
#[cfg(not(windows))]
fn git_restoration_reviews_gate_unstaging_and_preserves_worktree_bytes() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let entry = root.join(".gate/repos/acme");
    fs::create_dir_all(&entry).unwrap();
    let git = |args: &[&str]| {
        let out = restoration_git(&entry, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        out.stdout
    };
    let policy = root.join(".shield/config.yml");
    let original = fs::read(&policy).unwrap();
    git(&["init", "-q"]);
    git(&["config", "core.worktree", root.to_str().unwrap()]);
    git(&["add", "--", ":/.shield/config.yml"]);
    git(&["commit", "-qm", "Acme base"]);
    let mut modified = original.clone();
    modified.extend_from_slice(b"\n# Acme staged change\n");
    fs::write(&policy, &modified).unwrap();
    let unsupported = "git -C .gate/repos/acme restore --staged :/.shield/config.yml --worktree";
    let refused = shell(root, "codex", unsupported);
    assert_eq!(refused["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(offered_id(&refused).is_none(), "{refused}");

    for restore in [
        &["restore", "--staged", ":/.shield/config.yml"][..],
        &["restore", "-S", "--", ":/.shield/config.yml"],
    ] {
        git(&["add", "--", ":/.shield/config.yml"]);
        assert_ne!(git(&["show", ":.shield/config.yml"]), original);
        let command = format!("git -C .gate/repos/acme {}", restore.join(" "));
        let ask = shell(root, "claude", &command);
        assert_eq!(
            ask["hookSpecificOutput"]["permissionDecision"], "ask",
            "{ask}"
        );
        assert!(reason(&ask).contains("Target worktrees:"), "{ask}");
        let blocked = shell(root, "codex", &command);
        let id = offered_id(&blocked).unwrap_or_else(|| panic!("{command}: {blocked}"));
        let form =
            review::hook_approval::confirmation(&mcp(root, "codex"), &json!({"request_id":id}))
                .unwrap();
        assert!(form.contains(&command), "{form}");
        assert!(form.contains(root.to_str().unwrap()), "{form}");
        assert_eq!(
            request_approve(root, "codex", &id, true)["data"]["status"],
            "approved"
        );
        let retry = shell(root, "codex", &command);
        assert!(agent_context(&retry).contains("allowed once"), "{retry}");
        git(restore);
        assert_eq!(git(&["show", ":.shield/config.yml"]), original);
        assert_eq!(fs::read(&policy).unwrap(), modified);
        assert_ne!(offered_id(&shell(root, "codex", &command)).unwrap(), id);
    }
}

#[cfg(not(windows))]
#[test]
fn git_restoration_reviews_both_effects_and_allows_only_the_identical_retry() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    assert!(restoration_git(root, &["init", "-q"]).status.success());
    // Claude asks natively unless auto mode hands the Ask to Shield's review.
    review::claude_auto_mode_review_fixture(&context, true);
    let shell = |root, agent, command| match agent {
        "claude" => claude_auto(root, command),
        _ => shell(root, agent, command),
    };
    for agent in ["codex", "claude"] {
        let command = "git checkout --ours -- .shield/config.yml .codex/hooks.json";
        let refused = shell(root, agent, command);
        let id = offered_id(&refused).expect("a modeled policy restoration offers exact approval");
        let question =
            review::hook_approval::confirmation(&mcp(root, agent), &json!({"request_id":id}))
                .unwrap();
        // Project agent settings are ordinary files; only the policy effect is reviewed.
        assert!(!question.contains("Changing agent settings"), "{question}");
        assert!(
            question.contains("replace Shield's policy files"),
            "{question}"
        );
        assert!(question.contains("Git target worktrees:"), "{question}");
        assert!(question.contains(root.to_str().unwrap()), "{question}");
        assert_eq!(
            request_approve(root, agent, &id, false)["error"]["code"],
            "operator_review_required"
        );
        assert_eq!(
            request_approve(root, agent, &id, true)["data"]["status"],
            "approved"
        );
        let changed = shell(
            root,
            agent,
            "git checkout --theirs -- .shield/config.yml .codex/hooks.json",
        );
        assert_eq!(
            changed["hookSpecificOutput"]["permissionDecision"], "deny",
            "{changed}"
        );
        assert_ne!(offered_id(&changed).unwrap(), id);
        let retry = shell(root, agent, command);
        assert!(agent_context(&retry).contains("allowed once"), "{retry}");
        let again = shell(root, agent, command);
        assert_eq!(
            again["hookSpecificOutput"]["permissionDecision"], "deny",
            "{again}"
        );
        assert_ne!(offered_id(&again).unwrap(), id);
    }
}

#[cfg(not(windows))]
#[test]
fn invalid_policy_recovery_records_reviews_and_consumes_without_policy_writes() {
    for agent in ["claude", "codex"] {
        for file in ["config.yml", "rules.yml", "shield.lock"] {
            let (_folder, context) = fixture();
            let root = Path::new(&context.project_root);
            assert!(restoration_git(root, &["init", "-q"]).status.success());
            let broken = "<<<<<<< main\ninvalid policy\n=======\nother policy\n>>>>>>> topic\n";
            let path = root.join(".shield").join(file);
            if file == "rules.yml" {
                fs::write(
                    root.join(".shield/config.yml"),
                    "schema_version: 1\npacks: []\nrules: rules.yml\n",
                )
                .unwrap();
            }
            fs::write(&path, broken).unwrap();
            let command = format!("git checkout --ours -- .shield/{file} .codex/hooks.json");
            let refused = shell(root, agent, &command);
            let id = offered_id(&refused).unwrap_or_else(|| panic!("{file}: {refused}"));
            assert!(
                reason(&refused).contains("policy files in .shield/ are invalid"),
                "{refused}"
            );
            let question =
                review::hook_approval::confirmation(&mcp(root, agent), &json!({"request_id":id}))
                    .unwrap();
            for warning in [
                "current policy files are invalid",
                "replace Shield's policy files",
                "Git target worktrees:",
            ] {
                assert!(question.contains(warning), "{question}");
            }
            assert_eq!(
                request_approve(root, agent, &id, false)["error"]["code"],
                "operator_review_required"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), broken);
            assert_eq!(
                offered_id(&shell(root, agent, &command)).as_deref(),
                Some(id.as_str())
            );
            assert_eq!(
                request_approve(root, agent, &id, true)["data"]["status"],
                "approved"
            );
            // Current broken bytes may change between review and retry; no
            // earlier policy becomes authority and Git content is not frozen.
            fs::write(&path, format!("{broken}# changed after confirmation\n")).unwrap();
            let retry = shell(root, agent, &command);
            assert!(agent_context(&retry).contains("allowed once"), "{retry}");
            assert_ne!(
                offered_id(&shell(root, agent, &command)).as_deref(),
                Some(id.as_str())
            );
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                format!("{broken}# changed after confirmation\n")
            );
        }
    }
}

#[test]
fn invalid_policy_recovery_trace_explains_work() {
    use clap::Parser as _;
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    fs::write(root.join(".shield/config.yml"), "packs: [\n").unwrap();
    let logs = assert_fs::TempDir::new().unwrap();
    let cli = crate::cli::Cli::parse_from([
        "shield",
        "--debug-log-dir",
        logs.path().to_str().unwrap(),
        "--project",
        root.to_str().unwrap(),
        "--json",
        "status",
    ]);
    let log = std::sync::Arc::new(crate::diagnostics::Log::open(&cli));
    let trace = log
        .request("native_hook", "native_hook", None, None)
        .unwrap();
    let started = std::time::Instant::now();
    {
        let _scope = trace.enter();
        let refused = shell(root, "codex", "node --version");
        assert!(offered_id(&refused).is_some(), "{refused}");
    }
    trace.finish("blocked");
    log.flush();
    assert_eq!(
        trace.recorded_count("integration.binary_hashes"),
        0,
        "invalid policy must stop source-dependent maintenance before executable hashing"
    );
    let rebinds = trace.recorded_count("integration.rebind_attempts");
    let binary_hashes = trace.recorded_count("integration.binary_hashes");
    let captures = trace.recorded_count("policy.captures");
    let log_path = log.path().unwrap().to_path_buf();
    drop(trace);
    drop(log);
    println!(
        "invalid policy hook: {:?}, rebinds {}, binary hashes {}, policy captures {}\n{}",
        started.elapsed(),
        rebinds,
        binary_hashes,
        captures,
        fs::read_to_string(&log_path).unwrap()
    );
}

#[cfg(unix)]
#[test]
fn invalid_policy_recovery_rechecks_fixed_targets_before_spending_an_approval() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    assert!(restoration_git(root, &["init", "-q"]).status.success());
    fs::write(root.join(".shield/config.yml"), "packs: [\n").unwrap();
    let command = "git checkout --ours -- .shield/config.yml .codex/hooks.json";
    let id = offered_id(&shell(root, "codex", command)).unwrap();
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );
    let settings = root.join(".codex/hooks.json");
    let original = fs::read(&settings).unwrap();
    let moved = settings.clone();
    let state = root.join(".shield/state/state.json");
    let boundary = crate::enforcement::protocol::before_native_authority(move || {
        fs::remove_file(&moved).unwrap();
        std::os::unix::fs::symlink(state, moved).unwrap();
    });
    let refused = shell(root, "codex", command);
    assert_eq!(
        refused["hookSpecificOutput"]["permissionDecision"], "deny",
        "{refused}"
    );
    assert!(offered_id(&refused).is_none(), "{refused}");
    drop(boundary);
    fs::remove_file(&settings).unwrap();
    fs::write(&settings, original).unwrap();
    let retry = shell(root, "codex", command);
    assert!(agent_context(&retry).contains("allowed once"), "{retry}");
}

#[cfg(not(windows))]
#[test]
fn invalid_policy_recovery_keeps_pending_and_approved_requests_actionable() {
    for before_approval in [false, true] {
        let (_folder, context) = fixture();
        let root = Path::new(&context.project_root);
        assert!(restoration_git(root, &["init", "-q"]).status.success());
        let command = "git checkout --ours -- .shield/config.yml .codex/hooks.json";
        let id = offered_id(&shell(root, "codex", command)).unwrap();
        if before_approval {
            assert_eq!(
                request_approve(root, "codex", &id, true)["data"]["status"],
                "approved"
            );
        }
        fs::write(root.join(".shield/config.yml"), "packs: [\n").unwrap();
        if !before_approval {
            assert_eq!(
                offered_id(&shell(root, "codex", command)).as_deref(),
                Some(id.as_str())
            );
            let approved = request_approve(root, "codex", &id, true);
            assert_eq!(approved["data"]["status"], "approved", "{approved}");
        }
        let retry = shell(root, "codex", command);
        assert!(agent_context(&retry).contains("allowed once"), "{retry}");
        let followup = hook(
            root,
            "codex",
            Event::Permission,
            &json!({"hook_event_name":"PermissionRequest","session_id":"acme-session","cwd":root,
                "tool_name":"Bash","tool_input":{"command":command,"workdir":root}}),
        );
        assert_eq!(followup, json!({}), "{followup}");
        assert_eq!(
            shell(root, "codex", command)["hookSpecificOutput"]["permissionDecision"],
            "deny"
        );
    }
}

#[test]
fn invalid_policy_recovery_preserves_fixed_guards_and_never_uses_old_allow() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    assert!(restoration_git(root, &["init", "-q"]).status.success());
    fs::write(root.join(".shield/config.yml"), "packs: [\n").unwrap();
    for agent in ["claude", "codex"] {
        for command in [
            "cat .shield/state/state.json",
            "cat .shield/cache/compiled.bin",
        ] {
            let refused = shell(root, agent, command);
            assert_eq!(
                refused["hookSpecificOutput"]["permissionDecision"], "deny",
                "{command}: {refused}"
            );
            // Codex runs PowerShell on Windows, where `cat` has no exact review.
            assert_eq!(
                offered_id(&refused).is_some(),
                !(cfg!(windows) && agent == "codex"),
                "{agent}: {command}: {refused}"
            );
        }
        for command in [
            "printf bad > .shield/state/state.json",
            "printf bad > .shield/cache/compiled.bin",
            "printf bad > .shield/config.yml",
            "shield history configure",
            "git checkout --ours -- .shield",
            "git checkout --ours -- .shield/.gitignore",
            "git checkout --ours -- .shield/state/state.json",
            "git checkout --ours -- .shield/config.yml; printf bad > .shield/rules.yml",
            "eval acme",
        ] {
            let refused = shell(root, agent, command);
            assert_eq!(
                refused["hookSpecificOutput"]["permissionDecision"], "deny",
                "{command}: {refused}"
            );
            assert!(offered_id(&refused).is_none(), "{command}: {refused}");
        }
        let refused = shell(root, agent, "node --version");
        let id = offered_id(&refused).unwrap_or_else(|| panic!("{refused}"));
        assert_eq!(refused["hookSpecificOutput"]["permissionDecision"], "deny");
        let other = mcp(root, if agent == "claude" { "codex" } else { "claude" });
        assert!(review::hook_approval::approve(&other, &json!({"request_id":id}), true).is_err());
        assert_eq!(
            request_approve(root, agent, &id, true)["data"]["status"],
            "approved"
        );
        let other_session = hook(
            root,
            agent,
            Event::Before,
            &json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"other-call",
                "session_id":"other-session","cwd":root,"tool_input":{"command":"node --version"}}),
        );
        assert_eq!(
            other_session["hookSpecificOutput"]["permissionDecision"], "deny",
            "{other_session}"
        );
        let retry = shell(root, agent, "node --version");
        assert!(agent_context(&retry).contains("allowed once"), "{retry}");
    }
}

#[cfg(not(windows))]
#[test]
fn invalid_policy_recovery_repairs_and_aborts_a_real_active_worktree_rebase() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let checked = |arguments: &[&str]| {
        let out = restoration_git(root, arguments);
        assert!(out.status.success(), "{arguments:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    checked(&["init", "-q"]);
    let lock = root.join(".shield/shield.lock");
    fs::write(&lock, r#"{"packs":[],"note":"Acme base"}"#).unwrap();
    checked(&["add", ".shield/config.yml", ".shield/shield.lock"]);
    checked(&["commit", "-qm", "base"]);
    checked(&["switch", "-qc", "topic"]);
    let config = root.join(".shield/config.yml");
    fs::write(&config, "schema_version: 1\npacks: []\n# Acme topic\n").unwrap();
    fs::write(&lock, r#"{"packs":[],"note":"Acme topic"}"#).unwrap();
    fs::write(root.join("feature.txt"), "Acme feature\n").unwrap();
    checked(&[
        "add",
        ".shield/config.yml",
        ".shield/shield.lock",
        "feature.txt",
    ]);
    checked(&["commit", "-qm", "feature"]);
    let original = checked(&["rev-parse", "HEAD"]);
    checked(&["switch", "-q", "main"]);
    let main = "schema_version: 1\npacks: []\n# Acme main\n";
    fs::write(&config, main).unwrap();
    fs::write(&lock, r#"{"packs":[],"note":"Acme main"}"#).unwrap();
    checked(&["add", ".shield/config.yml", ".shield/shield.lock"]);
    checked(&["commit", "-qm", "main"]);
    checked(&["switch", "-q", "topic"]);
    assert!(!restoration_git(root, &["rebase", "main"]).status.success());
    assert!(fs::read_to_string(&config).unwrap().contains("<<<<<<<"));
    assert!(fs::read_to_string(&lock).unwrap().contains("<<<<<<<"));
    let command = "git checkout --ours -- .shield/config.yml .shield/shield.lock";
    let refused = shell(root, "codex", command);
    let message = reason(&refused).replace('\\', "/");
    for detail in ["Git conflict", ".shield/config.yml", ".shield/shield.lock"] {
        assert!(message.contains(detail), "{refused}");
    }
    let id = offered_id(&refused).unwrap();
    let approved = request_approve(root, "codex", &id, true);
    assert_eq!(approved["data"]["status"], "approved", "{approved}");
    let retry = shell(root, "codex", command);
    assert!(agent_context(&retry).contains("allowed once"), "{retry}");
    checked(&[
        "checkout",
        "--ours",
        "--",
        ".shield/config.yml",
        ".shield/shield.lock",
    ]);
    assert_eq!(fs::read_to_string(&config).unwrap(), main);
    assert!(
        crate::runtime::Project::open(root)
            .unwrap()
            .snapshot()
            .is_ok()
    );
    checked(&["add", ".shield/config.yml", ".shield/shield.lock"]);
    checked(&["-c", "core.editor=true", "rebase", "--continue"]);
    assert_eq!(
        fs::read_to_string(root.join("feature.txt")).unwrap(),
        "Acme feature\n"
    );
    assert_eq!(
        checked(&["status", "--porcelain", "--untracked-files=no"]),
        ""
    );
    checked(&["reset", "--hard", &original]);
    assert!(!restoration_git(root, &["rebase", "main"]).status.success());
    let command = "git rebase --abort";
    let id = offered_id(&shell(root, "codex", command)).unwrap();
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );
    let retry = shell(root, "codex", command);
    assert!(agent_context(&retry).contains("allowed once"), "{retry}");
    checked(&["rebase", "--abort"]);
    assert_eq!(checked(&["rev-parse", "HEAD"]), original);
    assert!(
        crate::runtime::Project::open(root)
            .unwrap()
            .snapshot()
            .is_ok()
    );
}

#[test]
fn stash_pathspec_files_explain_the_unverified_scope_without_offering_an_override() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    fs::write(root.join("paths.txt"), b":(top,literal)src/app.txt\0").unwrap();
    for agent in ["codex", "claude"] {
        let command = "git stash push --all --pathspec-from-file=paths.txt --pathspec-file-nul";
        let refused = shell(root, agent, command);
        assert_eq!(
            refused["hookSpecificOutput"]["permissionDecision"], "deny",
            "{refused}"
        );
        assert!(reason(&refused).contains("whole worktree"), "{refused}");
        assert!(
            agent_context(&refused).contains("git stash push --all -- <literal paths>"),
            "{refused}"
        );
        assert!(offered_id(&refused).is_none(), "{refused}");
        assert!(!reason(&refused).contains("hooks.json"), "{refused}");
    }
}

#[test]
#[cfg(not(windows))]
fn scoped_stash_all_can_review_exact_agent_settings_but_never_fixed_state() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    for arguments in [
        &["init", "-q"][..],
        &["add", "--", ".codex/hooks.json"],
        &["commit", "-qm", "Acme base"],
    ] {
        let output = restoration_git(root, arguments);
        assert!(output.status.success(), "{output:?}");
    }
    fs::write(root.join(".codex/hooks.json"), "{\"acme\":true}\n").unwrap();
    let command = "git stash push --all -- .codex/hooks.json";
    let refused = shell(root, "codex", command);
    let id = offered_id(&refused).expect("literal settings change can be reviewed");
    let fixed = shell(root, "codex", &format!("{command} .shield/state"));
    assert!(offered_id(&fixed).is_none(), "{fixed}");
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );
    let retry = shell(root, "codex", command);
    assert!(agent_context(&retry).contains("allowed once"), "{retry}");
    assert!(offered_id(&shell(root, "codex", command)).is_some());

    fs::create_dir_all(root.join(".shield/state")).unwrap();
    fs::write(root.join(".shield/state/acme.txt"), "Acme private state\n").unwrap();
    let staged = restoration_git(root, &["add", "-f", "--", ".shield/state/acme.txt"]);
    assert!(staged.status.success(), "{staged:?}");
    let fixed = shell(root, "codex", "git stash push --all -- recovery.txt");
    assert!(reason(&fixed).contains("the full index"), "{fixed}");
    assert!(offered_id(&fixed).is_none(), "{fixed}");
}

#[test]
fn git_restoration_keeps_direct_writes_unknown_forms_and_fixed_neighbors_closed() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    assert!(restoration_git(root, &["init", "-q"]).status.success());
    for command in [
        "git checkout --ours -- .shield/state/state.json .codex/hooks.json",
        "git checkout --ours -- .codex/hooks.json .shield/config.yml .shield/state/state.json",
        "git checkout --ours -- .shield/.gitignore .shield/config.yml",
        "git checkout --ours -- .shield/cache/acme",
        "git checkout --ours -- .shield",
        "git checkout --ours -- .",
        "git checkout --ours -- '.shield/*'",
        "git checkout --ours -- .shield/config.yml > .shield/config.yml",
        "git checkout --ours -- .shield/config.yml; printf x > .shield/config.yml",
        "git checkout --ours -- .shield/config.yml; shield history configure",
        "git restore --future-option -- .shield/config.yml",
        "git restore --pathspec-from-file=paths -- .shield/config.yml",
        "git -c alias.restore='!acme' restore -- .shield/config.yml",
        "cat acme.txt > .shield/config.yml",
    ] {
        for agent in ["claude", "codex"] {
            let refused = shell(root, agent, command);
            assert_eq!(
                refused["hookSpecificOutput"]["permissionDecision"], "deny",
                "{command}: {refused}"
            );
            assert!(offered_id(&refused).is_none(), "{command}: {refused}");
        }
    }
}

#[cfg(not(windows))]
#[test]
fn git_restoration_supports_revision_index_forms_decline_and_project_settings() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    assert!(restoration_git(root, &["init", "-q"]).status.success());
    for command in [
        "git checkout HEAD -- .shield/config.yml",
        "git restore --source=HEAD -- .shield/config.yml",
        "git restore --source HEAD --staged --worktree -- .shield/config.yml",
        "git checkout-index --stage=2 -- .shield/config.yml",
    ] {
        let refused = shell(root, "codex", command);
        let id = offered_id(&refused).expect("a complete literal restoration can be reviewed");
        let denied = review::mcp::call_with_confirmation(
            &mcp(root, "codex"),
            &review::mcp::Connection::new("acme-decline".into()),
            "request_deny",
            &json!({"request_id":id}),
            &|| Ok(()),
            true,
        );
        assert_eq!(denied["data"]["status"], "revoked", "{denied}");
        let retry = shell(root, "codex", command);
        assert_eq!(
            retry["hookSpecificOutput"]["permissionDecision"], "deny",
            "{retry}"
        );
        assert_ne!(offered_id(&retry).unwrap(), id);
    }
    // Agent settings files in the project are ordinary files: restoring one
    // beside a policy file asks only about the policy file.
    let command = "git restore --source=HEAD -- .shield/config.yml .codex/hooks.json";
    let refused = shell(root, "codex", command);
    let id = offered_id(&refused).unwrap();
    let question =
        review::hook_approval::confirmation(&mcp(root, "codex"), &json!({"request_id":id}))
            .unwrap();
    assert!(!question.contains("configuration folder"), "{question}");
    assert!(
        question.contains("replace Shield's policy files"),
        "{question}"
    );
    let claude = shell(root, "claude", command);
    assert_eq!(
        claude["hookSpecificOutput"]["permissionDecision"], "ask",
        "{claude}"
    );
    assert!(
        !reason(&claude).contains("configuration folder"),
        "{claude}"
    );
    assert!(reason(&claude).contains("Target worktrees:"), "{claude}");
}

#[test]
#[cfg(unix)]
fn git_restoration_cannot_spend_a_grant_after_the_target_link_moves() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    for name in ["first", "second"] {
        let target = root.join(name);
        fs::create_dir_all(target.join(".shield")).unwrap();
        fs::write(
            target.join(".shield/config.yml"),
            "schema_version: 1\npacks: []\n",
        )
        .unwrap();
        assert!(restoration_git(&target, &["init", "-q"]).status.success());
    }
    let link = root.join("target");
    std::os::unix::fs::symlink(root.join("first"), &link).unwrap();
    let command = "git -C target checkout --ours -- .shield/config.yml";
    let id = offered_id(&shell(root, "codex", command)).unwrap();
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(root.join("second"), &link).unwrap();
    let moved = shell(root, "codex", command);
    assert_eq!(
        moved["hookSpecificOutput"]["permissionDecision"], "deny",
        "{moved}"
    );
    assert_ne!(offered_id(&moved).unwrap(), id);
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(root.join("first"), &link).unwrap();
    assert!(agent_context(&shell(root, "codex", command)).contains("allowed once"));
}

#[test]
fn git_restoration_without_a_known_root_cannot_open_policy_even_for_index_only_changes() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    for command in [
        "git checkout --ours -- .shield/config.yml",
        "git restore --staged -- .shield/config.yml",
        "git restore --staged :/.shield/config.yml",
    ] {
        let refused = shell(root, "codex", command);
        assert_eq!(
            refused["hookSpecificOutput"]["permissionDecision"], "deny",
            "{refused}"
        );
        assert!(offered_id(&refused).is_none(), "{refused}");
    }
}

#[test]
#[cfg(unix)]
fn git_restoration_binds_each_call_when_a_compound_commands_target_set_stays_the_same() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    for name in ["first", "second"] {
        let target = root.join(name);
        fs::create_dir_all(target.join(".shield")).unwrap();
        fs::write(
            target.join(".shield/config.yml"),
            "schema_version: 1\npacks: []\n",
        )
        .unwrap();
        assert!(restoration_git(&target, &["init", "-q"]).status.success());
    }
    let a = root.join("a");
    let b = root.join("b");
    std::os::unix::fs::symlink(root.join("first"), &a).unwrap();
    std::os::unix::fs::symlink(root.join("second"), &b).unwrap();
    let command = "git -C a checkout --ours -- .shield/config.yml; git -C b checkout --theirs -- .shield/config.yml";
    let id = offered_id(&shell(root, "codex", command)).unwrap();
    let form = review::hook_approval::confirmation(&mcp(root, "codex"), &json!({"request_id":id}))
        .unwrap();
    assert!(form.contains("Git restoration calls"), "{form}");
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );
    fs::remove_file(&a).unwrap();
    fs::remove_file(&b).unwrap();
    std::os::unix::fs::symlink(root.join("second"), &a).unwrap();
    std::os::unix::fs::symlink(root.join("first"), &b).unwrap();
    let swapped = shell(root, "codex", command);
    assert_eq!(
        swapped["hookSpecificOutput"]["permissionDecision"], "deny",
        "{swapped}"
    );
    assert_ne!(offered_id(&swapped).unwrap(), id);
}

/// Review through the hook/MCP consumer, then execute only the accepted fixture command.
#[cfg(not(windows))]
fn reviewed_restoration_git(root: &Path, arguments: &[&str]) -> std::process::Output {
    let command = format!("git -C target {}", arguments.join(" "));
    let refused = shell(root, "codex", &command);
    let id = offered_id(&refused).unwrap_or_else(|| panic!("{command}: {refused}"));
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );
    let retry = shell(root, "codex", &command);
    assert!(
        agent_context(&retry).contains("allowed once"),
        "{command}: {retry}"
    );
    restoration_git(&root.join("target"), arguments)
}

#[cfg(not(windows))]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Keep the divergent-branch fixture, reviewed continuations and abort assertions together"
)]
fn git_restoration_rebase_lifecycle_resolves_continues_and_aborts_in_another_worktree() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let target = root.join("target");
    fs::create_dir_all(target.join(".shield")).unwrap();
    fs::create_dir_all(target.join(".codex")).unwrap();
    let checked = |args: &[&str]| {
        let out = restoration_git(&target, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let write_side = |side: &str| {
        fs::write(
            target.join(".shield/config.yml"),
            format!("schema_version: 1\npacks: []\n# Acme {side}\n"),
        )
        .unwrap();
        fs::write(
            target.join(".codex/hooks.json"),
            format!("{{\"acme\":\"{side}\"}}\n"),
        )
        .unwrap();
    };
    checked(&["init", "-q"]);
    write_side("base");
    fs::write(target.join("keep.txt"), "Acme unchanged\n").unwrap();
    checked(&[
        "add",
        "--",
        ".shield/config.yml",
        ".codex/hooks.json",
        "keep.txt",
    ]);
    checked(&["commit", "-q", "-m", "Acme base"]);
    checked(&["switch", "-q", "-c", "topic"]);
    for side in ["topic-one", "topic-two"] {
        write_side(side);
        fs::write(target.join(side), "Acme feature\n").unwrap();
        checked(&["add", "--", "."]);
        checked(&["commit", "-q", "-m", side]);
    }
    let original = checked(&["rev-parse", "HEAD"]);
    checked(&["switch", "-q", "main"]);
    write_side("main");
    checked(&["commit", "-q", "-am", "Acme main"]);
    checked(&["switch", "-q", "topic"]);
    let parent_policy = fs::read(root.join(".shield/config.yml")).unwrap();
    assert!(
        !reviewed_restoration_git(root, &["rebase", "main"])
            .status
            .success()
    );
    for pass in 0..2 {
        assert!(
            fs::read_to_string(target.join(".shield/config.yml"))
                .unwrap()
                .contains("<<<<<<<")
        );
        assert!(
            reviewed_restoration_git(
                root,
                &[
                    "checkout",
                    "--ours",
                    "--",
                    ":/.shield/config.yml",
                    ":/.codex/hooks.json"
                ]
            )
            .status
            .success()
        );
        assert!(
            reviewed_restoration_git(
                root,
                &["add", "--", ":/.shield/config.yml", ":/.codex/hooks.json"]
            )
            .status
            .success()
        );
        let continued =
            reviewed_restoration_git(root, &["-c", "core.editor=true", "rebase", "--continue"]);
        assert_eq!(continued.status.success(), pass == 1, "{continued:?}");
    }
    assert!(target.join("topic-one").is_file() && target.join("topic-two").is_file());
    assert!(
        fs::read_to_string(target.join(".shield/config.yml"))
            .unwrap()
            .contains("Acme main")
    );
    assert_eq!(checked(&["status", "--porcelain"]), "");
    checked(&["reset", "--hard", &original]);
    assert!(
        !reviewed_restoration_git(root, &["rebase", "main"])
            .status
            .success()
    );
    assert!(
        reviewed_restoration_git(root, &["rebase", "--abort"])
            .status
            .success()
    );
    assert_eq!(checked(&["rev-parse", "HEAD"]), original);
    assert_eq!(checked(&["status", "--porcelain"]), "");
    assert_eq!(
        fs::read_to_string(target.join("keep.txt")).unwrap(),
        "Acme unchanged\n"
    );
    assert_eq!(
        fs::read(root.join(".shield/config.yml")).unwrap(),
        parent_policy
    );
}

#[test]
fn a_git_policy_change_beside_a_project_settings_write_warns_only_about_policy() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    // Windows one-time approval needs a supported native command sequence.
    let command = if cfg!(windows) {
        "git stash pop; git mv acme.txt .claude/settings.json"
    } else {
        "git stash pop; cat acme.txt > .claude/settings.json"
    };
    let agent = "codex";
    let refused = shell(root, agent, command);
    let id = offered_id(&refused).unwrap_or_else(|| panic!("{refused}"));
    let question =
        review::hook_approval::confirmation(&mcp(root, agent), &json!({"request_id":id})).unwrap();
    assert!(!question.contains("Changing agent settings"), "{question}");
    assert!(question.contains("not a frozen Git revision"), "{question}");
}

#[test]
fn a_git_policy_deny_override_also_warns_about_replacing_policy() {
    let folder = assert_fs::TempDir::new().unwrap();
    let rules = crate::policy::rules::document(&[
        json!({"id":"acme-git-deny","decision":"deny","conditions":{
            "domain":"argv","executable":"git","arguments":{"kind":"any"}}}),
    ])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(folder.path(), &bundle);
    let root = Path::new(&context.project_root);
    enroll(root);
    let id = offered_id(&shell(root, "codex", "git stash pop")).unwrap();
    let question =
        review::hook_approval::confirmation(&mcp(root, "codex"), &json!({"request_id":id}))
            .unwrap();
    assert!(question.contains("acme-git-deny"), "{question}");
    assert!(
        question.contains("turn off Shield's protection"),
        "{question}"
    );
}

#[cfg(not(windows))]
#[test]
fn claude_retry_survives_unrelated_calls_during_approval() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let outside = assert_fs::TempDir::new().unwrap();
    let output = outside.path().join("tool-results");
    fs::create_dir(&output).unwrap();
    review::claude_auto_mode_review_fixture(&context, true);
    let call = |id: &str, file: &str| {
        hook(
            root,
            "claude",
            Event::Before,
            &json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":id,
                "session_id":"acme-session","cwd":root,"permission_mode":"auto",
                "tool_input":{"command":format!("rm '{}'", output.join(file).display())}}),
        )
    };
    let first = call("first", "report.txt");
    let id = offered_id(&first).unwrap_or_else(|| panic!("{first}"));
    let start = std::sync::Barrier::new(3);
    std::thread::scope(|scope| {
        for file in ["other.txt", "notes.txt"] {
            let start = &start;
            let call = &call;
            scope.spawn(move || {
                start.wait();
                assert!(offered_id(&call(file, file)).is_some());
            });
        }
        start.wait();
        let approved = request_approve(root, "claude", &id, true);
        assert_eq!(approved["data"]["status"], "approved", "{approved}");
    });
    let retry = call("retry", "report.txt");
    assert_eq!(
        retry["hookSpecificOutput"]["permissionDecision"], "allow",
        "{retry}"
    );
    assert_ne!(offered_id(&call("again", "report.txt")).unwrap(), id);
}

#[test]
fn claude_denied_discard_recovers_in_the_session_once() {
    let (_root, context) = discard_deny_fixture();
    let root = Path::new(&context.project_root);
    let command = "git checkout -- .claude/settings.json";
    let refused = shell(root, "claude", command);
    assert_eq!(refused["hookSpecificOutput"]["permissionDecision"], "deny");
    let id = offered_id(&refused).expect("the refusal names request_approve");
    // Another agent's connection cannot answer for this one.
    assert!(!request_approve(root, "codex", &id, true)["error"].is_null());
    assert_eq!(
        request_approve(root, "claude", &id, true)["data"]["status"],
        "approved"
    );
    let retried = shell(root, "claude", command);
    assert_eq!(
        retried["hookSpecificOutput"]["permissionDecision"], "allow",
        "{retried}"
    );
}

#[test]
fn patch_review_limit_uses_the_exact_form_and_never_offers_oversized_approval() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let patch = |content: &str| {
        hook(
            root,
            "codex",
            Event::Before,
            &json!({
                "hook_event_name":"PreToolUse","tool_name":"apply_patch","tool_use_id":"acme-patch",
                "session_id":"acme-session","cwd":root,"tool_input":{
                    "command":format!("*** Begin Patch\n*** Update File: .codex/hooks.json\n@@\n-{{}}\n+{content}\n*** End Patch")
                }
            }),
        )
    };
    let confirm = |response: &Value| {
        let id = offered_id(response).unwrap_or_else(|| panic!("approval not offered: {response}"));
        review::hook_approval::confirmation(&mcp(root, "codex"), &json!({"request_id":id})).unwrap()
    };
    let sample = confirm(&patch("x"));
    let limit = review::hook_approval::MAX_FORM;
    let boundary = "x".repeat(limit - sample.len() + 1);
    assert_eq!(confirm(&patch(&boundary)).len(), limit);

    let too_long = patch(&format!("{boundary}é"));
    assert_eq!(
        too_long["hookSpecificOutput"]["permissionDecision"], "deny",
        "{too_long}"
    );
    assert!(offered_id(&too_long).is_none(), "{too_long}");
    assert!(!reason(&too_long).contains(super::OFFER), "{too_long}");
    assert!(
        agent_context(&too_long).contains(&format!(
            "needs {} UTF-8 bytes and the limit is {limit}",
            limit + 2
        )),
        "{too_long}"
    );
    assert!(
        agent_context(&too_long).contains("file or hunk boundaries"),
        "{too_long}"
    );
    let listed = review::mcp::call_with_confirmation(
        &mcp(root, "codex"),
        &review::mcp::Connection::new("acme-connection".into()),
        "request_list",
        &json!({}),
        &|| Ok(()),
        false,
    );
    assert_eq!(
        listed["data"]["requests"].as_array().unwrap().len(),
        2,
        "{listed}"
    );
}

#[test]
fn pending_request_filters_preserve_agent_ownership() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    let refused = shell(root, "codex", "git checkout -- .codex/hooks.json");
    let id = offered_id(&refused).unwrap();
    let list = |agent, session| {
        review::mcp::call_with_confirmation(
            &mcp(root, agent),
            &review::mcp::Connection::new("acme-connection".into()),
            "request_list",
            &json!({"session_id":session,"approvable_only":true}),
            &|| Ok(()),
            false,
        )["data"]
            .clone()
    };
    assert_eq!(
        list("codex", "acme-session")["requests"][0]["request_id"],
        id
    );
    assert_eq!(list("codex", "other")["total"], 0);
    assert_eq!(list("claude", "acme-session")["total"], 0);
}

#[test]
fn grouping_guidance_keeps_the_single_request_route_and_pending_id() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    shell(root, "codex", "git checkout -- .codex/hooks.json");
    let command = "git checkout -- .claude/settings.json";
    let refused = shell(root, "codex", command);
    let id = offered_id(&refused).unwrap();
    let guidance = agent_context(&refused);
    assert!(
        guidance.contains("only requests still needed"),
        "{guidance}"
    );
    assert!(guidance.contains("up to eight"), "{guidance}");
    assert!(guidance.contains("12,000-byte"), "{guidance}");
    assert!(guidance.contains("retry_arguments"), "{guidance}");
    assert!(guidance.contains("one request_id"), "{guidance}");
    // An identical refusal keeps its ID; the hint does not require collecting more.
    assert_eq!(offered_id(&shell(root, "codex", command)), Some(id.clone()));
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );
    assert!(agent_context(&shell(root, "codex", command)).contains("allowed once"));
}

#[test]
fn a_retry_with_changed_execution_options_needs_its_own_approval() {
    let (_root, context) = discard_deny_fixture();
    let root = Path::new(&context.project_root);
    let call = |sandbox_off: bool, description: &str| {
        hook(
            root,
            "claude",
            Event::Before,
            &json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"acme-call",
                "session_id":"acme-session","cwd":root,"tool_input":{
                    "command":"git checkout -- .claude/settings.json",
                    "description":description,"dangerouslyDisableSandbox":sandbox_off}}),
        )
    };
    let id = offered_id(&call(false, "Restore the Acme settings")).unwrap();
    let question =
        review::hook_approval::confirmation(&mcp(root, "claude"), &json!({"request_id":id}))
            .unwrap();
    assert!(
        question.contains("\"dangerouslyDisableSandbox\": false"),
        "{question}"
    );
    assert_eq!(
        request_approve(root, "claude", &id, true)["data"]["status"],
        "approved"
    );

    // Turning off the sandbox is a different request; the grant stays unused.
    let changed = call(true, "Restore the Acme settings");
    assert_eq!(changed["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_ne!(offered_id(&changed).unwrap(), id);
    // Only the explanatory description may differ on the identical retry.
    let retried = call(false, "Retry the Acme restore");
    assert_eq!(
        retried["hookSpecificOutput"]["permissionDecision"], "allow",
        "{retried}"
    );
}

#[test]
fn a_policy_deny_names_its_rule_and_recovers_once() {
    let (_root, context) = policy_fixture();
    let root = Path::new(&context.project_root);
    for agent in ["codex", "claude"] {
        let command = format!("just config set {agent}");
        let refused = shell(root, agent, &command);
        assert_eq!(refused["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(reason(&refused).ends_with(super::OFFER), "{refused}");
        let id = offered_id(&refused).expect("a policy deny can be approved once");
        let question =
            review::hook_approval::confirmation(&mcp(root, agent), &json!({"request_id":id}))
                .unwrap();
        assert!(question.contains(&format!("    {command}")), "{question}");
        assert!(
            question.contains("overrides the rule that denies it: acme-config."),
            "{question}"
        );
        assert_eq!(
            request_approve(root, agent, &id, true)["data"]["status"],
            "approved"
        );
        let retried = shell(root, agent, &command);
        assert_ne!(
            retried["hookSpecificOutput"]["permissionDecision"], "deny",
            "{retried}"
        );
    }
}

/// Explicit policy whose rules publish Codex prefixes, with the generated
/// prefix file in place as reviewed setup leaves it.
#[cfg(not(windows))]
fn codex_prefix_fixture() -> (assert_fs::TempDir, review::Context) {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = crate::policy::rules::document(&[
        json!({"id":"acme-release","decision":"allow",
            "agents":{"codex":{"prefixes":[["node","acme-release.mjs"]]}},
            "conditions":{"domain":"argv","executable":"node",
                "arguments":{"kind":"prefix","values":["acme-release.mjs"]}}}),
        json!({"id":"acme-list","decision":"allow",
            "agents":{"codex":{"prefixes":[["just","list"]]}},
            "conditions":{"domain":"argv","executable":"just",
                "arguments":{"kind":"exact","values":["list"]}}}),
        json!({"id":"acme-list-private","decision":"deny","conditions":{"domain":"argv",
            "executable":"just","arguments":{"kind":"exact","values":["list","private"]}}}),
        json!({"id":"acme-container","decision":"allow",
            "agents":{"codex":{"prefixes":[["docker","exec"]]}},
            "conditions":{"domain":"argv","executable":"docker",
                "arguments":{"kind":"prefix","values":["exec"]}}}),
        json!({"id":"acme-count","decision":"allow","conditions":{"domain":"argv",
            "executable":"acme-count","arguments":{"kind":"any"}}}),
    ])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 2\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    enroll(root.path());
    let snapshot = crate::runtime::Project::open(root.path())
        .unwrap()
        .snapshot()
        .unwrap();
    let prefixes = find("codex")
        .unwrap()
        .prefix_rules(snapshot.codex_prefixes())
        .unwrap();
    fs::create_dir_all(root.path().join(".codex/rules")).unwrap();
    fs::write(root.path().join(".codex/rules/shield.rules"), prefixes).unwrap();
    (root, context)
}

#[cfg(not(windows))]
#[test]
fn codex_prefix_commands_without_a_complete_allow_can_be_approved_once() {
    let (_root, context) = codex_prefix_fixture();
    let root = Path::new(&context.project_root);
    let refuse = |source: &str| {
        let refused = shell(root, "codex", source);
        assert_eq!(
            refused["hookSpecificOutput"]["permissionDecision"], "deny",
            "{source}: {refused}"
        );
        refused
    };
    let ask = |source: &str| {
        let refused = refuse(source);
        assert!(
            reason(&refused).starts_with("Shield: approval required."),
            "{source}: {refused}"
        );
        let id = offered_id(&refused).unwrap_or_else(|| panic!("{source}: {refused}"));
        (refused, id)
    };
    assert_eq!(shell(root, "codex", "just list"), json!({}));

    let script = "node acme-release.mjs 1.2.3";
    let (refused, id) = ask(script);
    // The agent learns what keeps the matching Allow from applying.
    assert!(refused.to_string().contains("trust_execution"), "{refused}");
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );
    assert_eq!(shell(root, "codex", script), json!({}));
    refuse(script);

    let container = "docker exec acme acme-count";
    let evaluated = review::mcp::call(
        &mcp(root, "codex"),
        &review::mcp::Connection::new("acme-connection".into()),
        "policy_evaluate",
        &json!({"input":{"kind":"shell","source":container,"dialect":"posix",
            "original_input":{"command":container}},"context":{"cwd":root}}),
        &|| Ok(()),
    );
    assert_eq!(evaluated["data"]["decision"], "allow", "{evaluated}");
    for source in [
        // No rule decides this variant, and Codex would run it unasked.
        "just list --all",
        "echo ready && node acme-release.mjs 1.2.3",
    ] {
        ask(source);
    }
    // Allowed, but the container's program is outside the analysis, so another
    // rule would not help.
    let (refused, id) = ask(container);
    let text = refused.to_string();
    assert!(text.contains("A rule allows this command"), "{refused}");
    assert!(!text.contains("policy_propose"), "{refused}");
    assert_eq!(
        request_approve(root, "codex", &id, true)["data"]["status"],
        "approved"
    );
    assert_eq!(shell(root, "codex", container), json!({}));
    // Words Shield cannot resolve need a literal request before any approval.
    for (source, variable) in [
        ("just list $ACME_UNKNOWN", "`$ACME_UNKNOWN`"),
        ("node $ACME_SCRIPT", "`$ACME_SCRIPT`"),
        (
            "echo ready && ACME_MODE=fast node $ACME_SCRIPT",
            "`$ACME_SCRIPT`",
        ),
    ] {
        let refused = refuse(source);
        let text = refused.to_string();
        assert!(
            text.contains(variable) && text.contains("supply it as a quoted literal"),
            "{source}: {refused}"
        );
        assert!(offered_id(&refused).is_none(), "{source}: {refused}");
    }
    let denied = refuse("just list private");
    assert!(offered_id(&denied).is_none(), "{denied}");
}

/// A session grant neither gives a covered command host access nor takes the
/// one-time approval away from the project's Ask.
#[cfg(not(windows))]
#[test]
fn codex_prefix_asks_can_be_approved_once_during_a_session_grant() {
    let (_root, context) = codex_prefix_fixture();
    let root = Path::new(&context.project_root);
    assert_eq!(shell(root, "codex", "just list"), json!({}));
    let mut granting = mcp(root, "codex");
    granting.session_id = Some("acme-session".into());
    granting.source = "host".into();
    let grant = review::session_grants::propose(
        &granting,
        &json!({"change":{"kind":"rule_add","rule":{"id":"list-all","decision":"allow",
            "conditions":{"domain":"argv","executable":"just",
                "arguments":{"kind":"exact","values":["list","--all"]}}}}}),
    )
    .unwrap();
    review::session_grants::apply(&granting, &grant["apply_arguments"], true).unwrap();

    assert_eq!(shell(root, "codex", "just list"), json!({}));
    for (source, granted) in [("just list --all", true), ("just list --json", false)] {
        let refused = shell(root, "codex", source);
        let id = offered_id(&refused).unwrap_or_else(|| panic!("{source}: {refused}"));
        assert_eq!(
            refused
                .to_string()
                .contains("A session rule allows this command"),
            granted,
            "{source}: {refused}"
        );
        assert_eq!(
            request_approve(root, "codex", &id, true)["data"]["status"],
            "approved"
        );
        assert_eq!(shell(root, "codex", source), json!({}), "{source}");
        let again = shell(root, "codex", source);
        assert_eq!(
            again["hookSpecificOutput"]["permissionDecision"], "deny",
            "{source}: {again}"
        );
    }
    let denied = shell(root, "codex", "just list private");
    assert_eq!(
        denied["hookSpecificOutput"]["permissionDecision"], "deny",
        "{denied}"
    );
    assert!(offered_id(&denied).is_none(), "{denied}");
}

/// A session can lift a project Deny for itself. On a covered command that
/// opens neither host access nor a one-time approval.
#[cfg(not(windows))]
#[test]
fn a_session_that_lifts_a_project_deny_cannot_release_a_codex_prefix() {
    let (_root, context) = codex_prefix_fixture();
    let root = Path::new(&context.project_root);
    let mut granting = mcp(root, "codex");
    granting.session_id = Some("acme-session".into());
    granting.source = "host".into();
    let grant = review::session_grants::propose(
        &granting,
        &json!({"change":{"kind":"rule_remove","rule_id":"acme-list-private"}}),
    )
    .unwrap();
    review::session_grants::apply(&granting, &grant["apply_arguments"], true).unwrap();

    let denied = shell(root, "codex", "just list private");
    assert_eq!(
        denied["hookSpecificOutput"]["permissionDecision"], "deny",
        "{denied}"
    );
    assert!(
        denied
            .to_string()
            .contains("the saved project policy refuses it"),
        "{denied}"
    );
    assert!(offered_id(&denied).is_none(), "{denied}");
}

#[cfg(not(windows))]
#[test]
fn codex_decides_scripts_whose_known_arguments_no_prefix_covers() {
    let (_root, context) = codex_prefix_fixture();
    let root = Path::new(&context.project_root);
    for source in [
        "node acme-other.mjs 1.2.3",
        "echo ready && node acme-other.mjs",
        "just build $ACME_UNKNOWN",
    ] {
        assert_eq!(shell(root, "codex", source), json!({}), "{source}");
    }
}

#[test]
fn codex_offers_its_unpromptable_ask_only_when_the_form_shows_it_whole() {
    let (_root, context) = policy_fixture();
    let root = Path::new(&context.project_root);
    let asked = shell(root, "codex", "just push origin");
    assert!(offered_id(&asked).is_some(), "{asked}");
    assert_eq!(
        reason(&asked),
        format!(
            "Shield: approval required. Codex cannot request approval here.{}",
            super::OFFER
        )
    );

    // A request the form cannot show whole is never offered.
    let long = vec!["a".repeat(400); 33].join(" ");
    for command in [format!("just push {long}"), format!("just config {long}")] {
        let refused = shell(root, "codex", &command);
        assert_eq!(refused["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(offered_id(&refused).is_none(), "{refused}");
        assert!(!reason(&refused).contains(super::OFFER), "{refused}");
        assert!(
            agent_context(&refused).contains("Split the operation into smaller complete requests")
                && agent_context(&refused).contains("12000"),
            "{refused}"
        );
    }
}

#[test]
fn a_patch_that_also_reaches_review_state_is_not_offered() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    for state in [".shield/state", ".shield/review"] {
        let patch = format!(
            "*** Begin Patch\n*** Update File: .codex/hooks.json\n@@\n-{{}}\n+{{\"acme\":true}}\n*** Add File: {state}/acme.json\n+{{}}\n*** End Patch"
        );
        let value = hook(
            root,
            "codex",
            Event::Before,
            &json!({"hook_event_name":"PreToolUse","tool_name":"apply_patch","tool_use_id":"acme-call",
                "session_id":"acme-session","cwd":root,"tool_input":{"command":patch}}),
        );
        assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(offered_id(&value).is_none(), "{value}");
        assert!(!reason(&value).contains(super::OFFER), "{value}");
    }
}

#[test]
fn fixed_protected_state_never_offers_in_session_approval() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    for agent in ["codex", "claude"] {
        for command in [
            "cat acme.txt > .shield/state/acme.json",
            "cat acme.txt > .shield/review/acme.json",
            "rm -rf .shield",
            "cat acme.txt > .shield/.gitignore",
            // A settings change cannot carry runtime state with it.
            "sed -i 's/a/b/' .codex/hooks.json; touch .shield/state/acme",
            "sed -i 's/a/b/' .codex/hooks.json; touch .shield/review/acme",
            "shield history configure",
        ] {
            let value = shell(root, agent, command);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{agent} {command}: {value}"
            );
            assert!(offered_id(&value).is_none(), "{agent} {command}: {value}");
            assert!(
                !value.to_string().contains("request_approve"),
                "{agent} {command}: {value}"
            );
        }
    }
}

/// The reference the hook reports beside a session's call to a Shield tool.
fn reported_reference(root: &Path, agent: &str, session: &str, tool: &str) -> String {
    let allowed = hook(
        root,
        agent,
        Event::Before,
        &json!({"hook_event_name":"PreToolUse","tool_name":format!("mcp__shield__{tool}"),
            "tool_use_id":"acme-call","session_id":session,"cwd":root,"tool_input":{}}),
    );
    agent_context(&allowed)
        .split_once("Shield conversation reference: ")
        .and_then(|(_, rest)| rest.split_once('.'))
        .unwrap_or_else(|| panic!("{agent} {tool}: {allowed}"))
        .0
        .to_owned()
}

const POLICY_CONTRACTS: [&str; 2] = [
    "schema_version: 1\npacks: []\n",
    "schema_version: 2\npacks: []\n",
];

#[test]
fn every_tool_that_takes_a_session_reference_reports_it_on_a_sessions_first_call() {
    let catalog = review::mcp::tools();
    let tools: Vec<_> = catalog["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| tool["inputSchema"]["properties"]["session_ref"].is_object())
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(tools.contains(&"session_mode_set"), "{tools:?}");
    for config in POLICY_CONTRACTS {
        let (_root, context) = fixture();
        let root = Path::new(&context.project_root);
        fs::write(crate::layout::config_file(root), config).unwrap();
        for agent in ["claude", "codex"] {
            for tool in &tools {
                let session = format!("acme-{tool}");
                let reference = reported_reference(root, agent, &session, tool);
                assert!(reference.starts_with("session-"), "{reference}");
            }
        }
    }
}

#[test]
fn a_first_mode_change_succeeds_with_the_reference_reported_beside_its_refusal() {
    for config in POLICY_CONTRACTS {
        for agent in ["claude", "codex"] {
            let (_root, context) = fixture();
            let root = Path::new(&context.project_root);
            fs::write(crate::layout::config_file(root), config).unwrap();
            let call = |tool: &str, arguments: &Value| {
                review::mcp::call_with_confirmation(
                    &mcp(root, agent),
                    &review::mcp::Connection::new("acme-connection".into()),
                    tool,
                    arguments,
                    &|| Ok(()),
                    false,
                )
            };
            let reference = reported_reference(root, agent, "acme-first", "session_mode_set");
            let refused = call("session_mode_set", &json!({"mode":"deny-asks"}));
            assert_eq!(refused["error"]["code"], "session_unavailable", "{refused}");
            // The refusal names the label the hook reports the value under.
            assert!(
                refused["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("Shield conversation reference: session-"),
                "{refused}"
            );
            let set = call(
                "session_mode_set",
                &json!({"mode":"deny-asks","session_ref":reference}),
            );
            assert_eq!(set["data"]["mode"], "deny-asks", "{set}");
            let shown = call("session_mode_show", &json!({"session_ref":reference}));
            assert_eq!(shown["data"]["mode"], "deny-asks", "{shown}");
        }
    }
}

#[test]
fn a_refusal_in_a_sibling_checkout_names_the_project_that_can_approve_it() {
    let (_main, session) = fixture();
    let (_sibling, context) = discard_deny_fixture();
    let sibling = Path::new(&context.project_root);
    let refused = shell(sibling, "codex", "git checkout -- .codex/hooks.json");
    let id = offered_id(&refused).expect("the refusal names request_approve");

    // The session's connection serves the main checkout and cannot find it.
    let missing = request_approve(Path::new(&session.project_root), "codex", &id, true);
    assert_eq!(missing["error"]["code"], "not_found", "{missing}");
    let guidance = agent_context(&refused);
    assert!(guidance.contains(&context.project_root), "{refused}");
    assert!(guidance.contains("new request_id"), "{refused}");
    assert!(!guidance.contains("request approve"), "{refused}");

    let fresh = || {
        hook(
            sibling,
            "codex",
            Event::Before,
            &json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"new-call",
                "session_id":"new-session","cwd":sibling,
                "tool_input":{"command":"git checkout -- .codex/hooks.json"}}),
        )
    };
    let new_id = offered_id(&fresh()).unwrap();
    assert_ne!(new_id, id);
    let approved = request_approve(sibling, "codex", &new_id, true);
    assert_eq!(approved["data"]["status"], "approved", "{approved}");
    assert_eq!(
        offered_id(&shell(
            sibling,
            "codex",
            "git checkout -- .codex/hooks.json"
        )),
        Some(id)
    );
    assert!(agent_context(&fresh()).contains("allowed once"));
}
