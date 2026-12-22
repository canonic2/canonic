//! Observed command evidence and non-command proposals for agent policy review.
use serde_json::{Value, json};
use std::path::Path;

/// Shared installation guidance for startup, pack offers and conversation prompts.
pub const PACK_SETUP_GUIDANCE: &str = "pack_info exposes declared setup/settings. pack_add.settings selects optional settings whose values the review form collects; omitted optional settings are not requested. Available settings may not express every restriction. Local storage does not restrict targets.";

pub(crate) const UNMATCHED_RULE: &str = "policy_propose can prepare a matching pack or rule for review; preparation does not activate permission.";
pub(crate) const CHECK_EXECUTABLE_SETTING: &str =
    "suggestion_list exposes any matching installed pack settings and custom-rule evidence.";

#[must_use]
pub fn check_executable_setting(guidance: &Value) -> bool {
    guidance["source"] == "decisive"
        && guidance["request"]["executable"]
            .as_str()
            .is_some_and(|path| Path::new(path).is_absolute())
        && guidance["alternatives"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| {
                    item == CHECK_EXECUTABLE_SETTING
                        || item == UNMATCHED_RULE
                        // Saved observations retain the wording from their build.
                        || item == "Check suggestion_list for a matching installed pack setting before proposing a custom rule."
                        || item == "If it should run without asking, propose a pack or rule that covers it with policy_propose."
                })
        })
}

/// Whether a matched pack rule's guidance for this operation asks for a project
/// rule proposal, as pack rules for project scripts do. Standalone requests
/// share a null operation reference. Shield's own generic advice has no rule
/// reference and does not count.
#[must_use]
pub fn invited(guidance: &Value, operation_ref: &Value) -> bool {
    guidance
        .as_array()
        .into_iter()
        .flatten()
        .filter(|guidance| guidance["operation_ref"] == *operation_ref)
        .filter(|guidance| guidance["rule_ref"]["scope"] == "pack")
        .flat_map(|guidance| guidance["alternatives"].as_array().into_iter().flatten())
        .any(|alternative| {
            alternative
                .as_str()
                .is_some_and(|text| text.contains("policy_propose"))
        })
}

/// Internal exact-command representation for evidence,
/// limited to the project when the request was normalized to run there.
pub fn decisive_command(guidance: &Value) -> Option<Value> {
    if guidance["source"] != "decisive" {
        return None;
    }
    let request = &guidance["request"];
    let arguments: Option<Vec<&str>> = request["arguments"]
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect();
    let mut change = command(request["executable"].as_str()?, &arguments?)?;
    if request["cwd"] == "project" {
        change["rule"]["conditions"]["cwd"] = json!({"within":{"root":"project"}});
        let reason = change["rule"]["reason"].as_str().unwrap_or_default();
        let reason = format!(
            "{} in the project without asking.",
            reason.trim_end_matches(" without asking.")
        );
        change["rule"]["reason"] = json!(reason);
    }
    Some(change)
}

/// An internal rule shape for command evidence; never offered to agents as a draft.
pub(crate) fn command(executable: &str, arguments: &[&str]) -> Option<Value> {
    if executable.is_empty()
        || arguments.len() > 64
        || [executable]
            .iter()
            .chain(arguments)
            .any(|word| word.len() > 512 || word.contains('\0'))
    {
        return None;
    }
    let shown = std::iter::once(executable)
        .chain(arguments.iter().copied())
        .collect::<Vec<_>>()
        .join(" ");
    Some(json!({"kind":"rule_add","rule":{
        "id":identifier("allow", &shown),
        "decision":"allow",
        "reason":format!("Allow `{}` without asking.", excerpt(&shown)),
        "conditions":{"domain":"argv","executable":executable,
            "arguments":{"kind":"exact","values":arguments}}}}))
}

/// Installing a registry pack whose rules decide this kind of command.
#[must_use]
pub fn pack(reference: &str) -> Value {
    json!({"kind":"pack_add","reference":reference})
}

/// A rule allowing every web search. A query can carry project text, so the
/// reason says so for the user reviewing it.
#[must_use]
pub fn web_search() -> Value {
    json!({"kind":"rule_add","rule":{
        "id":"allow-web-search",
        "decision":"allow",
        "reason":"Allow web searches without asking; queries can include project text.",
        "conditions":{"domain":"web","action":"search","query":{"regex":"(?s).*"}}}})
}

/// Loopback names a local development server answers on.
const LOOPBACK: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

/// A rule for the URL's site and subdomains on any port, without endpoint or
/// query restrictions. Loopback URLs share a local-server allowance.
pub fn web_fetch(url: &str) -> Option<Value> {
    fetch(url, local_fetch)
}

/// [`web_fetch`] for an agent host's own web tool; a loopback URL allows that
/// tool's fetches from every local server.
pub fn host_web_fetch(url: &str) -> Option<Value> {
    fetch(url, local_host_fetch)
}

fn fetch(url: &str, local: fn() -> Value) -> Option<Value> {
    let parsed = url::Url::parse(url).ok()?;
    let scheme = parsed.scheme();
    let host = parsed.host_str()?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    if LOOPBACK.contains(&host) || host.ends_with(".localhost") {
        return Some(local());
    }
    let domain = if matches!(parsed.host(), Some(url::Host::Domain(_))) {
        psl::domain_str(host)
    } else {
        None
    };
    let site = domain.unwrap_or(host);
    let mut url = json!({"schemes":["http","https"],"hosts":[site]});
    if domain.is_some() {
        url["subdomains"] = json!(true);
    }
    let scope = if domain.is_some() {
        " and its subdomains"
    } else {
        ""
    };
    Some(json!({"kind":"rule_add","rule":{
        "id":identifier("allow-fetch", site),
        "decision":"allow",
        "reason":format!("Allow HTTP(S) fetches from {site}{scope} on any port without asking."),
        "conditions":{"domain":"web","action":"fetch","url":url}}}))
}

/// GET/HEAD downloads from local servers, without permission to follow redirects.
fn local_fetch() -> Value {
    json!({"kind":"rule_add","rule":{
        "id":"allow-fetch-localhost",
        "decision":"allow",
        "reason":"Allow GET/HEAD requests to localhost and its subdomains on any port without following redirects.",
        "conditions":{"domain":"web","action":"fetch",
            "request_fields":{"/client":{"exact":"shell"},"/redirects":{"exact":"none"}},
            "url":{"schemes":["http","https"],"hosts":LOOPBACK,"subdomains":true}}}})
}

/// Agent web-tool fetches from local servers. Shell downloads keep their own
/// redirect-limited rule.
fn local_host_fetch() -> Value {
    json!({"kind":"rule_add","rule":{
        "id":"allow-agent-fetch-localhost",
        "decision":"allow",
        "reason":"Allow the agent's web tool to fetch pages from localhost and its subdomains on any port without asking.",
        "conditions":{"domain":"web","action":"fetch",
            "request_fields":{"/client":{"exact":"agent"}},
            "url":{"schemes":["http","https"],"hosts":LOOPBACK,"subdomains":true}}}})
}

/// An extra readable or writable folder outside the project.
#[must_use]
pub fn folder(access: &str, path: &Path) -> Option<Value> {
    let path = path.to_str()?;
    (["read", "write"].contains(&access) && Path::new(path).is_absolute() && path.len() <= 4096)
        .then(|| json!({"kind":"access_path_add","access":access,"path":path}))
}

/// The tool arguments, linked to the history entry that prompted them. The
/// agent adds its own reason; the server derives the retry key.
#[must_use]
pub fn arguments(change: &Value, entry: Option<&str>) -> Value {
    let mut value = json!({"change":change});
    if let Some(entry) = entry.filter(|entry| entry.len() <= 128) {
        value["source_entry_id"] = json!(entry);
    }
    value
}

/// The sentence an agent reads: what to call, with what, and what the user does.
pub fn offer(arguments: &Value) -> String {
    if arguments["change"]["kind"] == "pack_add" {
        let input = json!({"reference":arguments["change"]["reference"]});
        let observed = arguments["source_entry_id"]
            .as_str()
            .map_or_else(String::new, |entry| format!(" Observed request {entry}."));
        return format!(
            "{PACK_SETUP_GUIDANCE} pack_add accepts base arguments {input} with selected settings and returns an inactive proposal; policy_apply requires apply_arguments unchanged for approval.{observed}"
        );
    }
    let entry = arguments["source_entry_id"]
        .as_str()
        .map_or_else(String::new, |entry| format!(" and source_entry_id {entry}"));
    format!(
        "policy_propose accepts change {}{entry} with agent_reason; policy_apply requires the returned apply_arguments unchanged for user approval.",
        arguments["change"]
    )
}

/// No executable policy is guessed from one command. The agent reviews its
/// effects and the documented grammar before authoring a reusable rule.
pub const COMMAND_OFFER: &str = "policy_propose links review_ids to a grouped review; policy_apply requires apply_arguments unchanged. Observed commands do not establish the safety of scripts, lifecycle hooks or other argument variants. Decline or cancellation ends the offer.";
pub const RECURRING_COMMAND_GUIDANCE: &str = "policy_propose supports packs and bounded custom rules. Supplied command_checks require 3-33 examples within 16 KiB: two different allowed argument vectors (one when every Allow rule has exact arguments and no pack changes) and one Ask or Deny boundary. Linked families with multiple observed variants require two observed Allow variants. Optional rule-design workflow: skill://shield/custom-rules/SKILL.md.";

fn excerpt(text: &str) -> String {
    let mut short: String = text.chars().take(120).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    short
}

/// A readable rule identity: a prefix, the request's words and a short digest so
/// different requests never share one.
fn identifier(prefix: &str, text: &str) -> String {
    let mut slug = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let digest = crate::policy::fingerprint(text.as_bytes());
    format!(
        "{prefix}-{}-{}",
        slug.trim_matches('-'),
        &digest[digest.len() - 8..]
    )
    .replace("--", "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_setting_evidence_survives_guidance_wording_changes() {
        let executable = std::env::current_dir().unwrap().join("acme-tool");
        for alternative in [
            CHECK_EXECUTABLE_SETTING,
            UNMATCHED_RULE,
            "Check suggestion_list for a matching installed pack setting before proposing a custom rule.",
            "If it should run without asking, propose a pack or rule that covers it with policy_propose.",
        ] {
            let mut guidance = json!({"source":"decisive","request":{"executable":executable},"alternatives":[alternative]});
            assert!(check_executable_setting(&guidance));
            guidance["request"]["executable"] = json!("tool");
            assert!(!check_executable_setting(&guidance));
            guidance["request"]["executable"] = json!(executable);
            guidance["source"] = json!("authored");
            assert!(!check_executable_setting(&guidance));
        }
    }

    fn evaluator(change: &Value) -> crate::configuration::Evaluator {
        use crate::configuration::{Candidate, Evaluator};
        use crate::policy::Scope;
        let document = crate::policy::rules::document(&[change["rule"].clone()]).unwrap();
        let candidate = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n")
            .unwrap()
            .capture(&[], Some(&document.to_string()))
            .unwrap();
        Evaluator::new(vec![(Scope::Project, candidate)]).unwrap()
    }

    /// A typed agent web-tool fetch, as native hooks submit it.
    fn host_fetch(evaluator: &crate::configuration::Evaluator, cwd: &str, url: &str) -> String {
        use crate::policy::resolution::normalized::{Context, Input};
        let input = Input::Web {
            action: "fetch".into(),
            query: None,
            url: Some(url.into()),
            method: Some("GET".into()),
            conditions: json!({"client":"agent"}),
            original_input: json!({"kind":"web","action":"fetch","url":url}),
        };
        let context = Context {
            cwd: cwd.into(),
            environment: None,
            working_files: None,
        };
        let request = crate::policy::Request {
            executable: "shield:web-fetch".into(),
            arguments: vec![url.into()],
            cwd: cwd.into(),
            project: cwd.into(),
        };
        let result = evaluator
            .evaluate_resource(&request, &input, &context, &|| Ok(()))
            .unwrap();
        serde_json::to_value(result.decision)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn web_site_drafts_cover_site_boundaries_without_endpoints_or_ports() {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().to_str().unwrap();
        for (source, site, allowed, refused) in [
            (
                "https://api.example.co.uk:8443/v1?q=x",
                "example.co.uk",
                "http://docs.example.co.uk:9000/other?q=y",
                "https://other.co.uk/",
            ),
            (
                "https://api.alice.github.io/v1",
                "alice.github.io",
                "https://alice.github.io/other",
                "https://bob.github.io/",
            ),
            (
                "https://docs.example.com/guide",
                "example.com",
                "https://api.example.com/other",
                "https://example.com.evil.test/",
            ),
        ] {
            let change = host_web_fetch(source).unwrap();
            assert_eq!(change["rule"]["conditions"]["url"]["hosts"], json!([site]));
            assert!(change["rule"]["conditions"]["url"].get("path").is_none());
            assert!(change["rule"]["conditions"]["url"].get("ports").is_none());
            let evaluator = evaluator(&change);
            assert_eq!(host_fetch(&evaluator, cwd, allowed), "allow");
            assert_eq!(host_fetch(&evaluator, cwd, refused), "ask");
        }
        let ip = host_web_fetch("http://192.0.2.1:8080/").unwrap();
        assert!(ip["rule"]["conditions"]["url"].get("subdomains").is_none());
        let bare_suffix = host_web_fetch("https://github.io/").unwrap();
        assert!(
            bare_suffix["rule"]["conditions"]["url"]
                .get("subdomains")
                .is_none()
        );
    }

    #[test]
    fn loopback_host_fetch_drafts_cover_agent_web_tools_only() {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().to_str().unwrap();
        let change = host_web_fetch("http://localhost:3000/health").unwrap();
        let evaluator = evaluator(&change);
        for (url, expected) in [
            ("http://localhost:3000/health", "allow"),
            ("http://127.0.0.1:8080/", "allow"),
            ("http://auth.workspace.localhost:51075/csrf-token", "allow"),
            ("http://notlocalhost:51075/", "ask"),
            ("http://localhost.evil.test/", "ask"),
            ("https://example.com/", "ask"),
        ] {
            assert_eq!(host_fetch(&evaluator, cwd, url), expected, "{url}");
        }
        // Shell downloads keep their redirect-limited draft.
        let result = crate::shell::analyze(
            "curl -q -L http://localhost:3000/health",
            crate::shell::Dialect::Bash,
            cwd,
            cwd,
            &evaluator,
        )
        .unwrap();
        assert_eq!(result["decision"], "ask", "{result}");
        // Non-loopback host drafts match the shell form.
        assert_eq!(
            host_web_fetch("https://docs.example.com/"),
            web_fetch("https://docs.example.com/")
        );
    }

    #[test]
    fn loopback_fetch_drafts_require_shell_clients_without_redirects() {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().to_str().unwrap();
        let evaluator = evaluator(&web_fetch("http://localhost:3000/health").unwrap());
        assert_eq!(
            host_fetch(&evaluator, cwd, "http://localhost:3000/health"),
            "ask"
        );
        for (source, expected) in [
            ("curl -q http://localhost:3000/health", "allow"),
            ("curl -q -I http://127.0.0.1:8080/health", "allow"),
            (
                "curl -q http://auth.workspace.localhost:51075/csrf-token",
                "allow",
            ),
            ("curl -q http://notlocalhost:51075/", "ask"),
            ("curl -q http://localhost.evil.test/", "ask"),
            ("curl -q -L http://localhost:3000/health", "ask"),
            ("curl -q https://example.com/", "ask"),
            ("curl -q -X POST http://localhost:3000/health", "ask"),
            (
                "wget --no-hsts --no-netrc --max-redirect=0 -qO- http://localhost:3000/health",
                "allow",
            ),
            (
                "wget --no-hsts --no-netrc -qO- http://localhost:3000/health",
                "ask",
            ),
        ] {
            let result =
                crate::shell::analyze(source, crate::shell::Dialect::Bash, cwd, cwd, &evaluator)
                    .unwrap();
            assert_eq!(result["decision"], expected, "{source}: {result}");
        }
    }

    #[test]
    fn a_command_normalized_into_the_project_drafts_a_project_limited_rule() {
        let guidance = json!({"source":"decisive",
            "request":{"executable":"npm","arguments":["run","dev"],"cwd":"project"}});
        let change = decisive_command(&guidance).unwrap();
        let rule = &change["rule"];
        assert_eq!(
            rule["conditions"]["arguments"]["values"],
            json!(["run", "dev"])
        );
        assert_eq!(
            rule["conditions"]["cwd"],
            json!({"within":{"root":"project"}})
        );
        assert_eq!(
            rule["reason"],
            "Allow `npm run dev` in the project without asking."
        );
        let rule: crate::policy::resolution::normalized::Rule =
            serde_json::from_value(rule.clone()).unwrap();
        assert!(rule.validate().is_ok());
    }

    #[test]
    fn drafts_are_valid_rules_with_stable_distinct_identities() {
        let npm = command("npm", &["install", "express@5"]).unwrap();
        let other = command("npm", &["install", "express@4"]).unwrap();
        assert_ne!(npm["rule"]["id"], other["rule"]["id"]);
        assert_eq!(npm, command("npm", &["install", "express@5"]).unwrap());
        let fetch = web_fetch("https://docs.example.com/guide?q=1").unwrap();
        assert_eq!(
            fetch["rule"]["conditions"]["url"]["hosts"],
            json!(["example.com"])
        );
        // Site allowances cover every port and omit endpoints and queries.
        let ported = web_fetch("https://docs.example.com:8443/").unwrap();
        assert_eq!(ported, fetch);
        let local = web_fetch("http://localhost:3000/health").unwrap();
        assert_eq!(local, web_fetch("http://127.0.0.1:8080/").unwrap());
        assert_eq!(
            local,
            web_fetch("http://grafana.workspace.localhost:51075/api?q=x").unwrap()
        );
        assert_eq!(local["rule"]["conditions"]["url"].get("ports"), None);
        for change in [npm, web_search(), fetch, ported, local] {
            let rule: crate::policy::resolution::normalized::Rule =
                serde_json::from_value(change["rule"].clone()).unwrap();
            rule.validate().unwrap();
        }
        assert!(web_fetch("ftp://docs.example.com/").is_none());
        assert!(folder("read", Path::new("relative")).is_none());
        let args = arguments(
            &folder(
                "read",
                Path::new(crate::test_support::absolute("/acme/shared").as_ref()),
            )
            .unwrap(),
            Some("request-acme"),
        );
        assert_eq!(args["source_entry_id"], "request-acme");
        assert!(args.get("idempotency_key").is_none());
    }
}
