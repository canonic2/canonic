//! Resolves a captured snapshot into the effective configuration: shared
//! selections first, then explicit local changes by stable identity, keeping
//! the origin of every effective value. Pure: no I/O, clock or environment.

use super::{
    Error, Result,
    layout::{self, Layer},
    model::{
        self, Attribution, Authority, Connection, Decision, DefaultDecision, Definition, Exposure,
        Hook, Package, Permissions, Target,
    },
    sources::Snapshot,
};
use serde::Serialize;
use std::collections::BTreeMap;

/// Where an effective value came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Provenance {
    /// `shared`, `local` or `default`.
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
    Shared,
    /// A local file replaces the complete shared connection.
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
    pub(crate) targets: Traced<BTreeMap<String, Target>>,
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
            || self.targets.from.is_local()
    }

    /// The native key on `host`: its alias, or the server ID.
    pub(crate) fn alias(&self, host: &str) -> &str {
        self.targets
            .value
            .get(host)
            .and_then(|target| target.alias.as_deref())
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
    pub(crate) servers: BTreeMap<String, Server>,
    pub(crate) skills: BTreeMap<String, super::skills::Skill>,
}

/// Most effective servers in one candidate.
pub(crate) const MAX_SERVERS: usize = 128;

/// Resolve `snapshot`. Deterministic for the same source bytes and catalog.
#[expect(
    clippy::too_many_lines,
    reason = "One pass applies the tabled merge rules in order; splitting it hides their sequence"
)]
pub(crate) fn resolve(snapshot: Snapshot) -> Result<Effective> {
    let config_file = snapshot.config.name();
    let default_local = snapshot.root.local_config().to_string_lossy().into_owned();
    let shared = model::shared_config(&snapshot.config.bytes, &config_file)?;
    let local_file = snapshot
        .local_config
        .as_ref()
        .map(super::sources::Source::name);
    let local = snapshot
        .local_config
        .as_ref()
        .map(|source| model::local_config(&source.bytes, &source.name()))
        .transpose()?;
    let shared_origin = match snapshot.root.scope {
        layout::Scope::Project => model::Origin::Shared,
        layout::Scope::User => model::Origin::Personal,
    };
    let mut definitions = BTreeMap::new();
    for (id, source) in &snapshot.definitions {
        definitions.insert(
            id.clone(),
            model::server_source(&source.bytes, &source.name(), shared_origin)?,
        );
    }
    let mut replacements = BTreeMap::new();
    for (id, source) in &snapshot.local_definitions {
        replacements.insert(
            id.clone(),
            (
                model::local_connection(&source.bytes, &source.name())?,
                source.name(),
            ),
        );
    }

    let agents = AgentSelection {
        chosen: snapshot.agents.clone(),
    };

    let overrides = local.as_ref().map(|local| &local.mcp);
    if let (Some(overrides), Some(file)) = (overrides, local_file.as_deref()) {
        for id in overrides.keys() {
            if !definitions.contains_key(id) && !replacements.contains_key(id) {
                return Err(Error::invalid(
                    file,
                    format!("mcp.{id}"),
                    "names no shared or local definition",
                ));
            }
        }
    }

    let mut ids: Vec<&String> = definitions.keys().chain(replacements.keys()).collect();
    ids.sort();
    ids.dedup();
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
    let mut servers = BTreeMap::new();
    for id in ids {
        let shared_file = snapshot
            .root
            .definition(Layer::Shared, id)
            .to_string_lossy()
            .into_owned();
        let base = definitions.get(id);
        let (definition_origin, connection, connection_from) = match (base, replacements.get(id)) {
            (Some(_), Some((connection, file))) => (
                DefinitionOrigin::LocalReplacement,
                connection.clone(),
                Provenance::local(file, "connection"),
            ),
            (None, Some((connection, file))) => (
                DefinitionOrigin::LocalOnly,
                connection.clone(),
                Provenance::local(file, "connection"),
            ),
            (Some(definition), None) => (
                DefinitionOrigin::Shared,
                definition.connection.clone(),
                Provenance::shared(&shared_file, "connection"),
            ),
            (None, None) => unreachable!("every ID comes from a definition"),
        };
        let inherited = |field: &str| match base {
            Some(_) => Provenance::shared(&shared_file, field),
            None => Provenance::default(field),
        };
        // A local-only connection starts from the documented defaults.
        let fallback;
        let base: &Definition = if let Some(definition) = base {
            definition
        } else {
            fallback = Definition {
                enabled: true,
                agents: None,
                connection: connection.clone(),
                permissions: Permissions::default(),
                exposure: Exposure::default(),
                targets: BTreeMap::new(),
                hooks: Vec::new(),
            };
            &fallback
        };
        let change = overrides.and_then(|overrides| overrides.get(id));
        let local_field = |field: &str| {
            Provenance::local(
                local_file.as_deref().unwrap_or(&default_local),
                format!("mcp.{id}.{field}"),
            )
        };

        let mut enabled = Traced::new(base.enabled, inherited("enabled"));
        if let Some(value) = change.and_then(|c| c.enabled) {
            enabled = enabled.overridden(value, local_field("enabled"));
        }
        let mut requested = Traced::new(base.agents.clone(), inherited("agents"));
        if let Some(value) = change.and_then(|c| c.agents.clone()) {
            requested = requested.overridden(Some(value), local_field("agents"));
        }
        let (effective, excluded) = match &requested.value {
            None => (agents.chosen.clone(), Vec::new()),
            Some(list) => list
                .iter()
                .cloned()
                .partition(|id| agents.chosen.contains(id)),
        };

        let local_permissions = change.and_then(|c| c.permissions.as_ref());
        let mut default = Traced::new(base.permissions.default, inherited("permissions.default"));
        if let Some(value) = local_permissions.and_then(|p| p.default) {
            default = default.overridden(value, local_field("permissions.default"));
        }
        let use_default_tools = local_permissions.map_or_default(|p| p.use_default_tools.clone());
        let mut tools: BTreeMap<String, Traced<Decision>> = base
            .permissions
            .tools
            .iter()
            .filter(|(name, _)| !use_default_tools.contains(name))
            .map(|(name, decision)| {
                (
                    name.clone(),
                    Traced::new(*decision, inherited(&format!("permissions.tools.{name}"))),
                )
            })
            .collect();
        for (name, decision) in local_permissions.map(|p| &p.tools).into_iter().flatten() {
            let from = local_field(&format!("permissions.tools.{name}"));
            let traced = match tools.remove(name) {
                Some(shared) => shared.overridden(*decision, from),
                None => Traced::new(*decision, from),
            };
            tools.insert(name.clone(), traced);
        }

        let mut exposure = Traced::new(base.exposure.clone(), inherited("exposure"));
        if let Some(value) = change.and_then(|c| c.exposure.clone()) {
            exposure = exposure.overridden(value, local_field("exposure"));
        }
        let mut targets = Traced::new(base.targets.clone(), inherited("targets"));
        if let Some(value) = change.and_then(|c| c.targets.clone()) {
            targets = targets.overridden(value, local_field("targets"));
        }
        let targets_file = if targets.from.is_local() {
            local_file.clone().unwrap_or_else(|| default_local.clone())
        } else {
            shared_file.clone()
        };
        model::targets(&targets.value, &connection, &targets_file, "targets")?;

        let activation = if !enabled.value {
            Activation::Disabled
        } else if effective.is_empty() {
            // A nonempty request none of whose agents was chosen is skipped,
            // unless the server is requested explicitly.
            if requested
                .value
                .as_ref()
                .is_some_and(|list| !list.is_empty())
            {
                Activation::SelectionEmpty
            } else {
                Activation::NoTargets
            }
        } else {
            Activation::Active
        };
        servers.insert(
            id.clone(),
            Server {
                id: id.clone(),
                definition: definition_origin,
                connection,
                connection_from,
                enabled,
                agents: ServerAgents {
                    requested,
                    effective,
                    excluded,
                },
                permissions: EffectivePermissions {
                    agents: base.permissions.agents.clone(),
                    default,
                    tools,
                    use_default_tools,
                },
                exposure,
                targets,
                hooks: base.hooks.clone(),
                activation,
            },
        );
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
        && local
            .as_ref()
            .is_some_and(|v| !v.mcp.is_empty() || v.permissions.is_some())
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
        servers,
        skills,
    })
}

#[cfg(test)]
pub(crate) mod tests;
