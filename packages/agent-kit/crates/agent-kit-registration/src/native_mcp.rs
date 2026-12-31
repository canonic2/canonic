//! Defines native configuration targets independently of chat backends and assets.

mod login;
pub use crate::events::Client;
use anyhow::{Context, Result, bail, ensure};
pub use login::{callback, login_command, preflight};
use serde_json::{Map, Value, json};
use std::path::Path;

impl Client {
    #[must_use]
    pub fn relative(self, user: bool) -> &'static Path {
        use crate::agents::{claude, codex};
        let file = match (user, self) {
            (false, Client::Claude) => claude::PROJECT_FILE,
            (true, Client::Claude) => claude::USER_FILE,
            (_, Client::Codex) => codex::MCP_FILE,
        };
        Path::new(file.path)
    }

    #[must_use]
    pub const fn helper_key(self) -> &'static str {
        match self {
            Self::Claude => "headersHelper",
            Self::Codex => "http_headers_helper",
        }
    }
    #[must_use]
    pub fn header_entry(self, url: &str, helper: &str) -> Value {
        let mut entry =
            self.host()
                .schema
                .encode_http(url, &std::collections::BTreeMap::new(), None);
        entry[self.helper_key()] = json!(helper);
        entry
    }

    /// The server argument must already be quoted for display in a shell.
    #[must_use]
    pub fn login_hint(self, key: &str) -> String {
        match self {
            Client::Codex => format!("codex mcp login {key}"),
            Client::Claude => format!("/mcp in Claude Code, then authenticate {key}"),
        }
    }
}
/// The MCP server entries in one agent's configuration file, as JSON values.
///
/// # Errors
/// Returns an error if the supplied configuration cannot be decoded.
pub fn entries(client: Client, bytes: Option<&[u8]>) -> Result<Vec<(String, Value)>> {
    let Some(bytes) = bytes else {
        return Ok(Vec::new());
    };
    match client {
        Client::Claude => {
            let config: Value =
                serde_json::from_slice(bytes).context("Invalid Claude Code configuration")?;
            Ok(config
                .get("mcpServers")
                .and_then(Value::as_object)
                .map_or_default(|servers| {
                    servers
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect()
                }))
        }
        Client::Codex => codex_entries(bytes),
    }
}

/// Codex `mcp_servers` tables as JSON values with their keys.
///
/// # Errors
/// Returns an error for invalid UTF-8 or TOML.
pub fn codex_entries(bytes: &[u8]) -> Result<Vec<(String, Value)>> {
    let text = std::str::from_utf8(bytes).context("Invalid Codex configuration encoding")?;
    let doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid Codex configuration"))?;
    let Some(servers) = doc
        .get("mcp_servers")
        .and_then(toml_edit::Item::as_table_like)
    else {
        return Ok(Vec::new());
    };
    Ok(servers
        .iter()
        .map(|(key, item)| (key.to_owned(), toml_value(item)))
        .collect())
}

/// A TOML item as JSON, for comparing entries independently of their encoding.
fn toml_value(item: &toml_edit::Item) -> Value {
    match item {
        toml_edit::Item::None => Value::Null,
        toml_edit::Item::Value(value) => from_scalar(value),
        toml_edit::Item::Table(table) => Value::Object(
            table
                .iter()
                .map(|(key, item)| (key.to_owned(), toml_value(item)))
                .collect(),
        ),
        toml_edit::Item::ArrayOfTables(tables) => Value::Array(
            tables
                .iter()
                .map(|table| toml_value(&toml_edit::Item::Table(table.clone())))
                .collect(),
        ),
    }
}

fn from_scalar(value: &toml_edit::Value) -> Value {
    match value {
        toml_edit::Value::String(text) => json!(text.value()),
        toml_edit::Value::Integer(number) => json!(number.value()),
        toml_edit::Value::Float(number) => json!(number.value()),
        toml_edit::Value::Boolean(flag) => json!(flag.value()),
        toml_edit::Value::Datetime(time) => json!(time.value().to_string()),
        toml_edit::Value::Array(items) => Value::Array(items.iter().map(from_scalar).collect()),
        toml_edit::Value::InlineTable(table) => Value::Object(
            table
                .iter()
                .map(|(key, value)| (key.to_owned(), from_scalar(value)))
                .collect(),
        ),
    }
}

/// Replace only the named servers, retaining unrelated entries and Codex comments.
///
/// # Errors
/// Returns an error for malformed documents or values the native format cannot represent.
pub fn edit<'a>(
    client: Client,
    bytes: Option<&[u8]>,
    changes: impl IntoIterator<Item = (&'a str, &'a Value)>,
) -> Result<Vec<u8>> {
    match client {
        Client::Claude => edit_claude(bytes, changes),
        Client::Codex => edit_codex(bytes, changes),
    }
}

fn edit_claude<'a>(
    bytes: Option<&[u8]>,
    changes: impl IntoIterator<Item = (&'a str, &'a Value)>,
) -> Result<Vec<u8>> {
    let mut config: Value = bytes
        .map_or_else(|| Ok(json!({})), serde_json::from_slice)
        .context("Invalid Claude Code configuration")?;
    ensure!(config.is_object(), "Invalid Claude Code configuration");
    if config.get("mcpServers").is_none() {
        config["mcpServers"] = json!({});
    }
    let servers = config["mcpServers"]
        .as_object_mut()
        .context("Invalid mcpServers map")?;
    for (key, after) in changes {
        servers.insert(key.to_owned(), after.clone());
    }
    let mut bytes = serde_json::to_vec_pretty(&config)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn edit_codex<'a>(
    bytes: Option<&[u8]>,
    changes: impl IntoIterator<Item = (&'a str, &'a Value)>,
) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(bytes.unwrap_or_default())
        .context("Invalid Codex configuration encoding")?;
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid Codex configuration"))?;
    if doc.get("mcp_servers").is_none() {
        let mut servers = toml_edit::Table::new();
        servers.set_implicit(true);
        doc["mcp_servers"] = toml_edit::Item::Table(servers);
    }
    let servers = doc["mcp_servers"]
        .as_table_mut()
        .context("Expected a Codex mcp_servers table")?;
    for (key, after) in changes {
        let desired = after.as_object().context("Invalid entry")?;
        if servers.get(key).is_none_or(|item| !item.is_table()) {
            servers.insert(key, toml_edit::Item::Table(toml_edit::Table::new()));
        }
        let table = servers[key]
            .as_table_mut()
            .context("Expected a Codex server table")?;
        // Touch only keys whose value changes, so comments on the rest survive.
        let stale: Vec<String> = table
            .iter()
            .map(|(name, _)| name.to_owned())
            .filter(|name| !desired.contains_key(name))
            .collect();
        for name in stale {
            table.remove(&name);
        }
        for (name, value) in desired {
            if table.get(name).map(toml_value).as_ref() != Some(value) {
                table.insert(name, toml_item(value)?);
            }
        }
    }
    Ok(doc.to_string().into_bytes())
}

fn toml_item(value: &Value) -> Result<toml_edit::Item> {
    Ok(match value {
        Value::Object(object) => {
            let mut table = toml_edit::Table::new();
            for (name, value) in object {
                table.insert(name, toml_item(value)?);
            }
            toml_edit::Item::Table(table)
        }
        other => toml_edit::Item::Value(toml_scalar(other)?),
    })
}

fn toml_scalar(value: &Value) -> Result<toml_edit::Value> {
    Ok(match value {
        Value::String(text) => text.as_str().into(),
        Value::Bool(flag) => (*flag).into(),
        Value::Number(number) => match number.as_i64() {
            Some(integer) => integer.into(),
            None => number.as_f64().context("Invalid number")?.into(),
        },
        Value::Array(items) => {
            let mut array = toml_edit::Array::new();
            for item in items {
                array.push(toml_scalar(item)?);
            }
            array.into()
        }
        Value::Object(object) => {
            let mut table = toml_edit::InlineTable::new();
            for (name, value) in object {
                table.insert(name, toml_scalar(value)?);
            }
            table.into()
        }
        Value::Null => bail!("Codex configuration cannot hold null"),
    })
}

/// Settings a native remote entry carries, read for moving it to the
/// passthrough: its URL and the agent's own OAuth client settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub url: String,
    pub client_id: Option<String>,
    pub callback_url: Option<String>,
    pub callback_port: Option<u16>,
}

/// Keys that carry fixed credentials in either agent's configuration.
const STATIC_CREDENTIALS: [&str; 5] = [
    "headers",
    "headersHelper",
    "http_headers",
    "env_http_headers",
    "bearer_token_env_var",
];

/// Read a reversible HTTP OAuth entry. Ignore static credentials and unrelated transports.
///
/// # Errors
/// Returns an error for legacy SSE, ambiguous credentials or OAuth settings that cannot round trip.
pub fn remote(client: Client, key: &str, entry: &Value) -> Result<Option<Remote>> {
    let Some(object) = entry.as_object() else {
        return Ok(None);
    };
    let Some(url) = object.get("url").and_then(Value::as_str) else {
        return Ok(None);
    };
    let kind = object.get("type").and_then(Value::as_str);
    if client == Client::Claude && kind.is_some_and(|kind| !matches!(kind, "http" | "sse")) {
        return Ok(None);
    }
    // The passthrough speaks Streamable HTTP; a legacy SSE server would
    // neither work through it nor come back as SSE from `--remove`.
    let legacy = || -> Result<()> {
        ensure!(
            !(client == Client::Claude && kind == Some("sse")),
            "{key} uses the legacy SSE transport; only Streamable HTTP can be converted"
        );
        Ok(())
    };
    let Some(oauth) = object.get("oauth").and_then(Value::as_object) else {
        // A server sending a static credential keeps it: fixed credentials are outside this conversion.
        if STATIC_CREDENTIALS
            .iter()
            .any(|field| object.contains_key(*field))
        {
            return Ok(None);
        }
        legacy()?;
        return Ok(Some(Remote {
            url: url.to_owned(),
            client_id: None,
            callback_url: None,
            callback_port: None,
        }));
    };
    if let Some(field) = STATIC_CREDENTIALS
        .iter()
        .find(|field| object.contains_key(**field))
    {
        bail!("{key} sets both OAuth settings and {field}; remove {field} before converting it");
    }
    legacy()?;
    let names = match client {
        Client::Claude => ["clientId", "callbackUrl", "callbackPort"],
        Client::Codex => ["client_id", "callback_url", "callback_port"],
    };
    // Only these fields round trip; any other setting would be ignored
    // while moved and lost by `--remove`.
    if let Some(other) = oauth.keys().find(|name| !names.contains(&name.as_str())) {
        bail!("{key} sets the OAuth setting {other}, which cannot be preserved");
    }
    let text = |name: &str| {
        oauth
            .get(name)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    };
    let callback_port = match oauth.get(names[2]) {
        None => None,
        Some(port) => Some(
            port.as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .with_context(|| format!("{key} has an invalid OAuth callback port"))?,
        ),
    };
    Ok(Some(Remote {
        url: url.to_owned(),
        client_id: text(names[0]),
        callback_url: text(names[1]),
        callback_port,
    }))
}

/// The passthrough entry for `target`, keeping the entry's settings that do
/// not describe the remote connection (such as timeouts and tool filters).
#[must_use]
pub fn to_passthrough_entry(
    client: Client,
    existing: Option<&Value>,
    target: &Remote,
    url: &str,
    helper: &str,
) -> Value {
    let mut drop = vec![
        "type",
        "url",
        "oauth",
        "command",
        "args",
        "http_headers_helper",
    ];
    drop.extend(STATIC_CREDENTIALS);
    let mut object = keep(existing, &drop);
    let entry = client.header_entry(url, helper);
    for (key, value) in entry.as_object().into_iter().flatten() {
        object.insert(key.clone(), value.clone());
    }
    let names = match client {
        Client::Claude => ["callbackUrl", "callbackPort"],
        Client::Codex => ["callback_url", "callback_port"],
    };
    let mut oauth = Map::new();
    if let Some(url) = &target.callback_url {
        oauth.insert(names[0].into(), json!(url));
    }
    if let Some(port) = target.callback_port {
        oauth.insert(names[1].into(), json!(port));
    }
    if !oauth.is_empty() {
        object.insert("oauth".into(), Value::Object(oauth));
    }
    Value::Object(object)
}

/// The native remote entry rebuilt from a passthrough or earlier bridge
/// target, keeping unrelated settings.
#[must_use]
pub fn to_native_entry(client: Client, existing: Option<&Value>, target: &Remote) -> Value {
    let mut object = keep(
        existing,
        &[
            "type",
            "url",
            "oauth",
            "command",
            "args",
            "env",
            "headersHelper",
            "http_headers_helper",
        ],
    );
    let mut oauth = Map::new();
    let names = match client {
        Client::Claude => {
            object.insert("type".into(), json!("http"));
            ["clientId", "callbackUrl", "callbackPort"]
        }
        Client::Codex => ["client_id", "callback_url", "callback_port"],
    };
    object.insert("url".into(), json!(target.url));
    if let Some(id) = &target.client_id {
        oauth.insert(names[0].into(), json!(id));
    }
    if let Some(url) = &target.callback_url {
        oauth.insert(names[1].into(), json!(url));
    }
    if let Some(port) = target.callback_port {
        oauth.insert(names[2].into(), json!(port));
    }
    if !oauth.is_empty() {
        object.insert("oauth".into(), Value::Object(oauth));
    }
    Value::Object(object)
}

fn keep(existing: Option<&Value>, drop: &[&str]) -> Map<String, Value> {
    existing
        .and_then(Value::as_object)
        .map_or_default(|object| {
            object
                .iter()
                .filter(|(key, _)| !drop.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_a_claude_server_preserves_neighbor_and_entry_order() {
        let before = br#"{"version":1,"mcpServers":{"z":{},"acme":{},"a":{}},"firstRun":false}"#;
        let client = Client::Claude;
        let entry = client.header_entry("https://example.com", "acme-headers");
        let encoded = edit(client, Some(before), [("acme", &entry)]).expect("edit");
        let config: Value = serde_json::from_slice(&encoded).expect("valid JSON");
        assert_eq!(
            config.to_string(),
            r#"{"version":1,"mcpServers":{"z":{},"acme":{"type":"http","url":"https://example.com","headersHelper":"acme-headers"},"a":{}},"firstRun":false}"#
        );
    }
}
