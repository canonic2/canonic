//! Recipe resolution into a private executable plan without running project code.

use super::model::{Command, Executable, GenerationReceipt, Plan};
#[cfg(unix)]
use super::model::{Inputs, PortLease, Probe, Service};
#[cfg(unix)]
use crate::features::configuration;
#[cfg(unix)]
use crate::features::configuration::model::{Kind, Recipe};
#[cfg(unix)]
use crate::interface::hash;
use crate::workspaces::model::{Binding, Error, Result};
use crate::workspaces::storage;
#[cfg(unix)]
use std::collections::BTreeSet;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Platform keys every generation captures from the requesting client.
pub(crate) const BASELINE: &[&str] = &[
    "PATH",
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "LANG",
    "LC_ALL",
    "USER",
    "SHELL",
    "SDKROOT",
    "DEVELOPER_DIR",
];

/// Terminal capabilities and color preferences, captured only for exec and
/// shell plans. Target nodes, named commands included, omit them: they would
/// enter fingerprints and stop callers with different terminals from sharing
/// a generation.
pub(crate) const TERMINAL: &[&str] = &[
    "TERM",
    "COLORTERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "NO_COLOR",
    "FORCE_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
];

#[cfg(unix)]
pub(crate) struct Context {
    pub(crate) root_id: String,
    pub(crate) project_id: String,
    pub(crate) workspace_id: String,
    pub(crate) generation_id: String,
    pub(crate) checkout: Binding,
    /// Public Git navigation entries supplied by a checkout provider.
    pub(crate) git_entries: Vec<PathBuf>,
    pub(crate) data: PathBuf,
}

pub(crate) fn owned_paths(data: &Path) -> Result<BTreeMap<String, Binding>> {
    let mut result = BTreeMap::new();
    for name in ["config", "data", "cache"] {
        let path = data.join(name);
        storage::identity(&path)?;
        let binding = storage::binding(&path)?;
        if binding.path != path {
            return Err(Error::new("runtime_storage", "owned path is redirected"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if std::fs::metadata(&path)?.permissions().mode() & 0o077 != 0 {
                return Err(Error::new(
                    "private_permissions",
                    "managed paths must be owner-private",
                ));
            }
        }
        result.insert(name.into(), binding);
    }
    Ok(result)
}

/// The project holding the generation whose plan is at `plan`:
/// `<state>/workspaces/<id>/generations/<id>/plan.json`.
#[cfg(unix)]
pub(crate) fn project_of(plan: &Path) -> Result<PathBuf> {
    let root = plan
        .ancestors()
        .nth(5)
        .ok_or_else(|| Error::new("runtime_storage", "generation root missing"))?;
    Ok(crate::workspaces::project::root_of(root).to_owned())
}

/// `document` as written to disk: project paths become placeholders and
/// folder identities are dropped, so the file holds no absolute project path.
#[cfg(unix)]
pub(crate) fn frozen<T: serde::Serialize + serde::de::DeserializeOwned>(
    document: &T,
    project: &Path,
    checkout: Option<&Path>,
) -> Result<T> {
    let mut value = serde_json::to_value(document)?;
    storage::freeze(&mut value, project, checkout)?;
    Ok(serde_json::from_value(value)?)
}

/// A document [`frozen`] produced, resolved against the current project. A
/// document from formats 8 and 9 holds absolute paths of the project at
/// `recorded`; it is resolved as if frozen there.
fn thawed<T: serde::Serialize + serde::de::DeserializeOwned>(
    document: &T,
    project: &Path,
    recorded: Option<(&Path, Option<&Path>)>,
) -> Result<T> {
    let mut value = serde_json::to_value(document)?;
    if let Some((recorded, checkout)) = recorded {
        storage::freeze(&mut value, recorded, checkout)?;
    }
    storage::thaw(&mut value, project)?;
    Ok(serde_json::from_value(value)?)
}

/// The digest a run records for `plan`: over its stored form, so it is the
/// same wherever the project is.
#[cfg(unix)]
pub(crate) fn digest(plan: &Plan, project: &Path) -> Result<String> {
    Ok(hash::digest(&encode_plan(plan, project)?))
}

/// Publishes the exact stored plan admitted by the manager.
#[cfg(unix)]
pub(crate) fn write(path: &Path, plan: &Plan, admitted_digest: &str) -> Result<()> {
    let bytes = encode_plan(plan, &project_of(path)?)?;
    if hash::digest(&bytes) != admitted_digest {
        return Err(Error::new(
            "runtime_plan",
            "private launch plan differs from admission",
        ));
    }
    storage::atomic(path, &bytes)
}

#[cfg(unix)]
fn encode_plan(plan: &Plan, project: &Path) -> Result<Vec<u8>> {
    storage::encode(&frozen(plan, project, Some(&plan.checkout.path))?)
}

/// Writes a generation's owner receipt in its stored form.
#[cfg(unix)]
pub(crate) fn write_receipt(plan: &Path, receipt: &GenerationReceipt) -> Result<()> {
    let parent = plan
        .parent()
        .ok_or_else(|| Error::new("runtime_storage", "generation parent missing"))?;
    storage::atomic(
        &parent.join("owner.json"),
        &storage::encode(&frozen(receipt, &project_of(plan)?, None)?)?,
    )
}

/// The receipt in `owner.json` resolved against the current project, and the
/// project root an earlier format recorded it under.
fn stored_receipt(root: &Path, parent: &Path) -> Result<(GenerationReceipt, Option<PathBuf>)> {
    let project = crate::workspaces::project::root_of(root);
    let receipt: GenerationReceipt = storage::receipt(root, &parent.join("owner.json"))?;
    let recorded = receipt
        .root
        .path
        .is_absolute()
        .then(|| crate::workspaces::project::root_of(&receipt.root.path).to_owned());
    let resolved = thawed(
        &receipt,
        project,
        recorded.as_deref().map(|recorded| (recorded, None)),
    )?;
    Ok((resolved, recorded))
}

pub(crate) fn verify_storage(plan: &Path) -> Result<GenerationReceipt> {
    verified_storage(plan).map(|(receipt, _)| receipt)
}

fn verified_storage(plan: &Path) -> Result<(GenerationReceipt, Option<PathBuf>)> {
    let parent = plan
        .parent()
        .ok_or_else(|| Error::new("runtime_storage", "generation parent missing"))?;
    let root = parent
        .ancestors()
        .nth(4)
        .ok_or_else(|| Error::new("runtime_storage", "generation root missing"))?;
    let (receipt, recorded) = stored_receipt(root, parent)?;
    if receipt.root.path != root
        || receipt.data.path
            != receipt
                .root
                .path
                .join("workspaces")
                .join(&receipt.workspace_id)
        || receipt.directory.path != parent
        || receipt
            .data
            .path
            .join("generations")
            .join(&receipt.generation_id)
            != parent
    {
        return Err(Error::new(
            "runtime_storage",
            "generation path differs from receipt",
        ));
    }
    storage::root_receipt(&receipt.root.path, &receipt.root_id)?;
    for binding in [&receipt.root, &receipt.data, &receipt.directory] {
        storage::verify(binding)?;
    }
    for (name, binding) in &receipt.services {
        if binding.path != parent.join(name) {
            return Err(Error::new(
                "runtime_storage",
                "service path differs from receipt",
            ));
        }
        storage::verify(binding)?;
    }
    for (name, binding) in &receipt.paths {
        let expected = match name.as_str() {
            "config" | "data" | "cache" => receipt.data.path.join(name),
            "tmp" => receipt.directory.path.join(".tmp"),
            _ => {
                return Err(Error::new(
                    "runtime_storage",
                    "unknown managed path receipt",
                ));
            }
        };
        if binding.path != expected {
            return Err(Error::new(
                "runtime_storage",
                "managed path differs from receipt",
            ));
        }
        storage::verify(binding)?;
    }
    Ok((receipt, recorded))
}

/// Loads the plan bound to the manager's recorded digest.
pub(crate) fn load(path: &Path, expected_digest: &str) -> Result<super::model::Plan> {
    load_verified(path, Some(expected_digest)).map(|(plan, _)| plan)
}

/// Verifies the plan against its storage receipt and, when supplied, the
/// manager's recorded digest. Resolves both using the same receipt read.
pub(crate) fn load_verified(
    path: &Path,
    expected_digest: Option<&str>,
) -> Result<(Plan, GenerationReceipt)> {
    let (receipt, recorded) = verified_storage(path)?;
    let original: Plan = storage::decode(&storage::read(path)?)?;
    if expected_digest.is_some_and(|digest| receipt.plan_digest != digest)
        || receipt.plan_digest != super::digest(&original)?
        || original.workspace_id != receipt.workspace_id
        || original.generation_id != receipt.generation_id
    {
        return Err(Error::new(
            "runtime_plan",
            "private launch plan differs from its receipt",
        ));
    }
    let checkout = original.checkout.path.clone();
    let plan = thawed(
        &original,
        crate::workspaces::project::root_of(&receipt.root.path),
        recorded
            .as_deref()
            .map(|recorded| (recorded, Some(checkout.as_path()))),
    )?;
    Ok((plan, receipt))
}

#[cfg(unix)]
fn environment_keys(recipe: &Recipe) -> BTreeSet<String> {
    BASELINE
        .iter()
        .map(|key| (*key).into())
        .chain(recipe.inherit_env.iter().cloned())
        .chain(
            recipe
                .services
                .values()
                .flat_map(|service| service.inherit_env.iter().cloned()),
        )
        .chain(
            recipe
                .commands
                .values()
                .flat_map(|command| command.inherit_env.iter().cloned()),
        )
        .collect()
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn build(
    context: Context,
    recipe: &Recipe,
    client: &BTreeMap<String, String>,
    ports: BTreeMap<String, PortLease>,
) -> Result<Plan> {
    build_selected(context, recipe, client, ports, None)
}

/// Dependency endpoints are borrowed from exact frozen service generations;
/// only `owned` leases enter the returned plan's cleanup authority.
#[cfg(unix)]
pub(crate) struct NodeBindings<'a> {
    pub(crate) hooks_approved: bool,
    pub(crate) target: &'a str,
    pub(crate) execution: Option<&'a str>,
    pub(crate) borrowed: BTreeMap<String, PortLease>,
    pub(crate) borrowed_env: BTreeMap<String, String>,
    pub(crate) inspection_docker: Option<&'a Command>,
    pub(crate) resolved_port_env: BTreeMap<String, String>,
}

#[cfg(unix)]
pub(crate) fn build_node(
    context: Context,
    recipe: &configuration::ValidatedRecipe,
    client: &BTreeMap<String, String>,
    owned: BTreeMap<String, PortLease>,
    node: &NodeBindings<'_>,
) -> Result<Plan> {
    let graph = recipe.graph().map_err(|error| {
        Error::new(
            "runtime_configuration",
            format!("{}: {}", error.field, error.message),
        )
    })?;
    let visible_ports = graph
        .visible_ports(node.target)
        .map_err(|error| Error::new("runtime_configuration", error.message))?;
    let available: BTreeSet<_> = owned.keys().chain(node.borrowed.keys()).cloned().collect();
    let expected: BTreeSet<_> = recipe
        .services
        .get(node.target)
        .into_iter()
        .flat_map(|service| service.ports.keys().cloned())
        .collect();
    if &available != visible_ports
        || owned.keys().cloned().collect::<BTreeSet<_>>() != expected
        || owned.values().any(|lease| lease.service != node.target)
        || (recipe.services.contains_key(node.target) && node.execution.is_some())
    {
        return Err(Error::new(
            "runtime_port_lease",
            "node endpoints or execution ownership differ from its explicit graph",
        ));
    }
    let command = recipe
        .commands
        .get(node.target)
        .map(configuration::model::NamedCommand::node_service);
    let service = command
        .as_ref()
        .or_else(|| recipe.services.get(node.target))
        .ok_or_else(|| Error::new("target_missing", "hub.yml has no such target"))?;
    build_selected(context, recipe, client, owned, Some((node, service)))
}

#[expect(
    clippy::too_many_lines,
    reason = "Resolution freezes one or all declared nodes while preserving native launch and cleanup authority"
)]
#[cfg(unix)]
fn build_selected(
    context: Context,
    recipe: &Recipe,
    client: &BTreeMap<String, String>,
    mut ports: BTreeMap<String, PortLease>,
    selected: Option<(&NodeBindings<'_>, &configuration::model::Service)>,
) -> Result<Plan> {
    let node = selected.map(|(node, _)| node);
    let Context {
        root_id,
        project_id,
        workspace_id: workspace,
        generation_id: generation,
        checkout,
        git_entries,
        data,
    } = context;
    super::native::supported()?;
    let allowed = environment_keys(recipe);
    let inherit_all = recipe.inherits_all();
    if client
        .keys()
        .any(|key| !(allowed.contains(key) || inherit_all && inheritable(key)))
    {
        return Err(Error::new(
            "runtime_environment",
            "unexpected inherited environment key",
        ));
    }
    let mut values = BTreeMap::from([
        (
            "hub.checkout".into(),
            checkout.path.to_string_lossy().into(),
        ),
        ("hub.workspace_id".into(), workspace.clone()),
        ("hub.generation_id".into(), generation.clone()),
        (
            "hub.paths.data".into(),
            data.join("data").to_string_lossy().into(),
        ),
        (
            "hub.paths.config".into(),
            data.join("config").to_string_lossy().into(),
        ),
        (
            "hub.paths.cache".into(),
            data.join("cache").to_string_lossy().into(),
        ),
    ]);
    let owned_names: BTreeSet<_> = ports.keys().cloned().collect();
    let names: BTreeSet<_> = if let Some(node) = &node {
        let mut names = owned_names.clone();
        for (name, lease) in &node.borrowed {
            if !names.insert(name.clone())
                || lease.root_id != root_id
                || lease.workspace_id != workspace
                || lease.generation_id == generation
            {
                return Err(Error::new(
                    "runtime_port_lease",
                    "borrowed endpoint identity conflicts with the node",
                ));
            }
        }
        ports.extend(node.borrowed.clone());
        names
    } else {
        recipe
            .services
            .values()
            .flat_map(|service| service.ports.keys().cloned())
            .collect()
    };
    if ports.keys().cloned().collect::<BTreeSet<_>>() != names
        || ports.iter().any(|(name, p)| {
            p.root_id != root_id
                || p.workspace_id != workspace
                || (owned_names.contains(name) && p.generation_id != generation)
                || p.address != "127.0.0.1"
                || name != &p.name
                || p.port == 0
                || !crate::workspaces::model::valid_id(&p.token)
                || !recipe.services.get(&p.service).is_some_and(|s| {
                    s.ports.get(&p.name).is_some_and(|declaration| {
                        declaration.fixed.is_some() == p.fixed
                            && declaration.fixed.is_none_or(|number| number == p.port)
                    })
                })
        })
    {
        return Err(Error::new(
            "runtime_port_lease",
            "port intents do not match the generation's configuration",
        ));
    }
    for (name, lease) in &ports {
        values.insert(format!("hub.ports.{name}"), lease.port.to_string());
    }
    let directory = data.join("generations").join(&generation);
    let temporary = super::temporary::path(&directory);
    let temporary_storage = super::temporary::storage(&directory);
    values.insert("hub.paths.tmp".into(), temporary.to_string_lossy().into());
    let expand = |text: &str| {
        configuration::tokens::expand(text, &names, Some(&values)).map_err(|_| {
            Error::new(
                "runtime_token",
                "a referenced port or path token is unavailable to this target",
            )
        })
    };
    let bindings = Bindings {
        project_id: &project_id,
        workspace: &workspace,
        generation: &generation,
        command: None,
        checkout: &checkout,
        data: &data,
        tmp: temporary,
        ports: &ports,
        resolved_port_env: node.map(|node| &node.resolved_port_env),
    };
    let mut services = BTreeMap::new();
    let all = selected.is_none().then_some(&recipe.services);
    let services_to_build = all
        .into_iter()
        .flat_map(|services| {
            services
                .iter()
                .map(|(name, service)| (name.as_str(), service))
        })
        .chain(selected.map(|(node, service)| (node.target, service)));
    for (name, service) in services_to_build {
        let mut environment = bindings.environment(
            name,
            client,
            (
                recipe.inherit_env.iter().chain(service.inherit_env.iter()),
                recipe.inherit_env.all() || service.inherit_env.all(),
            ),
            (
                node.as_ref().map(|node| &node.borrowed_env),
                recipe.env.iter().chain(&service.env),
            ),
            service.env_file.as_deref(),
            &expand,
        )?;
        if let Some(execution) = node.as_ref().and_then(|node| node.execution) {
            environment.insert("HUB_EXECUTION_ID".into(), execution.into());
            if environment
                .iter()
                .map(|(key, value)| key.len() + value.len() + 2)
                .sum::<usize>()
                > 128 * 1024
            {
                return Err(Error::new(
                    "runtime_environment",
                    "expanded environment exceeds 128 KiB",
                ));
            }
        }
        let cwd = storage::binding(&checkout.path.join(service.cwd.as_deref().unwrap_or(".")))?;
        if !cwd.path.starts_with(&checkout.path) {
            return Err(Error::new(
                "runtime_cwd",
                "service cwd escapes the checkout",
            ));
        }
        let docker = vec!["docker".to_owned()];
        let hooks = node.as_ref().map_or_else(BTreeMap::new, |node| {
            crate::execution::hooks::target_commands(recipe, name, node.hooks_approved)
        });
        let sandbox = if service.kind == Kind::Compose {
            None
        } else {
            confine(
                recipe.sandbox_for(service.sandbox.as_ref()),
                (&checkout.path, &data, &temporary_storage, &git_entries),
                &environment,
                &expand,
            )?
        };
        let hook_sandbox = if !hooks.is_empty() && service.kind == Kind::Compose {
            confine(
                recipe.sandbox.clone(),
                (&checkout.path, &data, &temporary_storage, &git_entries),
                &environment,
                &expand,
            )?
        } else {
            None
        };
        let inspection_docker = node.and_then(|node| node.inspection_docker);
        let mut command = if let Some(docker) = inspection_docker {
            Command {
                cwd: cwd.clone(),
                environment: environment.clone(),
                ..docker.clone()
            }
        } else {
            command(
                match service.kind {
                    Kind::Compose => &docker,
                    Kind::Process => service.command.as_ref().expect("validated process command"),
                    Kind::Borrowed => {
                        &service
                            .ready
                            .as_ref()
                            .and_then(|ready| ready.exec.as_ref())
                            .expect("validated borrowed readiness command")
                            .command
                    }
                },
                &cwd,
                &environment,
                &expand,
            )?
        };
        command.sandbox.clone_from(&sandbox);
        let probe = if let Some(ready) = &service.ready {
            if let Some(exec) = &ready.exec {
                let probe = if service.kind == Kind::Borrowed {
                    command.clone()
                } else {
                    let mut probe = self::command(&exec.command, &cwd, &environment, &expand)?;
                    probe.sandbox = sandbox;
                    probe
                };
                Some(Probe::Exec { command: probe })
            } else if let Some(http) = &ready.http {
                let (port, path) = super::probes::http_target(&expand(&http.url)?)?;
                Some(Probe::Http { port, path })
            } else if let Some(tcp) = &ready.tcp {
                Some(Probe::Tcp {
                    port: ports[&tcp.port].port,
                })
            } else {
                Some(Probe::Compose)
            }
        } else {
            None
        };
        if service.kind == Kind::Compose
            && let Some(Probe::Http { port, .. } | Probe::Tcp { port }) = &probe
            && !service.ports.keys().any(|name| ports[name].port == *port)
        {
            return Err(Error::new(
                "runtime_probe",
                format!(
                    "{name}: Compose readiness must use one of the group's allocated published ports"
                ),
            ));
        }
        let named_command = recipe.commands.get(name);
        let docker_listener = if service.kind == Kind::Process
            && let Some(context) = &service.docker_context
        {
            let mut listeners = BTreeMap::new();
            for (name, port) in service.ports.iter() {
                if let Some(configuration::model::Listener::Docker(labels)) = &port.listener {
                    listeners.insert(
                        ports[name].port,
                        crate::execution::compose::listeners::Selector::new(labels, &expand)?,
                    );
                }
            }
            Some(crate::execution::compose::listeners::Plan::new(
                self::command(&docker, &cwd, &environment, &expand)?,
                context.clone(),
                listeners,
            )?)
        } else {
            None
        };
        services.insert(
            name.to_owned(),
            Service {
                borrowed: service.kind == Kind::Borrowed,
                hooks,
                hook_sandbox,
                maintenance: named_command
                    .and_then(|command| command.compose.as_ref())
                    .map(|compose| {
                        use crate::execution::compose::MemberStep;
                        let expand_argv = |args: &[String]| {
                            args.iter()
                                .map(|arg| expand(arg))
                                .collect::<Result<Vec<_>>>()
                        };
                        let steps = compose
                            .steps
                            .iter()
                            .map(|step| {
                                Ok(match MemberStep::from(step) {
                                    MemberStep::Exec(argv) => MemberStep::Exec(expand_argv(&argv)?),
                                    MemberStep::ExecDirect(argv) => {
                                        MemberStep::ExecDirect(expand_argv(&argv)?)
                                    }
                                    step => step,
                                })
                            })
                            .collect::<Result<_>>()?;
                        Ok::<_, Error>(crate::execution::compose::Maintenance {
                            generation: String::new(),
                            target: compose.target.clone(),
                            service: Some(compose.service.clone()),
                            steps,
                        })
                    })
                    .transpose()?,
                compose: if service.kind == Kind::Compose {
                    Some(crate::execution::compose::freeze(
                        &command,
                        service,
                        (&root_id, &workspace, &generation, name),
                        recipe.compose.as_ref(),
                    )?)
                } else {
                    None
                },
                docker_listener,
                command,
                job: service.is_job(),
                follow_process_groups: service.kind != Kind::Compose
                    && service.process_groups != Some(configuration::model::ProcessGroups::Strict),
                allow_unverified_listener: service.kind == Kind::Process
                    && service.route.is_none()
                    && service.ownership != Some(configuration::model::ListenerOwnership::Strict)
                    && matches!(&probe, Some(Probe::Http { port, .. } | Probe::Tcp { port })
                        if service.ports.keys().any(|name| ports[name].port == *port)),
                dependencies: if node.is_some() {
                    BTreeMap::new()
                } else {
                    service.depends_on.clone()
                },
                probe,
                deadline_ms: if service.is_job() {
                    service.timeout_ms.unwrap_or(300_000)
                } else {
                    service
                        .ready
                        .as_ref()
                        .and_then(|r| r.timeout_ms)
                        .unwrap_or(60_000)
                },
                ports: service.ports.keys().cloned().collect(),
                route: service.route.as_ref().map(|route| route.port.clone()),
                routes: service.routes.clone(),
                terminal: None,
            },
        );
        if service.kind == Kind::Compose
            && storage::encode(&services)?.len() > crate::workspaces::model::MAX_STATE
        {
            return Err(Error::new(
                "runtime_plan",
                "frozen Compose plans exceed 64 MiB",
            ));
        }
    }
    let plan = Plan {
        version: 3,
        root_id,
        workspace_id: workspace,
        generation_id: generation,
        checkout,
        services,
        secrets: None,
        ports: ports
            .into_iter()
            .filter(|(name, _)| owned_names.contains(name))
            .collect(),
        // Node admission retains static inputs once per execution. Its guards
        // need only the expanded node, not a clone/encoding of the whole recipe.
        inputs: node.is_none().then(|| Inputs {
            project_id,
            recipe: recipe.clone(),
            environment: client.clone(),
        }),
    };
    if storage::encode(&plan)?.len() > crate::workspaces::model::MAX_STATE {
        return Err(Error::new(
            "runtime_plan",
            "private expanded plan exceeds 64 MiB",
        ));
    }
    Ok(plan)
}

/// Generation values shared by every command environment in one plan.
#[cfg(unix)]
struct Bindings<'a> {
    project_id: &'a str,
    workspace: &'a str,
    generation: &'a str,
    /// A command generation's own ID, when it differs from the bound generation.
    command: Option<&'a str>,
    checkout: &'a Binding,
    data: &'a Path,
    tmp: PathBuf,
    ports: &'a BTreeMap<String, PortLease>,
    resolved_port_env: Option<&'a BTreeMap<String, String>>,
}

#[cfg(unix)]
impl Bindings<'_> {
    #[expect(
        clippy::too_many_lines,
        reason = "Environment layers apply in order and share the same configured token expansion"
    )]
    fn environment<'k>(
        &self,
        name: &str,
        client: &BTreeMap<String, String>,
        (inherit, inherit_all): (impl Iterator<Item = &'k String>, bool),
        (borrowed, configured): (
            Option<&BTreeMap<String, String>>,
            impl Iterator<Item = (&'k String, &'k String)>,
        ),
        env_file: Option<&str>,
        expand: &impl Fn(&str) -> Result<String>,
    ) -> Result<BTreeMap<String, String>> {
        let mut environment: BTreeMap<_, _> = if inherit_all {
            client
                .iter()
                .filter(|(key, _)| inheritable(key))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        } else {
            BTreeMap::new()
        };
        // Only commands run for a caller see its terminal; target nodes may be shared.
        let terminal = if self.command.is_some() {
            TERMINAL
        } else {
            &[]
        };
        for key in BASELINE.iter().chain(terminal) {
            if let Some(value) = client.get(*key) {
                environment.insert((*key).into(), value.clone());
            }
        }
        for key in inherit {
            if self.ports.contains_key(key)
                || self
                    .resolved_port_env
                    .is_some_and(|ports| ports.contains_key(key))
            {
                continue;
            }
            environment.insert(
                key.clone(),
                client
                    .get(key)
                    .ok_or_else(|| {
                        Error::new(
                            "runtime_environment",
                            format!("{name}: required inherited key {key} is missing"),
                        )
                    })?
                    .clone(),
            );
        }
        for (key, value) in borrowed.into_iter().flatten() {
            if !self.ports.contains_key(key) {
                environment.insert(key.clone(), value.clone());
            }
        }
        if let Some(file) = env_file {
            for (key, value) in
                crate::execution::secrets::dotenv::environment(&self.checkout.path, file)?
            {
                if configuration::reserved_environment(&key) {
                    return Err(Error::new(
                        "runtime_environment",
                        format!("{name}: {file} sets the reserved environment key {key}"),
                    ));
                }
                environment.insert(key, value);
            }
        }
        for (key, value) in configured {
            if self.ports.contains_key(key)
                || self
                    .resolved_port_env
                    .is_some_and(|ports| ports.contains_key(key))
            {
                continue;
            }
            let value = expand(value)
                .map_err(|error| Error::new(&error.code, format!("{key}: {}", error.message)))?;
            environment.insert(key.clone(), value);
        }
        for (key, value) in [
            ("HUB_PROJECT_ID", self.project_id),
            ("HUB_WORKSPACE_ID", self.workspace),
            ("HUB_GENERATION_ID", self.generation),
        ] {
            environment.insert(key.into(), value.into());
        }
        if let Some(command) = self.command {
            environment.insert("HUB_COMMAND_ID".into(), command.into());
        }
        environment.insert(
            "HUB_CHECKOUT".into(),
            self.checkout.path.to_string_lossy().into(),
        );
        // The user's XDG folders stay borrowed so tools keep their logins and
        // settings; a recipe opts a node into workspace folders through its env.
        for (key, path) in [
            ("HUB_CONFIG_DIR", self.data.join("config")),
            ("HUB_DATA_DIR", self.data.join("data")),
            ("HUB_CACHE_DIR", self.data.join("cache")),
            ("TMPDIR", self.tmp.clone()),
            ("TMP", self.tmp.clone()),
            ("TEMP", self.tmp.clone()),
        ] {
            environment.insert(key.into(), path.to_string_lossy().into());
        }
        environment.extend(
            self.resolved_port_env
                .into_iter()
                .flatten()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        for (name, lease) in self.ports {
            environment.insert(name.clone(), lease.port.to_string());
        }
        if environment.values().any(|value| value.contains('\0'))
            || environment
                .iter()
                .map(|(k, v)| k.len() + v.len() + 2)
                .sum::<usize>()
                > 128 * 1024
        {
            return Err(Error::new(
                "runtime_environment",
                "expanded environment exceeds 128 KiB or contains NUL",
            ));
        }
        Ok(environment)
    }
}

/// Full inheritance is opt-in and excludes process-control keys owned by Hub.
#[cfg(unix)]
pub(crate) fn inheritable(key: &str) -> bool {
    !key.is_empty() && !key.contains(['=', '\0']) && !configuration::reserved_environment(key)
}

/// What a command, exec or shell command generation runs.
#[cfg(unix)]
pub(crate) struct CommandSpec {
    pub(crate) use_storage_temp: bool,
    pub(crate) follow_process_groups: bool,
    pub(crate) command: Vec<String>,
    pub(crate) cwd: String,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) inherit_env: Vec<String>,
    /// Recipe commands expand Hub tokens; exec and shell arguments are literal.
    pub(crate) expand_arguments: bool,
    pub(crate) timeout_ms: u64,
    pub(crate) terminal: Option<super::model::TerminalPlan>,
    /// The recipe's sandbox combined with a named command's own.
    pub(crate) sandbox: Option<configuration::model::Sandbox>,
}

/// Freezes a declared sandbox for one command's checkout, workspace paths and HOME.
#[cfg(unix)]
fn confine(
    declared: Option<configuration::model::Sandbox>,
    roots: (&Path, &Path, &Path, &[PathBuf]),
    environment: &BTreeMap<String, String>,
    expand: &impl Fn(&str) -> Result<String>,
) -> Result<Option<super::model::Sandbox>> {
    let (checkout, data, tmp, git_entries) = roots;
    declared
        .map(|declared| {
            super::sandbox::resolve(
                &declared,
                &super::sandbox::Roots {
                    checkout,
                    git_entries,
                    data,
                    tmp,
                    home: environment.get("HOME").map(String::as_str),
                },
                expand,
            )
        })
        .transpose()
}

/// Builds a one-command plan bound to a runtime plan's endpoints, or transient.
///
/// A bound command sees the runtime generation's ports, IDs and workspace paths and
/// gets its own temporary directory. A transient command has no ports, so port
/// tokens refuse instead of reusing an old generation's numbers.
#[cfg(unix)]
#[expect(
    clippy::too_many_lines,
    reason = "Command resolution validates every launch input before any process effect"
)]
pub(crate) fn command_plan(
    context: Context,
    recipe: &Recipe,
    client: &BTreeMap<String, String>,
    bound: Option<&Plan>,
    mut spec: CommandSpec,
) -> Result<Plan> {
    super::native::supported()?;
    let shell = spec.terminal.is_some();
    let declared: BTreeSet<_> = recipe
        .services
        .values()
        .flat_map(|s| s.ports.keys().cloned())
        .collect();
    if shell {
        // Shells inherit caller settings; identities and endpoints belong to
        // this execution, never to an enclosing Hub shell.
        spec.inherit_env.extend(
            client
                .keys()
                .filter(|key| !key.starts_with("HUB_") && !declared.contains(*key))
                .cloned(),
        );
    }
    let allowed: BTreeSet<_> = environment_keys(recipe)
        .into_iter()
        .chain(TERMINAL.iter().map(|key| (*key).into()))
        .chain(spec.inherit_env.iter().cloned())
        .collect();
    if (!shell
        && client
            .keys()
            .any(|key| !(allowed.contains(key) || recipe.inherit_env.all() && inheritable(key))))
        || client
            .keys()
            .any(|key| key.is_empty() || key.contains(['=', '\0']))
    {
        return Err(Error::new(
            "runtime_environment",
            "unexpected inherited environment key",
        ));
    }
    if spec.command.is_empty() {
        return Err(Error::new("runtime_arguments", "a command is required"));
    }
    let empty = BTreeMap::new();
    let ports = bound.map_or(&empty, |plan| &plan.ports);
    let generation = if recipe.version == 2 {
        context.generation_id.as_str()
    } else {
        bound.map_or(context.generation_id.as_str(), |p| &p.generation_id)
    };
    let directory = context
        .data
        .join("generations")
        .join(&context.generation_id);
    let temporary_storage = super::temporary::storage(&directory);
    let tmp = if spec.use_storage_temp {
        temporary_storage.clone()
    } else {
        super::temporary::path(&directory)
    };
    let mut values = BTreeMap::from([
        (
            "hub.checkout".to_owned(),
            context.checkout.path.to_string_lossy().into_owned(),
        ),
        ("hub.workspace_id".into(), context.workspace_id.clone()),
        ("hub.generation_id".into(), generation.to_owned()),
        ("hub.paths.tmp".into(), tmp.to_string_lossy().into_owned()),
    ]);
    for name in ["data", "config", "cache"] {
        values.insert(
            format!("hub.paths.{name}"),
            context.data.join(name).to_string_lossy().into_owned(),
        );
    }
    for (name, lease) in ports {
        values.insert(format!("hub.ports.{name}"), lease.port.to_string());
    }
    let expand = |text: &str| {
        configuration::tokens::expand(text, &declared, Some(&values)).map_err(|_| {
            Error::new(
                "runtime_token",
                "a referenced port or path is unavailable; borrow a live execution's ports with --execution",
            )
        })
    };
    let bindings = Bindings {
        project_id: &context.project_id,
        workspace: &context.workspace_id,
        generation,
        command: Some(&context.generation_id),
        checkout: &context.checkout,
        data: &context.data,
        tmp,
        ports,
        resolved_port_env: None,
    };
    let environment = bindings.environment(
        "command",
        client,
        (
            recipe.inherit_env.iter().chain(&spec.inherit_env),
            recipe.inherit_env.all(),
        ),
        (None, recipe.env.iter().chain(&spec.env)),
        None,
        &expand,
    )?;
    let cwd = storage::binding(&context.checkout.path.join(&spec.cwd))?;
    if !cwd.path.starts_with(&context.checkout.path) {
        return Err(Error::new(
            "runtime_cwd",
            "command cwd escapes the checkout",
        ));
    }
    let literal = |text: &str| Ok(text.to_owned());
    let mut command = if spec.expand_arguments {
        command(&spec.command, &cwd, &environment, &expand)?
    } else {
        command(&spec.command, &cwd, &environment, &literal)?
    };
    command.sandbox = confine(
        spec.sandbox,
        (
            &context.checkout.path,
            &context.data,
            &temporary_storage,
            &context.git_entries,
        ),
        &environment,
        &expand,
    )?;
    let service = Service {
        borrowed: false,
        docker_listener: None,
        follow_process_groups: spec.follow_process_groups,
        allow_unverified_listener: false,
        hooks: BTreeMap::new(),
        hook_sandbox: None,
        maintenance: None,
        compose: None,
        command,
        job: true,
        dependencies: BTreeMap::new(),
        probe: None,
        deadline_ms: spec.timeout_ms,
        ports: Vec::new(),
        route: None,
        routes: BTreeMap::new(),
        terminal: spec.terminal,
    };
    let plan = Plan {
        version: 3,
        root_id: context.root_id,
        workspace_id: context.workspace_id,
        generation_id: context.generation_id,
        checkout: context.checkout,
        services: BTreeMap::from([("command".into(), service)]),
        secrets: None,
        ports: BTreeMap::new(),
        inputs: None,
    };
    if storage::encode(&plan)?.len() > crate::workspaces::model::MAX_STATE {
        return Err(Error::new("runtime_plan", "command plan exceeds 64 MiB"));
    }
    Ok(plan)
}

pub(crate) const MAX_ARGUMENT_BYTES: usize = 32 * 1024;

pub(crate) fn command(
    args: &[String],
    cwd: &Binding,
    environment: &BTreeMap<String, String>,
    expand: &impl Fn(&str) -> Result<String>,
) -> Result<Command> {
    let args = args.iter().map(|a| expand(a)).collect::<Result<Vec<_>>>()?;
    if args.len() > 1024
        || args.iter().any(|a| a.len() > MAX_ARGUMENT_BYTES)
        || args.iter().map(String::len).sum::<usize>() > 128 * 1024
    {
        return Err(Error::new(
            "runtime_arguments",
            "expanded command exceeds its bounds",
        ));
    }
    let name = Path::new(&args[0]);
    let executable = if name.components().count() > 1 || name.is_absolute() {
        cwd.path.join(name)
    } else {
        std::env::split_paths(
            &environment
                .get("PATH")
                .map_or_else(|| std::ffi::OsString::from(""), std::ffi::OsString::from),
        )
        .map(|p| {
            if p.is_absolute() {
                p.join(name)
            } else {
                cwd.path.join(p).join(name)
            }
        })
        .find(|p| p.is_file())
        .ok_or_else(|| {
            Error::new(
                "runtime_executable",
                "service executable is unavailable on the explicit PATH",
            )
        })?
    };
    Ok(Command {
        executable: executable_receipt(&executable)?,
        arguments: args[1..].to_vec(),
        cwd: cwd.clone(),
        environment: environment.clone(),
        program: Some(args[0].clone()),
        sandbox: None,
    })
}

pub(crate) fn executable_receipt(path: &Path) -> Result<Executable> {
    let path: PathBuf = path
        .canonicalize()
        .map_err(|_| Error::new("runtime_executable", "executable does not exist"))?;
    let metadata = std::fs::metadata(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            return Err(Error::new(
                "runtime_executable",
                "executable is not a runnable regular file",
            ));
        }
        Ok(Executable {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        Err(Error::new(
            "runtime_platform",
            "executable identity is unavailable",
        ))
    }
}
