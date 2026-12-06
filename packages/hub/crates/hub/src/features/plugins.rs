//! Optional process-tool adapters. Core selection and persistence know no vendor formats.

pub(crate) mod api;
pub(crate) mod catalog;
mod configuration;
mod files;
mod model;
mod operations;
mod process;
mod service;
mod speckit;
mod workflow;

pub(crate) use crate::features::plugins::model::Binding;
pub(crate) use crate::features::plugins::operations::Operation;
pub(crate) use crate::features::plugins::operations::{
    update as update_operation, validate as validate_operations,
};
pub(crate) use crate::features::plugins::service::{execute, render};
pub(crate) use crate::features::plugins::workflow::execute_with;

use crate::features::plugins::model::{Context, Detection, Work};
use crate::workspaces::Result;
use catalog::{Plugin, Registry};
use std::{collections::BTreeMap, path::Path};

/// Vendor code only receives a bounded checkout view and relative identifiers.
trait Adapter: Plugin + Sync {
    fn supports_launch(&self) -> bool {
        false
    }
    fn launch_providers(&self) -> &'static [&'static str] {
        &[]
    }
    fn discover(&self, files: &files::Files<'_>) -> Result<Detection>;
    fn works(&self, files: &files::Files<'_>) -> Result<Vec<Work>>;
    fn context(&self, files: &files::Files<'_>, work: &str) -> Result<Context>;
    fn environment(&self, root: &Path, work: &str) -> BTreeMap<String, String>;
    fn supports_workflows(&self) -> bool {
        false
    }
    fn validate_options(&self, options: &BTreeMap<String, String>) -> Result<()> {
        if options.is_empty() {
            Ok(())
        } else {
            Err(crate::workspaces::Error::new(
                "plugin_configuration",
                "adapter does not support these options",
            ))
        }
    }
    fn workflow(
        &self,
        _: &files::Files<'_>,
        _: &model::Invocation,
        _: &BTreeMap<String, String>,
    ) -> Result<Vec<String>> {
        Err(crate::workspaces::Error::new(
            "plugin_unsupported",
            "adapter does not support workflow operations",
        ))
    }
    fn outcome(&self, _: &[u8], _: &model::Invocation) -> Result<model::Outcome> {
        Err(crate::workspaces::Error::new(
            "plugin_unsupported",
            "adapter does not support workflow outcomes",
        ))
    }
}

static SPECKIT: speckit::SpecKit = speckit::SpecKit;
static ADAPTERS: &[&dyn Adapter] = &[&SPECKIT];

fn adapter(id: &str) -> Result<&'static dyn Adapter> {
    Registry(ADAPTERS).get(id).ok_or_else(|| {
        if crate::execution::secrets::provider_plugin(id).is_some() {
            crate::workspaces::Error::new(
                "plugin_unsupported",
                "secret provider plugins are selected by private host grants",
            )
        } else {
            crate::workspaces::Error::new("plugin_unknown", "unknown workflow plugin ID")
        }
    })
}

#[cfg(test)]
mod tests;
