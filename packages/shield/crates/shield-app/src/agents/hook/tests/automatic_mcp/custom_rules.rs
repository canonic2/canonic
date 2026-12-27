//! The project's own MCP rules, as each agent's hook and a preview apply them
//! to a server no permission pack covers and Hub handed no decision for.
use super::hub_decisions::{AGENTS, assert_reply, preview, project};
use super::*;

/// What each tool's call comes to. `None` leaves the call to the agent's own
/// permissions.
const CASES: [(&str, Option<&str>); 5] = [
    ("status", Some("allow")),
    ("publish", Some("ask")),
    ("purge", Some("deny")),
    // Its rule lists arguments these calls don't send.
    ("export", None),
    // No rule names it.
    ("search", None),
];

fn rules() -> String {
    let rule = |id: &str, decision: &str, tool: &str| {
        json!({"id":id,"decision":decision,
            "conditions":{"domain":"mcp","server":"host:acme","tool":tool}})
    };
    let mut export = rule("export-monthly", "allow", "export");
    export["conditions"]["arguments"] = json!({"query":"monthly"});
    // A bare name is not the identity of a server from the agent's settings.
    let mut bare = rule("bare-name", "allow", "search");
    bare["conditions"]["server"] = json!("acme");
    let mut absent = rule("absent-server", "allow", "status");
    absent["conditions"]["server"] = json!("host:other");
    let mut hyphen = rule("hyphenated-server", "deny", "purge");
    hyphen["conditions"]["server"] = json!("host:acme-app");
    let mut expired = rule("expired", "deny", "search");
    expired["expires_at"] = json!("2020-01-01T00:00:00Z");
    crate::policy::rules::document(&[
        absent,
        hyphen,
        expired,
        rule("status", "allow", "status"),
        rule("confirm-publish", "ask", "publish"),
        rule("never-purge", "deny", "purge"),
        export,
        bare,
    ])
    .unwrap()
    .to_string()
}

pub(super) fn check() {
    for schema_version in [1, 2] {
        rule_alone(schema_version);
    }
    pack_matched_server();
}

/// A rule decides its tool with no pack and nothing from Hub, on both policy
/// contracts.
fn rule_alone(schema_version: u8) {
    let config = json!({"schema_version":schema_version,"packs":[],"rules":"rules.yml"});
    let (_folder, mut context) = project(&config, Some(&rules()));
    let root = Path::new(&context.project_root).to_path_buf();
    for agent in AGENTS {
        for (tool, expected) in CASES {
            assert_reply(&root, agent, tool, expected);
        }
    }
    for agent in ["claude", "codex"] {
        assert_decision(
            &call(&root, agent, "acme", "export", "monthly"),
            agent,
            "allow",
        );
        // A preview states what the hook does, by either name of the server.
        context.agent = Some(agent.into());
        for server in ["acme", "host:acme"] {
            for (tool, expected) in CASES {
                let data = preview(&context, server, tool);
                let case = format!("{agent} {server} {tool}: {data}");
                assert_eq!(data["decision"], expected.unwrap_or("ask"), "{case}");
                if expected.is_some() {
                    assert_eq!(data["mcp_match"]["server"], "host:acme", "{case}");
                    assert_eq!(data["mcp_match"]["matches"], json!([]), "{case}");
                    assert!(data.get("left_to_agent").is_none(), "{case}");
                } else {
                    assert!(data["mcp_match"].is_null(), "{case}");
                    assert_eq!(data["left_to_agent"], true, "{case}");
                    let next = data["next_action"].as_str().unwrap_or_default();
                    assert!(next.contains("agent's own permissions"), "{case}");
                }
            }
        }
        // A rule for a server the agent's settings don't hold.
        assert_eq!(call(&root, agent, "other", "status", ""), json!({}));
        let data = preview(&context, "host:other", "status");
        assert_eq!(data["left_to_agent"], true, "{agent}: {data}");
        assert_eq!(data["decision"], "ask", "{agent}: {data}");
        assert!(!data.to_string().contains("absent-server"), "{data}");
    }

    // Where the settings cannot name the server, a rule that asks or denies
    // still holds, and any other call is the agent's.
    fs::write(root.join(".mcp.json"), "{").unwrap();
    assert_reply(&root, "claude", "status", None);
    assert_reply(&root, "claude", "search", None);
    for tool in ["publish", "purge"] {
        assert_reply(&root, "claude", tool, Some("deny"));
    }

    // Codex calls both of these servers `acme_app`.
    let (path, first) = configure(&root, "codex", "acme-app", "acme-server");
    let (_, second) = configure(&root, "codex", "acme_app", "acme-server");
    fs::write(path, format!("{first}\n{second}")).unwrap();
    assert_decision(
        &call(&root, "codex", "acme_app", "purge", ""),
        "codex",
        "deny",
    );
    assert_eq!(
        call(&root, "codex", "acme_app", "status", ""),
        json!({}),
        "an Allow needs a server the settings identify"
    );
}

/// Where a pack matches the server, a custom Allow of the tool answers the
/// agent's prompt. A pack's Allow still leaves it to the agent, even when a
/// custom rule allows the command the tool runs.
fn pack_matched_server() {
    let mut pack: Value = serde_json::from_str(&pack()).unwrap();
    pack["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("mcp-command-fields-v1"));
    pack["mcp_integrations"]["connector"]["command_fields"] = json!({
        "run":{"executable":"acme","pointer":"/query","encoding":"posix-literal-v1"}});
    pack["rules"].as_array_mut().unwrap().push(json!({
        "id":"run","decision":"allow",
        "conditions":{"domain":"mcp","server":"connector","tool":"run"}}));
    let status = json!({"id":"status","decision":"allow",
        "conditions":{"domain":"mcp","server":"host:acme","tool":"status"}});
    let command = json!({"id":"report","decision":"allow",
        "conditions":{"domain":"argv","executable":"acme",
            "arguments":{"kind":"exact","values":["report"]}}});
    let rules = crate::policy::rules::document(&[status, command])
        .unwrap()
        .to_string();
    let config = json!({"schema_version":2,"rules":"rules.yml",
        "packs":[{"id":"acme/connector","version":"1.0.0","path":"pack.yml"}]});
    let folder = assert_fs::TempDir::new().unwrap();
    let context = configure_project_with(folder.path(), &config, &[pack.to_string()], Some(&rules));
    let root = Path::new(&context.project_root);
    for agent in ["claude", "codex"] {
        configure(root, agent, "acme", "acme-connector");
    }
    assert_reply(root, "claude", "status", Some("allow"));
    for (tool, query) in [("docs_search", "rename"), ("run", "acme report")] {
        assert_eq!(
            call(root, "claude", "acme", tool, query),
            json!({}),
            "{tool}"
        );
        // Policy does allow both: Codex applies a pack's Allow.
        assert_decision(&call(root, "codex", "acme", tool, query), "codex", "allow");
    }
}
