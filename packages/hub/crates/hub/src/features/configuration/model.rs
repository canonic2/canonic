//! Typed recipe format shared by validation and generated editor schemas.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recipe {
    #[schemars(range(min = 2, max = 2))]
    pub(crate) version: u8,
    #[serde(default)]
    pub(crate) checkout: Checkout,
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) inherit_env: InheritEnv,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Compose")]
    pub(crate) compose: Option<Compose>,
    #[serde(default)]
    pub(crate) services: BTreeMap<String, Service>,
    #[serde(default)]
    pub(crate) commands: BTreeMap<String, NamedCommand>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) secrets: BTreeMap<String, super::secrets::Target>,
    /// Provider sources and destinations that the host owner can review for development.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) secret_grants: super::secrets::Suggestions,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) secret_shells: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "super::hooks::Hooks::is_empty")]
    pub(crate) hooks: super::hooks::Hooks,
    /// Confines every process service, named command, exec and shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Sandbox")]
    pub(crate) sandbox: Option<Sandbox>,
    /// Foreground agent run reporting for this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Reporting")]
    pub(crate) reporting: Option<Reporting>,
    /// Local metadata capture for agents launched by Hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Tracing")]
    pub(crate) tracing: Option<Tracing>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tracing {
    /// Opt out of recording new agent traces for this project.
    #[serde(default)]
    pub(crate) disabled: bool,
    /// Tags applied by default at agent launch.
    #[serde(default, skip_serializing_if = "super::super::tracing::Tags::is_empty")]
    pub(crate) tags: super::super::tracing::Tags,
    /// Age in days of inactive trace records eligible for explicit pruning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "std::num::NonZeroU32")]
    pub(crate) max_age_days: Option<std::num::NonZeroU32>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reporting {
    /// Measure foreground agent runs when the call does not choose explicitly.
    #[serde(default)]
    pub(crate) measure_by_default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Retention")]
    pub(crate) retention: Option<Retention>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retention {
    /// Maximum inactivity in days for reports when pruning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "std::num::NonZeroU32")]
    pub(crate) max_age_days: Option<std::num::NonZeroU32>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Compose {
    /// Prefix for every managed Compose project. Hub appends a workspace and target hash.
    #[schemars(regex(pattern = "^[a-z0-9][a-z0-9_-]*$"))]
    pub(crate) project_prefix: String,
}

/// An operating-system restriction applied to a command and its descendants.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sandbox {
    pub(crate) mode: SandboxMode,
    /// Extra writable paths: absolute, `~/`-relative or starting with a
    /// `${hub.*}` path token. A trailing `*` allows every path with that prefix.
    #[serde(default)]
    pub(crate) writable: Vec<String>,
}

// `write_guard` allows writes only to the workspace's own roots and declared paths;
// reads, network and system services stay open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SandboxMode {
    WriteGuard,
}

impl Recipe {
    #[cfg(unix)]
    pub(crate) fn inherits_all(&self) -> bool {
        self.inherit_env.all()
            || self
                .services
                .values()
                .any(|service| service.inherit_env.all())
            || self
                .commands
                .values()
                .any(|command| command.inherit_env.all())
    }

    /// The sandbox for one entry: the recipe's, with the entry's paths added,
    /// or the entry's own when the recipe has none.
    #[cfg(unix)]
    pub(crate) fn sandbox_for(&self, entry: Option<&Sandbox>) -> Option<Sandbox> {
        match (&self.sandbox, entry) {
            (None, None) => None,
            (Some(base), None) => Some(base.clone()),
            (None, Some(entry)) => Some(entry.clone()),
            (Some(base), Some(entry)) => Some(Sandbox {
                mode: entry.mode,
                writable: base
                    .writable
                    .iter()
                    .chain(&entry.writable)
                    .cloned()
                    .collect(),
            }),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum InheritEnv {
    Keys(Vec<String>),
    Mode(InheritMode),
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InheritMode {
    All,
}

impl Default for InheritEnv {
    fn default() -> Self {
        Self::Keys(Vec::new())
    }
}

impl InheritEnv {
    pub(crate) fn iter(&self) -> std::slice::Iter<'_, String> {
        match self {
            Self::Keys(keys) => keys.iter(),
            Self::Mode(InheritMode::All) => [].iter(),
        }
    }

    #[cfg(unix)]
    pub(crate) fn all(&self) -> bool {
        matches!(self, Self::Mode(InheritMode::All))
    }

    /// The keys a client sends, with `*` requesting full inheritance.
    #[cfg(unix)]
    pub(crate) fn requested(&self) -> impl Iterator<Item = String> + '_ {
        self.iter()
            .cloned()
            .chain(self.all().then(|| "*".to_owned()))
    }

    pub(crate) fn is_empty(&self) -> bool {
        matches!(self, Self::Keys(keys) if keys.is_empty())
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Checkout {
    /// Integration remote and branch for new tasks; omitted fields are discovered.
    #[serde(default)]
    pub(crate) base: Base,
    /// Gate repository-specific integration defaults, layered over `base`.
    #[serde(default)]
    pub(crate) bases: BTreeMap<String, Base>,
    /// Workspace supplying configured ignored files; omitted means the project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub(crate) copy_source: Option<String>,
    #[serde(default)]
    pub(crate) provider: Provider,
    /// Where `hub workspace create` puts a checkout when no path is given.
    #[serde(default)]
    pub(crate) location: Location,
    /// Ignored source paths `hub workspace create` copies into a new workspace, keyed by a
    /// checkout-relative pattern where `*` matches within one path segment.
    /// `false` disables an entry, such as a shared one in `hub.local.yml`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) copy: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Base {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub(crate) remote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub(crate) branch: Option<String>,
}

impl Checkout {
    /// The enabled copy patterns, sorted.
    pub(crate) fn copy_patterns(&self) -> Vec<String> {
        self.copy
            .iter()
            .filter(|(_, enabled)| **enabled)
            .map(|(pattern, _)| pattern.clone())
            .collect()
    }
}

// Named checkout layouts for `hub workspace create`: `sibling` is
// `<source-parent>/<source-basename>-<workspace-name>`; `gate` is
// `<source>/.gate/worktrees/<workspace-name>` and requires the Gate provider. Plain
// comments keep the generated schema a simple enum, which local schemas retain.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Location {
    #[default]
    Sibling,
    Gate,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Provider {
    #[default]
    Git,
    Gate,
    Directory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Process,
    Compose,
    Borrowed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Lifecycle {
    LongRunning,
    Job,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Condition {
    Ready,
    /// A live service, including one recovering from readiness loss.
    Started,
    Completed,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Service {
    pub(crate) kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<String>")]
    pub(crate) command: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub(crate) cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Lifecycle")]
    pub(crate) lifecycle: Option<Lifecycle>,
    /// Follow observed descendants that create another process group or session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ProcessGroups")]
    pub(crate) process_groups: Option<ProcessGroups>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ListenerOwnership")]
    pub(crate) ownership: Option<ListenerOwnership>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<String>")]
    pub(crate) files: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<String>")]
    pub(crate) profiles: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub(crate) docker_context: Option<String>,
    /// Deadline in milliseconds for `docker compose up`, including dependency waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub(crate) startup_timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub(crate) compose_env_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub(crate) env_file: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) allow_external_binds: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) compose_allow: Vec<ComposeEffect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) isolation: Option<Isolation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) volume_drivers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ComposeExternal")]
    pub(crate) compose_external: Option<ComposeExternal>,
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) inherit_env: InheritEnv,
    #[serde(default)]
    pub(crate) depends_on: BTreeMap<String, Condition>,
    #[serde(default)]
    pub(crate) ports: Ports,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Ready")]
    pub(crate) ready: Option<Ready>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Route")]
    pub(crate) route: Option<Route>,
    /// Independently gated browser routes for members of a Compose group.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) routes: BTreeMap<String, MemberRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub(crate) timeout_ms: Option<u64>,
    /// Confines this process service; adds to the top-level sandbox paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Sandbox")]
    pub(crate) sandbox: Option<Sandbox>,
}

impl Service {
    pub(crate) fn is_job(&self) -> bool {
        self.lifecycle == Some(Lifecycle::Job)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct NamedCommand {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ComposeCommand")]
    pub(crate) compose: Option<ComposeCommand>,
    /// Follow observed descendants that create another process group or session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ProcessGroups")]
    pub(crate) process_groups: Option<ProcessGroups>,
    #[serde(default = "root_directory")]
    pub(crate) cwd: String,
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) inherit_env: InheritEnv,
    #[serde(default)]
    pub(crate) requires: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) depends_on: BTreeMap<String, Condition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub(crate) timeout_ms: Option<u64>,
    /// Confines this command; adds to the top-level sandbox paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Sandbox")]
    pub(crate) sandbox: Option<Sandbox>,
}

impl NamedCommand {
    /// A finite node's process definition; graph edges stay with its execution.
    #[cfg(unix)]
    pub(crate) fn node_service(&self) -> Service {
        Service {
            kind: Kind::Process,
            command: Some(if self.compose.is_some() {
                vec!["docker".into()]
            } else {
                self.command.clone()
            }),
            cwd: Some(self.cwd.clone()),
            lifecycle: Some(Lifecycle::Job),
            process_groups: self.process_groups,
            ownership: None,
            files: None,
            profiles: None,
            docker_context: None,
            startup_timeout_ms: None,
            compose_env_file: None,
            env_file: None,
            allow_external_binds: Vec::new(),
            compose_allow: Vec::new(),
            isolation: None,
            volume_drivers: Vec::new(),
            compose_external: None,
            env: self.env.clone(),
            inherit_env: self.inherit_env.clone(),
            depends_on: BTreeMap::new(),
            ports: Ports::default(),
            ready: None,
            route: None,
            routes: BTreeMap::new(),
            timeout_ms: self.timeout_ms,
            sandbox: self.sandbox.clone(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComposeExternal {
    #[serde(default)]
    pub(crate) volumes: Vec<String>,
    #[serde(default)]
    pub(crate) networks: Vec<String>,
}

#[derive(
    Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ComposeEffect {
    Privileged,
    Devices,
    CapAdd,
    HostPid,
    HostIpc,
    HostNetwork,
    DockerSocket,
    DockerSocketReadonly,
    Replicas,
}

impl ComposeEffect {
    #[cfg(unix)]
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Privileged => "privileged",
            Self::Devices => "devices",
            Self::CapAdd => "cap_add",
            Self::HostPid => "host_pid",
            Self::HostIpc => "host_ipc",
            Self::HostNetwork => "host_network",
            Self::DockerSocket => "docker_socket",
            Self::DockerSocketReadonly => "docker_socket_readonly",
            Self::Replicas => "replicas",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Isolation {
    Strict,
    Relaxed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProcessGroups {
    Follow,
    Strict,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ListenerOwnership {
    Warn,
    Strict,
}

/// A finite, ordered operation on one member of an owned Compose target.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComposeCommand {
    pub(crate) target: String,
    pub(crate) service: String,
    pub(crate) steps: Vec<ComposeStep>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ComposeStep {
    Exec(Vec<String>),
    /// Run exact argv using Docker without an in-container supervision wrapper.
    ExecDirect(Vec<String>),
    Restart {
        #[serde(default)]
        wait_ready: bool,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberRoute {
    pub(crate) port: String,
    pub(crate) service: String,
}

fn root_directory() -> String {
    ".".into()
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum Ports {
    Auto(AutoPorts),
    WithAuto {
        auto: bool,
        #[serde(flatten)]
        named: BTreeMap<String, Port>,
    },
    Named(BTreeMap<String, Port>),
}

impl<'de> Deserialize<'de> for Ports {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{Error, MapAccess, Unexpected, Visitor};

        struct PortsVisitor;

        impl<'de> Visitor<'de> for PortsVisitor {
            type Value = Ports;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("`auto` or a map of port declarations")
            }

            fn visit_str<E: Error>(self, value: &str) -> Result<Ports, E> {
                if value == "auto" {
                    Ok(Ports::Auto(AutoPorts::Auto))
                } else {
                    Err(E::invalid_value(Unexpected::Str(value), &self))
                }
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ports, A::Error> {
                let mut auto = None;
                let mut named = BTreeMap::new();
                while let Some(name) = map.next_key::<String>()? {
                    if name == "auto" {
                        if auto.is_some() {
                            return Err(A::Error::duplicate_field("auto"));
                        }
                        auto = Some(map.next_value()?);
                    } else {
                        named.insert(name, map.next_value()?);
                    }
                }
                Ok(match auto {
                    Some(auto) => Ports::WithAuto { auto, named },
                    None => Ports::Named(named),
                })
            }
        }

        deserializer.deserialize_any(PortsVisitor)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AutoPorts {
    Auto,
}

impl Default for Ports {
    fn default() -> Self {
        Self::Named(BTreeMap::new())
    }
}

impl Ports {
    pub(crate) fn automatic(&self) -> bool {
        matches!(self, Self::Auto(_) | Self::WithAuto { auto: true, .. })
    }

    #[cfg(unix)]
    pub(crate) fn named_mut(&mut self) -> &mut BTreeMap<String, Port> {
        if matches!(self, Self::Auto(_)) {
            *self = Self::WithAuto {
                auto: true,
                named: BTreeMap::new(),
            };
        }
        match self {
            Self::WithAuto { named, .. } | Self::Named(named) => named,
            Self::Auto(_) => unreachable!("converted automatic declarations"),
        }
    }
}

impl std::ops::Deref for Ports {
    type Target = BTreeMap<String, Port>;

    fn deref(&self) -> &Self::Target {
        static EMPTY: BTreeMap<String, Port> = BTreeMap::new();
        match self {
            Self::WithAuto { named, .. } | Self::Named(named) => named,
            Self::Auto(_) => &EMPTY,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Port {
    #[serde(default)]
    pub(crate) protocol: Protocol,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u16", range(min = 1, max = 65535))]
    pub(crate) fixed: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Listener")]
    pub(crate) listener: Option<Listener>,
    /// Match an upstream Compose publication by member and container port.
    #[expect(
        clippy::struct_field_names,
        reason = "Matches the recipe key and distinguishes container from host ports"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ComposePort")]
    pub(crate) container_port: Option<ComposePort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "PortBind")]
    pub(crate) bind: Option<PortBind>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComposePort {
    pub(crate) service: String,
    #[schemars(range(min = 1, max = 65535))]
    pub(crate) port: u16,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PortBind {
    Loopback,
    Any,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Listener {
    Docker(DockerLabels),
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct DockerLabels {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub(crate) label: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub(crate) label_prefix: Option<String>,
}

impl DockerLabels {
    pub(crate) fn exact(&self) -> impl Iterator<Item = &String> {
        self.label.iter().chain(&self.labels)
    }

    pub(crate) fn expressions(&self) -> impl Iterator<Item = &String> {
        self.exact().chain(&self.label_prefix)
    }

    /// One to sixteen selectors, each an exact Docker label in key=value form.
    pub(crate) fn valid(&self) -> bool {
        (1..=16).contains(&self.expressions().count())
            && self.expressions().all(|label| super::docker_label(label))
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Protocol {
    #[default]
    Tcp,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Route {
    pub(crate) port: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ready {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Http")]
    pub(crate) http: Option<Http>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Tcp")]
    pub(crate) tcp: Option<Tcp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Exec")]
    pub(crate) exec: Option<Exec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ComposeReadiness")]
    pub(crate) compose: Option<ComposeReadiness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub(crate) timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Http {
    pub(crate) url: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tcp {
    pub(crate) port: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Exec {
    pub(crate) command: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Health {
    Healthy,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum ComposeReadiness {
    All(Health),
    Selected(SelectedHealth),
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SelectedHealth {
    pub(crate) healthy: Vec<String>,
}
