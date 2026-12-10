//! CLI arguments and MCP command mapping for `hub lint`.
//!
//! Keeps `clap` and JSON-argument parsing at the feature's API boundary rather
//! than leaking transport types into the domain model.

use super::{Options, Severity, analyze};
use crate::workspaces::Result;
use clap::ValueEnum;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// CLI severity filter accepted by `hub lint --severity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SeverityArg {
    Error,
    Warning,
}

impl From<SeverityArg> for Severity {
    fn from(value: SeverityArg) -> Self {
        match value {
            SeverityArg::Error => Self::Error,
            SeverityArg::Warning => Self::Warning,
        }
    }
}

/// Arguments for `hub lint`.
#[derive(Clone, Debug, Default, clap::Args)]
pub struct Args {
    /// Explicit file or directory to lint (repeat for multiple); defaults to discovered project agent files.
    #[arg(long, value_name = "PATH")]
    pub path: Vec<PathBuf>,
    /// Target agent host ID to check limits for (repeat for multiple: agy, claude, codex, gemini).
    #[arg(long, value_name = "ID")]
    pub agent: Vec<String>,
    /// Report only findings at or above this severity.
    #[arg(long, value_enum)]
    pub severity: Option<SeverityArg>,
    /// Exit non-zero when any warning is reported.
    #[arg(long)]
    pub strict: bool,
}

/// Run the command and return its JSON payload.
pub(crate) fn run(project_root: &Path, args: &Args) -> Result<Value> {
    let options = Options {
        paths: args.path.clone(),
        agents: args.agent.clone(),
        min_severity: args.severity.map(Severity::from),
        strict: args.strict,
    };
    let report = analyze(project_root, &options)?;
    Ok(serde_json::to_value(report).expect("lint report serialization cannot fail"))
}

/// Map the MCP `lint` tool call to `Command::Lint`.
pub(crate) fn tool(name: &str, value: &Value) -> Option<crate::interface::cli::Command> {
    if name != "lint" {
        return None;
    }
    let strings = |field: &str| {
        value[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    };
    Some(crate::interface::cli::Command::Lint(Args {
        path: strings("paths").map(PathBuf::from).collect(),
        agent: strings("agents").map(ToOwned::to_owned).collect(),
        severity: value["severity"]
            .as_str()
            .and_then(|severity| SeverityArg::from_str(severity, false).ok()),
        strict: value["strict"] == true,
    }))
}
