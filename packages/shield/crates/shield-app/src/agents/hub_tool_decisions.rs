//! Tool decisions Hub hands to Shield.
//!
//! When Shield is the permission authority of a Hub configuration, Hub writes
//! no tool approvals into agent settings. `hub setup` reviews the decisions in
//! its MCP definitions and records them in one file of its state folder: the
//! project's for servers the project configures, the user's for servers
//! configured for every project. Shield reads that file when it decides a
//! call and applies Hub's decision beneath its own rules ([`Hub::decides`]).
//! It reads the entries Hub owns for the call's server and nothing else, so
//! both tools go by the same values. An entry that is not a decision decides
//! nothing.
use super::mcp_scopes::HostServer;
use crate::configuration;
use crate::policy::{self, Decision, resolution::compiled::ResolvedMcp};
use crate::review::Error;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The file in a project. A new project's `access_paths.deny_write` keeps
/// agents from changing it, as it does for agent settings.
pub(crate) const PROJECT_FILE: &str = ".hub/local/agent-config/tool-decisions.json";
/// The file below the user's home folder.
const USER_FILE: &str = ".hub/agent-config/tool-decisions.json";
/// The key holding each agent's servers, by the alias that agent knows them by.
const DECISIONS: &str = "decisions";
/// A server's key for the tools it names.
const TOOLS: &str = "tools";
/// A server's key for the tools without a decision of their own.
const DEFAULT: &str = "default";
/// The reason an evaluation gives, and the source of its guidance, when Hub's
/// decision and not a Shield rule decided the call.
pub(crate) const REASON: &str = "hub-tool-decision";

fn user_file() -> Option<PathBuf> {
    let home = std::env::home_dir().filter(|home| home.is_absolute())?;
    Some(home.join(USER_FILE))
}

/// Whether Hub handed decisions that could apply in `root`: the project or
/// the user has the file. Where neither does, a call costs what it did
/// without this module.
fn handed(root: &Path) -> bool {
    let exists = |path: PathBuf| path.symlink_metadata().is_ok();
    exists(root.join(PROJECT_FILE)) || user_file().is_some_and(exists)
}

/// The server `agent` configures as `namespace`, with Hub's decision for
/// `tool`, where something could decide the call: pack integrations are
/// installed, Hub handed decisions, or one of the project's own rules names
/// the tool. The agent's hook and `policy_evaluate` both start here, so they
/// bind the same server. `None` leaves the call to the agent's own
/// permissions.
///
/// # Errors
/// The agent's MCP settings cannot identify the server while pack
/// integrations or a rule that asks or denies depend on it. Otherwise the
/// agent decides.
pub(crate) fn host_server(
    evaluator: &configuration::Evaluator,
    agent: &str,
    root: &Path,
    cwd: &Path,
    (namespace, tool): (&str, &str),
) -> Result<Option<(HostServer, Option<Hub>)>, Error> {
    let integrations = evaluator.has_mcp_integrations();
    if !integrations && !handed(root) && evaluator.custom_mcp_rule(None, tool)?.is_none() {
        return Ok(None);
    }
    let managed = evaluator.effective().mcp_connections();
    let host = match super::mcp_scopes::host_server(agent, root, cwd, namespace, managed) {
        Ok(Some(host)) => host,
        Ok(None) => return Ok(None),
        Err(_) if !integrations && !restricted(evaluator, agent, namespace, tool)? => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    // The project's policy for a connection Shield manages decides its calls.
    let shield_manages = managed
        .values()
        .any(|connection| connection.agents.get(agent) == Some(&host.alias));
    let hub = if shield_manages {
        None
    } else {
        Hub::find(root, agent, &host.alias, host.source, tool)
    };
    Ok(Some((host, hub)))
}

/// Whether one of the project's own rules can ask about or deny `tool` on the
/// server `agent` calls as `namespace`. Codex spells a hyphen in a server's
/// name as an underscore, so there such a rule for any server counts.
fn restricted(
    evaluator: &configuration::Evaluator,
    agent: &str,
    namespace: &str,
    tool: &str,
) -> Result<bool, Error> {
    let rewritten = agent == "codex" && namespace.contains('_');
    let server = (!rewritten).then(|| format!("host:{namespace}"));
    let decision = evaluator.custom_mcp_rule(server.as_deref(), tool)?;
    Ok(decision.is_some_and(|decision| decision > Decision::Allow))
}

/// Whether Shield takes calls of `tool` on `server`: a pack matches it, Hub
/// handed a decision or one of the project's own rules names the tool. Any
/// other call is the agent's, whatever its context.
///
/// # Errors
/// The compiled rules are invalid.
pub(crate) fn takes(
    evaluator: &configuration::Evaluator,
    server: &ResolvedMcp,
    hub: Option<Hub>,
    tool: &str,
) -> Result<bool, Error> {
    Ok(!server.matches.is_empty()
        || hub.is_some()
        || evaluator
            .custom_mcp_rule(Some(&server.server), tool)?
            .is_some())
}

/// Whether a call Shield [`takes`] still goes to the agent's own permissions:
/// a rule names the tool but did not decide `evaluation`, and neither a pack
/// nor Hub covers the call.
pub(crate) fn left_to_agent(
    server: &ResolvedMcp,
    hub: Option<Hub>,
    evaluation: &policy::Evaluation,
) -> bool {
    server.matches.is_empty() && hub.is_none() && undecided(evaluation)
}

/// The decision a handed value spells.
fn decision(value: &Value) -> Option<Decision> {
    match value.as_str()? {
        "allow" => Some(Decision::Allow),
        "ask" => Some(Decision::Ask),
        "deny" => Some(Decision::Deny),
        _ => None,
    }
}

/// Whether an agent reports the tool Hub's definition names `written` as
/// `reported`. Some agents replace punctuation in a tool's name before their
/// hook sees it: with underscores, or in Copilot CLI with hyphens, which
/// leaves underscores alone. So each character that is no letter or digit
/// matches itself, an underscore, or a hyphen unless it is an underscore.
fn reported_as(written: &str, reported: &str) -> bool {
    written.chars().count() == reported.chars().count()
        && written
            .chars()
            .zip(reported.chars())
            .all(|(written, reported)| {
                written == reported
                    || (!written.is_ascii_alphanumeric()
                        && (reported == '_' || (reported == '-' && written != '_')))
            })
}

/// Whether Shield's rules left `evaluation`'s call undecided: nothing matched
/// it, or only a pack's fallback for the tools it does not name asked. A
/// review of the command a tool maps to is Shield's own decision.
fn undecided(evaluation: &policy::Evaluation) -> bool {
    evaluation.fallback_only_ask()
        && matches!(
            evaluation.reason,
            "unmatched-normalized-request" | "matched-policy"
        )
}

/// Hub's decision for one tool of one server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hub {
    decision: Decision,
}

impl Hub {
    /// Hub's decision for `tool` of the server `agent` configures as `alias`
    /// in the scope `source`, when Hub handed one. A named tool outranks the
    /// server's default. Where a rewritten name matches several named tools,
    /// the strictest of their decisions applies.
    fn find(root: &Path, agent: &str, alias: &str, source: &str, tool: &str) -> Option<Self> {
        let path = if source == "host-user" {
            user_file()?
        } else {
            root.join(PROJECT_FILE)
        };
        let text = super::mcp_scopes::read(&path).ok()??;
        let document = crate::json::parse(text.as_bytes()).ok()?;
        let server = document.get(DECISIONS)?.get(agent)?.get(alias)?;
        let tools = match server.get(TOOLS) {
            Some(tools) => Some(tools.as_object()?),
            None => None,
        };
        let named = tools
            .into_iter()
            .flatten()
            .filter(|(written, _)| reported_as(written, tool))
            .map(|(_, value)| decision(value))
            .collect::<Option<Vec<_>>>()?;
        let decision = match named.into_iter().max() {
            Some(decision) => decision,
            None => decision(server.get(DEFAULT)?)?,
        };
        Some(Self { decision })
    }

    pub(crate) fn decision(self) -> Decision {
        self.decision
    }

    /// Whether this decision, not Shield's own evaluation `shield`, is the
    /// call's outcome. Both declarations count: where Shield's rules left the
    /// call undecided, Hub's decision stands. Where a rule decided it, the
    /// stricter of the two does, so a Shield Ask or Deny outranks a Hub Allow
    /// and a Hub Ask or Deny outranks a Shield Allow.
    pub(crate) fn decides(self, shield: &policy::Evaluation) -> bool {
        self.outranks(shield.decision, undecided(shield))
    }

    fn outranks(self, shield: Decision, undecided: bool) -> bool {
        undecided || self.decision > shield
    }

    /// Record in an evaluation's explanation that this decision decided the
    /// call, in place of the guidance Shield's own outcome carried. A new
    /// Shield rule would not change an Ask or a Deny, so its guidance names
    /// the definition instead. An Allow needs none.
    pub(crate) fn explain(self, explanation: &mut Value) {
        explanation["decision"] = json!(self.decision);
        explanation["reason"] = json!(REASON);
        let message = match self.decision {
            Decision::Allow => {
                if let Some(fields) = explanation.as_object_mut() {
                    fields.remove("guidance");
                }
                return;
            }
            Decision::Ask => {
                "Hub's definition of this MCP server asks before this tool runs, and a Shield rule cannot allow it. To stop the prompt, change the tool's decision in the definition and run `hub setup`."
            }
            Decision::Deny => {
                "Hub's definition of this MCP server denies this tool, and a Shield rule cannot allow it. To permit it, change the tool's decision in the definition and run `hub setup`."
            }
        };
        explanation["guidance"] = json!([{"source":REASON,"message":message}]);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    /// Hand `decisions`, the value of the file's `decisions` key, to the
    /// project at `root`.
    pub(crate) fn hand(root: &Path, decisions: &Value) {
        write(&root.join(PROJECT_FILE), decisions);
    }

    /// Hand `decisions` to the user whose home folder is `home`.
    pub(crate) fn hand_user(home: &Path, decisions: &Value) {
        write(&home.join(USER_FILE), decisions);
    }

    fn write(path: &Path, decisions: &Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, json!({"decisions":decisions}).to_string()).unwrap();
    }

    /// The decision for `tool` of the server `agent` configures as `alias` in
    /// the project at `root`.
    fn find(root: &Path, agent: &str, alias: &str, tool: &str) -> Option<Decision> {
        Hub::find(root, agent, alias, "host-project", tool).map(Hub::decision)
    }

    #[test]
    fn a_named_tool_outranks_the_servers_default_and_agents_are_separate() {
        let temp = assert_fs::TempDir::new().unwrap();
        let root = temp.path();
        hand(
            root,
            &json!({"claude":{"acme":{"default":"allow","tools":{"delete":"deny","write":"ask"}}},
                "codex":{"acme":{"tools":{"read":"deny"}}},
                // What a withdrawn server can leave behind.
                "agy":{"acme":{"tools":{}}}}),
        );
        assert_eq!(find(root, "claude", "acme", "read"), Some(Decision::Allow));
        assert_eq!(find(root, "claude", "acme", "delete"), Some(Decision::Deny));
        assert_eq!(find(root, "claude", "acme", "write"), Some(Decision::Ask));
        assert_eq!(find(root, "claude", "other", "read"), None);
        assert_eq!(find(root, "codex", "acme", "read"), Some(Decision::Deny));
        assert_eq!(find(root, "agy", "acme", "read"), None);

        // Without a default, an unnamed tool has no Hub decision.
        assert_eq!(find(root, "codex", "acme", "write"), None);

        // A tool may carry the name of either key.
        hand(
            root,
            &json!({"claude":{"acme":{"default":"deny","tools":{"default":"allow","tools":"ask"}}}}),
        );
        assert_eq!(
            find(root, "claude", "acme", "default"),
            Some(Decision::Allow)
        );
        assert_eq!(find(root, "claude", "acme", "tools"), Some(Decision::Ask));
        assert_eq!(find(root, "claude", "acme", "read"), Some(Decision::Deny));
    }

    #[test]
    fn a_rewritten_tool_name_keeps_the_strictest_decision_handed_for_it() {
        let temp = assert_fs::TempDir::new().unwrap();
        let root = temp.path();
        let find = |tool| find(root, "claude", "acme", tool);
        hand(
            root,
            &json!({"claude":{"acme":{"default":"allow","tools":{"admin.purge":"deny"}}}}),
        );
        assert_eq!(find("admin.purge"), Some(Decision::Deny));
        assert_eq!(find("admin_purge"), Some(Decision::Deny));
        // Copilot CLI's spelling.
        assert_eq!(find("admin-purge"), Some(Decision::Deny));
        assert_eq!(find("adminxpurge"), Some(Decision::Allow));
        assert_eq!(find("admin_purge_"), Some(Decision::Allow));

        // An agent may report a hyphen as an underscore too.
        hand(
            root,
            &json!({"claude":{"acme":{"default":"allow","tools":{"admin-purge":"deny"}}}}),
        );
        assert_eq!(find("admin-purge"), Some(Decision::Deny));
        assert_eq!(find("admin_purge"), Some(Decision::Deny));
        assert_eq!(find("adminxpurge"), Some(Decision::Allow));

        // No agent reports an underscore as a hyphen, so that is another tool.
        hand(
            root,
            &json!({"claude":{"acme":{"default":"allow","tools":{"admin_purge":"deny"}}}}),
        );
        assert_eq!(find("admin_purge"), Some(Decision::Deny));
        assert_eq!(find("admin-purge"), Some(Decision::Allow));

        // Two tools an agent reports under one name.
        hand(
            root,
            &json!({"claude":{"acme":{"tools":{"admin_purge":"allow","admin.purge":"ask"}}}}),
        );
        assert_eq!(find("admin_purge"), Some(Decision::Ask));
        assert_eq!(find("admin.purge"), Some(Decision::Ask));
        assert_eq!(find("admin"), None);
    }

    #[test]
    fn an_entry_that_is_no_decision_decides_nothing() {
        let temp = assert_fs::TempDir::new().unwrap();
        let root = temp.path();
        let read = || find(root, "claude", "acme", "read");
        assert_eq!(read(), None, "no file");
        let path = root.join(PROJECT_FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for text in [
            "",
            "[]",
            r#"[{"claude":{"acme":{"default":"allow"}}}]"#,
            r#"{"decisions":{"claude":{"acme":"allow"}}}"#,
            r#"{"decisions":{"claude":{"acme":{"read":"allow"}}}}"#,
            r#"{"decisions":{"claude":{"acme":{"tools":{"read":"approve"}}}}}"#,
            r#"{"decisions":{"claude":{"acme":{"tools":{"read":{"allow":null}}}}}}"#,
            r#"{"decisions":{"claude":{"acme":{"default":"allow","tools":["read"]}}}}"#,
            r#"{"decisions":{"claude":{"acme":{"default":"allow","tools":{"read":true}}}}}"#,
            r#"{"decisions":{"claude":{"acme":{"default":["allow"]}}}}"#,
            r#"{"decisions":{"claude":{"acme":{"tools":{"read":"deny","read":"allow"}}}}}"#,
        ] {
            fs::write(&path, text).unwrap();
            assert_eq!(read(), None, "{text}");
        }
        // Hub's entries apply beside a key this reader does not know.
        fs::write(
            &path,
            r#"{"decisions":{"claude":{"acme":{"tools":{"read":"allow"}}}},"version":2}"#,
        )
        .unwrap();
        assert_eq!(read(), Some(Decision::Allow));
        // A link could name a file someone else wrote.
        #[cfg(unix)]
        {
            let target = root.join("target.json");
            fs::rename(&path, &target).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert_eq!(read(), None, "a symlink");
        }
    }

    #[test]
    fn both_declarations_count_and_the_stricter_explicit_one_stands() {
        use Decision::{Allow, Ask, Deny};
        let hub = |decision| Hub { decision };
        // Shield's rules left the call undecided: Hub's decision stands.
        for decision in [Allow, Ask, Deny] {
            assert!(hub(decision).outranks(Ask, true));
        }
        // A Shield rule's Ask or Deny outranks a Hub Allow.
        assert!(!hub(Allow).outranks(Ask, false));
        assert!(!hub(Allow).outranks(Deny, false));
        assert!(!hub(Allow).outranks(Allow, false));
        // A Hub Ask or Deny outranks a Shield rule's Allow.
        assert!(hub(Ask).outranks(Allow, false));
        assert!(hub(Deny).outranks(Allow, false));
        assert!(hub(Deny).outranks(Ask, false));
        assert!(!hub(Ask).outranks(Deny, false));
    }

    #[test]
    fn an_ask_or_deny_names_the_definition_and_an_allow_needs_no_guidance() {
        // What a pack's fallback Ask leaves in the explanation.
        let explained = |decision| {
            let mut explanation = json!({"decision":"ask","reason":"matched-policy",
                "guidance":[{"source":"pack","message":"Add a rule for this tool."}]});
            Hub { decision }.explain(&mut explanation);
            explanation
        };
        assert_eq!(
            explained(Decision::Allow),
            json!({"decision":"allow","reason":REASON})
        );
        for decision in [Decision::Ask, Decision::Deny] {
            let explanation = explained(decision);
            assert_eq!(explanation["decision"], json!(decision));
            assert_eq!(explanation["guidance"].as_array().unwrap().len(), 1);
            assert_eq!(explanation["guidance"][0]["source"], REASON);
            let message = explanation["guidance"][0]["message"].as_str().unwrap();
            assert!(message.contains("hub setup"), "{message}");
        }
    }
}
