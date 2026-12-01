//! Per-host and per-package skill projection into the shared publisher.
use super::{
    Skill,
    adapters::Adapter,
    invalid,
    model::ArgumentMode,
    plan::bundle,
    render::{self, Budget, Variables},
};
use crate::integrations::agent_config::layout::Scope;
use crate::integrations::agent_config::model::Package;
use crate::integrations::agent_config::publication::files;
use crate::integrations::agent_config::publication::projection::{Desired, EntryKey, Selection};
use crate::integrations::agent_config::resolve::Effective;
use crate::integrations::agent_config::{Error, Result};
use crate::integrations::hosts::Format;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::atomic::AtomicBool,
};

pub(crate) fn project(
    effective: &Effective,
    selection: &Selection,
    homes: &BTreeMap<String, PathBuf>,
) -> Result<Vec<Desired>> {
    selected(effective, selection, homes, None, &mut 0)
}

fn selected(
    effective: &Effective,
    selection: &Selection,
    homes: &BTreeMap<String, PathBuf>,
    only: Option<&str>,
    total_native_bytes: &mut usize,
) -> Result<Vec<Desired>> {
    if !selection.servers.is_empty() {
        return Ok(Vec::new());
    }
    let root = &effective.snapshot.root;
    let cancelled = AtomicBool::new(false);
    let mut desired: BTreeMap<String, Desired> = BTreeMap::new();
    for (id, skill) in &effective.skills {
        if only.is_some_and(|only| only != id)
            || !skill.manifest.enabled
            || skill.manifest.packages.as_ref().is_some_and(Vec::is_empty)
        {
            continue;
        }
        for host in &effective.snapshot.agents {
            if skill
                .manifest
                .agents
                .as_ref()
                .is_some_and(|v| !v.contains(host))
            {
                continue;
            }
            let adapter = match Adapter::get(host) {
                Ok(adapter) => adapter,
                Err(Error::CapabilityUnavailable(reason)) if selection.agent(host) => {
                    return Err(Error::CapabilityUnavailable(format!(
                        "skill {id} on {host}: {reason}. Disable this skill locally with skills.{id}.enabled: false in .hub/local/config.yml, or change your chosen agents with `hub setup --agent`. Restricting the skill's agents cannot isolate hosts that share its native directory"
                    )));
                }
                Err(error) if selection.agent(host) => return Err(error),
                Err(_) => continue,
            };
            let readers = adapter.readers(root.scope);
            if !selection.agent(host) && !selection.agents.iter().any(|h| readers.contains(h)) {
                continue;
            }
            if let Some(excluded) = effective.snapshot.agents.iter().find(|reader| {
                readers.contains(reader)
                    && skill
                        .manifest
                        .agents
                        .as_ref()
                        .is_some_and(|agents| !agents.contains(reader))
            }) {
                return Err(Error::CapabilityUnavailable(format!(
                    "skill {id}: {host}'s directory is also read by excluded chosen host {excluded}; Hub cannot isolate this skill between those surfaces. Disable this skill locally with skills.{id}.enabled: false in .hub/local/config.yml, or change your chosen agents with `hub setup --agent`"
                )));
            }
            let bindings = if let Some(names) = &skill.manifest.packages {
                if root.scope == Scope::User && !names.is_empty() {
                    return Err(invalid(
                        id,
                        "packages",
                        "personal skills cannot bind project packages",
                    ));
                }
                names
                    .iter()
                    .map(|n| {
                        Some(
                            effective
                                .packages
                                .iter()
                                .find(|p| &p.name == n)
                                .expect("validated package"),
                        )
                    })
                    .collect::<Vec<_>>()
            } else {
                vec![None]
            };
            let mut budget = Budget::new(&cancelled);
            for binding in bindings {
                for candidate in instance(
                    effective,
                    homes,
                    skill,
                    adapter,
                    host,
                    binding,
                    (&mut budget, total_native_bytes),
                )? {
                    merge(&mut desired, candidate)?;
                }
            }
        }
    }
    // Case-insensitive hosts must never choose an output by map traversal order.
    let mut seen = BTreeSet::new();
    for path in desired.keys() {
        if !seen.insert(super::path_key(path)) {
            return Err(Error::OwnershipConflict(
                "Native skill destination case collision".into(),
            ));
        }
    }
    Ok(desired.into_values().collect())
}

fn merge(desired: &mut BTreeMap<String, Desired>, candidate: Desired) -> Result<()> {
    let destination = candidate.entry.destination.clone();
    if let Some(previous) = desired.get_mut(&destination) {
        if previous.value != candidate.value || previous.identity != candidate.identity {
            return Err(Error::OwnershipConflict(format!(
                "incompatible skill outputs share {destination}"
            )));
        }
        previous.surfaces.extend(candidate.surfaces);
        previous.surfaces.sort();
        previous.surfaces.dedup();
    } else {
        desired.insert(destination, candidate);
    }
    Ok(())
}

fn instance(
    effective: &Effective,
    homes: &BTreeMap<String, PathBuf>,
    skill: &Skill,
    adapter: Adapter,
    host: &str,
    binding: Option<&Package>,
    limits: (&mut Budget<'_>, &mut usize),
) -> Result<Vec<Desired>> {
    let (budget, total_native_bytes) = limits;
    let root = &effective.snapshot.root;
    let id = &skill.manifest.name;
    let mut vars = Variables::new();
    for (key, v) in [
        ("values", json!(skill.values)),
        ("skill", json!({"id":id,"name":id})),
        (
            "host",
            json!({"id":host,"capabilities":adapter.capabilities()}),
        ),
        ("project", json!({"packages":effective.packages})),
    ] {
        vars.insert(key.into(), render::value(&v));
    }
    if let Some(p) = binding {
        vars.insert("package".into(), render::value(&json!(p)));
    }
    let (output, mut notes) = bundle(skill, adapter, host, &vars, budget)?;
    notes.push(format!("Native skill directories for {host} are also read by: {}. Activation and argument guarantees apply to {host}; reload that host to load changes.",adapter.readers(root.scope).join(", ")));
    if !skill.manifest.arguments.items.is_empty() {
        notes.push(format!("Skill {id} on {host}: {} argument handling; missing required inputs rely on agent behavior",if skill.manifest.arguments.mode==ArgumentMode::Context {"prompt-level"}else{"native substitution with prompt-level presence checks"}));
    }
    let base = adapter.destination(root, host, homes, binding)?.join(id);
    output
        .into_iter()
        .map(|(path, file)| {
            *total_native_bytes = total_native_bytes.saturating_add(file.bytes.len());
            if *total_native_bytes > super::capture::TOTAL_LIMIT {
                return Err(invalid(
                    id,
                    "output",
                    "selected native files exceed 128 MiB",
                ));
            }
            let destination = base.join(&path);
            let destination = destination
                .strip_prefix(&root.path)
                .unwrap_or(&destination)
                .to_string_lossy()
                .into_owned();
            Ok(Desired {
                catalog_agent: None,
                hook_template: None,
                bundle_root: Some(
                    base.strip_prefix(&root.path)
                        .unwrap_or(&base)
                        .to_string_lossy()
                        .into_owned(),
                ),
                entry: EntryKey {
                    destination,
                    key: Vec::new(),
                    alias: id.clone(),
                    list: false,
                },
                format: Format::Json,
                server: format!("skill:{id}"),
                surfaces: adapter.readers(root.scope),
                value: files::value(
                    &file.bytes,
                    if skill.private {
                        file.execute_bits & 0o100
                    } else {
                        file.execute_bits
                    },
                ),
                review: skill.private.then(|| json!({"content":"<private>"})),
                identity: crate::interface::hash::digest(
                    format!("skill:{id}:{}", binding.map_or("", |p| p.name.as_str())).as_bytes(),
                ),
                notes: notes.clone(),
            })
        })
        .collect()
}

/// Each inspected target uses a fresh publication render/admission budget,
/// without retaining native bytes in its display result.
pub(super) fn outcomes(effective: &Effective) -> Value {
    let homes = crate::integrations::agent_setup::agent_homes();
    effective.skills.iter().map(|(id,skill)| {
        let targets:Vec<_>=effective.snapshot.agents.iter().map(|host| {
            if !skill.manifest.enabled || skill.manifest.agents.as_ref().is_some_and(|v|!v.contains(host)) || skill.manifest.packages.as_ref().is_some_and(Vec::is_empty) {
                return json!({"host":host,"status":"excluded"});
            }
            let selection=Selection{agents:vec![host.clone()],servers:Vec::new()};
            let mut total = 0;
            match selected(effective,&selection,&homes,Some(id),&mut total) {
                Ok(files)=>json!({"host":host,"status":"rendered","files":files.len(),"private":skill.private}),
                Err(error)=>json!({"host":host,"status":if matches!(error,Error::CapabilityUnavailable(_)){"unsupported"}else{"invalid"},"code":error.code(),"message":error.to_string()}),
            }
        }).collect();
        json!({"id":id,"targets":targets})
    }).collect()
}
