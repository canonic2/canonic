//! Map Hub's lint invocation and diagnostics to the shared analyzer.
pub(crate) mod api;
#[cfg(test)]
mod tests;
#[cfg(test)]
use canonic_agent_kit::lint::Category;
use canonic_agent_kit::lint::{self, Options, Severity};

fn analyze(root: &std::path::Path, options: &Options) -> crate::workspaces::Result<lint::Report> {
    lint::analyze(root, options)
        .map_err(|msg| crate::workspaces::Error::new("invalid_arguments", msg))
}
