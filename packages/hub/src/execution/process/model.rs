//! Immutable private plans and redacted durable runtime observations.

use crate::features::configuration::model::{Condition, Recipe, SandboxMode};
use crate::workspaces::model::{Binding, RuntimeState};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Native {
    pub(crate) pid: u32,
    pub(crate) birth_seconds: u64,
    pub(crate) birth_micros: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Executable {
    pub(crate) path: PathBuf,
    pub(crate) device: u64,
    pub(crate) inode: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Command {
    pub(crate) executable: Executable,
    pub(crate) arguments: Vec<String>,
    pub(crate) cwd: Binding,
    pub(crate) environment: BTreeMap<String, String>,
    /// The program name as the recipe wrote it, passed as `argv[0]` while the
    /// verified executable path runs. Multicall tools such as rustup proxies
    /// select their behavior from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) program: Option<String>,
    /// The operating-system restriction applied before the program runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sandbox: Option<Sandbox>,
}

/// A frozen sandbox: resolved, canonical writable roots.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sandbox {
    pub(crate) mode: SandboxMode,
    pub(crate) writable: Vec<Writable>,
}

/// One writable root, or every path starting with `path` when `prefix` is set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub(crate) struct Writable {
    pub(crate) path: PathBuf,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) prefix: bool,
}

impl Command {
    /// The `argv[0]` to launch with: the recipe's name, or the executable path.
    pub(crate) fn program(&self) -> std::ffi::OsString {
        self.program.as_ref().map_or_else(
            || self.executable.path.clone().into_os_string(),
            std::ffi::OsString::from,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Probe {
    Exec { command: Command },
    Http { port: u16, path: String },
    Tcp { port: u16 },
    Compose,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent execution settings are persisted in generation plans"
)]
pub(crate) struct Service {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) borrowed: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) hooks: crate::execution::hooks::Commands,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) hook_sandbox: Option<Sandbox>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) maintenance: Option<crate::execution::compose::Maintenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) compose: Option<crate::execution::compose::Plan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) docker_listener: Option<crate::execution::compose::listeners::Plan>,
    pub(crate) command: Command,
    pub(crate) job: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) follow_process_groups: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) allow_unverified_listener: bool,
    pub(crate) dependencies: BTreeMap<String, Condition>,
    pub(crate) probe: Option<Probe>,
    pub(crate) deadline_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) ports: Vec<String>,
    /// Port name exposed through the gateway once this service is ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) route: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) routes: BTreeMap<String, crate::features::configuration::model::MemberRoute>,
    /// Runs the command on a private PTY relayed to one attached client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) terminal: Option<TerminalPlan>,
}

/// PTY settings frozen in a shell's plan.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TerminalPlan {
    pub(crate) size: Terminal,
    pub(crate) socket: PathBuf,
    pub(crate) token_digest: String,
}

/// Generation-bound browser route record for one service.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Route {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) compose_service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) target: Option<String>,
    pub(crate) host: String,
    pub(crate) port: String,
    pub(crate) upstream: u16,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) upstream_ipv6: bool,
    /// pending, published, suspended or withdrawn.
    pub(crate) state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Inputs {
    pub(crate) project_id: String,
    pub(crate) recipe: Recipe,
    pub(crate) environment: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PortLease {
    pub(crate) name: String,
    pub(crate) service: String,
    pub(crate) address: String,
    pub(crate) port: u16,
    pub(crate) fixed: bool,
    pub(crate) token: String,
    pub(crate) root_id: String,
    pub(crate) workspace_id: String,
    pub(crate) generation_id: String,
    pub(crate) directory: Binding,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub(crate) version: u32,
    pub(crate) root_id: String,
    pub(crate) workspace_id: String,
    pub(crate) generation_id: String,
    pub(crate) checkout: Binding,
    pub(crate) services: BTreeMap<String, Service>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) secrets: Option<crate::execution::secrets::Snapshot>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) ports: BTreeMap<String, PortLease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) inputs: Option<Inputs>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Report {
    #[cfg(target_os = "macos")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) transferred: Vec<super::ownership::Transfer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) compose: Option<crate::execution::compose::Receipt>,
    pub(crate) generation_id: String,
    pub(crate) service: String,
    pub(crate) guard: Native,
    pub(crate) phase: String,
    pub(crate) application: Option<Native>,
    pub(crate) members: Vec<Native>,
    pub(crate) exit_code: Option<i32>,
    pub(crate) signal: Option<i32>,
    pub(crate) healthy: Option<bool>,
    pub(crate) cleaned: bool,
    pub(crate) issues: Vec<String>,
    /// The first descendant that left the service's process group: its PID
    /// and program name, so a `process_escaped` failure names what escaped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) escaped: Option<String>,
    /// Escaped births survive live-member pruning until reconciliation can
    /// verify every one absent. The diagnostic PID never authorizes a signal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) escaped_members: Vec<Native>,
    /// The sandbox mode the application runs under, when one applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sandbox: Option<SandboxMode>,
}

#[cfg(unix)]
impl Report {
    /// A failed launch keeps the stable issue first, with its detail beside it.
    pub(crate) fn launch_failure(&self) -> Option<(&str, &str)> {
        if self.phase != "failed" || self.application.is_some() {
            return None;
        }
        let [code, detail, ..] = self.issues.as_slice() else {
            return None;
        };
        Some((code, detail.strip_prefix(code)?.strip_prefix(": ")?))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    pub(crate) phase: String,
    pub(crate) guard: Option<Native>,
    pub(crate) report: Option<Report>,
}

impl Default for Observation {
    fn default() -> Self {
        Self {
            phase: "pending".into(),
            guard: None,
            report: None,
        }
    }
}

/// Machine-readable failure classification independent of target names/messages.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailureCode {
    JobTimeout,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Run {
    pub(crate) id: String,
    pub(crate) workspace_id: String,
    pub(crate) operation_id: String,
    pub(crate) manager_id: String,
    pub(crate) plan_path: PathBuf,
    pub(crate) plan_digest: String,
    pub(crate) inputs_digest: String,
    pub(crate) environment_digest: String,
    pub(crate) environment_keys: Vec<String>,
    pub(crate) state: RuntimeState,
    pub(crate) stop_requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) restart: Option<String>,
    pub(crate) services: BTreeMap<String, Observation>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) hooks: crate::execution::hooks::Outcomes,
    pub(crate) failure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) failure_code: Option<FailureCode>,
    pub(crate) cleanup_errors: Vec<String>,
    pub(crate) storage: Option<GenerationReceipt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) ports: BTreeMap<String, PortLease>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) endpoints: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) ports_released: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) next_generation: Option<String>,
    /// Historical format-2 retry links remain part of checksummed records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) previous_generation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) attempt: Option<u8>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) routes: BTreeMap<String, Route>,
    /// Present for a command, exec or shell command generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) consumer: Option<Consumer>,
}

impl Run {
    pub(crate) fn failure_code(&self) -> Option<FailureCode> {
        self.failure_code.or_else(|| {
            // Retained records can predate the typed code. Match the complete
            // recorded service identity and reason, never a message substring.
            let target = self.failure.as_deref()?.strip_suffix(": job_timeout")?;
            self.services
                .contains_key(target)
                .then_some(FailureCode::JobTimeout)
        })
    }

    /// Whether the run requires recovery and is no longer only waiting for exits.
    pub(crate) fn cleanup_blocked(&self) -> bool {
        self.state == RuntimeState::RecoveryRequired
            && (self.cleanup_errors.is_empty() || self.has_cleanup_blocker())
    }

    /// Whether cleanup recorded a blocker beyond processes still exiting.
    pub(crate) fn has_cleanup_blocker(&self) -> bool {
        self.cleanup_errors
            .iter()
            .any(|error| error != "process_cleanup_pending")
    }

    /// Whether every process this generation recorded is verifiably gone and
    /// it holds no unsettled Compose objects. A read-only probe: it signals
    /// nothing and treats an unreadable or unobservable birth as present.
    pub(crate) fn resources_gone(&self) -> bool {
        let gone = |native: &Native| {
            super::native::observe(native)
                .is_ok_and(|seen| seen == super::native::Observation::Gone)
        };
        self.services.values().all(|observation| {
            observation.guard.as_ref().is_none_or(gone)
                && observation.report.as_ref().is_none_or(|report| {
                    (report.compose.is_none() || report.cleaned)
                        && gone(&report.guard)
                        && report.application.as_ref().is_none_or(gone)
                        && report.members.iter().all(gone)
                        && report.escaped_members.iter().all(gone)
                })
        })
    }
}

/// A recorded command generation that runs one owned command in a workspace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Consumer {
    /// command, exec or shell.
    pub(crate) kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) named_command: Option<String>,
    /// The runtime generation whose endpoints it uses; absent when transient.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) binding: Option<String>,
    /// Private terminal socket; its attach token is returned only to the admitting client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) terminal: Option<PathBuf>,
    pub(crate) timeout_ms: u64,
}

/// Initial terminal size for a PTY command.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Terminal {
    pub(crate) rows: u16,
    pub(crate) cols: u16,
    /// Relay literal stdin/stdout/stderr without allocating a controlling PTY.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) pipe: bool,
}

impl Plan {
    pub(crate) fn docker_publishes(&self, service: &str, port: u16) -> bool {
        self.services
            .get(service)
            .and_then(|service| service.docker_listener.as_ref())
            .is_some_and(|docker| docker.publishes(port))
    }

    /// Builds pending route records from the plan's routed services and leases.
    #[cfg(unix)]
    pub(crate) fn routes(&self) -> BTreeMap<String, Route> {
        self.services
            .iter()
            .filter_map(|(name, service)| {
                let port = service.route.as_ref()?;
                Some((
                    name.clone(),
                    Route {
                        target: None,
                        compose_service: None,
                        host: crate::execution::routing::gateway::host(name, &self.workspace_id),
                        port: port.clone(),
                        upstream: self.ports[port].port,
                        upstream_ipv6: false,
                        state: "pending".into(),
                    },
                ))
            })
            .chain(self.services.iter().flat_map(|(target, service)| {
                service.routes.iter().map(move |(name, route)| {
                    let name = crate::features::configuration::member_route_name(target, name);
                    (
                        name.clone(),
                        Route {
                            target: Some(target.clone()),
                            compose_service: Some(route.service.clone()),
                            host: crate::execution::routing::gateway::host(
                                &name,
                                &self.workspace_id,
                            ),
                            port: route.port.clone(),
                            upstream: self.ports[&route.port].port,
                            upstream_ipv6: false,
                            state: "pending".into(),
                        },
                    )
                })
            }))
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct GenerationReceipt {
    pub(crate) root_id: String,
    pub(crate) workspace_id: String,
    pub(crate) generation_id: String,
    pub(crate) plan_digest: String,
    pub(crate) root: Binding,
    pub(crate) data: Binding,
    pub(crate) directory: Binding,
    pub(crate) services: BTreeMap<String, Binding>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) paths: BTreeMap<String, Binding>,
}

#[cfg(test)]
mod failure_tests;
