//! Tool decisions Hub hands to Shield, as each agent's hook and a preview
//! apply them to a server no permission pack covers.
use super::*;
use crate::agents::hub_tool_decisions::{
    PROJECT_FILE, REASON,
    tests::{hand, hand_user},
};

/// What each tool's call comes to once Hub handed `DECISIONS` beside the
/// project's own rules. `None` leaves the call to the agent's own permissions.
const CASES: [(&str, Option<&str>); 7] = [
    // Hub allows it and no Shield rule covers it.
    ("search", Some("allow")),
    // A Shield rule's Deny or Ask outranks Hub's Allow.
    ("purge", Some("deny")),
    ("publish", Some("ask")),
    // Hub's Deny outranks a Shield rule's Allow.
    ("export", Some("deny")),
    // Hub's Ask and Deny stand where no Shield rule covers the tool.
    ("archive", Some("ask")),
    ("remove", Some("deny")),
    // Neither decides it.
    ("status", None),
];

fn decisions() -> Value {
    json!({"tools":{"search":"allow","purge":"allow","publish":"allow","export":"deny","archive":"ask","remove":"deny"}})
}

fn rules() -> String {
    let rule = |id: &str, decision: &str, tool: &str| {
        json!({"id":id,"decision":decision,
            "conditions":{"domain":"mcp","server":"host:acme","tool":tool}})
    };
    crate::policy::rules::document(&[
        rule("never-purge", "deny", "purge"),
        rule("confirm-publish", "ask", "publish"),
        rule("export", "allow", "export"),
    ])
    .unwrap()
    .to_string()
}

/// The agents whose hook applies a handed decision.
pub(super) const AGENTS: [&str; 4] = ["claude", "codex", "agy", "copilot-cli"];

/// A project whose agents all configure the server `acme`, which no installed
/// pack matches. Copilot CLI reads the file Claude Code does.
pub(super) fn project(
    config: &Value,
    rules: Option<&str>,
) -> (assert_fs::TempDir, review::Context) {
    let folder = assert_fs::TempDir::new().unwrap();
    let context = configure_project(folder.path(), config, rules);
    let root = Path::new(&context.project_root);
    for agent in ["claude", "codex"] {
        configure(root, agent, "acme", "acme-server");
    }
    write_servers(&root.join(".agents/mcp_config.json"));
    (folder, context)
}

fn write_servers(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let servers = json!({"mcpServers":{"acme":{"command":"acme-server","args":["mcp","serve"]}}});
    fs::write(path, servers.to_string()).unwrap();
}

/// Hand `server`, one server's default and named tools, to every agent.
fn hand_all(root: &Path, server: &Value) {
    let agents: serde_json::Map<String, Value> = AGENTS
        .iter()
        .map(|agent| ((*agent).to_owned(), json!({"acme":server})))
        .collect();
    hand(root, &Value::Object(agents));
}

/// The agent's reply to a call of `tool`: `expected`, in the agent's own
/// terms, or the reply that leaves the call to the agent's prompt.
pub(super) fn assert_reply(root: &Path, agent: &str, tool: &str, expected: Option<&str>) {
    let reply = match agent {
        "agy" => antigravity_call(root, &[root], tool, ""),
        "copilot-cli" => {
            // Copilot CLI joins the server's name and the tool's with `-`.
            let name = format!("acme-{tool}");
            let host = native_host(root, agent, "preToolUse", &name, &json!({}));
            let bytes = serde_json::to_vec(&host).unwrap();
            translate_for(root, agent, Event::Before, &bytes)
        }
        _ => call(root, agent, "acme", tool, ""),
    };
    match (agent, expected) {
        ("copilot-cli", Some(decision)) => {
            assert_eq!(reply["permissionDecision"], decision, "{tool}: {reply}");
        }
        ("agy", None) => assert_eq!(reply, json!({"decision":"allow"}), "{tool}"),
        ("agy", Some(decision)) => {
            let native = match decision {
                "allow" => "auto_approve",
                "ask" => "force_ask",
                other => other,
            };
            assert_eq!(reply["decision"], native, "{tool}: {reply}");
        }
        (_, None) => assert_eq!(reply, json!({}), "{agent} {tool}"),
        (_, Some(decision)) => assert_decision(&reply, agent, decision),
    }
}

pub(super) fn preview(context: &review::Context, server: &str, tool: &str) -> Value {
    let args = json!({"input":{"kind":"mcp","server":server,"tool":tool,"arguments":{},
        "original_input":{}},"context":{"cwd":context.project_root}});
    review::mcp::call(
        context,
        &review::mcp::Connection::new("hub-decisions".into()),
        "policy_evaluate",
        &args,
        &|| Ok(()),
    )["data"]
        .clone()
}

pub(super) fn check() {
    explicit_policy();
    legacy_policy();
    pack_fallback();
    user_scope();
}

fn explicit_policy() {
    let config = json!({"schema_version":2,"packs":[],"rules":"rules.yml"});
    let (_folder, mut context) = project(&config, Some(&rules()));
    let root = Path::new(&context.project_root).to_path_buf();
    assert!(review::uses_explicit_policy(&root));

    // Until Hub hands a decision, an undeclared tool keeps the agent's prompt.
    for agent in AGENTS {
        assert_reply(&root, agent, "search", None);
    }

    hand_all(&root, &decisions());
    for agent in AGENTS {
        for (tool, expected) in CASES {
            assert_reply(&root, agent, tool, expected);
        }
    }
    // A preview states what the hook does and why.
    for agent in ["claude", "codex"] {
        context.agent = Some(agent.into());
        for (tool, expected) in CASES {
            let data = preview(&context, "acme", tool);
            let Some(expected) = expected else {
                assert!(data["mcp_match"].is_null(), "{agent} {tool}: {data}");
                assert_eq!(data["decision"], "ask", "{agent} {tool}: {data}");
                assert_eq!(data["left_to_agent"], true, "{agent} {tool}: {data}");
                continue;
            };
            assert_eq!(data["decision"], expected, "{agent} {tool}: {data}");
            assert_eq!(data["mcp_match"]["server"], "host:acme", "{data}");
            // A Shield rule's own Ask or Deny keeps its own explanation.
            let shield = matches!(tool, "purge" | "publish");
            assert_eq!(data.to_string().contains(REASON), !shield, "{data}");
            if tool == "remove" {
                let summary = data["summary"].as_str().unwrap_or_default();
                assert!(summary.contains("Hub's definition"), "{data}");
            }
        }
    }

    // The server's default covers every tool without a decision of its own,
    // still beneath Shield's rules.
    hand_all(
        &root,
        &json!({"default":"allow","tools":{"remove":"deny","admin.purge":"deny"}}),
    );
    for agent in AGENTS {
        for (tool, expected) in [
            ("status", "allow"),
            ("search", "allow"),
            ("remove", "deny"),
            // A tool the agent reports with its punctuation rewritten.
            ("admin_purge", "deny"),
            ("purge", "deny"),
            ("publish", "ask"),
        ] {
            assert_reply(&root, agent, tool, Some(expected));
        }
    }
    // Copilot CLI rewrites that punctuation to a hyphen.
    assert_reply(&root, "copilot-cli", "admin-purge", Some("deny"));

    // Another agent's decisions, another server's, and an entry that is no
    // decision decide nothing.
    hand(
        &root,
        &json!({"claude":{"other":{"tools":{"search":"allow"}}},
            "codex":{"acme":{"tools":{"search":"allow"}}}}),
    );
    assert_reply(&root, "claude", "search", None);
    assert_reply(&root, "agy", "search", None);
    assert_reply(&root, "codex", "search", Some("allow"));
    fs::write(
        root.join(PROJECT_FILE),
        json!({"decisions":{"codex":{"acme":{"tools":{"search":"approve"}}}}}).to_string(),
    )
    .unwrap();
    assert_reply(&root, "codex", "search", None);
}

/// A project on the earlier policy contract answers the same way, here with
/// a pack installed that does not match the server.
fn legacy_policy() {
    let config = json!({"schema_version":1,
        "packs":[{"id":"acme/connector","version":"1.0.0","path":"pack.yml"}]});
    let (_folder, context) = project(&config, None);
    let root = Path::new(&context.project_root);
    assert!(!review::uses_explicit_policy(root));
    hand_all(root, &json!({"tools":{"search":"allow","remove":"deny"}}));
    for agent in AGENTS {
        assert_reply(root, agent, "search", Some("allow"));
        assert_reply(root, agent, "remove", Some("deny"));
        assert_reply(root, agent, "status", None);
    }
}

/// A pack that matches the server decides the tools its rules name. Its
/// fallback for every other tool is no decision, so Hub's stands there.
fn pack_fallback() {
    let mut pack: Value = serde_json::from_str(&pack()).unwrap();
    pack["capabilities"]
        .as_array_mut()
        .unwrap()
        .extend([json!("fallback-rules-v1"), json!("negated-selectors-v1")]);
    pack["rules"].as_array_mut().unwrap().push(json!({
        "id":"unlisted","decision":"ask","fallback":true,
        "conditions":{"domain":"mcp","server":{"one_of":["connector","remote"]},
            "tool":{"not":{"one_of":["docs_search","delete","review"]}}}}));
    let config = json!({"schema_version":2,
        "packs":[{"id":"acme/connector","version":"1.0.0","path":"pack.yml"}]});
    let folder = assert_fs::TempDir::new().unwrap();
    let context = configure_project_with(folder.path(), &config, &[pack.to_string()], None);
    let root = Path::new(&context.project_root);
    configure(root, "claude", "acme", "acme-connector");

    assert_reply(root, "claude", "search", Some("ask"));
    hand(
        root,
        &json!({"claude":{"acme":{"tools":{"search":"allow","review":"allow","delete":"allow"}}}}),
    );
    assert_reply(root, "claude", "search", Some("allow"));
    assert_reply(root, "claude", "review", Some("ask"));
    assert_reply(root, "claude", "delete", Some("deny"));
}

/// A server the user configures for every project takes the decisions Hub
/// handed for the user, and a project's decisions never reach it.
fn user_scope() {
    let config = json!({"schema_version":2,"packs":[]});
    let (_folder, context) = project(&config, None);
    let root = Path::new(&context.project_root);
    let home = std::env::home_dir().unwrap();
    fs::remove_file(root.join(".agents/mcp_config.json")).unwrap();
    write_servers(&home.join(".gemini/config/mcp_config.json"));
    hand_all(root, &json!({"tools":{"search":"allow"}}));
    assert_reply(root, "agy", "search", None);
    hand_user(&home, &json!({"agy":{"acme":{"tools":{"search":"allow"}}}}));
    assert_reply(root, "agy", "search", Some("allow"));
}
