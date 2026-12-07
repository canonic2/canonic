//! Ad hoc input keys, exact saved-output reads and historical command receipts.

use super::{Engine, Error, Path, Phase, Result, Run, RuntimeState, Value, lock, storage};
use crate::execution::process;
use crate::features::configuration;
use crate::features::configuration::model::Recipe;
use serde_json::json;
use std::collections::BTreeMap;

fn recipe(checkout: &Path, file: Option<&Path>, required: bool) -> Result<Recipe> {
    match configuration::load_at(checkout, file, &BTreeMap::new()) {
        Ok(config) => Ok(config.recipe.into_recipe()),
        Err(error) if !required && !configuration::location::configured(checkout, file) => {
            let _ = error;
            Ok(serde_json::from_value(json!({"version":2})).expect("empty recipe"))
        }
        Err(error) => Err(Error::new("runtime_configuration", error.to_string())),
    }
}

impl Engine {
    /// Environment keys a command may inherit: the baseline, terminal, recipe and command keys.
    /// The key names authorize nothing: admission verifies the checkout and
    /// refuses every key its own configuration does not name.
    pub(crate) fn command_inputs(
        &self,
        selector: &str,
        named_command: Option<&str>,
        file: Option<&Path>,
    ) -> Result<Value> {
        let workspace = self.runtime_workspace(selector)?;
        if crate::workspaces::model::exact_workspace_id(selector).is_some() {
            storage::verify(&workspace.checkout).map_err(super::super::unavailable_checkout)?;
        }
        let recipe = recipe(&workspace.checkout.path, file, named_command.is_some())?;
        let mut keys: std::collections::BTreeSet<String> = process::plan::BASELINE
            .iter()
            .chain(process::plan::TERMINAL)
            .map(|key| (*key).into())
            .chain(recipe.inherit_env.requested())
            .collect();
        if let Some(name) = named_command {
            let named_command = recipe.commands.get(name).ok_or_else(|| {
                Error::new("command_missing", "hub.yml has no such named command")
            })?;
            keys.extend(named_command.inherit_env.requested());
            return Ok(json!({"keys":keys,"requires":named_command.requires}));
        }
        Ok(json!({"keys":keys,"requires":[]}))
    }

    pub(super) fn publish_command(&self, observed: &Run, phase: Option<Phase>) -> Result<()> {
        let mut store = lock(&self.store)?;
        // An observation that changes nothing commits nothing. It returns
        // once durable, without holding the store across the flush.
        let ((), pending) = store.update_pending(|state| {
            let run = state
                .runs
                .get_mut(&observed.id)
                .ok_or_else(|| Error::new("runtime_missing", "command generation missing"))?;
            if run.manager_id != self.manager_id || run.consumer.is_none() {
                return Err(Error::new("stale_generation", "command owner changed"));
            }
            run.services.clone_from(&observed.services);
            run.state = observed.state;
            run.failure.clone_from(&observed.failure);
            run.cleanup_errors.clone_from(&observed.cleanup_errors);
            run.storage.clone_from(&observed.storage);
            if let Some(phase) = phase {
                let op = state
                    .operations
                    .get_mut(&observed.operation_id)
                    .expect("command operation");
                op.phase = phase;
                op.detail.clone_from(&observed.failure);
            }
            Ok(())
        })?;
        drop(store);
        let changed = pending.queued();
        pending.wait()?;
        self.finish_run_publication(observed, changed);
        Ok(())
    }

    /// Requests that every active command bound to a generation stops.
    pub(crate) fn stop_bound_commands(&self, generation: &str) -> Result<()> {
        let store = lock(&self.store)?;
        let pending = |run: &Run| {
            run.consumer
                .as_ref()
                .is_some_and(|c| c.binding.as_deref() == Some(generation))
                && !run.stop_requested
        };
        // A stopping generation asks on every loop; it reads only runs that
        // have not stopped and commits only a change.
        let selected: Vec<_> = store
            .state
            .runs
            .live()
            .filter(|(_, run)| pending(run))
            .map(|(id, _)| id.clone())
            .collect();
        if selected.is_empty() {
            return Ok(());
        }
        crate::workspaces::storage::Store::commit_released(store, |state| {
            for id in selected {
                state
                    .runs
                    .get_mut(&id)
                    .expect("bound command")
                    .stop_requested = true;
            }
            Ok(())
        })
    }

    /// Bound commands still running, and whether any ended without verified cleanup.
    pub(crate) fn bound_commands(&self, generation: &str) -> Result<(usize, bool)> {
        let store = lock(&self.store)?;
        let bound = store.state.runs.values().filter(|run| {
            run.consumer
                .as_ref()
                .is_some_and(|c| c.binding.as_deref() == Some(generation))
        });
        let mut active = 0;
        let mut unverified = false;
        for run in bound {
            match run.state {
                RuntimeState::Stopped => {}
                RuntimeState::RecoveryRequired => unverified = true,
                _ if run.manager_id != self.manager_id => unverified = true,
                _ => active += 1,
            }
        }
        Ok((active, unverified))
    }

    /// Reads up to 256 KiB of a command's or service's private output from an offset.
    pub(crate) fn read_output(
        &self,
        selector: &str,
        operation: Option<&str>,
        service: Option<&str>,
        stream: &str,
        offset: u64,
    ) -> Result<Value> {
        // The committed version, with history when the operation is retained.
        let store = match operation {
            Some(operation) => self.version_with(operation)?,
            None => self.version(),
        };
        crate::workspaces::inspection::logs::read(
            &store.root,
            &store.state,
            &crate::workspaces::inspection::logs::Selection {
                workspace: selector,
                operation,
                service,
                stream,
            },
            crate::workspaces::inspection::logs::Position::From(offset),
            false,
        )
    }
}

/// A short private socket path beside the project's manager endpoints:
/// `<endpoints>/t/<16 hex>.sock` stays within Unix limits.
pub(in crate::execution::coordination) fn terminal_socket(
    root: &Path,
    generation: &str,
) -> Result<std::path::PathBuf> {
    let endpoints = crate::workspaces::manager::admission::endpoint_root(root)?;
    let directory = endpoints.path().join("t");
    storage::directory(&directory)?;
    let socket = directory.join(format!("{}.sock", &generation[..16]));
    if socket.as_os_str().len() > 100 {
        return Err(Error::new(
            "socket_path",
            "the account's Hub directory is too long for a terminal socket",
        ));
    }
    Ok(socket)
}
