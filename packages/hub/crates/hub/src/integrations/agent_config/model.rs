//! Typed source schemas and their validation. Parsing rejects unknown fields
//! and wrong types; validation enforces cross-field rules and value formats
//! without echoing values in errors.

use super::{Error, Result, yaml};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const SCHEMA_VERSION: u32 = 1;

/// A per-tool permission decision.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Decision {
    Ask,
    Allow,
    Deny,
}

/// The decision for tools without an exact decision. `Allow` approves every
/// current and future tool and is admitted only in shared or personal
/// definitions, not the local layer.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DefaultDecision {
    #[default]
    Ask,
    Allow,
    Deny,
}

/// Who enforces tool permissions.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Authority {
    #[default]
    Hub,
    Shield,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthorityConfig {
    #[serde(default)]
    pub(crate) authority: Authority,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attribution {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) commit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pr: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Package {
    pub(crate) name: String,
    pub(crate) path: String,
}

/// `.hub/config.yml` (or `~/.hub/config.yml` for user scope). It chooses no
/// agents: each developer does, through `hub setup`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SharedConfig {
    pub(crate) schema_version: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) packages: Vec<Package>,
    #[serde(default)]
    pub(crate) permissions: AuthorityConfig,
    #[serde(default, skip_serializing_if = "attribution_is_empty")]
    pub(crate) attribution: Attribution,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) skills: BTreeMap<String, super::skills::model::Values>,
    /// Hub MCP tools set to ask before they run, or to run without asking;
    /// `hub mcp serve` reads them when it starts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) approvals: BTreeMap<String, canonic_mcp_kit::Approval>,
}

fn attribution_is_empty(attribution: &Attribution) -> bool {
    attribution.commit.is_none() && attribution.pr.is_none()
}

/// Local permission overrides for one server.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalPermissions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) default: Option<DefaultDecision>,
    #[serde(default)]
    pub(crate) tools: BTreeMap<String, Decision>,
    /// Exact tools that use the effective default instead of a shared decision.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) use_default_tools: Vec<String>,
}

/// One server's private selection and permission changes.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ServerOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) agents: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) permissions: Option<LocalPermissions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) exposure: Option<Exposure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) targets: Option<BTreeMap<String, Target>>,
}

/// `.hub/local/config.yml`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalConfig {
    pub(crate) schema_version: u32,
    #[serde(default)]
    pub(crate) mcp: BTreeMap<String, ServerOverride>,
    /// Only `authority: shield`, requesting delegation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) permissions: Option<AuthorityConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) skills: BTreeMap<String, super::skills::model::Settings>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Permissions {
    /// Hosts receiving these native approval settings; others retain host policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) agents: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) default: DefaultDecision,
    #[serde(default)]
    pub(crate) tools: BTreeMap<String, Decision>,
}

/// Which catalog tools hosts expose; omission exposes the full catalog.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Exposure {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tools: Option<Vec<String>>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Callback {
    pub(crate) callback_url: String,
    pub(crate) callback_port: u16,
}

/// Per-host alias and native OAuth callback override.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) oauth: Option<Callback>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Transport {
    Stdio,
    Http,
}

/// An environment value: a public literal or a launch-time reference.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum EnvValue {
    Literal(String),
    Reference(EnvReference),
    Port(PortReference),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum Argument {
    Literal(String),
    Port(PortReference),
}

impl Argument {
    fn is_agent(&self) -> bool {
        matches!(self, Self::Literal(value) if value == "{agent}")
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PortReference {
    pub(crate) from_hub_port: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fallback_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) template_from_env: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum HttpUrl {
    Literal(String),
    Route(RouteReference),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RouteReference {
    pub(crate) owner: RouteOwner,
    pub(crate) route: String,
    pub(crate) path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fallback_url: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) catalog: bool,
    #[serde(default, skip_serializing_if = "RouteStart::is_explicit")]
    pub(crate) start: RouteStart,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RouteStart {
    #[default]
    Explicit,
    OnCall,
}

impl RouteStart {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde's skip_serializing_if predicate takes a reference"
    )]
    fn is_explicit(&self) -> bool {
        *self == Self::Explicit
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RouteOwner {
    Hub,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnvReference {
    pub(crate) from_env: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CredentialReference {
    pub(crate) scope: CredentialScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) id: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CredentialScope {
    Project,
    User,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawAuth {
    pub(crate) owner: String,
    pub(crate) method: String,
    #[serde(default)]
    pub(crate) client_id: Option<String>,
    #[serde(default)]
    pub(crate) callback_url: Option<String>,
    #[serde(default)]
    pub(crate) callback_port: Option<u16>,
    #[serde(default)]
    pub(crate) scopes: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) credential: Option<CredentialReference>,
    #[serde(default)]
    pub(crate) header: Option<String>,
    #[serde(default)]
    pub(crate) scheme: Option<String>,
}

/// Every connection field, before the transport decides which are admitted.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawConnection {
    pub(crate) transport: Transport,
    #[serde(default)]
    pub(crate) command: Option<String>,
    #[serde(default)]
    pub(crate) args: Option<Vec<Argument>>,
    #[serde(default)]
    pub(crate) cwd: Option<String>,
    #[serde(default)]
    pub(crate) env: Option<BTreeMap<String, EnvValue>>,
    #[serde(default)]
    pub(crate) inherit_env: Option<bool>,
    #[serde(default)]
    pub(crate) url: Option<HttpUrl>,
    #[serde(default)]
    pub(crate) headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub(crate) auth: Option<RawAuth>,
}

/// An agent lifecycle event a hook runs on, in portable form.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HookEvent {
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    PermissionRequest,
    UserPromptSubmit,
    SessionStart,
    Stop,
    SessionEnd,
    Interrupt,
}

/// One hook or host plugin module a server installs alongside its connection.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hook {
    /// Native handler/definition name where the host requires one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    /// Agents this hook is published to, within the server's own; omission
    /// means all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) agents: Option<Vec<String>>,
    pub(crate) events: Vec<HookEvent>,
    /// The host's tool matcher; omission matches every tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) matcher: Option<String>,
    /// A POSIX shell command line with `{command}`, `{project}`, `{agent}` and `{event}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) command: Option<String>,
    /// A portable JavaScript module written for plugin-hook hosts (`OpenCode` V1).
    #[serde(
        default,
        deserialize_with = "plugin_source",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) plugin: Option<String>,
    /// Seconds before the host stops waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) timeout: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) status_message: Option<String>,
}

/// Shield plugins a definition can name, with their adapter ID. The first
/// supports `OpenCode` 1 only and stays for projects whose Shield still names it.
const SHIELD_PLUGINS: [(&str, &str); 2] = [
    ("shield-opencode-v1", include_str!("shield-opencode-v1.mjs")),
    ("shield-opencode-v2", include_str!("shield-opencode-v2.mjs")),
];

// The only artifact resolver is this binary's offline, versioned copies. Legacy
// source still goes through the same validation and publication review.
fn plugin_source<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let plugin = Option::<Value>::deserialize(deserializer)?;
    let Some(value) = plugin else {
        return Ok(None);
    };
    if let Value::String(source) = value {
        return Ok(Some(source));
    }
    for (adapter, source) in SHIELD_PLUGINS {
        let mut digest = String::with_capacity(64);
        for byte in Sha256::digest(source.as_bytes()) {
            write!(digest, "{byte:02x}").map_err(serde::de::Error::custom)?;
        }
        if value == json!({"adapter":adapter,"sha256":digest}) {
            return Ok(Some(source.to_owned()));
        }
    }
    Err(serde::de::Error::custom(
        "unknown plugin or digest mismatch, check the publisher version",
    ))
}

#[cfg(test)]
#[test]
fn shield_adapter_requires_the_bundled_digest() {
    let (v1, v2) = (SHIELD_PLUGINS[0].1, SHIELD_PLUGINS[1].1);
    // Shield's own tests pin the same digests.
    for (adapter, sha256, source) in [
        (
            "shield-opencode-v1",
            "53dbf512adbf8c2dcd26ece837b7c4d50008cef0bbf02fcfde56656f359b031d",
            v1,
        ),
        (
            "shield-opencode-v2",
            "6b28063ee73677f004e52ea45fd15ef6871dc3c4c023894cac63849c1bbc7100",
            v2,
        ),
    ] {
        let mut hook =
            json!({"events":["pre_tool_use"], "plugin":{"adapter":adapter,"sha256":sha256}});
        let parsed: Hook = serde_json::from_value(hook.clone()).unwrap();
        assert_eq!(parsed.plugin.as_deref(), Some(source));
        hook["plugin"]["sha256"] = json!("wrong");
        assert!(serde_json::from_value::<Hook>(hook).is_err());
    }
}

/// Most hooks one server can declare.
pub(crate) const MAX_HOOKS: usize = 16;
/// Largest inline plugin module source Hub admits in a hook definition.
pub(crate) const MAX_PLUGIN_BYTES: usize = 256 * 1024;

/// `.hub/mcp/<id>.yml`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ServerSource {
    pub(crate) schema_version: u32,
    #[serde(default = "enabled")]
    pub(crate) enabled: bool,
    #[serde(default)]
    pub(crate) agents: Option<Vec<String>>,
    pub(crate) connection: RawConnection,
    #[serde(default)]
    pub(crate) permissions: Permissions,
    #[serde(default)]
    pub(crate) exposure: Exposure,
    #[serde(default)]
    pub(crate) targets: BTreeMap<String, Target>,
    #[serde(default)]
    pub(crate) hooks: Vec<Hook>,
}

fn enabled() -> bool {
    true
}

/// `.hub/local/mcp/<id>.yml`: a complete replacement or local-only connection.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalConnection {
    pub(crate) schema_version: u32,
    pub(crate) connection: RawConnection,
}

/// A validated connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Connection {
    Stdio(Stdio),
    Http(Http),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stdio {
    pub(crate) command: String,
    pub(crate) args: Vec<Argument>,
    pub(crate) cwd: Cwd,
    pub(crate) env: BTreeMap<String, EnvValue>,
    pub(crate) inherit_env: bool,
}

impl Stdio {
    pub(crate) fn uses_agent(&self) -> bool {
        self.args.iter().any(Argument::is_agent)
    }

    pub(crate) fn for_agent(&self, agent: Option<&str>) -> std::borrow::Cow<'_, Self> {
        if let Some(agent) = agent.filter(|_| self.uses_agent()) {
            let mut launch = self.clone();
            for arg in launch.args.iter_mut().filter(|arg| arg.is_agent()) {
                *arg = Argument::Literal(agent.to_owned());
            }
            std::borrow::Cow::Owned(launch)
        } else {
            std::borrow::Cow::Borrowed(self)
        }
    }
}

/// A stdio server's working directory policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Cwd {
    /// The selected checkout's root.
    Project,
    /// A normalized project-relative directory.
    Relative(String),
    /// A private absolute path (local or user configuration only).
    Absolute(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Http {
    pub(crate) url: HttpUrl,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) auth: Auth,
}

/// Who logs in to a remote server, and how.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::enum_variant_names,
    reason = "OAuth names the login method in the documented owner/method pairs"
)]
pub(crate) enum Auth {
    None,
    /// The host logs in itself with these public client settings.
    NativeOAuth {
        client_id: String,
        callback: Callback,
        scopes: Option<Vec<String>>,
    },
    /// Hub holds the OAuth session and hosts run its bridge.
    HubOAuth {
        client_id: Option<String>,
        callback: Option<Callback>,
        scopes: Option<Vec<String>>,
        credential: CredentialReference,
    },
    /// A static secret held by Hub. Definitions may declare it, and publication
    /// refuses it: Hub holds no API keys.
    HubSecret {
        credential: CredentialReference,
        header: String,
        scheme: Option<String>,
    },
}

impl Auth {
    pub(crate) fn credential(&self) -> Option<&CredentialReference> {
        match self {
            Self::HubOAuth { credential, .. } | Self::HubSecret { credential, .. } => {
                Some(credential)
            }
            _ => None,
        }
    }

    pub(crate) fn owner(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::NativeOAuth { .. } => "native",
            Self::HubOAuth { .. } | Self::HubSecret { .. } => "hub",
        }
    }
}

/// A validated shared definition, or a local-only one with defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Definition {
    pub(crate) enabled: bool,
    pub(crate) agents: Option<Vec<String>>,
    pub(crate) connection: Connection,
    pub(crate) permissions: Permissions,
    pub(crate) exposure: Exposure,
    pub(crate) targets: BTreeMap<String, Target>,
    pub(crate) hooks: Vec<Hook>,
}

/// Where a connection's values came from, which bounds where they may go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// Shared, committed configuration; absolute paths are refused.
    Shared,
    /// Private local configuration; absolute cwd is admitted.
    Private,
    /// The personal baseline: absolute cwd is admitted and Hub-held logins
    /// default to user scope, since there is no project to bind them to.
    Personal,
}

pub(crate) fn version(version: u32, file: &str) -> Result<()> {
    if version == SCHEMA_VERSION {
        Ok(())
    } else {
        Err(Error::invalid(
            file,
            "schema_version",
            "unsupported schema version; expected 1",
        ))
    }
}

/// Parse and validate a shared configuration marker.
pub(crate) fn shared_config(bytes: &[u8], file: &str) -> Result<SharedConfig> {
    let config: SharedConfig = yaml::parse(bytes, file)?;
    version(config.schema_version, file)?;
    let mut names = BTreeSet::new();
    let mut paths: Vec<&str> = Vec::new();
    for (index, package) in config.packages.iter().enumerate() {
        let field = format!("packages[{index}]");
        if package.name.trim().is_empty()
            || package.name.chars().any(char::is_control)
            || !names.insert(package.name.as_str())
        {
            return Err(Error::invalid(
                file,
                format!("{field}.name"),
                "package names must be nonempty and unique",
            ));
        }
        let path = relative_path(&package.path).ok_or_else(|| {
            Error::invalid(
                file,
                format!("{field}.path"),
                "expected a normalized project-relative path",
            )
        })?;
        if paths
            .iter()
            .any(|other| nested(other, &path) || nested(&path, other))
        {
            return Err(Error::invalid(
                file,
                format!("{field}.path"),
                "package paths must not overlap",
            ));
        }
        paths.push(package.path.as_str());
    }
    Ok(config)
}

fn nested(parent: &str, child: &str) -> bool {
    child == parent || child.starts_with(&format!("{parent}/"))
}

/// Parse and validate the local configuration.
pub(crate) fn local_config(bytes: &[u8], file: &str) -> Result<LocalConfig> {
    let config: LocalConfig = yaml::parse(bytes, file)?;
    version(config.schema_version, file)?;
    if config
        .permissions
        .as_ref()
        .is_some_and(|permissions| permissions.authority != Authority::Shield)
    {
        return Err(Error::invalid(
            file,
            "permissions.authority",
            "the local layer can only request `shield`; changing to Hub needs the authority transition review",
        ));
    }
    for (id, server) in &config.mcp {
        let field = format!("mcp.{id}");
        if !super::layout::valid_id(id) {
            return Err(Error::invalid(file, field, "invalid server ID"));
        }
        if let Some(agents) = &server.agents {
            hosts(agents, file, &format!("{field}.agents"))?;
        }
        if let Some(permissions) = &server.permissions {
            if permissions.default == Some(DefaultDecision::Allow) {
                return Err(Error::invalid(
                    file,
                    format!("{field}.permissions.default"),
                    "the local layer can set only `ask` or `deny`; approve every tool in the shared definition",
                ));
            }
            tool_names(
                permissions.tools.keys(),
                file,
                &format!("{field}.permissions.tools"),
            )?;
            tool_names(
                permissions.use_default_tools.iter(),
                file,
                &format!("{field}.permissions.use_default_tools"),
            )?;
            let mut seen = BTreeSet::new();
            if permissions
                .use_default_tools
                .iter()
                .any(|name| !seen.insert(name) || permissions.tools.contains_key(name))
            {
                return Err(Error::invalid(
                    file,
                    format!("{field}.permissions.use_default_tools"),
                    "names must be unique and absent from permissions.tools",
                ));
            }
        }
        if let Some(exposure) = &server.exposure {
            exposure_tools(exposure, file, &format!("{field}.exposure"))?;
        }
    }
    Ok(config)
}

/// Parse and validate a shared definition.
pub(crate) fn server_source(bytes: &[u8], file: &str, origin: Origin) -> Result<Definition> {
    let source: ServerSource = yaml::parse(bytes, file)?;
    version(source.schema_version, file)?;
    if let Some(agents) = &source.agents {
        hosts(agents, file, "agents")?;
    }
    if let Some(agents) = &source.permissions.agents {
        hosts(agents, file, "permissions.agents")?;
    }
    tool_names(source.permissions.tools.keys(), file, "permissions.tools")?;
    exposure_tools(&source.exposure, file, "exposure")?;
    let connection = connection(source.connection, file, origin)?;
    targets(&source.targets, &connection, file, "targets")?;
    hooks(&source.hooks, file)?;
    Ok(Definition {
        enabled: source.enabled,
        agents: source.agents,
        connection,
        permissions: source.permissions,
        exposure: source.exposure,
        targets: source.targets,
        hooks: source.hooks,
    })
}

fn hooks(hooks: &[Hook], file: &str) -> Result<()> {
    if hooks.len() > MAX_HOOKS {
        return Err(Error::invalid(
            file,
            "hooks",
            format!("at most {MAX_HOOKS} hooks per server"),
        ));
    }
    for (index, hook) in hooks.iter().enumerate() {
        validate_hook(hook, file, index)?;
    }
    Ok(())
}

fn validate_hook(hook: &Hook, file: &str, index: usize) -> Result<()> {
    let field = format!("hooks[{index}]");
    if let Some(agents) = &hook.agents {
        self::hosts(agents, file, &format!("{field}.agents"))?;
    }
    let mut seen = BTreeSet::new();
    if hook.events.is_empty() || !hook.events.iter().all(|event| seen.insert(event)) {
        return Err(Error::invalid(
            file,
            format!("{field}.events"),
            "list one or more distinct events",
        ));
    }
    match (&hook.command, &hook.plugin) {
        (Some(command), None) => validate_command_hook(hook, command, file, &field),
        (None, Some(plugin)) => {
            if plugin.is_empty() || plugin.contains('\0') || plugin.len() > MAX_PLUGIN_BYTES {
                return Err(Error::invalid(
                    file,
                    format!("{field}.plugin"),
                    "expected nonempty UTF-8 source without NUL bytes (at most 256 KiB)",
                ));
            }
            if hook.name.is_some()
                || hook.description.is_some()
                || hook.matcher.is_some()
                || hook.timeout.is_some()
                || hook.status_message.is_some()
            {
                return Err(Error::invalid(
                    file,
                    field,
                    "plugin hooks do not accept command hook fields (name, description, matcher, timeout, status_message)",
                ));
            }
            Ok(())
        }
        (Some(_), Some(_)) => Err(Error::invalid(
            file,
            field,
            "set either command or plugin, not both",
        )),
        (None, None) => Err(Error::invalid(
            file,
            field,
            "expected either command or plugin",
        )),
    }
}

fn validate_command_hook(hook: &Hook, command: &str, file: &str, field: &str) -> Result<()> {
    let text = |value: &str| !value.is_empty() && !value.chars().any(char::is_control);
    if !text(command) {
        return Err(Error::invalid(
            file,
            format!("{field}.command"),
            "expected a nonempty one-line shell command",
        ));
    }
    for (name, value) in [("name", &hook.name), ("description", &hook.description)] {
        if value
            .as_deref()
            .is_some_and(|value| !text(value) || value.len() > 200)
        {
            return Err(Error::invalid(
                file,
                format!("{field}.{name}"),
                "expected one line of at most 200 bytes",
            ));
        }
    }
    if hook
        .matcher
        .as_deref()
        .is_some_and(|matcher| !text(matcher))
    {
        return Err(Error::invalid(
            file,
            format!("{field}.matcher"),
            "expected a nonempty one-line matcher",
        ));
    }
    if hook
        .status_message
        .as_deref()
        .is_some_and(|message| !text(message) || message.len() > 200)
    {
        return Err(Error::invalid(
            file,
            format!("{field}.status_message"),
            "expected one line of at most 200 bytes",
        ));
    }
    if hook
        .timeout
        .is_some_and(|seconds| !(1..=600).contains(&seconds))
    {
        return Err(Error::invalid(
            file,
            format!("{field}.timeout"),
            "expected 1–600 seconds",
        ));
    }
    Ok(())
}

/// Parse and validate a local connection file.
pub(crate) fn local_connection(bytes: &[u8], file: &str) -> Result<Connection> {
    let source: LocalConnection = yaml::parse(bytes, file)?;
    version(source.schema_version, file)?;
    connection(source.connection, file, Origin::Private)
}

fn hosts(ids: &[String], file: &str, field: &str) -> Result<()> {
    let mut seen = BTreeSet::new();
    for id in ids {
        if crate::integrations::hosts::get(id).is_none() {
            return Err(Error::invalid(
                file,
                field,
                "unknown agent ID; see the host catalog",
            ));
        }
        if !seen.insert(id) {
            return Err(Error::invalid(file, field, "duplicate agent ID"));
        }
    }
    Ok(())
}

pub(super) fn valid_tool(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn tool_names<'a>(names: impl Iterator<Item = &'a String>, file: &str, field: &str) -> Result<()> {
    for name in names {
        if !valid_tool(name) {
            return Err(Error::invalid(
                file,
                field,
                "tool names are 1–128 characters without whitespace or control characters",
            ));
        }
    }
    Ok(())
}

fn exposure_tools(exposure: &Exposure, file: &str, field: &str) -> Result<()> {
    if let Some(tools) = &exposure.tools {
        tool_names(tools.iter(), file, &format!("{field}.tools"))?;
        let mut seen = BTreeSet::new();
        if !tools.iter().all(|name| seen.insert(name)) {
            return Err(Error::invalid(
                file,
                format!("{field}.tools"),
                "duplicate tool name",
            ));
        }
    }
    Ok(())
}

/// Validate per-host targets against the connection they configure.
pub(crate) fn targets(
    targets: &BTreeMap<String, Target>,
    connection: &Connection,
    file: &str,
    field: &str,
) -> Result<()> {
    for (host, target) in targets {
        let field = format!("{field}.{host}");
        if crate::integrations::hosts::get(host).is_none() {
            return Err(Error::invalid(file, field, "unknown agent ID"));
        }
        if let Some(alias) = &target.alias
            && (alias.is_empty()
                || alias.len() > 128
                || alias.chars().any(|c| c.is_control() || c.is_whitespace()))
        {
            return Err(Error::invalid(
                file,
                format!("{field}.alias"),
                "aliases are 1–128 characters without whitespace or control characters",
            ));
        }
        if let Some(callback) = &target.oauth {
            if !matches!(
                connection,
                Connection::Http(Http {
                    auth: Auth::NativeOAuth { .. },
                    ..
                })
            ) {
                return Err(Error::invalid(
                    file,
                    format!("{field}.oauth"),
                    "callback overrides apply only to remote servers with native OAuth",
                ));
            }
            self::callback(callback, file, &format!("{field}.oauth"))?;
        }
    }
    Ok(())
}

/// Validate a raw connection into its transport's shape.
pub(crate) fn connection(raw: RawConnection, file: &str, origin: Origin) -> Result<Connection> {
    match raw.transport {
        Transport::Stdio => {
            if raw.url.is_some() || raw.headers.is_some() || raw.auth.is_some() {
                return Err(Error::invalid(
                    file,
                    "connection",
                    "stdio connections do not accept url, headers or auth",
                ));
            }
            let command = raw.command.ok_or_else(|| {
                Error::invalid(
                    file,
                    "connection.command",
                    "stdio connections require a command",
                )
            })?;
            if command.is_empty() || command.chars().any(char::is_control) {
                return Err(Error::invalid(
                    file,
                    "connection.command",
                    "expected a nonempty literal executable without control characters",
                ));
            }
            let args = raw.args.unwrap_or_default();
            for arg in &args {
                match arg {
                    Argument::Literal(arg) if arg.contains('\0') => {
                        return Err(Error::invalid(
                            file,
                            "connection.args",
                            "arguments cannot contain NUL",
                        ));
                    }
                    Argument::Port(port) if port.template_from_env.is_some() => {
                        return Err(Error::invalid(
                            file,
                            "connection.args",
                            "template_from_env is only allowed in env",
                        ));
                    }
                    Argument::Port(port) => port.validate(file, "connection.args")?,
                    Argument::Literal(_) => {}
                }
            }
            let cwd = cwd(raw.cwd.as_deref(), file, origin)?;
            let env = raw.env.unwrap_or_default();
            validate_stdio_env(&env, file)?;
            Ok(Connection::Stdio(Stdio {
                command,
                args,
                cwd,
                env,
                inherit_env: raw.inherit_env.unwrap_or(true),
            }))
        }
        Transport::Http => http_connection(raw, file, origin),
    }
}

fn http_connection(raw: RawConnection, file: &str, origin: Origin) -> Result<Connection> {
    if raw.command.is_some()
        || raw.args.is_some()
        || raw.cwd.is_some()
        || raw.env.is_some()
        || raw.inherit_env.is_some()
    {
        return Err(Error::invalid(
            file,
            "connection",
            "http connections do not accept command, args, cwd, env or inherit_env",
        ));
    }
    let url = raw
        .url
        .ok_or_else(|| Error::invalid(file, "connection.url", "http connections require a url"))?;
    url.validate(file)?;
    let headers = raw.headers.unwrap_or_default();
    public_headers(&headers, file)?;
    let auth = auth(raw.auth, file, origin)?;
    if matches!(&url, HttpUrl::Route(_)) && !matches!(auth, Auth::None) {
        return Err(Error::invalid(
            file,
            "connection.auth",
            "workspace routes require auth.owner: none",
        ));
    }
    if let HttpUrl::Route(route) = &url
        && route.catalog
        && (origin != Origin::Shared || !headers.is_empty())
    {
        return Err(Error::invalid(
            file,
            "connection.url.catalog",
            "shared catalogs require a shared workspace route without custom headers",
        ));
    }
    if let Auth::HubSecret { header, .. } = &auth
        && headers.keys().any(|name| name.eq_ignore_ascii_case(header))
    {
        return Err(Error::invalid(
            file,
            "connection.headers",
            "the secret header cannot also be a public header",
        ));
    }
    Ok(Connection::Http(Http { url, headers, auth }))
}

fn validate_stdio_env(env: &BTreeMap<String, EnvValue>, file: &str) -> Result<()> {
    for (name, value) in env {
        if !valid_env_name(name) {
            return Err(Error::invalid(
                file,
                "connection.env",
                "environment names are nonempty without `=` or NUL",
            ));
        }
        match value {
            EnvValue::Literal(text) if text.contains('\0') => {
                return Err(Error::invalid(
                    file,
                    format!("connection.env.{name}"),
                    "values cannot contain NUL",
                ));
            }
            EnvValue::Reference(reference) if !valid_env_name(&reference.from_env) => {
                return Err(Error::invalid(
                    file,
                    format!("connection.env.{name}.from_env"),
                    "expected an environment variable name",
                ));
            }
            EnvValue::Port(port) => port.validate(file, &format!("connection.env.{name}"))?,
            _ => {}
        }
    }
    Ok(())
}

impl Stdio {
    pub(crate) fn uses_workspace_ports(&self) -> bool {
        self.args.iter().any(|arg| matches!(arg, Argument::Port(_)))
            || self
                .env
                .values()
                .any(|value| matches!(value, EnvValue::Port(_)))
    }
}

impl PortReference {
    pub(crate) fn validate(&self, file: &str, field: &str) -> Result<()> {
        if !crate::features::configuration::variable_name(&self.from_hub_port) {
            return Err(Error::invalid(
                file,
                field,
                "from_hub_port must name a Hub port",
            ));
        }
        if self.fallback_port == Some(0) {
            return Err(Error::invalid(
                file,
                field,
                "fallback_port must be between 1 and 65535",
            ));
        }
        if self
            .template
            .as_deref()
            .is_some_and(|text| !Self::valid_template(text))
        {
            return Err(Error::invalid(
                file,
                field,
                "template must contain exactly one {port} and no NUL",
            ));
        }
        if self
            .template_from_env
            .as_ref()
            .is_some_and(|name| self.template.is_some() || !valid_env_name(name))
        {
            return Err(Error::invalid(
                file,
                field,
                "template_from_env requires an environment name and excludes template",
            ));
        }
        Ok(())
    }

    pub(crate) fn valid_template(text: &str) -> bool {
        !text.contains('\0') && text.matches("{port}").count() == 1
    }
}

impl HttpUrl {
    fn validate(&self, file: &str) -> Result<()> {
        match self {
            Self::Literal(value) => resource_url(value, file, "connection.url"),
            Self::Route(route) => route.validate(file),
        }
    }
}

impl RouteReference {
    pub(crate) fn validate(&self, file: &str) -> Result<()> {
        if self.start == RouteStart::OnCall && (!self.catalog || self.fallback_url.is_some()) {
            return Err(Error::invalid(
                file,
                "connection.url.start",
                "on_call requires a shared catalog and a Hub route without a fallback URL",
            ));
        }
        let route = self.route.as_bytes();
        let label = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        if route.len() > 63
            || !route.first().is_some_and(label)
            || !route.last().is_some_and(label)
            || !route.iter().all(|byte| label(byte) || *byte == b'-')
        {
            return Err(Error::invalid(
                file,
                "connection.url.route",
                "expected a lower-case Hub route name",
            ));
        }
        let base = "http://127.0.0.1";
        if self.path.len() > 2048
            || !self.path.starts_with('/')
            || self.path.starts_with("//")
            || self.path.contains(['\\', '#', '?'])
            || self
                .path
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
            || url::Url::parse(&format!("{base}{}", self.path)).is_err()
        {
            return Err(Error::invalid(
                file,
                "connection.url.path",
                "expected an absolute HTTP path without query or fragment",
            ));
        }
        if let Some(fallback) = &self.fallback_url {
            resource_url(fallback, file, "connection.url.fallback_url")?;
            if fallback.len() > 2048
                || !url::Url::parse(fallback).is_ok_and(|url| local_server(&url))
            {
                return Err(Error::invalid(
                    file,
                    "connection.url.fallback_url",
                    "expected a loopback URL of at most 2048 bytes",
                ));
            }
        }
        Ok(())
    }
}

fn valid_env_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('=') && !name.contains('\0')
}

fn cwd(value: Option<&str>, file: &str, origin: Origin) -> Result<Cwd> {
    let Some(value) = value else {
        return Ok(Cwd::Project);
    };
    if value == "project" {
        return Ok(Cwd::Project);
    }
    if std::path::Path::new(value).is_absolute() {
        if origin == Origin::Shared {
            return Err(Error::invalid(
                file,
                "connection.cwd",
                "absolute directories belong in local or user configuration",
            ));
        }
        if value.chars().any(char::is_control) {
            return Err(Error::invalid(file, "connection.cwd", "invalid directory"));
        }
        return Ok(Cwd::Absolute(value.into()));
    }
    relative_path(value).map(Cwd::Relative).ok_or_else(|| {
        Error::invalid(
            file,
            "connection.cwd",
            "expected `project`, a normalized project-relative path or a private absolute path",
        )
    })
}

/// A normalized relative path without `..`, empty or `.` components; a
/// leading `./` is accepted and removed.
pub(crate) fn relative_path(value: &str) -> Option<String> {
    let value = value.strip_prefix("./").unwrap_or(value);
    let valid = !value.is_empty()
        && !value.starts_with('/')
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
        && value
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
    valid.then(|| value.to_owned())
}

/// The loopback hosts an agent's own OAuth callback listener answers on.
fn loopback(url: &url::Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// A server URL that stays on this machine: loopback addresses and the
/// reserved `localhost` names (RFC 6761), such as a local proxy's
/// `grafana.localhost`.
fn local_server(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(name)) => name == "localhost" || name.ends_with(".localhost"),
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

const CREDENTIAL_QUERY: [&str; 10] = [
    "access_token",
    "id_token",
    "refresh_token",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "password",
    "secret",
    "client_secret",
];

/// HTTPS, or HTTP on loopback, without userinfo, fragments or credential
/// query parameters.
pub(crate) fn resource_url(value: &str, file: &str, field: &str) -> Result<()> {
    let refuse = || {
        Error::invalid(
            file,
            field,
            "expected an HTTPS URL (or HTTP to localhost, a .localhost name or a loopback address) without credentials, fragment or control characters",
        )
    };
    if value.chars().any(char::is_control) {
        return Err(refuse());
    }
    let url = url::Url::parse(value).map_err(|_| refuse())?;
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && local_server(&url));
    if !scheme_ok
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(refuse());
    }
    if url
        .query_pairs()
        .any(|(key, _)| CREDENTIAL_QUERY.contains(&key.to_ascii_lowercase().as_str()))
    {
        return Err(Error::invalid(
            file,
            field,
            "credential query parameters are not configuration; use Hub-owned authentication",
        ));
    }
    Ok(())
}

/// Credential headers: only secret mode may send them.
const CREDENTIAL_HEADERS: [&str; 4] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "x-api-key",
];

/// Hop-by-hop and protocol headers no configuration may set.
const PROTOCOL_HEADERS: [&str; 15] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
    "content-length",
    "content-type",
    "accept",
    "last-event-id",
    "mcp-session-id",
    "mcp-protocol-version",
    crate::integrations::workspace_mcp::BINDING_HEADER,
];

fn token(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn public_headers(headers: &BTreeMap<String, String>, file: &str) -> Result<()> {
    let mut seen = BTreeSet::new();
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if !token(name) || !seen.insert(lower.clone()) {
            return Err(Error::invalid(
                file,
                "connection.headers",
                "header names must be unique HTTP tokens",
            ));
        }
        if CREDENTIAL_HEADERS.contains(&lower.as_str())
            || PROTOCOL_HEADERS.contains(&lower.as_str())
        {
            return Err(Error::invalid(
                file,
                format!("connection.headers.{name}"),
                "reserved or credential header; use `auth.method: secret` for credentials",
            ));
        }
        if value.contains(['\r', '\n', '\0']) {
            return Err(Error::invalid(
                file,
                format!("connection.headers.{name}"),
                "header values cannot contain CR, LF or NUL",
            ));
        }
    }
    Ok(())
}

fn callback(callback: &Callback, file: &str, field: &str) -> Result<()> {
    let url = url::Url::parse(&callback.callback_url).ok();
    let valid = url.is_some_and(|url| {
        url.scheme() == "http"
            && loopback(&url)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && callback.callback_port > 0
            && url.port_or_known_default() == Some(callback.callback_port)
    });
    if valid {
        Ok(())
    } else {
        Err(Error::invalid(
            file,
            field,
            "callback_url must be loopback HTTP whose port matches callback_port",
        ))
    }
}

fn pair(url: Option<String>, port: Option<u16>, file: &str) -> Result<Option<Callback>> {
    match (url, port) {
        (None, None) => Ok(None),
        (Some(callback_url), Some(callback_port)) => {
            let value = Callback {
                callback_url,
                callback_port,
            };
            callback(&value, file, "connection.auth")?;
            Ok(Some(value))
        }
        _ => Err(Error::invalid(
            file,
            "connection.auth",
            "callback_url and callback_port go together",
        )),
    }
}

fn client_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

fn scopes(value: Option<&Vec<String>>, file: &str) -> Result<()> {
    if let Some(scopes) = value {
        let mut seen = BTreeSet::new();
        if !scopes.iter().all(|scope| {
            !scope.is_empty()
                && !scope.chars().any(|c| c.is_whitespace() || c.is_control())
                && seen.insert(scope)
        }) {
            return Err(Error::invalid(
                file,
                "connection.auth.scopes",
                "scopes are unique tokens without whitespace",
            ));
        }
    }
    Ok(())
}

fn auth(raw: Option<RawAuth>, file: &str, origin: Origin) -> Result<Auth> {
    let Some(raw) = raw else {
        return Ok(Auth::None);
    };
    let scope = match (origin, raw.credential.as_ref().map(|c| c.scope)) {
        (Origin::Personal, Some(CredentialScope::Project)) => {
            return Err(Error::invalid(
                file,
                "connection.auth.credential.scope",
                "personal configuration has no project; use user scope",
            ));
        }
        (Origin::Personal, _) => CredentialScope::User,
        (_, scope) => scope.unwrap_or(CredentialScope::Project),
    };
    let id = raw.credential.as_ref().and_then(|c| c.id.clone());
    if let Some(id) = &id
        && (scope != CredentialScope::Project
            || !crate::integrations::mcp_auth::valid_project_id(id))
    {
        return Err(Error::invalid(
            file,
            "connection.auth.credential.id",
            "expected a lowercase UUID at project credential scope",
        ));
    }
    let credential = CredentialReference { scope, id };
    let oauth_fields = raw.client_id.is_some()
        || raw.callback_url.is_some()
        || raw.callback_port.is_some()
        || raw.scopes.is_some();
    let secret_fields = raw.header.is_some() || raw.scheme.is_some();
    let refuse = |message: &str| Err(Error::invalid(file, "connection.auth", message));
    match (raw.owner.as_str(), raw.method.as_str()) {
        ("none", "none") => {
            if oauth_fields || secret_fields || raw.credential.is_some() {
                return refuse("owner none takes no other fields");
            }
            Ok(Auth::None)
        }
        ("native", "oauth") => {
            if secret_fields || raw.credential.is_some() {
                return refuse(
                    "native OAuth takes only client_id, callback_url, callback_port and scopes",
                );
            }
            let client = raw.client_id.filter(|id| client_id(id));
            let callback = pair(raw.callback_url, raw.callback_port, file)?;
            scopes(raw.scopes.as_ref(), file)?;
            match (client, callback) {
                (Some(client_id), Some(callback)) => Ok(Auth::NativeOAuth {
                    client_id,
                    callback,
                    scopes: raw.scopes,
                }),
                _ => refuse("native OAuth requires a public client_id and a callback pair"),
            }
        }
        ("hub", "oauth") => {
            if secret_fields {
                return refuse("Hub OAuth does not take header or scheme");
            }
            if raw.client_id.as_deref().is_some_and(|id| !client_id(id)) {
                return refuse("invalid public client_id");
            }
            let callback = pair(raw.callback_url, raw.callback_port, file)?;
            scopes(raw.scopes.as_ref(), file)?;
            Ok(Auth::HubOAuth {
                client_id: raw.client_id,
                callback,
                scopes: raw.scopes,
                credential,
            })
        }
        ("hub", "secret") => {
            if oauth_fields {
                return refuse("secret mode does not take OAuth fields");
            }
            let header = raw.header.unwrap_or_else(|| "Authorization".into());
            let lower = header.to_ascii_lowercase();
            if !token(&header)
                || lower == "proxy-authorization"
                || PROTOCOL_HEADERS.contains(&lower.as_str())
            {
                return refuse("the secret header must be a nonreserved HTTP token");
            }
            if lower == "authorization" {
                if raw.scheme.as_deref().is_some_and(|scheme| !token(scheme)) {
                    return refuse("the scheme must be an HTTP token");
                }
            } else if raw.scheme.is_some() {
                return refuse("scheme applies only to the Authorization header");
            }
            Ok(Auth::HubSecret {
                credential,
                header,
                scheme: raw.scheme,
            })
        }
        _ => refuse("unsupported owner/method pair; see the authentication table"),
    }
}

impl Connection {
    /// The workspace route of an HTTP connection, if it names one.
    pub(crate) fn route(&self) -> Option<&RouteReference> {
        match self {
            Self::Http(Http {
                url: HttpUrl::Route(route),
                ..
            }) => Some(route),
            _ => None,
        }
    }

    /// The canonical source form, for writing converted or generated sources.
    pub(crate) fn to_value(&self) -> Value {
        match self {
            Self::Stdio(stdio) => {
                let mut value = json!({"transport":"stdio","command":stdio.command});
                if !stdio.args.is_empty() {
                    value["args"] = json!(stdio.args);
                }
                match &stdio.cwd {
                    Cwd::Project => {}
                    Cwd::Relative(path) | Cwd::Absolute(path) => value["cwd"] = json!(path),
                }
                if !stdio.env.is_empty() {
                    value["env"] = json!(stdio.env);
                }
                if !stdio.inherit_env {
                    value["inherit_env"] = json!(false);
                }
                value
            }
            Self::Http(http) => {
                let mut value = json!({"transport":"http","url":http.url});
                if !http.headers.is_empty() {
                    value["headers"] = json!(http.headers);
                }
                let auth = match &http.auth {
                    Auth::None => None,
                    Auth::NativeOAuth {
                        client_id,
                        callback,
                        scopes,
                    } => {
                        let mut auth = json!({"owner":"native","method":"oauth","client_id":client_id,
                            "callback_url":callback.callback_url,"callback_port":callback.callback_port});
                        if let Some(scopes) = scopes {
                            auth["scopes"] = json!(scopes);
                        }
                        Some(auth)
                    }
                    Auth::HubOAuth {
                        client_id,
                        callback,
                        scopes,
                        credential,
                    } => {
                        let mut auth = json!({"owner":"hub","method":"oauth"});
                        if let Some(client_id) = client_id {
                            auth["client_id"] = json!(client_id);
                        }
                        if let Some(callback) = callback {
                            auth["callback_url"] = json!(callback.callback_url);
                            auth["callback_port"] = json!(callback.callback_port);
                        }
                        if let Some(scopes) = scopes {
                            auth["scopes"] = json!(scopes);
                        }
                        if credential.scope == CredentialScope::User || credential.id.is_some() {
                            auth["credential"] = json!(credential);
                        }
                        Some(auth)
                    }
                    Auth::HubSecret {
                        credential,
                        header,
                        scheme,
                    } => {
                        let mut auth = json!({"owner":"hub","method":"secret"});
                        if header != "Authorization" {
                            auth["header"] = json!(header);
                        }
                        if let Some(scheme) = scheme {
                            auth["scheme"] = json!(scheme);
                        }
                        if credential.scope == CredentialScope::User || credential.id.is_some() {
                            auth["credential"] = json!(credential);
                        }
                        Some(auth)
                    }
                };
                if let Some(auth) = auth {
                    value["auth"] = auth;
                }
                value
            }
        }
    }
}

#[cfg(test)]
mod tests;
