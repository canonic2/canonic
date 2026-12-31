//! Isolation environment and container configuration for program targets.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How a program run's HOME starts.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeMode {
    /// An empty, writable HOME inside the run root.
    #[default]
    Seeded,
    /// HOME names a path that does not exist.
    Strict,
}

/// The isolation tier.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationMode {
    /// The write guard where the host provides one, otherwise environment
    /// isolation; the result reports which applied.
    #[default]
    Auto,
    /// Environment isolation only: run root, allowlisted environment and a
    /// process group.
    Environment,
    /// Require the write guard; refuse where it is unavailable.
    Guard,
    /// Run inside a container.
    Container,
}

/// Environment and isolation settings for a program target run.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentSpec {
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub inherit_env: Vec<String>,
    #[serde(default)]
    pub home: HomeMode,
    #[serde(default)]
    pub isolation: IsolationMode,
    /// Extra writable paths outside the run root, relative to the
    /// application root or absolute.
    #[serde(default)]
    pub writable: Vec<String>,
    #[serde(default)]
    pub network: NetworkSpec,
    pub container: Option<ContainerSpec>,
}

/// Hosts reachable through the proxy while the guard denies network.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkSpec {
    #[serde(default)]
    pub allow: Vec<String>,
}

/// The opt-in container tier.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContainerSpec {
    pub image: String,
    pub runtime: Option<String>,
}
