//! Copilot CLI's MCP files, observed read-only, and the configured server a
//! flattened tool name belongs to.
use crate::{agents::mcp_scopes, mcp_connections::Transport, review::Error};
use serde_json::{Value, json};
use std::path::Path;

/// Servers Copilot configures itself. Shield observes no settings for them,
/// so their calls keep Copilot's permissions.
const BUILT_IN: [&str; 5] = [
    "github-mcp-server",
    "WorkIQ",
    "browser-use",
    "computer-use",
    "github-copilot-browser",
];

/// Copilot caps a tool name at this length, so a name this long may be cut.
const NAME_LIMIT: usize = 64;

/// A transport Shield compares, with the entry settings that identify it.
type Launch = (&'static str, &'static [&'static str]);
const STDIO: Launch = ("stdio", &["command", "args", "env"]);
const HTTP: Launch = ("http", &["url"]);

const AMBIGUOUS: &str = "ambiguous MCP server aliases; another server's name is or begins this one, so Copilot tool names cannot tell the two servers apart; rename one";

/// Stands in for the server of a call Copilot's MCP files could not identify.
/// No server has it: Shield knows a server by a name without `.`.
const UNIDENTIFIED: &str = "copilot.unidentified";

/// Copilot loads the user's `mcp-config.json`, then `.mcp.json` and
/// `.github/mcp.json` from the working directory up to its repository root.
/// Shield reads the enrolled root's parents up to the folder holding `.git`,
/// then the enrolled root down to the working directory. Each server is known
/// by the name Copilot gives it in tool names, so two servers Copilot names
/// alike are duplicates.
pub(super) fn discover(root: &Path, cwd: &Path) -> Result<mcp_scopes::Observation, Error> {
    let mut observed = mcp_scopes::Observation::new(super::SPEC.id, root, cwd);
    let folders = mcp_scopes::repository_layers(root, cwd)?;
    let user = mcp_scopes::configuration("COPILOT_HOME", ".copilot")?;
    add(&mut observed, &user.join("mcp-config.json"), "host-user")?;
    for directory in folders {
        for file in [".mcp.json", ".github/mcp.json"] {
            add(&mut observed, &directory.join(file), "host-project")?;
        }
    }
    refuse_ambiguous(&mut observed);
    Ok(observed)
}

/// The call a flattened `<server>-<tool>` name makes on a configured server.
/// Copilot gives no other server identity, so the longest server name that
/// begins the tool name wins. `None` leaves the call to Copilot: no configured
/// server begins the name, a longer built-in server's name does, or the name
/// is long enough to have been cut.
pub(super) fn operation(
    observed: &mcp_scopes::Observation,
    tool: &str,
    arguments: &Value,
) -> Option<Value> {
    if tool.len() >= NAME_LIMIT {
        return None;
    }
    let configured = observed.entries.keys().map(|name| (name.as_str(), true));
    // A file's server with a built-in server's name is refused as ambiguous.
    // It takes the tie, so its calls reach that refusal.
    let (_, configured, alias, name) = BUILT_IN
        .map(|name| (name, false))
        .into_iter()
        .chain(configured)
        .filter_map(|(alias, configured)| {
            let name = tool.strip_prefix(alias)?.strip_prefix('-')?;
            (!name.is_empty()).then_some((alias.len(), configured, alias, name))
        })
        .max()?;
    (configured && crate::mcp_connections::valid_name(alias))
        .then(|| json!({"kind":"mcp","alias":alias,"tool":name,"arguments":arguments}))
}

/// An MCP call whose server is unknown because Copilot's MCP files cannot be
/// read. Where a pack's MCP rules could apply, the hook's own read of the
/// files refuses the call with the reason; otherwise the call keeps Copilot's
/// permissions. No server is guessed: the stand-in name matches none.
pub(super) fn unidentified(tool: &str, arguments: &Value) -> Option<Value> {
    (tool.len() <= 128)
        .then(|| json!({"kind":"mcp","alias":UNIDENTIFIED,"tool":tool,"arguments":arguments}))
}

/// The name Copilot gives a server in its tool names: the configured name,
/// with `-` for each character other than a letter, a digit, `_` and `-`.
fn flattened(alias: &str) -> String {
    alias
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Refuse a server whose tool names could be another server's, configured or
/// built in: `acme-browser-open` is `open` on `acme-browser` or `browser-open`
/// on `acme`, and no file shows whether Copilot runs its own
/// `github-mcp-server` or a file's.
fn refuse_ambiguous(observed: &mut mcp_scopes::Observation) {
    let names: Vec<String> = observed.entries.keys().cloned().collect();
    for name in &names {
        let begins = |other: &str| {
            name.strip_prefix(other)
                .is_some_and(|rest| rest.starts_with('-'))
        };
        if BUILT_IN.contains(&name.as_str())
            || names.iter().map(String::as_str).chain(BUILT_IN).any(begins)
        {
            observed.refuse(name, AMBIGUOUS);
        }
    }
}

fn add(
    observed: &mut mcp_scopes::Observation,
    path: &Path,
    scope: &'static str,
) -> Result<(), Error> {
    let Some(source) = observed.read(path)? else {
        return Ok(());
    };
    for (alias, entry) in servers(&source)? {
        let (name, transport) = server(&alias, entry);
        observed.add(&name, transport, scope)?;
    }
    Ok(())
}

/// A configured server under the name Copilot gives it. Rules and history
/// know a server by its configured name, so one Copilot calls by another name
/// stays unidentified: its calls keep Copilot's permissions.
fn server(alias: &str, entry: Value) -> (String, Result<Option<Transport>, Error>) {
    let name = flattened(alias);
    let transport = observe(entry).map(|transport| transport.filter(|_| name == alias));
    (name, transport)
}

/// A file's servers: an object of them, alone or under `mcpServers`.
fn servers(source: &str) -> Result<serde_json::Map<String, Value>, Error> {
    let invalid = Error::Invalid("invalid Copilot MCP configuration");
    let Ok(Value::Object(mut document)) = crate::json::parse(source.as_bytes()) else {
        return Err(invalid);
    };
    match document.remove("mcpServers") {
        Some(Value::Object(servers)) => Ok(servers),
        Some(_) => Err(invalid),
        None => Ok(document),
    }
}

/// A server Shield can identify from its launch settings. Other settings,
/// such as headers or a legacy SSE endpoint, leave the server to Copilot's
/// permissions.
fn observe(entry: Value) -> Result<Option<Transport>, Error> {
    let Value::Object(mut fields) = entry else {
        return Err(Error::Invalid("MCP entry must be an object"));
    };
    // Which tools the server offers is not part of which server it is, and an
    // empty header map sends nothing.
    fields.remove("tools");
    if fields.get("headers") == Some(&json!({})) {
        fields.remove("headers");
    }
    let (kind, settings) = match fields.remove("type") {
        None => STDIO,
        Some(Value::String(kind)) => match kind.as_str() {
            "local" | "stdio" => STDIO,
            "http" => HTTP,
            _ => return Ok(None),
        },
        Some(_) => return Err(Error::Invalid("invalid Copilot MCP server type")),
    };
    if fields.keys().any(|key| !settings.contains(&key.as_str())) {
        return Ok(None);
    }
    fields.insert("type".into(), json!(kind));
    serde_json::from_value(Value::Object(fields))
        .map(Some)
        .map_err(|_| Error::Invalid("unsupported MCP connection settings"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observed(aliases: &[&str]) -> mcp_scopes::Observation {
        let folder = std::env::temp_dir();
        let mut observed = mcp_scopes::Observation::new("copilot-cli", &folder, &folder);
        let entry = json!({"type":"local","command":"acme-connector"});
        for alias in aliases {
            let (name, transport) = server(alias, entry.clone());
            observed.add(&name, transport, "host-user").unwrap();
        }
        refuse_ambiguous(&mut observed);
        observed
    }

    fn refused(observed: &mcp_scopes::Observation, name: &str) -> bool {
        observed.entries[name].transport.is_err()
    }

    /// The server and tool a flattened name is attributed to.
    fn call(observed: &mcp_scopes::Observation, tool: &str) -> Option<(String, String)> {
        let operation = operation(observed, tool, &json!({}))?;
        let field = |name: &str| operation[name].as_str().unwrap().to_owned();
        Some((field("alias"), field("tool")))
    }

    /// Asserts the server and tool a flattened name is attributed to.
    fn calls(observed: &mcp_scopes::Observation, name: &str, alias: &str, tool: &str) {
        let expected = Some((alias.to_owned(), tool.to_owned()));
        assert_eq!(call(observed, name), expected, "{name}");
    }

    #[test]
    fn flattened_names_belong_to_the_longest_configured_server() {
        let servers = observed(&["acme", "prod-db"]);
        calls(&servers, "acme-fixture_echo", "acme", "fixture_echo");
        calls(&servers, "prod-db-read", "prod-db", "read");
        for tool in ["other-read", "prod-read", "acme-", "acme"] {
            assert_eq!(call(&servers, tool), None, "{tool}");
        }

        // `acme-browser-open` could be either server's tool, so the longer
        // name is refused; the shorter name's other tools are still its own.
        let servers = observed(&["acme", "acme-browser"]);
        calls(&servers, "acme-browser-open", "acme-browser", "open");
        assert!(refused(&servers, "acme-browser"));
        calls(&servers, "acme-docs_search", "acme", "docs_search");
        assert!(!refused(&servers, "acme"));

        // Copilot writes `acme docs` as `acme-docs`. Under that name the
        // server takes its calls but stays unidentified, is ambiguous beside
        // `acme`, and duplicates a second server Copilot writes the same way.
        let servers = observed(&["acme docs"]);
        calls(&servers, "acme-docs-search", "acme-docs", "search");
        assert_eq!(servers.entries["acme-docs"].transport, Ok(None));
        assert!(refused(&observed(&["acme", "acme docs"]), "acme-docs"));
        assert!(refused(&observed(&["acme-docs", "acme docs"]), "acme-docs"));
    }

    #[test]
    fn names_copilot_owns_or_cuts_keep_its_permissions() {
        // A built-in server's tools are not a shorter configured server's.
        let servers = observed(&["github", "browser"]);
        for tool in ["github-mcp-server-list_issues", "browser-use-open"] {
            assert_eq!(call(&servers, tool), None, "{tool}");
        }
        calls(&servers, "github-list_issues", "github", "list_issues");
        // A file's server with a built-in server's name, or one that name
        // begins, could be either server: its calls reach the refusal.
        for name in ["github-mcp-server", "browser-use-cloud"] {
            let servers = observed(&[name]);
            assert!(refused(&servers, name), "{name}");
            calls(&servers, &format!("{name}-open"), name, "open");
        }

        // A name at Copilot's length cap may have lost its end.
        let servers = observed(&["acme"]);
        let longest = format!("acme-{}", "a".repeat(NAME_LIMIT - 6));
        calls(&servers, &longest, "acme", &longest[5..]);
        assert_eq!(call(&servers, &format!("{longest}a")), None);
    }

    #[test]
    fn servers_are_identified_by_their_launch_settings() {
        let transport = |value: Value| Some(serde_json::from_value::<Transport>(value).unwrap());
        let stdio = transport(json!({"type":"stdio","command":"acme-connector","args":["mcp"]}));
        for entry in [
            json!({"type":"local","command":"acme-connector","args":["mcp"],"tools":["*"]}),
            json!({"type":"stdio","command":"acme-connector","args":["mcp"]}),
            json!({"command":"acme-connector","args":["mcp"]}),
        ] {
            assert_eq!(observe(entry.clone()).unwrap(), stdio, "{entry}");
        }
        let http = transport(json!({"type":"http","url":"https://cloud.example.com/mcp"}));
        for entry in [
            json!({"type":"http","url":"https://cloud.example.com/mcp","tools":["read"]}),
            json!({"type":"http","url":"https://cloud.example.com/mcp","headers":{}}),
        ] {
            assert_eq!(observe(entry.clone()).unwrap(), http, "{entry}");
        }
        // Settings Shield does not compare leave the server unidentified.
        for entry in [
            json!({"type":"http","url":"https://cloud.example.com/mcp","headers":{"X-Acme":"1"}}),
            json!({"type":"sse","url":"https://cloud.example.com/sse"}),
            json!({"url":"https://cloud.example.com/mcp"}),
            json!({"type":"local","command":"acme-connector","cwd":"/acme"}),
        ] {
            assert_eq!(observe(entry.clone()).unwrap(), None, "{entry}");
        }
        for entry in [
            json!("acme-connector"),
            json!({"type":7,"command":"acme-connector"}),
            json!({"type":"local"}),
        ] {
            assert!(observe(entry.clone()).is_err(), "{entry}");
        }

        let aliases = |source: &str| servers(source).map(|servers| servers.len());
        assert_eq!(aliases(r#"{"mcpServers":{"acme":{}}}"#).unwrap(), 1);
        assert_eq!(aliases(r#"{"acme":{},"other":{}}"#).unwrap(), 2);
        for source in ["{", "[]", r#"{"mcpServers":[]}"#] {
            assert!(aliases(source).is_err(), "{source}");
        }
    }
}
