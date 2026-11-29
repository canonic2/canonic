//! Passthrough entries in native agent configuration: building them, reading
//! their remote server back, finding a server's entry by key and converting
//! between a native remote entry and the passthrough entry that replaces it.
//! Earlier stdio bridge entries are read so setup can move or restore them.
//!
//! Scope resolution: at project scope the project root is `--project`, or the
//! nearest ancestor of the current directory holding `.mcp.json`,
//! `.codex/config.toml`, `.hub/` or `.git`, stopping before the account home,
//! or else the current directory.
//! At user scope the files are Claude Code's `~/.claude.json` and Codex's
//! `~/.codex/config.toml` under the account's home directory.

use super::key::Target;
use crate::integrations::mcp_config::bridge;
use crate::integrations::mcp_config::bridge::BridgeArgs;
use crate::integrations::mcp_options::{AuthSelection, Scope};
use crate::integrations::mcp_project;
use crate::integrations::native_client::Client;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const USER_LIMIT: u64 = 16 * 1024 * 1024;
const CLIENTS: [Client; 2] = [Client::Claude, Client::Codex];

/// A passthrough entry found in an agent's configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Located {
    pub(crate) target: Target,
    /// The project root at project scope; `None` at user scope.
    pub(crate) project: Option<PathBuf>,
}

/// The remote server a passthrough entry reaches, or `None` for any other entry.
/// The agent's callback settings ride along under `oauth` so `--remove` can
/// restore them; the agent's login with Hub ignores them.
pub(crate) fn passthrough_target(entry: &Value) -> Option<Target> {
    let mut target = BridgeArgs::from_entry(entry).map(from_args)?;
    if let Some(oauth) = entry.get("oauth").and_then(Value::as_object) {
        let field = |names: [&str; 2]| names.iter().find_map(|name| oauth.get(*name));
        target.callback_url = field(["callbackUrl", "callback_url"])
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        target.callback_port = field(["callbackPort", "callback_port"])
            .and_then(Value::as_u64)
            .and_then(|port| u16::try_from(port).ok());
    }
    Some(target)
}

/// The remote server an earlier stdio bridge entry reached, and whether that
/// entry sent a static secret Hub held.
pub(crate) fn legacy_target(entry: &Value) -> Option<(Target, bool)> {
    BridgeArgs::from_legacy_entry(entry)
        .map(|legacy| (from_args(legacy.args), legacy.static_secret))
}

fn to_args(target: &Target) -> BridgeArgs {
    BridgeArgs {
        url: target.url.clone(),
        client_id: target.client_id.clone(),
        callback_url: target.callback_url.clone(),
        callback_port: target.callback_port,
        project_id: target.project_id.clone(),
    }
}

fn from_args(args: BridgeArgs) -> Target {
    Target {
        url: args.url,
        client_id: args.client_id,
        callback_url: args.callback_url,
        callback_port: args.callback_port,
        project_id: args.project_id,
    }
}

/// Where agent configuration is read and written for one command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Location {
    pub(crate) scope: Scope,
    /// The project root, or the home directory holding the agents' user files.
    pub(crate) dir: PathBuf,
}

impl Location {
    pub(crate) fn resolve(selection: &AuthSelection) -> Result<Self> {
        match selection.scope.unwrap_or_default() {
            Scope::Project => {
                let start = match &selection.project {
                    Some(path) => path.clone(),
                    None => std::env::current_dir().context("Read the current directory")?,
                };
                Ok(Self {
                    scope: Scope::Project,
                    dir: project_root(&start, selection.project.is_some())?,
                })
            }
            Scope::User => {
                ensure!(
                    selection.project.is_none(),
                    "--project and --scope user cannot be combined"
                );
                Ok(Self {
                    scope: Scope::User,
                    dir: agent_home()?,
                })
            }
        }
    }

    /// The configuration file path relative to `dir`.
    pub(crate) fn relative(&self, client: Client) -> &'static Path {
        Path::new(match (self.scope, client) {
            (Scope::Project, Client::Claude) => ".mcp.json",
            (Scope::User, Client::Claude) => ".claude.json",
            (_, Client::Codex) => ".codex/config.toml",
        })
    }

    pub(crate) fn path(&self, client: Client) -> PathBuf {
        self.dir.join(self.relative(client))
    }

    pub(crate) fn project(&self) -> Option<&Path> {
        (self.scope == Scope::Project).then_some(self.dir.as_path())
    }

    pub(crate) fn read(&self, client: Client) -> Result<Option<Vec<u8>>> {
        match self.scope {
            Scope::Project => mcp_project::read(&self.dir, self.relative(client)),
            Scope::User => read_user(&self.path(client)),
        }
    }
}

fn project_root(start: &Path, explicit: bool) -> Result<PathBuf> {
    project_root_below_home(start, explicit, &agent_home()?)
}

fn project_root_below_home(start: &Path, explicit: bool, home: &Path) -> Result<PathBuf> {
    let start = fs::canonicalize(start)
        .with_context(|| format!("Resolve project directory {}", start.display()))?;
    ensure!(start.is_dir(), "Project must be a directory");
    if explicit {
        return Ok(start);
    }
    let home = fs::canonicalize(home).context("Resolve account home directory")?;
    ensure!(
        start != home,
        "The account home is not a project; select --scope user or an explicit --project"
    );
    for dir in start.ancestors() {
        if dir == home {
            break;
        }
        if [
            ".mcp.json",
            ".codex/config.toml",
            ".hub",
            ".config/hub/config.yml",
            ".git",
        ]
        .iter()
        .any(|marker| dir.join(marker).symlink_metadata().is_ok())
        {
            return Ok(dir.to_path_buf());
        }
    }
    Ok(start)
}

/// The home directory holding agents' user configuration: the account's home,
/// or `HUB_TEST_AGENT_HOME` in debug builds.
fn agent_home() -> Result<PathBuf> {
    if cfg!(debug_assertions)
        && let Some(dir) = std::env::var_os("HUB_TEST_AGENT_HOME")
    {
        return Ok(PathBuf::from(dir));
    }
    super::home::account_home()
}

fn read_user(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("Read {}", path.display())),
    };
    ensure!(
        file.metadata()?.is_file(),
        "{} is not a regular file",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(USER_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= USER_LIMIT,
        "{} exceeds the size limit",
        path.display()
    );
    Ok(Some(bytes))
}

/// The MCP server entries in one agent's configuration file, as JSON values.
pub(crate) fn entries(client: Client, bytes: Option<&[u8]>) -> Result<Vec<(String, Value)>> {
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
        Client::Codex => bridge::codex_entries(bytes),
    }
}

/// Find the passthrough entry named `server` in the selected scope's agent
/// configuration (Claude Code first, then Codex).
pub(crate) fn locate(selection: &AuthSelection, server: &str) -> Result<Located> {
    locate_in(&Location::resolve(selection)?, server)
}

pub(crate) fn locate_in(location: &Location, server: &str) -> Result<Located> {
    let mut found: Vec<Target> = Vec::new();
    for client in CLIENTS {
        let bytes = location.read(client)?;
        for (key, entry) in entries(client, bytes.as_deref())? {
            if key == server
                && let Some(target) = passthrough_target(&entry)
            {
                found.push(target);
            }
        }
    }
    let Some(target) = found.first().cloned() else {
        let searched: Vec<String> = CLIENTS
            .iter()
            .map(|client| location.path(*client).display().to_string())
            .collect();
        bail!(
            "No Hub passthrough entry named {server} in {}; run hub mcp auth setup {server} first",
            searched.join(" or ")
        );
    };
    ensure!(
        found.iter().all(|other| *other == target),
        "The Claude Code and Codex passthrough entries for {server} differ; run hub mcp auth setup {server} to make them match"
    );
    Ok(Located {
        target,
        project: location.project().map(Path::to_path_buf),
    })
}

/// Settings a native remote entry carries, read for moving it to the
/// passthrough: its URL and the agent's own OAuth client settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Remote {
    pub(crate) url: String,
    pub(crate) client_id: Option<String>,
    pub(crate) callback_url: Option<String>,
    pub(crate) callback_port: Option<u16>,
}

/// Keys that carry fixed credentials in either agent's configuration.
const STATIC_CREDENTIALS: [&str; 5] = [
    "headers",
    "headersHelper",
    "http_headers",
    "env_http_headers",
    "bearer_token_env_var",
];

/// Read a native remote entry that authenticates with OAuth, or an earlier
/// bridge entry. `Ok(None)` for entries that are neither, including servers
/// that send a static API key or token, which stay as the agent configures
/// them; an error for one that cannot move.
pub(crate) fn remote(client: Client, key: &str, entry: &Value) -> Result<Option<Remote>> {
    if let Some((legacy, static_secret)) = legacy_target(entry) {
        ensure!(
            !static_secret,
            "{key} sends a Hub-held API key through an earlier bridge; restore it with `hub mcp auth setup {key} --remove` and give the agent its key"
        );
        return Ok(Some(Remote {
            url: legacy.url,
            client_id: legacy.client_id,
            callback_url: legacy.callback_url,
            callback_port: legacy.callback_port,
        }));
    }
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
            "{key} uses the legacy SSE transport; Hub's passthrough speaks Streamable HTTP only, so setup cannot move it"
        );
        Ok(())
    };
    let Some(oauth) = object.get("oauth").and_then(Value::as_object) else {
        // A server sending a static credential keeps it: Hub holds no API keys.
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
        bail!(
            "{key} sets both OAuth settings and {field}; an agent runs one headers helper and Hub's passthrough sends one credential, so remove {field} before moving it"
        );
    }
    legacy()?;
    let names = match client {
        Client::Claude => ["clientId", "callbackUrl", "callbackPort"],
        Client::Codex => ["client_id", "callback_url", "callback_port"],
    };
    // Hub's login applies only these; any other setting would be ignored
    // while moved and lost by `--remove`.
    if let Some(other) = oauth.keys().find(|name| !names.contains(&name.as_str())) {
        bail!(
            "{key} sets the OAuth setting {other}, which Hub's login does not apply, so setup cannot move it"
        );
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

impl Remote {
    pub(crate) fn target(&self, project_id: Option<String>) -> Target {
        Target {
            url: self.url.clone(),
            client_id: self.client_id.clone(),
            callback_url: self.callback_url.clone(),
            callback_port: self.callback_port,
            project_id,
        }
    }
}

/// The passthrough entry for `target`, keeping the entry's settings that do
/// not describe the remote connection (such as timeouts and tool filters).
/// `command` is `hub` or an absolute path to it, for the headers helper.
pub(crate) fn to_passthrough_entry(
    client: Client,
    existing: Option<&Value>,
    target: &Target,
    command: &str,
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
    let entry = to_args(target).entry_running(client, command);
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
pub(crate) fn to_native_entry(client: Client, existing: Option<&Value>, target: &Target) -> Value {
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

    const ID: &str = "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913";

    fn target(project: Option<&str>) -> Target {
        Target {
            url: "https://mcp.example.com/mcp".into(),
            client_id: None,
            callback_url: None,
            callback_port: None,
            project_id: project.map(Into::into),
        }
    }

    #[test]
    fn remote_entries_convert_to_passthrough_entries_and_back_keeping_other_settings() {
        let native = json!({"type":"http","url":"https://mcp.example.com/mcp","timeout":30});
        let remote = remote(Client::Claude, "acme", &native).unwrap().unwrap();
        let bridged = to_passthrough_entry(
            Client::Claude,
            Some(&native),
            &remote.target(Some(ID.into())),
            "hub",
        );
        assert_eq!(bridged["timeout"], 30);
        assert_eq!(bridged["type"], "http");
        assert_eq!(
            bridged["url"],
            format!("http://127.0.0.1:4850/p/{ID}/https/mcp.example.com/mcp")
        );
        assert_eq!(bridged["headersHelper"], "hub mcp auth headers");
        assert!(bridged.get("oauth").is_none());
        assert_eq!(passthrough_target(&bridged), Some(target(Some(ID))));
        let restored = to_native_entry(
            Client::Claude,
            Some(&bridged),
            &passthrough_target(&bridged).unwrap(),
        );
        assert_eq!(restored, native);
    }

    #[test]
    fn plain_remote_entries_move_and_static_credentials_stay() {
        let url = "https://mcp.example.com/mcp";
        let plain = remote(Client::Codex, "acme", &json!({"url": url}))
            .unwrap()
            .unwrap();
        assert_eq!((plain.url.as_str(), plain.client_id), (url, None));
        let both = json!({"url":url,"oauth":{},"headers":{"X":"y"}});
        assert!(remote(Client::Claude, "acme", &both).is_err());
        let helper = json!({"url":url,"oauth":{},"headersHelper":"acme-headers"});
        assert!(remote(Client::Claude, "acme", &helper).is_err());
        for (client, entry) in [
            (
                Client::Claude,
                json!({"url":url,"headers":{"X-API-Key":"acme-key"}}),
            ),
            (
                Client::Claude,
                json!({"url":url,"headersHelper":"acme-headers"}),
            ),
            (
                Client::Codex,
                json!({"url":url,"http_headers":{"X-API-Key":"acme-key"}}),
            ),
            (
                Client::Codex,
                json!({"url":url,"bearer_token_env_var":"ACME_KEY"}),
            ),
            (
                Client::Codex,
                json!({"url":url,"env_http_headers":{"X-API-Key":"ACME_KEY"}}),
            ),
        ] {
            assert_eq!(remote(client, "acme", &entry).unwrap(), None, "{entry}");
        }
        let stdio = json!({"command":"acme"});
        assert_eq!(remote(Client::Claude, "acme", &stdio).unwrap(), None);
    }

    #[test]
    fn earlier_bridge_entries_move_unless_they_carried_an_api_key() {
        let bridge = json!({"type":"stdio","command":"hub","args":["mcp","auth","bridge",
            "--project-id",ID,"--url","https://mcp.example.com/mcp"]});
        let moved = remote(Client::Claude, "acme", &bridge).unwrap().unwrap();
        assert_eq!(moved.url, "https://mcp.example.com/mcp");
        assert_eq!(moved.client_id, None);
        let secret = json!({"command":"hub","args":["mcp","auth","bridge",
            "--url","https://mcp.example.com/mcp","--auth","secret"]});
        let error = remote(Client::Codex, "acme", &secret).unwrap_err();
        assert!(error.to_string().contains("--remove"), "{error}");
    }

    #[test]
    fn entries_that_remove_could_not_restore_do_not_move() {
        let url = "https://mcp.example.com/mcp";
        // Legacy SSE: refused unless it sends a static credential, which stays.
        for entry in [
            json!({"type":"sse","url":url,"oauth":{"clientId":"1234.5678"}}),
            json!({"type":"sse","url":url}),
        ] {
            let error = remote(Client::Claude, "acme", &entry).unwrap_err();
            assert!(error.to_string().contains("legacy SSE"), "{error}");
        }
        let keyed = json!({"type":"sse","url":url,"headers":{"X-API-Key":"acme-key"}});
        assert_eq!(remote(Client::Claude, "acme", &keyed).unwrap(), None);
        // OAuth settings Hub's login does not apply.
        let claude =
            json!({"type":"http","url":url,"oauth":{"clientId":"1234.5678","scopes":"read"}});
        let codex = json!({"url":url,"oauth":{"client_id":"1234.5678","authServerMetadataUrl":"https://auth.example.com"}});
        for (client, entry, setting) in [
            (Client::Claude, claude, "scopes"),
            (Client::Codex, codex, "authServerMetadataUrl"),
        ] {
            let error = remote(client, "acme", &entry).unwrap_err();
            assert!(error.to_string().contains(setting), "{error}");
        }
    }

    #[test]
    fn locate_finds_project_and_user_entries_and_refuses_disagreement() {
        let root = assert_fs::TempDir::new().unwrap();
        let project = Location {
            scope: Scope::Project,
            dir: root.path().to_path_buf(),
        };
        assert!(locate_in(&project, "acme").is_err());
        let entry = to_args(&target(Some(ID))).entry_running(Client::Claude, "hub");
        fs::write(
            root.path().join(".mcp.json"),
            serde_json::to_vec(&json!({"mcpServers":{"acme":entry}})).unwrap(),
        )
        .unwrap();
        let located = locate_in(&project, "acme").unwrap();
        assert_eq!(located.target, target(Some(ID)));
        assert_eq!(located.project.as_deref(), Some(root.path()));

        fs::create_dir(root.path().join(".codex")).unwrap();
        fs::write(
            root.path().join(".codex/config.toml"),
            format!("[mcp_servers.acme]\nurl = \"http://127.0.0.1:4850/p/{ID}/https/other.example.com/mcp\"\n"),
        )
        .unwrap();
        assert!(locate_in(&project, "acme").is_err());

        let home = assert_fs::TempDir::new().unwrap();
        let user = Location {
            scope: Scope::User,
            dir: home.path().to_path_buf(),
        };
        fs::write(
            home.path().join(".claude.json"),
            serde_json::to_vec(
                &json!({"mcpServers":{"acme":to_args(&target(None)).entry_running(Client::Claude, "hub")}}),
            )
            .unwrap(),
        )
        .unwrap();
        let located = locate_in(&user, "acme").unwrap();
        assert_eq!(located.target.project_id, None);
        assert_eq!(located.project, None);
    }

    #[test]
    fn project_discovery_stops_before_user_configuration() {
        let root = assert_fs::TempDir::new().unwrap();
        let home = root.path().join("home");
        let project = home.join("acme");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir(home.join(".hub")).unwrap();
        assert_eq!(
            project_root_below_home(&project, false, &home).unwrap(),
            project.canonicalize().unwrap()
        );
        for marker in [".codex/config.toml", ".mcp.json", ".git"] {
            let path = home.join(marker);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "").unwrap();
            assert_eq!(
                project_root_below_home(&project, false, &home).unwrap(),
                project.canonicalize().unwrap()
            );
            fs::remove_file(path).unwrap();
        }
        fs::write(root.path().join(".mcp.json"), "{}").unwrap();
        assert_eq!(
            project_root_below_home(&project, false, &home).unwrap(),
            project.canonicalize().unwrap()
        );
        assert!(project_root_below_home(&home, false, &home).is_err());
        assert_eq!(
            project_root_below_home(&home, true, &home).unwrap(),
            home.canonicalize().unwrap()
        );
        fs::write(project.join(".mcp.json"), "{}").unwrap();
        fs::create_dir(project.join("src")).unwrap();
        assert_eq!(
            project_root_below_home(&project.join("src"), false, &home).unwrap(),
            project.canonicalize().unwrap()
        );
    }

    #[test]
    fn the_project_root_is_the_nearest_configured_ancestor() {
        let root = assert_fs::TempDir::new().unwrap();
        fs::create_dir_all(root.path().join("app/src")).unwrap();
        fs::write(root.path().join(".mcp.json"), "{}").unwrap();
        let found = project_root(&root.path().join("app/src"), false).unwrap();
        assert_eq!(found, fs::canonicalize(root.path()).unwrap());
        let explicit = project_root(&root.path().join("app"), true).unwrap();
        assert_eq!(explicit, fs::canonicalize(root.path().join("app")).unwrap());
    }
}
