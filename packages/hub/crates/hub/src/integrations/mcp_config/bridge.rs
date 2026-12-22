//! Passthrough entries: the native HTTP entry that reaches a remote server
//! through Hub's loopback passthrough and names `hub mcp auth headers` as its
//! headers helper, the arguments of the stdio relay entry for agents without
//! a headers helper, how to read a passthrough entry back, and the project
//! credential IDs passthrough entries carry. Earlier stdio bridge entries are
//! still recognized so setup can rewrite them.

use super::Client;
use crate::integrations::mcp_auth::passthrough::Address;
use crate::integrations::mcp_project;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{fmt::Write, path::Path};

/// The port committed passthrough entries use.
pub(crate) const PORT: u16 = 4850;

/// What a passthrough entry carries; every value is public.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BridgeArgs {
    pub(crate) url: String,
    pub(crate) client_id: Option<String>,
    pub(crate) callback_url: Option<String>,
    pub(crate) callback_port: Option<u16>,
    pub(crate) project_id: Option<String>,
}

/// An earlier stdio bridge entry: the server it reached, and whether it sent
/// a static secret Hub held (`--auth secret`), which no entry carries now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Legacy {
    pub(crate) args: BridgeArgs,
    pub(crate) static_secret: bool,
}

const PREFIX: [&str; 3] = ["mcp", "auth", "bridge"];
/// The arguments after `hub` of the relay, before its passthrough address.
const RELAY: [&str; 3] = ["mcp", "auth", "relay"];
/// The arguments after `hub` of the headers helper.
const HELPER: &str = "mcp auth headers";

impl BridgeArgs {
    /// The passthrough address of this server. A preregistered client goes in
    /// the address: Hub logs in with it through its own callback, and agents
    /// register with Hub as for any other server.
    pub(crate) fn address(&self) -> Result<Address> {
        let address = Address::new(self.project_id.as_deref(), &self.url)?;
        match &self.client_id {
            Some(client) => address.with_client(client),
            None => Ok(address),
        }
    }

    /// The native entry reaching this server through the passthrough, whose
    /// headers helper runs `command`: `hub` or an absolute path to it. The
    /// entry carries no OAuth client settings; the agent registers with Hub.
    pub(crate) fn entry_running(&self, client: Client, command: &str) -> Value {
        let url = self.passthrough_url();
        // The helper is one command line, and agents differ in how they split
        // it, so a path that needs quoting falls back to `hub` from `PATH`.
        let plain = |c: char| c.is_alphanumeric() || r"/\:._-+@~".contains(c);
        let command = if command.chars().all(plain) {
            command
        } else {
            "hub"
        };
        let helper = format!("{command} {HELPER}");
        match client {
            Client::Claude => json!({"type": "http", "url": url, "headersHelper": helper}),
            Client::Codex => json!({"url": url, "http_headers_helper": helper}),
        }
    }

    fn passthrough_url(&self) -> String {
        self.address()
            .map_or_else(|_| self.url.clone(), |address| address.url(PORT))
    }

    /// The arguments after `hub` of the stdio relay entry that reaches this
    /// server through the passthrough, for agents without a headers helper.
    pub(crate) fn relay_args(&self) -> Vec<String> {
        RELAY
            .iter()
            .map(|part| (*part).to_owned())
            .chain([self.passthrough_url()])
            .collect()
    }

    /// Whether a native entry, in any agent's format, runs the relay.
    pub(crate) fn is_relay_entry(entry: &Value) -> bool {
        let runs_hub = entry
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(is_hub);
        let args = entry.get("args").and_then(Value::as_array);
        runs_hub
            && args.is_some_and(|args| {
                args.len() == RELAY.len() + 1
                    && args.iter().zip(RELAY).all(|(arg, part)| arg == part)
            })
    }

    /// The passthrough address a native entry reaches: its `url`, or a relay
    /// entry's last argument. Managed routes read and rewrite it in both.
    pub(crate) fn entry_address(entry: &Value) -> Option<&str> {
        if Self::is_relay_entry(entry) {
            return entry["args"].as_array()?.last()?.as_str();
        }
        entry.get("url")?.as_str()
    }

    /// Replace the address [`Self::entry_address`] reads.
    pub(crate) fn set_entry_address(entry: &mut Value, address: String) {
        if Self::is_relay_entry(entry)
            && let Some(last) = entry["args"]
                .as_array_mut()
                .and_then(|args| args.last_mut())
        {
            *last = Value::String(address);
        } else {
            entry["url"] = Value::String(address);
        }
    }

    /// Read a passthrough entry back; `None` for any other entry.
    pub(crate) fn from_entry(entry: &Value) -> Option<Self> {
        let object = entry.as_object()?;
        if object
            .get("type")
            .is_some_and(|kind| kind.as_str() != Some("http"))
        {
            return None;
        }
        let address = Address::from_url(object.get("url")?.as_str()?).ok()?;
        Some(Self {
            url: address.remote,
            client_id: address.client_id,
            callback_url: None,
            callback_port: None,
            project_id: address.project_id,
        })
    }

    /// Read an earlier stdio bridge entry; `None` for any other entry.
    pub(crate) fn from_legacy_entry(entry: &Value) -> Option<Legacy> {
        if !is_hub(entry.get("command")?.as_str()?) {
            return None;
        }
        if entry
            .get("type")
            .is_some_and(|kind| kind.as_str() != Some("stdio"))
        {
            return None;
        }
        let args: Vec<String> = entry
            .get("args")?
            .as_array()?
            .iter()
            .map(|arg| arg.as_str().map(ToOwned::to_owned))
            .collect::<Option<_>>()?;
        Self::parse(&args)
    }

    /// The arguments after `hub` of an earlier bridge command, in a fixed order.
    #[cfg(test)]
    pub(crate) fn to_args(&self) -> Vec<String> {
        let mut args: Vec<String> = PREFIX.iter().map(|part| (*part).to_owned()).collect();
        let mut push = |flag: &str, value: Option<String>| {
            if let Some(value) = value {
                args.push(flag.to_owned());
                args.push(value);
            }
        };
        push("--project-id", self.project_id.clone());
        push("--url", Some(self.url.clone()));
        push("--client-id", self.client_id.clone());
        push("--callback-url", self.callback_url.clone());
        push(
            "--callback-port",
            self.callback_port.map(|port| port.to_string()),
        );
        args
    }

    /// Read earlier bridge arguments back, in any flag order. `None` when the
    /// arguments are not a complete, unambiguous bridge command.
    fn parse(args: &[String]) -> Option<Legacy> {
        if args.len() < 3 || args[..3] != PREFIX {
            return None;
        }
        let mut parsed = Self {
            url: String::new(),
            client_id: None,
            callback_url: None,
            callback_port: None,
            project_id: None,
        };
        let mut url = None;
        let mut auth = None;
        let mut header = None;
        let mut scheme = None;
        let mut rest = args[3..].iter();
        while let Some(flag) = rest.next() {
            let (flag, value) = match flag.split_once('=') {
                Some((flag, value)) if flag.starts_with("--") => (flag, value.to_owned()),
                _ => (flag.as_str(), rest.next()?.clone()),
            };
            let slot = match flag {
                "--url" => &mut url,
                "--project-id" => &mut parsed.project_id,
                "--client-id" => &mut parsed.client_id,
                "--callback-url" => &mut parsed.callback_url,
                "--auth" => &mut auth,
                "--secret-header" => &mut header,
                "--secret-scheme" => &mut scheme,
                "--callback-port" => {
                    if parsed.callback_port.is_some() {
                        return None;
                    }
                    parsed.callback_port = Some(value.parse().ok()?);
                    continue;
                }
                _ => return None,
            };
            if slot.replace(value).is_some() {
                return None;
            }
        }
        parsed.url = url?;
        let static_secret = match auth.as_deref() {
            Some("secret") => true,
            None | Some("oauth") if header.is_none() && scheme.is_none() => false,
            _ => return None,
        };
        Some(Legacy {
            args: parsed,
            static_secret,
        })
    }
}

/// Whether a command runs Hub: `hub` on `PATH`, or an absolute path to it.
/// On Windows the executable may also be named `hub.exe`, in any case.
fn is_hub(command: &str) -> bool {
    let path = Path::new(command);
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let named = name == "hub" || (cfg!(windows) && name.eq_ignore_ascii_case("hub.exe"));
    named && (path.components().count() == 1 || path.is_absolute())
}

/// Every project ID found in a project's Claude and Codex passthrough entries,
/// and in earlier bridge entries, sorted and deduplicated. Publication also
/// reads its own receipts.
pub(crate) fn project_ids(root: &Path) -> Result<Vec<String>> {
    project_ids_matching(root, |_, _| true)
}

/// Project IDs from native entries selected by client and alias.
pub(crate) fn project_ids_matching(
    root: &Path,
    include: impl Fn(Client, &str) -> bool,
) -> Result<Vec<String>> {
    let mut entries = Vec::new();
    if let Some(bytes) = mcp_project::read(root, Path::new(".mcp.json"))? {
        let config: Value = serde_json::from_slice(&bytes).context("Invalid .mcp.json")?;
        if let Some(servers) = config.get("mcpServers").and_then(Value::as_object) {
            entries.extend(
                servers
                    .iter()
                    .filter(|(alias, _)| include(Client::Claude, alias))
                    .map(|(_, value)| value.clone()),
            );
        }
    }
    if let Some(bytes) = mcp_project::read(root, Path::new(".codex/config.toml"))? {
        entries.extend(
            codex_entries(&bytes)?
                .into_iter()
                .filter(|(alias, _)| include(Client::Codex, alias))
                .map(|(_, entry)| entry),
        );
    }
    let mut ids: Vec<String> = entries
        .iter()
        .filter_map(|entry| {
            BridgeArgs::from_entry(entry)
                .or_else(|| BridgeArgs::from_legacy_entry(entry).map(|legacy| legacy.args))
        })
        .filter_map(|args| args.project_id)
        .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Codex `mcp_servers` tables as JSON values with their keys.
pub(crate) fn codex_entries(bytes: &[u8]) -> Result<Vec<(String, Value)>> {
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
pub(crate) fn toml_value(item: &toml_edit::Item) -> Value {
    match item {
        toml_edit::Item::None => Value::Null,
        toml_edit::Item::Value(value) => toml_scalar(value),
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

fn toml_scalar(value: &toml_edit::Value) -> Value {
    match value {
        toml_edit::Value::String(text) => json!(text.value()),
        toml_edit::Value::Integer(number) => json!(number.value()),
        toml_edit::Value::Float(number) => json!(number.value()),
        toml_edit::Value::Boolean(flag) => json!(flag.value()),
        toml_edit::Value::Datetime(time) => json!(time.value().to_string()),
        toml_edit::Value::Array(items) => Value::Array(items.iter().map(toml_scalar).collect()),
        toml_edit::Value::InlineTable(table) => Value::Object(
            table
                .iter()
                .map(|(key, value)| (key.to_owned(), toml_scalar(value)))
                .collect(),
        ),
    }
}

/// A new random (version 4) UUID.
pub(crate) fn new_project_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("System randomness unavailable"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut text = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        let _ = write!(text, "{byte:02x}");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> BridgeArgs {
        BridgeArgs {
            url: "https://mcp.example.com/mcp".into(),
            client_id: Some("1234.5678".into()),
            callback_url: Some("http://localhost:3118/callback".into()),
            callback_port: Some(3118),
            project_id: Some("3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913".into()),
        }
    }

    fn oauth(args: BridgeArgs) -> Legacy {
        Legacy {
            args,
            static_secret: false,
        }
    }

    #[test]
    fn earlier_secret_entries_are_recognized_and_secret_flags_need_the_secret_adapter() {
        let mut built = args().to_args();
        built.extend(["--auth", "secret", "--secret-header", "X-API-Key"].map(String::from));
        let legacy = json!({"command": "hub", "args": built});
        let read = BridgeArgs::from_legacy_entry(&legacy).unwrap();
        assert!(read.static_secret);
        assert_eq!(read.args, args());
        let parse = |extra: &[&str]| {
            let mut args: Vec<String> = [
                "mcp",
                "auth",
                "bridge",
                "--url",
                "https://mcp.example.com/mcp",
            ]
            .map(String::from)
            .to_vec();
            args.extend(extra.iter().map(|arg| (*arg).to_owned()));
            BridgeArgs::parse(&args)
        };
        assert!(parse(&["--auth", "secret"]).unwrap().static_secret);
        assert!(!parse(&["--auth", "oauth"]).unwrap().static_secret);
        assert_eq!(parse(&["--secret-header", "X-API-Key"]), None);
        assert_eq!(
            parse(&["--auth", "oauth", "--secret-scheme", "Token"]),
            None
        );
        assert_eq!(parse(&["--auth", "password"]), None);
    }

    #[test]
    fn arguments_have_a_fixed_order_and_parse_back_in_any_order() {
        let built = args().to_args();
        assert_eq!(
            built,
            [
                "mcp",
                "auth",
                "bridge",
                "--project-id",
                "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913",
                "--url",
                "https://mcp.example.com/mcp",
                "--client-id",
                "1234.5678",
                "--callback-url",
                "http://localhost:3118/callback",
                "--callback-port",
                "3118"
            ]
        );
        assert_eq!(BridgeArgs::parse(&built), Some(oauth(args())));
        let reordered: Vec<String> = [
            "mcp",
            "auth",
            "bridge",
            "--url=https://mcp.example.com/mcp",
            "--callback-port",
            "3118",
        ]
        .map(String::from)
        .to_vec();
        let parsed = BridgeArgs::parse(&reordered).unwrap().args;
        assert_eq!(parsed.callback_port, Some(3118));
        assert_eq!(parsed.project_id, None);
        for invalid in [
            &["mcp", "serve"][..],
            &["mcp", "auth", "bridge"],
            &["mcp", "auth", "bridge", "--url", "a", "--url", "b"],
            &["mcp", "auth", "bridge", "--url", "a", "--other", "b"],
            &[
                "mcp",
                "auth",
                "bridge",
                "--url",
                "a",
                "--callback-port",
                "x",
            ],
        ] {
            let invalid: Vec<String> = invalid.iter().map(|s| (*s).to_owned()).collect();
            assert_eq!(BridgeArgs::parse(&invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn passthrough_entries_round_trip_with_the_helper_and_a_preregistered_client() {
        // The client goes in the address; agent callbacks do not apply.
        let expected = BridgeArgs {
            callback_url: None,
            callback_port: None,
            ..args()
        };
        let claude = args().entry_running(Client::Claude, "hub");
        assert_eq!(claude["type"], "http");
        assert_eq!(
            claude["url"],
            "http://127.0.0.1:4850/p/3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913/c/1234.5678/https/mcp.example.com/mcp"
        );
        assert_eq!(claude["headersHelper"], "hub mcp auth headers");
        assert!(claude.get("oauth").is_none());
        let codex = args().entry_running(Client::Codex, "/opt/acme/bin/hub");
        assert_eq!(
            codex["http_headers_helper"],
            "/opt/acme/bin/hub mcp auth headers"
        );
        assert!(codex.get("oauth").is_none());
        let spaced = args().entry_running(Client::Claude, "/opt/acme tools/hub");
        assert_eq!(spaced["headersHelper"], "hub mcp auth headers");
        for entry in [claude, codex] {
            assert_eq!(BridgeArgs::from_entry(&entry), Some(expected.clone()));
        }
        let registered = BridgeArgs {
            client_id: None,
            ..expected.clone()
        };
        let plain = registered.entry_running(Client::Codex, "hub");
        assert_eq!(
            plain["url"],
            "http://127.0.0.1:4850/p/3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913/https/mcp.example.com/mcp"
        );
        assert_eq!(BridgeArgs::from_entry(&plain), Some(registered));
        let direct = json!({"type": "http", "url": "https://mcp.example.com/mcp"});
        assert_eq!(BridgeArgs::from_entry(&direct), None);
        let stdio = json!({"type": "stdio", "command": "hub", "args": ["mcp", "serve"]});
        assert_eq!(BridgeArgs::from_entry(&stdio), None);
    }

    #[test]
    fn relay_entries_carry_the_passthrough_address_and_run_hub() {
        let relay = args().relay_args();
        assert_eq!(
            relay,
            [
                "mcp",
                "auth",
                "relay",
                "http://127.0.0.1:4850/p/3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913/c/1234.5678/https/mcp.example.com/mcp"
            ]
        );
        let mut entry = json!({"command": "hub", "args": relay});
        assert!(BridgeArgs::is_relay_entry(&entry));
        assert_eq!(BridgeArgs::from_legacy_entry(&entry), None);
        entry["command"] = json!("acme");
        assert!(!BridgeArgs::is_relay_entry(&entry));
        let serve = json!({"command": "hub", "args": ["mcp", "serve"]});
        assert!(!BridgeArgs::is_relay_entry(&serve));

        // Managed routes read and rewrite the address in either entry form.
        entry["command"] = json!("hub");
        BridgeArgs::set_entry_address(&mut entry, "http://127.0.0.1:4850/x".into());
        assert_eq!(
            BridgeArgs::entry_address(&entry),
            Some("http://127.0.0.1:4850/x")
        );
        assert_eq!(entry["args"][2], "relay");
        let mut http = args().entry_running(Client::Claude, "hub");
        BridgeArgs::set_entry_address(&mut http, "http://127.0.0.1:4850/y".into());
        assert_eq!(
            BridgeArgs::entry_address(&http),
            Some("http://127.0.0.1:4850/y")
        );
    }

    #[test]
    fn earlier_bridge_commands_are_recognized_only_when_they_run_hub() {
        let mut entry = json!({"type": "stdio", "command": "hub", "args": args().to_args()});
        assert_eq!(BridgeArgs::from_legacy_entry(&entry), Some(oauth(args())));
        let absolute = if cfg!(windows) {
            r"C:\Acme\bin\Hub.exe"
        } else {
            "/opt/acme/bin/hub"
        };
        entry["command"] = json!(absolute);
        assert!(BridgeArgs::from_legacy_entry(&entry).is_some());
        entry["command"] = json!("bin/hub");
        assert!(BridgeArgs::from_legacy_entry(&entry).is_none());
        entry["command"] = json!("acme");
        assert!(BridgeArgs::from_legacy_entry(&entry).is_none());
    }

    #[test]
    fn project_ids_are_collected_from_passthrough_and_earlier_bridge_entries() {
        let root = assert_fs::TempDir::new().unwrap();
        assert_eq!(project_ids(root.path()).unwrap(), Vec::<String>::new());
        assert_eq!(new_project_id().unwrap().len(), 36);
        std::fs::write(
            root.path().join(".mcp.json"),
            serde_json::to_vec(
                &json!({"mcpServers":{"acme":args().entry_running(Client::Claude, "hub")}}),
            )
            .unwrap(),
        )
        .unwrap();
        std::fs::create_dir(root.path().join(".codex")).unwrap();
        std::fs::write(
            root.path().join(".codex/config.toml"),
            "[mcp_servers.other]\ncommand = \"hub\"\nargs = [\"mcp\", \"auth\", \"bridge\", \"--project-id\", \"0f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913\", \"--url\", \"https://other.example.com/mcp\"]\n",
        )
        .unwrap();
        assert_eq!(
            project_ids(root.path()).unwrap(),
            [
                "0f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913",
                "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913"
            ]
        );
    }
}
