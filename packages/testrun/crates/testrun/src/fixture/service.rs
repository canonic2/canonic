//! Worker-scoped service fixtures, such as a mock HTTP server: started once
//! per worker on an ephemeral loopback port, passed to goals through an
//! environment variable, redacted as `[LOCALHOST]` in output and stopped
//! with the worker.
//!
//! A suite run is one worker: its goals share a [`Pool`], so a service
//! starts on the first goal that uses it and stops when the suite ends. A
//! connected session without a pool starts its own services and stops them
//! when it closes.

use crate::error::{Error, Result};
use crate::program::config::{CliProject, ServiceSpec};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One running service.
pub(crate) struct Service {
    pub(crate) name: String,
    pub(crate) port: u16,
    pub(crate) url: String,
    pub(crate) env_var: String,
    child: tokio::process::Child,
    group: crate::isolation::group::Group,
    _root: crate::isolation::RunRoot,
}

impl Drop for Service {
    fn drop(&mut self) {
        self.group.kill();
        let _ = self.child.start_kill();
    }
}

/// Services shared by every goal of one worker (a suite run), by fixture
/// name. Each service starts once, on first use, and stops when the pool
/// and every goal holding it are gone. A failed start is not cached, so the
/// next goal that uses the service tries again.
#[derive(Clone, Default)]
pub(crate) struct Pool {
    cells: Arc<Mutex<BTreeMap<String, Cell>>>,
}

/// One service's slot: empty until its first successful start.
type Cell = Arc<tokio::sync::OnceCell<Arc<Service>>>;

impl Pool {
    /// The running service `name`, started now unless the pool runs it.
    async fn get(&self, project: &CliProject, name: &str) -> Result<Arc<Service>> {
        let cell = self
            .cells
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(name.to_owned())
            .or_default()
            .clone();
        // Concurrent goals wait for one start instead of starting twice.
        cell.get_or_try_init(|| async { start_declared(project, name).await.map(Arc::new) })
            .await
            .cloned()
    }
}

/// The services one goal or session uses, by fixture name. Shared services
/// stay running while any holder needs them.
#[derive(Default)]
pub(crate) struct Services {
    running: BTreeMap<String, Arc<Service>>,
}

impl Services {
    /// Starts `name` for this holder alone unless it already runs it.
    pub(crate) async fn ensure(&mut self, project: &CliProject, name: &str) -> Result<&Service> {
        if !self.running.contains_key(name) {
            let service = start_declared(project, name).await?;
            self.running.insert(name.to_owned(), Arc::new(service));
        }
        Ok(&self.running[name])
    }
    /// Uses `name` from the worker's `pool`, starting it there on first use.
    pub(crate) async fn ensure_shared(
        &mut self,
        pool: &Pool,
        project: &CliProject,
        name: &str,
    ) -> Result<&Service> {
        if !self.running.contains_key(name) {
            let service = pool.get(project, name).await?;
            self.running.insert(name.to_owned(), service);
        }
        Ok(&self.running[name])
    }
    /// Variables every goal of the worker receives.
    pub(crate) fn env(&self) -> BTreeMap<String, String> {
        self.running
            .values()
            .map(|s| (s.env_var.clone(), s.url.clone()))
            .collect()
    }
    /// Loopback ports the guard lets programs connect to.
    pub(crate) fn ports(&self) -> Vec<u16> {
        self.running.values().map(|s| s.port).collect()
    }
    pub(crate) fn describe(&self) -> Value {
        json!(
            self.running
                .values()
                .map(|s| json!({"name":s.name,"envVar":s.env_var,"port":s.port}))
                .collect::<Vec<_>>()
        )
    }
}

fn ephemeral_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|error| {
        Error::new(
            "SERVICE_START",
            format!("Cannot allocate a loopback port: {error}"),
        )
    })?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| Error::new("SERVICE_START", error.to_string()))
}

async fn start_declared(project: &CliProject, name: &str) -> Result<Service> {
    let (spec, params) = project
        .config
        .fixtures
        .get(name)
        .and_then(|fixture| Some((fixture.service.as_ref()?, &fixture.params)))
        .ok_or_else(|| {
            Error::new(
                "FIXTURE_NOT_FOUND",
                format!("`{name}` is not a declared service fixture"),
            )
        })?;
    start(project, name, spec, params).await
}

async fn start(
    project: &CliProject,
    name: &str,
    spec: &ServiceSpec,
    params: &BTreeMap<String, String>,
) -> Result<Service> {
    let port = ephemeral_port()?;
    let mut values = params.clone();
    values.insert("port".into(), port.to_string());
    let fill = |text: &str| super::substitute(&text.replace("{port}", &port.to_string()), &values);
    let argv: Vec<String> = spec.command.iter().map(|arg| fill(arg)).collect();
    let url = fill(spec.url.as_deref().unwrap_or("http://127.0.0.1:{port}"));
    let root = crate::isolation::RunRoot::create(
        &crate::program::runs_root()?,
        &format!("service-{name}"),
    )?;
    root.populate(None)?;
    let mut env_spec = project.config.environment.clone();
    // Services are support processes, not the program under test.
    env_spec.isolation = crate::program::config::IsolationMode::Environment;
    let binary = crate::program::binary::Binaries::default()
        .resolve(project, &argv[0], false)
        .await
        .map(|b| b.path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| argv[0].clone());
    let mut argv = argv;
    argv[0] = binary;
    let prepared = crate::isolation::prepare(crate::isolation::Request {
        argv,
        root: &root,
        spec: &env_spec,
        profile: crate::isolation::Profile::Command,
        extra: &BTreeMap::new(),
        writable: Vec::new(),
        ports: Vec::new(),
        binary_dirs: Vec::new(),
        cwd: project.root.clone(),
    })
    .await?;
    let mut command = tokio::process::Command::new(&prepared.argv[0]);
    command
        .args(&prepared.argv[1..])
        .env_clear()
        .envs(&prepared.env)
        .current_dir(&prepared.cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().map_err(|error| {
        Error::new(
            "SERVICE_START",
            format!("Cannot start service `{name}`: {error}"),
        )
    })?;
    let group = crate::isolation::group::Group::of(child.id().unwrap_or(0))?;
    let deadline = Instant::now() + Duration::from_millis(spec.ready_timeout_ms);
    let mut delay = Duration::from_millis(10);
    loop {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            break;
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(Error::new(
                "SERVICE_START",
                format!("Service `{name}` exited with {status} before accepting connections"),
            ));
        }
        if Instant::now() >= deadline {
            group.kill();
            return Err(Error::new(
                "SERVICE_START",
                format!(
                    "Service `{name}` did not accept connections on port {port} within {} ms",
                    spec.ready_timeout_ms
                ),
            ));
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_millis(200));
    }
    Ok(Service {
        name: name.to_owned(),
        port,
        url,
        env_var: spec.env_var.clone(),
        child,
        group,
        _root: root,
    })
}
