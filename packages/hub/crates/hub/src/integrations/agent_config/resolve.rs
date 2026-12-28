//! Resolves a captured snapshot into the effective configuration: shared
//! selections first, then explicit local changes by stable identity, keeping
//! the origin of every effective value. Pure: no I/O, clock or environment.

use super::{
    Error, Result, layout,
    model::{
        self, Attribution, Authority, Connection, Decision, DefaultDecision, Definition, Exposure,
        Hook, Package, Permissions, Target,
    },
    sources::{self, Snapshot},
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Where an effective value came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Provenance {
    /// `shared`, `local`, `builtin` or `default`.
    pub(crate) layer: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) file: Option<String>,
    pub(crate) field: String,
}

impl Provenance {
    fn shared(file: &str, field: impl Into<String>) -> Self {
        Self {
            layer: "shared",
            file: Some(file.into()),
            field: field.into(),
        }
    }

    fn local(file: &str, field: impl Into<String>) -> Self {
        Self {
            layer: "local",
            file: Some(file.into()),
            field: field.into(),
        }
    }

    fn default(field: impl Into<String>) -> Self {
        Self {
            layer: "default",
            file: None,
            field: field.into(),
        }
    }

    pub(crate) fn is_local(&self) -> bool {
        self.layer == "local"
    }
}

/// An effective value with its origin and, for a local override, the value
/// it supersedes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Traced<T> {
    pub(crate) value: T,
    pub(crate) from: Provenance,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) supersedes: Option<Box<Traced<T>>>,
}

impl<T> Traced<T> {
    fn new(value: T, from: Provenance) -> Self {
        Self {
            value,
            from,
            supersedes: None,
        }
    }

    /// Replace with a local value, remembering the inherited one.
    fn overridden(self, value: T, from: Provenance) -> Self {
        Self {
            value,
            from,
            supersedes: Some(Box::new(self)),
        }
    }
}

/// How a server's definition was formed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DefinitionOrigin {
    Builtin,
    Shared,
    /// A local file replaces the shared connection or its executable.
    LocalReplacement,
    /// A connection that exists only in the local layer.
    LocalOnly,
}

/// Whether a server can be activated as resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Activation {
    Active,
    Disabled,
    /// An explicit empty target list: deliberate, withdrawable configuration.
    NoTargets,
    /// A nonempty requested list none of whose agents was chosen.
    SelectionEmpty,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ServerAgents {
    /// The server's requested restriction; `None` targets every effective agent.
    pub(crate) requested: Traced<Option<Vec<String>>>,
    /// Requested agents the developer chose.
    pub(crate) effective: Vec<String>,
    /// Requested agents excluded because the developer did not choose them.
    pub(crate) excluded: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct EffectivePermissions {
    pub(crate) agents: Option<Vec<String>>,
    pub(crate) agents_from: Provenance,
    pub(crate) default: Traced<DefaultDecision>,
    pub(crate) tools: BTreeMap<String, Traced<Decision>>,
    /// Exact tools the local layer moved back to the default.
    pub(crate) use_default_tools: Vec<String>,
}

/// One effective MCP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Server {
    pub(crate) id: String,
    pub(crate) definition: DefinitionOrigin,
    pub(crate) connection: Connection,
    pub(crate) connection_from: Provenance,
    pub(crate) enabled: Traced<bool>,
    pub(crate) agents: ServerAgents,
    pub(crate) permissions: EffectivePermissions,
    pub(crate) exposure: Traced<Exposure>,
    pub(crate) targets: BTreeMap<String, Traced<Target>>,
    /// Hooks from the shared definition; the local layer has none.
    pub(crate) hooks: Vec<Hook>,
    pub(crate) activation: Activation,
}

impl Server {
    /// Whether any effective value comes from the private layer.
    pub(crate) fn private(&self) -> bool {
        self.connection_from.is_local()
            || self.enabled.from.is_local()
            || self.agents.requested.from.is_local()
            || self.permissions.default.from.is_local()
            || self.permissions.tools.values().any(|t| t.from.is_local())
            || !self.permissions.use_default_tools.is_empty()
            || self.exposure.from.is_local()
            || self.permissions.agents_from.is_local()
            || self.targets.values().any(|target| target.from.is_local())
    }

    /// The native key on `host`: its alias, or the server ID.
    pub(crate) fn alias(&self, host: &str) -> &str {
        self.targets
            .get(host)
            .and_then(|target| target.value.alias.as_deref())
            .unwrap_or(&self.id)
    }
}

/// The agents this checkout publishes to: its developer's choice, not
/// configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct AgentSelection {
    pub(crate) chosen: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct AuthorityState {
    /// The shared (or personal) authority selection.
    pub(crate) shared: Authority,
    /// The local layer's delegation request, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) local_request: Option<Authority>,
    /// The authority the sources request; activation still needs review.
    pub(crate) requested: Authority,
}

/// The resolved configuration of one root.
#[derive(Clone, Debug)]
pub(crate) struct Effective {
    pub(crate) snapshot: Snapshot,
    pub(crate) agents: AgentSelection,
    pub(crate) authority: AuthorityState,
    pub(crate) packages: Vec<Package>,
    pub(crate) attribution: Attribution,
    pub(crate) approvals: BTreeMap<String, canonic_mcp_kit::Approval>,
    pub(crate) servers: BTreeMap<String, Server>,
    pub(crate) skills: BTreeMap<String, super::skills::Skill>,
}

/// Most effective servers in one candidate.
pub(crate) const MAX_SERVERS: usize = 128;

/// Resolve `snapshot`. Deterministic for the same source bytes and catalog.
pub(crate) fn resolve(mut snapshot: Snapshot) -> Result<Effective> {
    let config_file = snapshot.config.name();
    let default_local = sources::name(&snapshot.root.local_config());
    let shared = model::shared_config(&snapshot.config.bytes, &config_file)?;
    let local = snapshot
        .local_config
        .as_ref()
        .map(|source| model::local_config(&source.bytes, &source.name()))
        .transpose()?;
    let shared_origin = match snapshot.root.scope {
        layout::Scope::Project => model::Origin::Shared,
        layout::Scope::User => model::Origin::Personal,
    };
    // App previews and linked checkouts may start with a raw snapshot.
    // A local overlay of Hub needs the same base as it has during setup.
    if snapshot.local_definitions.contains_key("hub") {
        snapshot = snapshot.with_hub();
    }
    let mut overrides = BTreeMap::new();
    for (id, source) in &snapshot.local_definitions {
        let change = model::local_source(&source.bytes, &source.name())?;
        // A complete private Hub definition stands alone. A settings-only
        // override inherits the built-in connection, like any other server.
        if id == "hub"
            && snapshot.has_builtin_hub()
            && change
                .connection
                .as_ref()
                .is_some_and(|raw| raw.transport.is_some())
        {
            snapshot.definitions.remove(id);
        }
        overrides.insert(id, change);
    }
    let ids: BTreeSet<_> = snapshot
        .definitions
        .keys()
        .chain(snapshot.local_definitions.keys())
        .collect();
    if ids
        .len()
        .saturating_sub(usize::from(snapshot.has_builtin_hub()))
        > MAX_SERVERS
    {
        return Err(Error::invalid(
            config_file,
            "",
            format!("more than {MAX_SERVERS} effective servers"),
        ));
    }
    let agents = AgentSelection {
        chosen: snapshot.agents.clone(),
    };
    let mut servers = BTreeMap::new();
    for id in ids {
        let server = resolve_server(
            &snapshot,
            id,
            shared_origin,
            overrides.remove(id).unwrap_or_default(),
        )?;
        servers.insert(id.clone(), server);
    }

    let local_request = local
        .as_ref()
        .and_then(|local| local.permissions.as_ref())
        .map(|permissions| permissions.authority);
    let authority = AuthorityState {
        shared: shared.permissions.authority,
        local_request,
        requested: if local_request == Some(Authority::Shield) {
            Authority::Shield
        } else {
            shared.permissions.authority
        },
    };
    if snapshot.root.scope == layout::Scope::User
        && local.as_ref().is_some_and(|v| v.permissions.is_some())
    {
        return Err(Error::invalid(
            default_local,
            "",
            "personal local configuration admits skill customizations only",
        ));
    }
    let empty_settings = BTreeMap::new();
    let skills = super::skills::resolve(
        &snapshot.skills,
        &snapshot.local_skills,
        &shared.skills,
        local.as_ref().map_or(&empty_settings, |v| &v.skills),
        &shared.packages,
        &snapshot.agents,
    )?;
    Ok(Effective {
        snapshot,
        agents,
        authority,
        packages: shared.packages,
        attribution: shared.attribution,
        approvals: shared.approvals,
        servers,
        skills,
    })
}

/// The two source names for this server. Only authored values have a file.
struct Origins {
    shared: Option<String>,
    local: Option<String>,
    builtin: bool,
}

impl Origins {
    fn inherited(&self, field: &str) -> Provenance {
        if self.builtin {
            Provenance {
                layer: "builtin",
                file: None,
                field: field.into(),
            }
        } else {
            Provenance::shared(
                self.shared.as_deref().expect("shared value has a source"),
                field,
            )
        }
    }

    fn local(&self, field: &str) -> Provenance {
        Provenance::local(
            self.local.as_deref().expect("local value has a source"),
            field,
        )
    }

    fn setting<T>(
        &self,
        field: &str,
        shared: Option<T>,
        local: Option<T>,
        fallback: T,
    ) -> Traced<T> {
        let base = match shared {
            Some(value) => Traced::new(value, self.inherited(field)),
            None => Traced::new(fallback, Provenance::default(field)),
        };
        match local {
            Some(value) => base.overridden(value, self.local(field)),
            None => base,
        }
    }

    fn connection(
        &self,
        base: Option<&Definition>,
        raw: Option<model::RawConnection>,
    ) -> Result<(DefinitionOrigin, Connection, Provenance)> {
        if let Some(raw) = raw {
            let field = if raw.transport.is_none() {
                "connection.command"
            } else {
                "connection"
            };
            let connection = model::local_connection(
                raw,
                self.local.as_deref().expect("local connection"),
                base.map(|b| &b.connection),
            )?;
            let definition = if base.is_some() {
                DefinitionOrigin::LocalReplacement
            } else {
                DefinitionOrigin::LocalOnly
            };
            return Ok((definition, connection, self.local(field)));
        }
        let Some(base) = base else {
            return Err(Error::invalid(
                self.local.as_deref().expect("local-only server"),
                "connection",
                "a local-only server requires a connection",
            ));
        };
        let definition = if self.builtin {
            DefinitionOrigin::Builtin
        } else {
            DefinitionOrigin::Shared
        };
        Ok((
            definition,
            base.connection.clone(),
            self.inherited("connection"),
        ))
    }

    /// Merge each named tool or target independently, preserving its origin.
    fn overlay<T>(
        &self,
        prefix: &str,
        shared: BTreeMap<String, T>,
        local: BTreeMap<String, T>,
    ) -> BTreeMap<String, Traced<T>> {
        let mut values: BTreeMap<_, _> = shared
            .into_iter()
            .map(|(key, value)| {
                let source = self.inherited(&format!("{prefix}.{key}"));
                (key, Traced::new(value, source))
            })
            .collect();
        for (key, value) in local {
            let source = self.local(&format!("{prefix}.{key}"));
            let traced = match values.remove(&key) {
                Some(previous) => previous.overridden(value, source),
                None => Traced::new(value, source),
            };
            values.insert(key, traced);
        }
        values
    }

    fn permissions(&self, base: Permissions, change: Permissions) -> EffectivePermissions {
        let default = self.setting(
            "permissions.default",
            base.default,
            change.default,
            DefaultDecision::Ask,
        );
        let mut tools = self.overlay("permissions.tools", base.tools, change.tools);
        for name in &change.use_default_tools {
            tools.remove(name);
        }
        let agents = self.setting(
            "permissions.agents",
            base.agents.map(Some),
            change.agents.map(Some),
            None,
        );
        EffectivePermissions {
            agents: agents.value,
            agents_from: agents.from,
            default,
            tools,
            use_default_tools: change.use_default_tools,
        }
    }
}

fn resolve_server(
    snapshot: &Snapshot,
    id: &str,
    origin: model::Origin,
    change: model::ServerSource,
) -> Result<Server> {
    let shared = snapshot.definitions.get(id);
    let sources = Origins {
        shared: shared.map(sources::Source::name),
        local: snapshot
            .local_definitions
            .get(id)
            .map(sources::Source::name),
        builtin: id == "hub" && snapshot.has_builtin_hub(),
    };
    let base = shared
        .map(|source| model::server_source(&source.bytes, &source.name(), origin))
        .transpose()?;
    let (definition, connection, connection_from) =
        sources.connection(base.as_ref(), change.connection)?;
    let base = base.unwrap_or_else(|| Definition {
        enabled: None,
        agents: None,
        connection: connection.clone(),
        permissions: Permissions::default(),
        exposure: None,
        targets: BTreeMap::new(),
        hooks: Vec::new(),
    });
    let enabled = sources.setting("enabled", base.enabled, change.enabled, true);
    let requested = sources.setting(
        "agents",
        base.agents.map(Some),
        change.agents.map(Some),
        None,
    );
    let (effective, excluded) = match &requested.value {
        None => (snapshot.agents.clone(), Vec::new()),
        Some(list) => list
            .iter()
            .cloned()
            .partition(|id| snapshot.agents.contains(id)),
    };
    let permissions = sources.permissions(base.permissions, change.permissions);
    let exposure = sources.setting(
        "exposure",
        base.exposure,
        change.exposure,
        Exposure::default(),
    );
    let targets = sources.overlay("targets", base.targets, change.targets);
    for (host, target) in &targets {
        model::validate_target(
            host,
            &target.value,
            &connection,
            target.from.file.as_deref().expect("authored target"),
        )?;
    }
    let activation = if !enabled.value {
        Activation::Disabled
    } else if !effective.is_empty() {
        Activation::Active
    } else if requested
        .value
        .as_ref()
        .is_some_and(|list| !list.is_empty())
    {
        Activation::SelectionEmpty
    } else {
        Activation::NoTargets
    };
    Ok(Server {
        id: id.into(),
        definition,
        connection,
        connection_from,
        enabled,
        agents: ServerAgents {
            requested,
            effective,
            excluded,
        },
        permissions,
        exposure,
        targets,
        hooks: base.hooks,
        activation,
    })
}

#[cfg(test)]
pub(crate) mod tests;
