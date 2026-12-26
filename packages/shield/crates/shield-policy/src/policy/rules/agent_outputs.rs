//! Agent-specific outputs a rule asks for, such as Codex command prefixes,
//! each checked against the rule's own conditions.
use crate::policy::{Decision, Error, rules::Rule};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use super::selectors;

/// The Claude-only declaration published packs use, `agents.claude.permissions`.
pub(crate) const CLAUDE_MCP_PERMISSIONS: &str = "claude-mcp-permissions-v1";
/// The agent-neutral declaration, an integration's `permissions`.
pub(crate) const MCP_TOOL_PERMISSIONS: &str = "mcp-tool-permissions-v1";
pub(crate) const CODEX_EXECUTABLE_PREFIXES: &str = "codex-executable-prefixes-v1";
pub(crate) const CODEX_EXECUTABLE_PREFIXES_V2: &str = "codex-executable-prefixes-v2";
/// Most executable prefixes one pack can declare, independent of rule outputs.
pub(in crate::policy) const MAX_PACK_PREFIXES: usize = 256;
pub(crate) const CODEX_RULE_EXECUTABLE_PREFIXES: &str = "codex-rule-executable-prefixes-v1";
pub(crate) const CODEX_HOME_EXECUTABLE_PREFIXES: &str = "codex-home-executable-prefixes-v1";
pub(crate) const CODEX_RELATIVE_EXECUTABLE_PREFIXES: &str = "codex-relative-executable-prefixes-v1";

pub(in crate::policy) fn validate_executable_prefixes(
    prefixes: &[[String; 1]],
    expected: &mut BTreeSet<String>,
) -> Result<(), Error> {
    if prefixes.len() > MAX_PACK_PREFIXES {
        return Err(Error::Limit);
    }
    let mut seen = BTreeSet::new();
    let mut uses_home_prefix = false;
    let mut uses_relative_prefix = false;
    let mut uses_v2 = prefixes.len() > MAX_PREFIXES;
    for [executable] in prefixes {
        let legacy_basename = matches!(executable.as_bytes(), [first, rest @ ..]
            if first.is_ascii_alphanumeric()
                && rest.iter().all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(byte)));
        let home_relative = selectors::home_executable_suffix(executable).is_some();
        let relative = selectors::relative_executable(executable);
        uses_home_prefix |= home_relative;
        uses_relative_prefix |= relative;
        uses_v2 |= !legacy_basename && !home_relative && !relative;
        let valid = executable.len() <= 128
            && (home_relative
                || relative
                || (!executable.is_empty()
                    && !executable.starts_with(['.', '~'])
                    && (executable == ":"
                        || !executable.chars().any(|c| {
                            c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | ':')
                        }))));
        if !valid || !seen.insert(executable) {
            return Err(Error::Contract(
                "Codex executable prefixes must be unique literal basenames, or ~/ or project-relative executable paths, of at most 128 bytes",
            ));
        }
    }
    if !prefixes.is_empty() {
        expected.insert(CODEX_EXECUTABLE_PREFIXES.into());
        // v2 supplements v1: Registry candidates declare both, and the
        // capability check requires exactly the features used.
        if uses_v2 {
            expected.insert(CODEX_EXECUTABLE_PREFIXES_V2.into());
        }
    }
    if uses_home_prefix {
        expected.insert(CODEX_HOME_EXECUTABLE_PREFIXES.into());
    }
    if uses_relative_prefix {
        expected.insert(CODEX_RELATIVE_EXECUTABLE_PREFIXES.into());
    }
    Ok(())
}

/// Whole-tool decisions an MCP integration declares, separate from call rules.
/// Each agent's setup writes them as that host's own per-tool settings.
pub(crate) type ToolPermissions = BTreeMap<String, Decision>;

/// The Claude-only form published packs declare. It stays Claude's alone:
/// its reviewers approved it for Claude, not for every agent.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpAgents {
    claude: Claude,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Claude {
    permissions: ToolPermissions,
}

impl McpAgents {
    pub(crate) fn claude_permissions(&self) -> &ToolPermissions {
        &self.claude.permissions
    }
}

/// Most tools one integration's permissions can name: high enough that a
/// pack can allow every tool of any real server, so Shield decides each call.
pub(crate) const MAX_TOOL_PERMISSIONS: usize = 2048;

/// Refuse declarations a host cannot write as one exact per-tool setting.
pub(crate) fn validate_tool_permissions(permissions: &ToolPermissions) -> Result<(), Error> {
    if !(1..=MAX_TOOL_PERMISSIONS).contains(&permissions.len()) {
        return Err(Error::Contract(
            "MCP tool permissions must name 1 to 2048 tools",
        ));
    }
    for tool in permissions.keys() {
        if !valid_claude_mcp_tool(tool) {
            return Err(Error::Contract(
                "MCP tool permission requires an exact unqualified tool name",
            ));
        }
    }
    Ok(())
}

/// Names every host can carry as one exact per-tool setting, including a
/// Claude MCP permission rule, where `__` separates alias and tool.
#[must_use]
pub fn valid_claude_mcp_tool(tool: &str) -> bool {
    (1..=128).contains(&tool.len())
        && tool
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        && !tool.contains("__")
}

/// Most prefixes one rule can declare.
pub(in crate::policy) const MAX_PREFIXES: usize = 16;
/// Most positions in one prefix, and most tokens in one position.
pub(in crate::policy) const MAX_TOKENS: usize = 32;

/// A rule's `agents` field.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Agents {
    codex: Codex,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Codex {
    prefixes: Vec<Vec<Token>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    trust_project_node_tests: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    trust_project_node_scripts: bool,
}

/// One prefix position: a literal token, or a list of accepted tokens.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
enum Token {
    One(String),
    Any(Vec<String>),
}

impl Token {
    fn tokens(&self) -> &[String] {
        match self {
            Self::One(token) => std::slice::from_ref(token),
            Self::Any(tokens) => tokens,
        }
    }
}

/// One Codex `prefix_rule` pattern: each position lists its accepted tokens.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct CodexPrefix {
    /// Pack identity, or `custom` for project rules.
    pub owner: String,
    pub rule: String,
    pub pattern: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) trust_project_node_tests: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) trust_project_node_scripts: bool,
}

impl CodexPrefix {
    pub(in crate::policy) fn executable(owner: &str, executable: &str) -> Self {
        Self {
            owner: owner.into(),
            rule: "codex_executable_prefixes".into(),
            pattern: vec![vec![executable.into()]],
            trust_project_node_tests: false,
            trust_project_node_scripts: false,
        }
    }

    #[must_use]
    pub fn has_home_executable(&self) -> bool {
        self.pattern
            .first()
            .iter()
            .flat_map(|position| position.iter())
            .any(|token| selectors::home_executable_suffix(token).is_some())
    }

    /// Local Codex projection. The policy and compiled plan retain the source
    /// tokens so a copied project derives its own executable paths.
    #[must_use]
    pub fn materialized_pattern(&self, home: Option<&Path>) -> Cow<'_, [Vec<String>]> {
        let Some(home) = home.filter(|_| self.has_home_executable()) else {
            return Cow::Borrowed(&self.pattern);
        };
        let mut pattern = self.pattern.clone();
        for source in &self.pattern[0] {
            if let Some(suffix) = selectors::home_executable_suffix(source)
                && let Some(absolute) = selectors::expand_home_executable(suffix, home)
                && !pattern[0].contains(&absolute)
            {
                pattern[0].push(absolute);
            }
        }
        Cow::Owned(pattern)
    }

    /// Whether this pattern covers an argv the way Codex matches it.
    #[must_use]
    pub fn covers(&self, executable: &str, arguments: &[&str]) -> bool {
        let Some((executables, tail)) = self.pattern.split_first() else {
            return false;
        };
        executables.iter().any(|token| {
            token == executable || selectors::executable_literal_matches(token, executable)
        }) && arguments.len() >= tail.len()
            && tail
                .iter()
                .zip(arguments)
                .all(|(position, argument)| position.iter().any(|token| token == argument))
    }
}

/// Match the portable executable spelling used by a reviewed prefix.
#[must_use]
pub fn home_executable_matches(token: &str, executable: &str) -> bool {
    selectors::executable_literal_matches(token, executable)
}

impl Agents {
    pub(super) fn has_executable_prefix(&self) -> bool {
        self.codex.prefixes.iter().any(|prefix| prefix.len() == 1)
    }

    pub(super) fn trusts_project_node_tests(&self) -> bool {
        self.codex.trust_project_node_tests
    }

    pub(super) fn trusts_project_node_scripts(&self) -> bool {
        self.codex.trust_project_node_scripts
    }

    /// Refuse prefixes this rule cannot vouch for. Each prefix starts within
    /// the rule's literal executable and argument prefix, so it never names a
    /// command family wider than the rule; later positions narrow it further.
    pub(in crate::policy) fn validate(&self, rule: &Rule) -> Result<(), Error> {
        if rule.conditions.get("graphql").is_some()
            || rule
                .requirements
                .as_ref()
                .is_some_and(|r| r.get("graphql").is_some())
        {
            return Err(Error::Contract(
                "GraphQL predicates cannot be represented by agent prefixes",
            ));
        }
        // A written prefix would outlive the rule's expiry until the next activation.
        if rule.expires_at.is_some() {
            return Err(Error::Contract("agents cannot be set on an expiring rule"));
        }
        let prefixes = &self.codex.prefixes;
        if prefixes.is_empty() || prefixes.len() > MAX_PREFIXES {
            return Err(Error::Contract(
                "agents.codex.prefixes lists between 1 and 16 prefixes",
            ));
        }
        let bound = bound(rule, self.trusts_project_node_scripts())?;
        for prefix in prefixes {
            validate_pattern(prefix)?;
            // Only a one-position declaration opts an all-arguments rule
            // into executable publication. Legacy policy omits that shape.
            let within = (bound.len() > 1 || prefix.len() == 1)
                && prefix.len() >= bound.len()
                && prefix
                    .iter()
                    .map(Token::tokens)
                    .zip(&bound)
                    .all(|(tokens, allowed)| tokens.iter().all(|t| allowed.contains(t)));
            if !within {
                return Err(Error::Contract(
                    "each agents.codex prefix starts with the rule's executable and argument prefix",
                ));
            }
            if self.trusts_project_node_tests()
                && !matches!(prefix.as_slice(), [name, flag, ..]
                    if name.tokens() == ["node"] && flag.tokens() == ["--test"])
            {
                return Err(Error::Contract(
                    "trusted Node test prefixes must start with node --test",
                ));
            }
            if self.trusts_project_node_scripts()
                && !matches!(prefix.as_slice(), [name, scripts, ..]
                    if name.tokens() == ["node"]
                        && scripts.tokens().iter().all(|s| project_node_script_path(s).is_some()))
            {
                return Err(Error::Contract(
                    "trusted Node script prefixes must start with node and a literal project-relative .js, .cjs or .mjs path",
                ));
            }
        }
        Ok(())
    }
}

/// The Codex prefixes of an active rule that allows.
pub(in crate::policy) fn codex_prefixes(rule: &Rule, owner: &str) -> Vec<CodexPrefix> {
    let Some(agents) = &rule.agents else {
        return Vec::new();
    };
    if rule.decision != Decision::Allow {
        return Vec::new();
    }
    agents
        .codex
        .prefixes
        .iter()
        .map(|prefix| CodexPrefix {
            owner: owner.into(),
            rule: rule.id.clone(),
            pattern: prefix
                .iter()
                .map(|position| position.tokens().to_vec())
                .collect(),
            trust_project_node_tests: agents.trusts_project_node_tests(),
            trust_project_node_scripts: agents.trusts_project_node_scripts(),
        })
        .collect()
}

/// An explicit path relative to the project root, in portable slash spelling.
pub(crate) fn project_node_script_path(argument: &str) -> Option<&str> {
    let path = argument.strip_prefix("./").unwrap_or(argument);
    (!argument.starts_with('-')
        && !path
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '[' | ']' | '{' | '}'))
        && path
            .split('/')
            .all(|component| !matches!(component, "" | "." | ".."))
        && path
            .rsplit_once('.')
            .is_some_and(|(_, suffix)| matches!(suffix, "js" | "cjs" | "mjs")))
    .then_some(path)
}

fn validate_pattern(prefix: &[Token]) -> Result<(), Error> {
    if !(1..=MAX_TOKENS).contains(&prefix.len()) {
        return Err(Error::Contract(
            "an agents.codex prefix has 1 to 32 positions starting with the executable",
        ));
    }
    for tokens in prefix.iter().map(Token::tokens) {
        if !(1..=MAX_TOKENS).contains(&tokens.len())
            || tokens
                .iter()
                .any(|t| t.is_empty() || t.chars().any(char::is_control))
        {
            return Err(Error::Contract(
                "agents.codex prefix tokens are nonempty printable text",
            ));
        }
    }
    Ok(())
}

/// Bounds host prefixes by the rule. Explicit script trust can publish a
/// prefix ending at the script path. Its hook allowance still needs this same
/// rule's applied Allow, including all remaining arguments and requirements.
fn bound(rule: &Rule, project_node_scripts: bool) -> Result<Vec<Vec<String>>, Error> {
    let refuse = Error::Contract(
        "agents.codex needs an argv rule with a literal executable and either any arguments or a literal argument prefix",
    );
    if rule.invocation.is_some() || rule.conditions["domain"] != "argv" {
        return Err(refuse);
    }
    let executable = &rule.conditions["executable"];
    let arguments = &rule.conditions["arguments"];
    let key = match arguments["kind"].as_str() {
        Some("any") => return Ok(vec![literals(executable).ok_or(refuse)?]),
        Some("prefix" | "exact") => "values",
        Some("sequence" | "risk_tokens" | "options") => "prefix",
        _ => return Err(refuse),
    };
    let tokens = arguments[key].as_array().ok_or(Error::Syntax)?;
    if tokens.is_empty() {
        return Err(refuse);
    }
    let tokens = if project_node_scripts {
        &tokens[..1]
    } else {
        tokens
    };
    std::iter::once(executable)
        .chain(tokens)
        .map(|selector| {
            literals(selector).ok_or(Error::Contract(
                "agents.codex needs a rule whose prefix tokens are literal",
            ))
        })
        .collect()
}

pub(super) fn literals(selector: &Value) -> Option<Vec<String>> {
    let values: Vec<&Value> = match selector {
        Value::String(_) => vec![selector],
        Value::Object(fields) if fields.len() == 1 => match fields.iter().next()? {
            (kind, value) if kind == "exact" => vec![value],
            (kind, Value::Array(items)) if kind == "one_of" => items.iter().collect(),
            _ => return None,
        },
        _ => return None,
    };
    values
        .into_iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pack_executable_prefixes_require_only_the_capabilities_they_use() {
        let pack = |prefixes: Value, home_capability| {
            let mut capabilities = vec!["structured-rules-v1", CODEX_EXECUTABLE_PREFIXES];
            if home_capability {
                capabilities.push(CODEX_HOME_EXECUTABLE_PREFIXES);
            }
            crate::policy::Pack::from_yaml(
                &json!({
                    "schema_version": 2, "kind": "pack", "id": "acme/tools", "version": "1.0.0",
                    "description": "Acme commands", "license": "MIT", "maintainers": ["Acme"],
                    "engines": {"shield": env!("CARGO_PKG_VERSION")},
                    "capabilities": capabilities, "codex_executable_prefixes": prefixes,
                    "rules": [],
                })
                .to_string(),
            )
        };
        let mixed = json!([["acme"], ["~/.local/bin/acme-tool"]]);
        assert!(crate::policy::CAPABILITIES.contains(&CODEX_HOME_EXECUTABLE_PREFIXES));
        assert!(pack(mixed.clone(), true).is_ok());
        assert!(pack(json!([["acme"]]), false).is_ok());
        for (prefixes, declared) in [(mixed, false), (json!([["acme"]]), true)] {
            assert!(matches!(
                pack(prefixes, declared),
                Err(Error::Capabilities(_))
            ));
        }
        for token in [
            "~/",
            "~//bin/acme",
            "~/bin/",
            "~/./acme",
            "~/bin/../acme",
            "~/bin\\acme",
            "~/C:/acme",
            "~/bin/acme\n",
            "/bin/acme",
            "./",
            "./../acme",
            "././acme",
            "../bin/acme",
            "bin/../acme",
            "bin//acme",
            "bin/acme/",
            "bin\\acme",
            "./bin\\acme",
            "C:/bin/acme",
            "bin/acme\n",
            "~other/bin/acme",
            "$HOME/bin/acme",
            ".acme",
        ] {
            assert!(
                matches!(pack(json!([[token]]), true), Err(Error::Contract(message))
                    if message.starts_with("Codex executable prefixes")),
                "{token:?}"
            );
        }
        let duplicate = json!([["~/bin/acme"], ["~/bin/acme"]]);
        assert!(pack(duplicate, true).is_err());
        let max_length = format!("~/{}", "é".repeat(63));
        assert!(pack(json!([[format!("{max_length}a")]]), true).is_err());
        assert!(pack(json!([[max_length]]), true).is_ok());
        let excess = (0..=MAX_PREFIXES)
            .map(|n| [format!("~/bin/tool{n}")])
            .collect::<Vec<_>>();
        assert!(
            matches!(pack(json!(excess), true), Err(Error::Capabilities(message))
            if message.contains(CODEX_EXECUTABLE_PREFIXES_V2))
        );
        assert!(pack(json!(excess[..MAX_PREFIXES]), true).is_ok());
    }

    #[test]
    fn pack_executable_prefixes_accept_project_relative_paths_as_written() {
        let pack = |prefixes: Value, capabilities: &[&str]| {
            crate::policy::Pack::from_yaml(
                &json!({
                    "schema_version": 2, "kind": "pack", "id": "acme/tools", "version": "1.0.0",
                    "description": "Acme commands", "license": "MIT", "maintainers": ["Acme"],
                    "engines": {"shield": "*"}, "capabilities": capabilities,
                    "codex_executable_prefixes": prefixes, "rules": [],
                })
                .to_string(),
            )
        };
        let v1 = ["structured-rules-v1", CODEX_EXECUTABLE_PREFIXES];
        let relative = [v1[0], v1[1], CODEX_RELATIVE_EXECUTABLE_PREFIXES];
        assert!(crate::policy::CAPABILITIES.contains(&CODEX_RELATIVE_EXECUTABLE_PREFIXES));
        let max_length = format!("./{}", "a".repeat(126));
        for token in [
            "./acme",
            "./vendor/bin/acme",
            "vendor/bin/acme",
            &max_length,
        ] {
            let prefixes = json!([["acme"], [token]]);
            assert!(pack(prefixes.clone(), &relative).is_ok(), "{token}");
            // A reader without the capability refuses the pack.
            assert!(
                matches!(pack(prefixes, &v1), Err(Error::Capabilities(message))
                    if message.contains(CODEX_RELATIVE_EXECUTABLE_PREFIXES)),
                "{token}"
            );
            let prefix = CodexPrefix::executable("acme/tools", token);
            assert_eq!(
                prefix
                    .materialized_pattern(Some(Path::new("/home/acme")))
                    .as_ref(),
                [vec![token.to_owned()]]
            );
            assert!(prefix.covers(token, &["--filter", "one"]));
            assert!(!prefix.covers("acme", &[]));
        }
        assert!(pack(json!([[format!("{max_length}a")]]), &relative).is_err());
        assert!(pack(json!([["acme"]]), &relative).is_err());
        // The two spellings are separate tokens to Codex, and neither repeats.
        assert!(pack(json!([["./bin/acme"], ["bin/acme"]]), &relative).is_ok());
        assert!(pack(json!([["./bin/acme"], ["./bin/acme"]]), &relative).is_err());
    }

    #[test]
    fn pack_executable_prefixes_v2_gate_extended_names_and_pack_limit() {
        let pack = |prefixes: Value, capabilities: Vec<&str>| {
            crate::policy::Pack::from_yaml(
                &json!({
                    "schema_version":2,"kind":"pack","id":"acme/tools","version":"1.0.0",
                    "description":"Acme commands","license":"MIT","maintainers":["Acme"],
                    "engines":{"shield":"*"},"capabilities":capabilities,
                    "codex_executable_prefixes":prefixes,"rules":[],
                })
                .to_string(),
            )
        };
        let v1 = vec!["structured-rules-v1", CODEX_EXECUTABLE_PREFIXES];
        let v2 = vec![
            "structured-rules-v1",
            CODEX_EXECUTABLE_PREFIXES,
            CODEX_EXECUTABLE_PREFIXES_V2,
        ];
        assert!(crate::policy::CAPABILITIES.contains(&CODEX_EXECUTABLE_PREFIXES_V2));
        for token in [
            "[", ":", "_acme", "-acme", "acme+", "é", "a\"b", "a'b", "a*b",
        ] {
            assert!(pack(json!([[token]]), v2.clone()).is_ok(), "{token:?}");
            assert!(pack(json!([[token]]), v1.clone()).is_err(), "{token:?}");
        }
        for token in [
            "", ".", "..", ".acme", "~acme", "a:b", "::", "a/b", "a\\b", "a b", "a\t", "a\n",
            "a\0", "a\u{7f}", "a\u{85}", "a\u{a0}",
        ] {
            assert!(pack(json!([[token]]), v2.clone()).is_err(), "{token:?}");
        }
        assert!(pack(json!([["é".repeat(64)]]), v2.clone()).is_ok());
        assert!(pack(json!([[format!("{}a", "é".repeat(64))]]), v2.clone()).is_err());
        assert!(pack(json!([["["], ["["]]), v2.clone()).is_err());
        assert!(pack(json!([["[", ":"]]), v2.clone()).is_err());
        assert!(pack(json!([["acme"]]), v2.clone()).is_err());
        assert!(pack(json!([]), v2.clone()).is_err());
        assert!(
            pack(
                json!([["["]]),
                vec!["structured-rules-v1", CODEX_EXECUTABLE_PREFIXES_V2]
            )
            .is_err()
        );
        let all = (0..=MAX_PACK_PREFIXES)
            .map(|n| [format!("tool{n}")])
            .collect::<Vec<_>>();
        for count in [16, 17, 256, 257] {
            assert_eq!(pack(json!(all[..count]), v1.clone()).is_ok(), count <= 16);
            assert_eq!(
                pack(json!(all[..count]), v2.clone()).is_ok(),
                (17..=256).contains(&count)
            );
        }
        let home = json!([["["], ["~/bin/acme"]]);
        assert!(pack(home.clone(), v2.clone()).is_err());
        let mut with_home = v2;
        with_home.push(CODEX_HOME_EXECUTABLE_PREFIXES);
        assert!(pack(home, with_home).is_ok());
        // Pack declarations never enlarge the per-rule output contract.
        let rule = rule(&json!(vec![vec!["acme", "logs", "filter"]; 17]));
        assert!(rule.agents.as_ref().unwrap().validate(&rule).is_err());
    }

    #[test]
    fn home_executable_prefix_keeps_its_literal_when_home_is_unusable() {
        let literal = "~/bin/acme";
        let prefix = CodexPrefix::executable("acme/tools", literal);
        let relative = Path::new("relative-home");
        let control = crate::test_support::absolute("/acme\nhome");
        for home in [None, Some(relative), Some(Path::new(control.as_ref()))] {
            assert_eq!(prefix.materialized_pattern(home).as_ref(), &prefix.pattern);
        }
        assert_eq!(prefix.pattern, vec![vec![literal]]);
    }

    fn rule(prefixes: &Value) -> Rule {
        serde_json::from_value(
            json!({"id":"logs","decision":"allow","agents":{"codex":{"prefixes":prefixes}},
            "conditions":{"domain":"argv","executable":"acme",
            "arguments":{"kind":"options","prefix":["logs",{"one_of":["tail","filter"]}],"flags":[],"values":[],"operands":false}}}),
        )
        .expect("rule")
    }

    #[test]
    fn trusted_project_node_scripts_must_bind_a_literal_relative_script() {
        for (script, accepted) in [
            ("tools/acme.mjs", true),
            ("./tools/acme.cjs", true),
            ("../tools/acme.mjs", false),
            ("/tools/acme.mjs", false),
            ("tools/../acme.mjs", false),
            ("tools/*.mjs", false),
            ("tools/acme.ps1", false),
            ("--import=tools/acme.mjs", false),
        ] {
            let rule: Rule = serde_json::from_value(json!({
                "id":"script","decision":"allow",
                "agents":{"codex":{"prefixes":[["node",script]],"trust_project_node_scripts":true}},
                "conditions":{"domain":"argv","executable":"node",
                    "arguments":{"kind":"sequence","prefix":[script,{"regex":".+"}],"rest":{"kind":"none"}}}
            })).unwrap();
            assert_eq!(
                rule.agents.as_ref().unwrap().validate(&rule).is_ok(),
                accepted,
                "{script}"
            );
        }
    }

    #[test]
    fn codex_rule_executable_prefix_requires_literal_all_argument_scope_without_node_trust() {
        let launch = json!({"id":"launch","decision":"allow",
            "conditions":{"domain":"argv","executable":{"exact":"node"},"arguments":{"kind":"any"}},
            "agents":{"codex":{"prefixes":[["node"]]}}});
        let valid = |row: &Value| crate::policy::rules::document(std::slice::from_ref(row)).is_ok();
        assert!(valid(&launch));
        let (codex, conditions) = ("/agents/codex", "/conditions");
        for (parent, key, value) in [
            (codex, "trust_project_node_tests", json!(true)),
            (codex, "trust_project_node_scripts", json!(true)),
            (codex, "prefixes", json!([[["node", "other"]]])),
            (codex, "prefixes", json!([["node", "--test"]])),
            (conditions, "arguments", json!({"kind":"exact","values":[]})),
            (
                conditions,
                "arguments",
                json!({"kind":"prefix","values":["logs"]}),
            ),
            (
                conditions,
                "arguments",
                json!({"kind":"sequence","prefix":[],"rest":{"kind":"any"}}),
            ),
            (conditions, "executable", json!({"regex":"^node$"})),
            ("", "expires_at", json!("2035-01-01T00:00:00Z")),
        ] {
            let mut row = launch.clone();
            row.pointer_mut(parent).unwrap()[key] = value;
            assert!(!valid(&row), "{row}");
        }
    }

    #[test]
    fn declared_prefixes_stay_within_the_rule_and_follow_its_decision() {
        let allowed = rule(&json!([
            ["acme", "logs", "filter"],
            ["acme", "logs", ["tail", "filter"], "--follow"]
        ]));
        allowed.agents.as_ref().unwrap().validate(&allowed).unwrap();
        let prefixes = codex_prefixes(&allowed, "acme/tools");
        assert_eq!(
            prefixes
                .iter()
                .map(|p| p.pattern.clone())
                .collect::<Vec<_>>(),
            vec![
                vec![vec!["acme"], vec!["logs"], vec!["filter"]],
                vec![
                    vec!["acme"],
                    vec!["logs"],
                    vec!["tail", "filter"],
                    vec!["--follow"]
                ],
            ]
        );
        assert!(prefixes[0].covers("acme", &["logs", "filter", "--since", "1h"]));
        assert!(!prefixes[0].covers("acme", &["--profile", "x", "logs", "filter"]));
        assert!(!prefixes[0].covers("acme", &["logs"]));

        let mut asking = allowed;
        asking.decision = Decision::Ask;
        assert_eq!(codex_prefixes(&asking, "acme/tools"), []);

        for prefixes in [
            // Wider than the rule: it would cover every `acme logs` command.
            json!([["acme", "logs"]]),
            json!([["acme", "logs", ["filter", "delete"]]]),
            json!([["other", "logs", "filter"]]),
            json!([["acme"]]),
            json!([]),
            json!([["acme", "logs", ""]]),
            json!([["acme", "logs", []]]),
        ] {
            let refused = rule(&prefixes);
            assert!(
                refused.agents.as_ref().unwrap().validate(&refused).is_err(),
                "{prefixes}"
            );
        }
        for arguments in [
            json!({"kind":"prefix","values":[{"regex":"^l"}]}),
            json!({"kind":"sequence","prefix":[],"rest":{"kind":"any"}}),
        ] {
            let mut open = rule(&json!([["acme", "logs", "filter"]]));
            open.conditions["arguments"] = arguments;
            assert!(bound(&open, false).is_err());
        }
    }
}
