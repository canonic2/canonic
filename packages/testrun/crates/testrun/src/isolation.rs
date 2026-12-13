//! Disposable run environments for command-line targets.
//!
//! Every goal or connected program gets its own run root holding HOME, the
//! XDG directories (APPDATA/USERPROFILE on Windows), TMPDIR and the working
//! directory, an allowlisted environment with deterministic defaults and its
//! own process group or job object. Where the host has one, a write guard
//! (Seatbelt on macOS; Landlock or bubblewrap on Linux) confines writes to the
//! run root and denies network except through an allowlist proxy, and blocked
//! accesses become findings. An opt-in container tier runs the program in a
//! Docker or Podman container instead.

pub(crate) mod container;
pub(crate) mod environment;
pub(crate) mod group;
pub(crate) mod guard;
#[cfg(target_os = "linux")]
pub(crate) mod landlock;
pub(crate) mod proxy;
pub(crate) mod root;

use crate::error::{Error, Result};
use crate::program::config::{EnvironmentSpec, IsolationMode};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub(crate) use environment::Profile;
pub(crate) use root::RunRoot;

/// One finding a guard or proxy reported: a blocked write or connection.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Violation {
    /// `write` or `network`.
    pub(crate) operation: String,
    pub(crate) target: String,
    /// The guard's own operation name, such as `file-write-create`.
    pub(crate) detail: String,
    pub(crate) process: Option<String>,
}

/// Violations collected for one run, shared with the guard monitor and proxy.
#[derive(Clone, Default)]
pub(crate) struct Findings(Arc<Mutex<Vec<Violation>>>);

impl Findings {
    pub(crate) fn push(&self, violation: Violation) {
        let mut list = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Bound retained findings; repeated identical denials add nothing.
        if list.len() < 1000 && !list.contains(&violation) {
            list.push(violation);
        }
    }
    pub(crate) fn snapshot(&self) -> Vec<Violation> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// The tier that actually applied to a run, as results report it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Applied {
    pub(crate) tier: &'static str,
    pub(crate) write_guard: &'static str,
    pub(crate) violation_reporting: bool,
    pub(crate) network: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

/// Everything a launcher needs to start a program in an isolated run.
pub(crate) struct Prepared {
    pub(crate) argv: Vec<String>,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) cwd: PathBuf,
    pub(crate) applied: Applied,
    pub(crate) findings: Findings,
    pub(crate) monitor: Option<guard::Watch>,
    pub(crate) proxy: Option<proxy::Proxy>,
    /// The container tier's container, removed when the run settles.
    pub(crate) container: Option<container::Container>,
}

impl Prepared {
    /// Waits until every violation of the finished run has arrived, and
    /// releases what the run held outside its process group.
    pub(crate) async fn settle(&mut self) {
        if let Some(watch) = self.monitor.take() {
            watch.finish().await;
        }
        if let Some(proxy) = self.proxy.take() {
            proxy.stop();
        }
        // Every stop path settles after killing the client, which leaves the
        // container itself running.
        if let Some(container) = self.container.take() {
            container.remove().await;
        }
    }
    /// The effective environment as results show it: every variable the
    /// program receives, which never includes host values outside the
    /// allowlist.
    pub(crate) fn describe_env(&self) -> Value {
        json!(self.env)
    }
}

/// The request to isolate one program start.
pub(crate) struct Request<'a> {
    pub(crate) argv: Vec<String>,
    pub(crate) root: &'a RunRoot,
    pub(crate) spec: &'a EnvironmentSpec,
    pub(crate) profile: Profile,
    /// Fixture, service and goal variables, applied after the project's.
    pub(crate) extra: &'a BTreeMap<String, String>,
    /// Extra writable paths, already absolute.
    pub(crate) writable: Vec<PathBuf>,
    /// Loopback ports the program may connect to, such as services.
    pub(crate) ports: Vec<u16>,
    /// The binary's directory, mounted read-only into a container.
    pub(crate) binary_dirs: Vec<PathBuf>,
    pub(crate) cwd: PathBuf,
}

/// Builds the environment, wraps argv for the selected tier and starts the
/// guard's violation monitor and network proxy.
pub(crate) async fn prepare(request: Request<'_>) -> Result<Prepared> {
    let findings = Findings::default();
    let env = environment::build(request.root, request.spec, request.profile, request.extra);
    let guard = guard::availability();
    let mode = request.spec.isolation;
    let (tier, use_guard) = match mode {
        IsolationMode::Environment => ("environment", false),
        IsolationMode::Guard if !guard.available => {
            return Err(Error::new(
                "WRITE_GUARD_UNAVAILABLE",
                format!(
                    "isolation: guard was requested but this host has no write guard: {}",
                    guard.reason.as_deref().unwrap_or("unsupported platform")
                ),
            )
            .details(json!({"recovery":"Use isolation: auto or environment, or run on macOS or Linux with Landlock or bubblewrap"})));
        }
        IsolationMode::Guard => ("guard", true),
        IsolationMode::Auto => {
            if guard.available {
                ("guard", true)
            } else {
                ("environment", false)
            }
        }
        IsolationMode::Container => ("container", false),
    };
    if mode == IsolationMode::Container {
        let spec = request.spec.container.as_ref().ok_or_else(|| {
            Error::new(
                "CONFIG_INVALID",
                "Container isolation needs container.image",
            )
        })?;
        let (argv, container) = container::launch(spec, &request, &env)?;
        return Ok(Prepared {
            argv,
            env: container::host_env(&env),
            cwd: request.cwd.clone(),
            applied: Applied {
                tier,
                write_guard: "container",
                violation_reporting: false,
                network: if request.spec.network.allow.is_empty() {
                    "denied"
                } else {
                    "allowed"
                },
                reason: None,
            },
            findings,
            monitor: None,
            proxy: None,
            container: Some(container),
        });
    }
    if !use_guard {
        return Ok(Prepared {
            argv: request.argv,
            env,
            cwd: request.cwd,
            applied: Applied {
                tier,
                write_guard: "off",
                violation_reporting: false,
                network: "unrestricted",
                reason: (mode == IsolationMode::Auto).then(|| {
                    format!(
                        "write guard unavailable: {}",
                        guard.reason.as_deref().unwrap_or("unsupported platform")
                    )
                }),
            },
            findings,
            monitor: None,
            proxy: None,
            container: None,
        });
    }
    prepare_guarded(request, env, findings, guard, tier).await
}

/// Routes the program's network through the proxy and wraps argv in the
/// host's write guard.
async fn prepare_guarded(
    request: Request<'_>,
    mut env: BTreeMap<String, String>,
    findings: Findings,
    guard: &guard::Availability,
    tier: &'static str,
) -> Result<Prepared> {
    let proxy = proxy::Proxy::start(request.spec.network.allow.clone(), findings.clone()).await?;
    for name in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        env.insert(name.into(), format!("http://127.0.0.1:{}", proxy.port()));
    }
    env.insert("NO_PROXY".into(), "localhost,127.0.0.1,::1".into());
    env.insert("no_proxy".into(), "localhost,127.0.0.1,::1".into());
    let mut writable = vec![request.root.path().to_owned()];
    writable.extend(request.writable.iter().cloned());
    let mut ports = request.ports.clone();
    ports.push(proxy.port());
    let tag = format!("_testrun_{}", uuid::Uuid::new_v4().simple());
    let monitor = guard::watch(&tag, findings.clone()).await;
    let argv = guard::wrap(guard.kind, request.argv, &writable, &ports, &tag)?;
    Ok(Prepared {
        argv,
        env,
        cwd: request.cwd,
        applied: Applied {
            tier,
            write_guard: guard.kind.name(),
            violation_reporting: monitor.is_some(),
            network: if guard.network {
                "proxy"
            } else {
                "proxy-unenforced"
            },
            reason: guard.reason.clone(),
        },
        findings,
        monitor,
        proxy: Some(proxy),
        container: None,
    })
}
