//! Shared CLI/MCP orchestration. Bindings use Hub's content transaction owner.

use super::{ADAPTERS, Adapter, Binding, adapter, api, configuration, files::Files};
use crate::execution::secrets::{PROVIDER_PLUGINS, ProviderPlugin, provider_plugin};
use crate::features::task::api::mutation_input;
use crate::features::task::model::{Change, Document, Input};
use crate::interface::cli::{Cli, Command};
use crate::workspaces;
use crate::workspaces::{Error, Result};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Copy)]
enum CatalogEntry {
    Workflow(&'static dyn Adapter),
    SecretProvider(&'static ProviderPlugin),
}

fn describe_provider(adapter: &ProviderPlugin) -> Value {
    json!({"plugin":adapter.id(),"kind":"secret_provider","adapter_version":1,
        "state":"available","selection":"host_grant",
        "capabilities":{"resolve":true,"authentication":adapter.authentication()}})
}

impl CatalogEntry {
    fn id(self) -> &'static str {
        match self {
            Self::Workflow(adapter) => adapter.id(),
            Self::SecretProvider(adapter) => adapter.id(),
        }
    }

    fn inspect(self, project: &Path, checkout: &Path, root: Option<&str>) -> Result<Value> {
        match self {
            Self::Workflow(adapter) => inspect(project, checkout, adapter, root),
            Self::SecretProvider(adapter) => Ok(describe_provider(adapter)),
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "One routing table keeps CLI and MCP operations on the same plugin service"
)]
pub(crate) fn execute(cli: &Cli, command: &api::Command) -> Result<(Value, Option<Command>)> {
    if matches!(
        command,
        api::Command::Workflow { .. } | api::Command::Check { .. }
    ) {
        return Ok((super::operations::execute(cli, command)?, None));
    }
    let project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
    let result = match command {
        api::Command::Binding {
            command: api::BindingCommand::List { workspace, page },
        } => {
            let (workspace, doc) = workspaces::workflow_context(&project, workspace.as_deref())?;
            let scope = crate::features::pagination::scope("plugin_binding_list", &workspace.id)?;
            let start = crate::features::pagination::start(&scope, page)?;
            let mut result = crate::features::pagination::collect(
                &scope,
                page,
                doc.workflow_bindings
                    .iter()
                    .filter(|(id, _)| {
                        start
                            .as_ref()
                            .is_none_or(|start| id.as_bytes() > start.as_slice())
                    })
                    .map(|(id, binding)| (id.as_bytes().to_vec(), binding)),
                |binding| Ok(json!(binding)),
                "plugin_context_show",
            )?;
            result["workspace_id"] = json!(workspace.id);
            return Ok((result, None));
        }
        api::Command::List {
            root,
            workspace,
            page,
        } => {
            let checkout = inspection_checkout(&project, workspace.as_deref())?;
            let scope = crate::features::pagination::scope(
                "plugin_list",
                &(&project.root, &checkout, root),
            )?;
            let start = crate::features::pagination::start(&scope, page)?;
            let mut adapters: Vec<_> = ADAPTERS
                .iter()
                .copied()
                .map(CatalogEntry::Workflow)
                .chain(
                    PROVIDER_PLUGINS
                        .iter()
                        .copied()
                        .map(CatalogEntry::SecretProvider),
                )
                .collect();
            adapters.sort_by_key(|adapter| adapter.id());
            return Ok((
                crate::features::pagination::collect(
                    &scope,
                    page,
                    adapters
                        .into_iter()
                        .filter(|adapter| {
                            start
                                .as_ref()
                                .is_none_or(|start| adapter.id().as_bytes() > start.as_slice())
                        })
                        .map(|adapter| (adapter.id().as_bytes().to_vec(), adapter)),
                    |adapter| {
                        Ok(adapter.inspect(&project.root, &checkout, root.as_deref()).unwrap_or_else(
                        |error| json!({"plugin":adapter.id(),"state":"unavailable","error":error}),
                    ))
                    },
                    "plugin_show",
                )?,
                None,
            ));
        }
        api::Command::Show {
            plugins,
            root,
            workspace,
        } => {
            crate::interface::batch::validate_items(plugins, "plugin")?;
            let show_one = |plugin: &str| -> Result<Value> {
                if let Some(provider) = provider_plugin(plugin) {
                    Ok(describe_provider(provider))
                } else {
                    inspect(
                        &project.root,
                        &inspection_checkout(&project, workspace.as_deref())?,
                        adapter(plugin)?,
                        root.as_deref(),
                    )
                }
            };
            if plugins.len() == 1 {
                show_one(&plugins[0])?
            } else {
                // Preflight every plugin ID before inspecting.
                for plugin in plugins {
                    if provider_plugin(plugin).is_none() {
                        adapter(plugin)?;
                    }
                }
                let outcomes =
                    crate::interface::batch::parallel_map(None, plugins.clone(), |plugin| {
                        let result = show_one(&plugin);
                        crate::interface::batch::ItemOutcome::from_workspace_result(plugin, result)
                    });
                crate::interface::batch::envelope(outcomes)
            }
        }
        api::Command::Enable {
            plugin,
            roots,
            options,
            local,
            dry_run,
        } => {
            adapter(plugin)?;
            let selection = configuration::configure(
                &project.root,
                plugin,
                true,
                roots,
                *local,
                *dry_run,
                options,
            )?;
            json!({"plugin":plugin,"selection":selection,"local":local,"dry_run":dry_run})
        }
        api::Command::Disable {
            plugins,
            local,
            dry_run,
        } => {
            crate::interface::batch::validate_items(plugins, "plugin")?;
            for plugin in plugins {
                adapter(plugin)?;
            }
            if plugins.len() == 1 {
                let plugin = &plugins[0];
                let selection = configuration::configure(
                    &project.root,
                    plugin,
                    false,
                    &[],
                    *local,
                    *dry_run,
                    &[],
                )?;
                json!({"plugin":plugin,"selection":selection,"local":local,"dry_run":dry_run})
            } else {
                let mut outcomes = Vec::with_capacity(plugins.len());
                for plugin in plugins {
                    let result = configuration::configure(
                        &project.root,
                        plugin,
                        false,
                        &[],
                        *local,
                        *dry_run,
                        &[],
                    )
                    .map(|selection| {
                        json!({"plugin":plugin,"selection":selection,"local":local,"dry_run":dry_run})
                    });
                    outcomes.push(crate::interface::batch::ItemOutcome::from_workspace_result(
                        plugin.clone(),
                        result,
                    ));
                }
                crate::interface::batch::envelope(outcomes)
            }
        }
        api::Command::Reset { plugins, dry_run } => {
            crate::interface::batch::validate_items(plugins, "plugin")?;
            for plugin in plugins {
                adapter(plugin)?;
            }
            if plugins.len() == 1 {
                let plugin = &plugins[0];
                if !dry_run {
                    configuration::reset(&project.root, plugin)?;
                }
                json!({"plugin":plugin,"reset_local":true,"dry_run":dry_run})
            } else {
                let mut outcomes = Vec::with_capacity(plugins.len());
                for plugin in plugins {
                    let result = if *dry_run {
                        Ok(json!({"plugin":plugin,"reset_local":true,"dry_run":dry_run}))
                    } else {
                        configuration::reset(&project.root, plugin)
                            .map(|()| json!({"plugin":plugin,"reset_local":true,"dry_run":dry_run}))
                    };
                    outcomes.push(crate::interface::batch::ItemOutcome::from_workspace_result(
                        plugin.clone(),
                        result,
                    ));
                }
                crate::interface::batch::envelope(outcomes)
            }
        }
        api::Command::Binding {
            command:
                api::BindingCommand::Add {
                    plugin,
                    work,
                    root,
                    mutation,
                },
        } => {
            let (workspace, document) =
                workspaces::workflow_context(&project, mutation.workspace.as_deref())?;
            let change = Change {
                op: "plugin_binding_add".into(),
                fields: json!({"plugin":plugin,"root":root,"work":work}),
                key: Some("binding".into()),
            };
            let input = Input {
                workspace: workspace.id.clone(),
                ..mutation_input(mutation, vec![change])
            };
            if mutation.request_id.as_ref().is_some_and(|id| {
                document.retries.iter().any(|retry| &retry.request_id == id)
                    || document.expired_requests.contains(id)
            }) {
                return Ok((workspaces::workflow_apply(&project.state, input)?, None));
            }
            let adapter = adapter(plugin)?;
            enabled(&project.root, plugin, root)?;
            workspaces::storage::verify(&workspace.checkout)?;
            let files = Files::new(&workspace.checkout.path, root)?;
            if !adapter.discover(&files)?.detected {
                return Err(Error::new(
                    "plugin_unavailable",
                    "tool marker is absent in the selected checkout",
                ));
            }
            adapter.context(&files, work)?;
            workspaces::workflow_apply(&project.state, input)?
        }
        api::Command::Binding {
            command: api::BindingCommand::Remove { bindings, mutation },
        } => {
            crate::interface::batch::validate_items(bindings, "binding")?;
            let (workspace, _) =
                workspaces::workflow_context(&project, mutation.workspace.as_deref())?;
            let changes = bindings
                .iter()
                .map(|binding| Change {
                    op: "plugin_binding_remove".into(),
                    fields: json!({"id":binding}),
                    key: None,
                })
                .collect();
            workspaces::workflow_apply(
                &project.state,
                Input {
                    workspace: workspace.id,
                    ..mutation_input(mutation, changes)
                },
            )?
        }
        api::Command::Context {
            command:
                api::ContextCommand::Show {
                    plugin,
                    read,
                    artifact,
                },
        } => context(&project, plugin, read, Some(artifact))?,
        api::Command::Prepare {
            plugin,
            read,
            command,
            if_digest,
        }
        | api::Command::Launch {
            plugin,
            read,
            command,
            if_digest,
        } => {
            let prepared = prepare(&project, plugin, read, command, if_digest.as_deref())?;
            if matches!(
                &cli.command,
                Command::Plugin {
                    command: api::Command::Launch { .. }
                }
            ) {
                return Ok((
                    prepared.clone(),
                    Some(Command::shell(
                        prepared["workspace_id"].as_str().map(str::to_owned),
                        serde_json::from_value(prepared["argv"].clone())?,
                    )),
                ));
            }
            prepared
        }
        api::Command::Workflow { .. } | api::Command::Check { .. } => {
            unreachable!("operation routing")
        }
    };
    Ok((bounded(result)?, None))
}

fn bounded(value: Value) -> Result<Value> {
    if serde_json::to_vec(&value)?.len() > 256 * 1024 {
        return Err(Error::new(
            "plugin_capacity",
            "plugin result exceeds 256 KiB; narrow the selected roots or artifacts",
        ));
    }
    Ok(value)
}

fn inspection_checkout(
    project: &workspaces::project::Location,
    workspace: Option<&str>,
) -> Result<std::path::PathBuf> {
    if let Some(workspace) = workspace {
        let (workspace, _) = workspaces::workflow_context(project, Some(workspace))?;
        workspaces::storage::verify(&workspace.checkout)?;
        Ok(workspace.checkout.path)
    } else {
        Ok(project.root.clone())
    }
}

pub(super) fn inspect(
    project: &Path,
    checkout: &Path,
    adapter: &dyn Adapter,
    selected: Option<&str>,
) -> Result<Value> {
    let (selection, provenance) = configuration::load(project, adapter.id())?;
    let roots: Vec<_> = selected.map_or_else(|| selection.roots.clone(), |r| vec![r.into()]);
    let mut observations = Vec::new();
    for root in roots {
        let files = Files::new(checkout, &root)?;
        let detection = adapter.discover(&files)?;
        let works = if selection.enabled && detection.detected {
            adapter.works(&files)?
        } else {
            Vec::new()
        };
        let state = if !selection.enabled && provenance != "absent" {
            "disabled"
        } else if !selection.enabled && detection.detected {
            "detected"
        } else if !selection.enabled {
            "absent"
        } else if detection.detected {
            "enabled"
        } else {
            "unavailable"
        };
        observations.push(json!({"root":root,"state":state,"detection":detection,"work":works}));
    }
    Ok(
        json!({"plugin":adapter.id(),"adapter_version":adapter.revision(),"selection":selection,"provenance":provenance,
        "roots":observations,"capabilities":{"artifacts":true,"bindings":true,"prepare_launch":adapter.supports_launch(),"launch_providers":adapter.launch_providers(),"workflow_run":adapter.supports_workflows(),"workflow_resume":adapter.supports_workflows(),"checks":true,"task_sync":false}}),
    )
}

pub(super) fn enabled(
    project: &Path,
    plugin: &str,
    root: &str,
) -> Result<configuration::Selection> {
    let (selection, _) = configuration::load(project, plugin)?;
    if !selection.enabled {
        return Err(Error::new(
            "plugin_disabled",
            "plugin is not enabled; enable it explicitly before binding or reading context",
        ));
    }
    let root = super::files::relative(root, true)?;
    if !selection
        .roots
        .iter()
        .any(|r| super::files::relative(r, true).ok().as_ref() == Some(&root))
    {
        return Err(Error::new(
            "plugin_root",
            "binding root is not in the plugin's enabled roots",
        ));
    }
    Ok(selection)
}

pub(super) fn selected<'a>(
    document: &'a Document,
    plugin: &str,
    id: Option<&str>,
) -> Result<&'a Binding> {
    let matches: Vec<_> = document
        .workflow_bindings
        .values()
        .filter(|b| b.plugin == plugin && id.is_none_or(|id| b.id == id))
        .collect();
    if matches.len() != 1 {
        return Err(Error::new(
            "plugin_binding",
            "select one existing binding with --binding; bind external work first if none exists",
        ));
    }
    Ok(matches[0])
}

fn context(
    project: &workspaces::project::Location,
    plugin: &str,
    read: &api::Read,
    artifact: Option<&api::ArtifactSelection>,
) -> Result<Value> {
    let (workspace, document) = workspaces::workflow_context(project, read.workspace.as_deref())?;
    let binding = selected(&document, plugin, read.binding.as_deref())?;
    context_binding(project, &workspace, &document, binding, artifact)
}

pub(super) fn context_binding(
    project: &workspaces::project::Location,
    workspace: &workspaces::model::Workspace,
    document: &Document,
    binding: &Binding,
    artifact: Option<&api::ArtifactSelection>,
) -> Result<Value> {
    let plugin = &binding.plugin;
    let adapter = adapter(plugin)?;
    let selection = enabled(&project.root, plugin, &binding.root)?;
    workspaces::storage::verify(&workspace.checkout)?;
    let files = Files::new(&workspace.checkout.path, &binding.root)?;
    let detection = adapter.discover(&files)?;
    if !detection.detected {
        return Err(Error::new(
            "plugin_binding_stale",
            "bound tool root is missing",
        ));
    }
    let context = adapter.context(&files, &binding.work)?;
    let digest = crate::features::task::digest(&(
        adapter.revision(),
        binding,
        &detection,
        &context,
        &selection.options,
    ))?;
    let mut result = json!({"plugin":plugin,"workspace_id":workspace.id,"revision":document.revision,"binding":binding,
        "checkout":workspace.checkout.path,"checkout_provider":workspace.provider,"tool_root":workspace.checkout.path.join(&files.root),
        "detection":detection,"context":context.references(),"digest":digest,"options":selection.options,"authority":"external","untrusted_content":true,
        "workspace_available":workspace.removal.is_none() && workspace.state != workspaces::model::RuntimeState::Preparing});
    if let Some(artifact) = artifact {
        if let Some(path) = &artifact.artifact {
            let offset = artifact.offset.unwrap_or(0);
            if offset > 0 && artifact.if_digest.is_none() {
                return Err(Error::new(
                    "invalid_arguments",
                    "Continuing an artifact requires if_digest from the preceding page",
                ));
            }
            require_digest(&result, artifact.if_digest.as_deref())?;
            result["artifact"] = context.read(path, offset)?;
        } else if artifact.offset.is_some() {
            return Err(Error::new(
                "invalid_arguments",
                "offset requires an artifact path",
            ));
        } else {
            require_digest(&result, artifact.if_digest.as_deref())?;
        }
    }
    bounded(result)
}

/// No shell interpolation: env replaces conflicting inherited feature bindings
/// and execs the explicitly selected command.
pub(super) fn env_argv(
    environment: &std::collections::BTreeMap<String, String>,
    command: &[String],
) -> Vec<String> {
    let mut argv = vec!["/usr/bin/env".into(), "--".into()];
    argv.extend(
        environment
            .iter()
            .map(|(key, value)| format!("{key}={value}")),
    );
    argv.extend_from_slice(command);
    argv
}

fn require_digest(result: &Value, expected: Option<&str>) -> Result<()> {
    if expected.is_some_and(|expected| result["digest"] != expected) {
        return Err(Error::new(
            "plugin_context_stale",
            "external context changed; inspect and prepare again",
        ));
    }
    Ok(())
}

pub(super) fn prepare(
    project: &workspaces::project::Location,
    plugin: &str,
    read: &api::Read,
    command: &[String],
    expected: Option<&str>,
) -> Result<Value> {
    let result = context(project, plugin, read, None)?;
    prepare_context(project, plugin, command, expected, result)
}

pub(super) fn prepare_context(
    project: &workspaces::project::Location,
    plugin: &str,
    command: &[String],
    expected: Option<&str>,
    result: Value,
) -> Result<Value> {
    if command.is_empty()
        || command.len() > 128
        || command[0].is_empty()
        || command[0].contains('=')
        || command.iter().any(|s| s.len() > 8192 || s.contains('\0'))
    {
        return Err(Error::new(
            "plugin_invocation",
            "supply 1–128 bounded literal command arguments",
        ));
    }
    if !adapter(plugin)?
        .launch_providers()
        .contains(&result["checkout_provider"].as_str().unwrap_or_default())
    {
        return Err(Error::new(
            "plugin_unsupported",
            "native launch has no accepted route for this checkout provider; artifact context remains available",
        ));
    }
    if result["workspace_available"] != true {
        return Err(Error::new(
            "plugin_unavailable",
            "workspace is preparing or removed",
        ));
    }
    require_digest(&result, expected)?;
    if result["detection"]["launch"] != true {
        return Err(Error::new(
            "plugin_unsupported",
            "adapter cannot establish explicit feature-context launch support for this tool installation",
        ));
    }
    if result["context"]["warnings"]
        .as_array()
        .is_some_and(|w| !w.is_empty())
    {
        return Err(Error::new(
            "plugin_conflict",
            "tool setup has launch conflicts; inspect plugin context and coordinate them before launching",
        ));
    }
    handoff(project, plugin, command, result)
}

/// Adds the launch environment, argv and terminal handoff to an accepted context.
#[cfg(unix)]
fn handoff(
    project: &workspaces::project::Location,
    plugin: &str,
    command: &[String],
    mut result: Value,
) -> Result<Value> {
    let root = result["tool_root"]
        .as_str()
        .ok_or_else(|| Error::new("plugin_path", "tool root must be UTF-8"))?;
    let work = result["binding"]["work"].as_str().unwrap_or_default();
    let environment = adapter(plugin)?.environment(Path::new(root), work);
    let argv = env_argv(&environment, command);
    result["environment"] = json!(environment);
    result["argv"] = json!(argv);
    result["command"] = json!(command);
    let mut handoff = vec![
        "hub".to_owned(),
        "--project".into(),
        project.root.to_string_lossy().into_owned(),
        "plugin".into(),
        "launch".into(),
        plugin.into(),
        "--workspace".into(),
        result["workspace_id"].as_str().unwrap_or_default().into(),
        "--binding".into(),
        result["binding"]["id"].as_str().unwrap_or_default().into(),
        "--if-digest".into(),
        result["digest"].as_str().unwrap_or_default().into(),
        "--".into(),
    ];
    handoff.extend_from_slice(command);
    result["terminal_command"] = json!(
        handoff
            .iter()
            .map(|arg| crate::interface::output::shell_quote(arg))
            .collect::<Vec<_>>()
            .join(" ")
    );
    result["workflow_ownership"] = json!("external; no automatic replay or resume");
    bounded(result)
}

#[cfg(not(unix))]
fn handoff(
    _project: &workspaces::project::Location,
    _plugin: &str,
    _command: &[String],
    _result: Value,
) -> Result<Value> {
    Err(Error::new(
        "unsupported_platform",
        "workflow-plugin launch currently requires Unix",
    ))
}

pub(crate) fn render(value: &Value) -> String {
    // Escape control characters from external text in the normal JSON renderer.
    serde_json::to_string_pretty(value)
        .expect("plugin result serialization")
        .lines()
        .map(crate::escape_controls)
        .collect::<Vec<_>>()
        .join("\n")
}
