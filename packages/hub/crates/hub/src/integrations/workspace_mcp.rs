//! Workspace-bound MCP connections. The agent starts the helper from its
//! checkout and the runtime manager supplies live endpoints for that checkout.

use super::agent_config::model::{
    self, Argument, Connection, Cwd, EnvValue, Origin, PortReference,
};
use crate::workspaces::{self, Action, project};
use anyhow::{Context as _, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

pub(crate) const PROXY_PATH: &str = "/workspace-mcp/";
pub(crate) const BINDING_HEADER: &str = "x-hub-workspace-mcp";

#[cfg(any(unix, windows))]
pub(crate) mod catalog;

pub(crate) fn dispatch(cli: &crate::interface::cli::Cli) -> Option<ExitCode> {
    use crate::interface::cli::{Command, McpCommand};
    let Command::Mcp { command } = &cli.command else {
        return None;
    };
    let result = match command {
        #[cfg(any(unix, windows))]
        McpCommand::WorkspaceHeaders { port, catalog } => {
            headers(&cli.root, *port, *catalog).map(|()| ExitCode::SUCCESS)
        }
        McpCommand::WorkspaceLaunch { definition } => launch(&cli.root, definition),
        _ => return None,
    };
    Some(result.unwrap_or_else(|error| {
        eprintln!("hub: {}", crate::escape_controls(&format!("{error:#}")));
        ExitCode::FAILURE
    }))
}

/// The checkout identity sent to the same-user loopback proxy. It lasts for
/// the life of the agent connection and carries no dynamically allocated port.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Binding {
    pub(crate) checkout: PathBuf,
    workspace: Option<String>,
}

impl Binding {
    pub(crate) fn verify(&self) -> Result<()> {
        bound_checkout(self).map(|_| ())
    }

    pub(crate) fn fallback_url<'a>(&self, route: &'a model::RouteReference) -> Option<&'a str> {
        if self.workspace.is_none() {
            route.fallback_url.as_deref()
        } else {
            None
        }
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.checkout.as_os_str().len() + self.workspace.as_ref().map_or(0, String::len)
    }
}

struct Checkout {
    project: PathBuf,
    state: PathBuf,
    binding: Binding,
}

impl Checkout {
    fn open(directory: &Path) -> Result<Self> {
        let _phase = crate::interface::trace::span("mcp.workspace.checkout");
        crate::interface::trace::count("workspace_mcp_checkout_lookups", 1);
        let directory = directory
            .canonicalize()
            .context("Cannot locate the agent checkout")?;
        let project = project::locate_canonical(directory, false)?;
        let binding = match project.linked_checkout {
            Some(link) => Binding {
                checkout: link.path,
                workspace: Some(link.workspace_id),
            },
            None => Binding {
                checkout: project.root.clone(),
                workspace: None,
            },
        };
        Ok(Self {
            project: project.root,
            state: project.state,
            binding,
        })
    }

    fn verify(&self) -> Result<()> {
        if let Some(expected) = &self.binding.workspace {
            let selected =
                workspaces::select_directory(&self.state, self.binding.checkout.clone())?;
            ensure!(
                &selected == expected,
                "Workspace checkout link does not match its registration"
            );
        }
        Ok(())
    }

    fn selection(&self) -> Result<Value> {
        let directory = self.binding.checkout.clone();
        let selected = match workspaces::request(
            &self.state,
            Action::SelectWorkspace {
                directory: directory.clone(),
                routing: true,
            },
            false,
        ) {
            Err(error)
                if error.code == "protocol_frame" && error.message == "invalid protocol object" =>
            {
                serde_json::json!({"workspace":workspaces::select_directory(&self.state, directory)?})
            }
            result => result?,
        };
        ensure!(
            self.binding
                .workspace
                .as_deref()
                .is_none_or(|expected| selected["workspace"] == expected),
            "Workspace checkout link does not match its registration"
        );
        Ok(selected)
    }

    fn endpoints(&self) -> Result<Value> {
        let _phase = crate::interface::trace::span("mcp.workspace.endpoints");
        crate::interface::trace::count("workspace_mcp_endpoint_requests", 1);
        match workspaces::request(
            &self.state,
            Action::WorkspaceUrls {
                workspace: self.binding.workspace.clone(),
                checkout: self.binding.checkout.clone(),
            },
            false,
        ) {
            // Pre-0.48 managers report this exact decode failure for WorkspaceUrls.
            // The same code also covers a missing project-state binding.
            Err(error)
                if error.code == "protocol_frame" && error.message == "invalid protocol object" =>
            {
                self.legacy_endpoints()
            }
            result => result.map_err(Into::into),
        }
    }

    fn legacy_endpoints(&self) -> Result<Value> {
        let checkout = &self.binding.checkout;
        let id = match &self.binding.workspace {
            Some(id) => id.clone(),
            None => workspaces::select_directory(&self.state, checkout.clone())?,
        };
        let registered = workspaces::request(
            &self.state,
            Action::Status {
                workspace: id.clone(),
            },
            false,
        )?;
        // Legacy selectors also accept names. Verify the exact live ID and path
        // before using it, then check the endpoint reply in case removal raced us.
        ensure!(
            registered["id"].as_str() == Some(id.as_str())
                && registered["checkout"]["path"].as_str().map(Path::new) == Some(checkout),
            "Workspace checkout no longer matches its registration"
        );
        let endpoints = workspaces::request(
            &self.state,
            Action::Urls {
                workspace: id.clone(),
            },
            false,
        )?;
        ensure!(
            endpoints["workspace_id"].as_str() == Some(id.as_str()),
            "Workspace checkout no longer matches its registration"
        );
        Ok(endpoints)
    }
}

pub(crate) fn pack(value: &impl Serialize) -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(value)?))
}

pub(crate) fn unpack<T: serde::de::DeserializeOwned>(encoded: &str) -> Result<T> {
    serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(encoded)
            .context("Invalid Hub MCP encoding")?,
    )
    .context("Invalid Hub MCP launch data")
}

#[cfg(any(unix, windows))]
pub(crate) fn headers(directory: &Path, port: u16, catalog: bool) -> Result<()> {
    let checkout = Checkout::open(directory)?;
    checkout.verify()?;
    let binding = pack(&checkout.binding)?;
    ensure!(
        binding.len() <= 8192,
        "Workspace MCP checkout path is too long"
    );
    super::mcp_auth::ensure_workspace_listener(port, catalog)?;
    println!("{}", serde_json::json!({BINDING_HEADER: binding}));
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RouteEndpoint {
    pub(crate) url: url::Url,
    pub(crate) gateway: Option<GatewayRoute>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GatewayRoute {
    pub(crate) generation: Option<String>,
    pub(crate) dispatch_refusal: bool,
}

#[derive(Debug, thiserror::Error)]
#[error(
    "Workspace route {0} is unavailable. Inspect `hub process url` and `hub process gateway status` in the checkout"
)]
pub(crate) struct RouteNotReady(String);

#[cfg(any(unix, windows))]
pub(crate) fn route_endpoint(
    binding: &Binding,
    route: &model::RouteReference,
) -> Result<RouteEndpoint> {
    // WorkspaceUrls verifies the exact registered ID and checkout together.
    // The legacy path performs its own equivalent registration check.
    locate_checkout(binding)?.route(route)
}

impl Checkout {
    fn route(&self, route: &model::RouteReference) -> Result<RouteEndpoint> {
        if let Some(fallback) = self.binding.fallback_url(route) {
            return Ok(RouteEndpoint {
                url: url::Url::parse(fallback)?,
                gateway: None,
            });
        }
        let endpoints = self.endpoints().map_err(|error| {
            if error
                .downcast_ref::<workspaces::Error>()
                .is_some_and(|error| error.code == "manager_unavailable")
            {
                RouteNotReady(route.route.clone()).into()
            } else {
                error
            }
        })?;
        let endpoint = &endpoints["routes"][&route.route];
        let base = endpoint["gateway_url"]
            .as_str()
            .ok_or_else(|| RouteNotReady(route.route.clone()))?;
        let upstream = url::Url::parse(base)?.join(&route.path)?;
        let generation = endpoint["generation_id"]
            .as_str()
            .filter(|id| endpoint["generation_fence"] == true && workspaces::model::valid_id(id))
            .map(str::to_owned);
        ensure!(
            !route.catalog || generation.is_some(),
            "The serving gateway worker cannot fence workspace MCP calls. Run `hub manager drain` when project work can be interrupted, then start the target with the current Hub build."
        );
        Ok(RouteEndpoint {
            url: upstream,
            gateway: Some(GatewayRoute {
                generation,
                dispatch_refusal: endpoint["dispatch_refusal"] == true,
            }),
        })
    }
}

fn locate_checkout(binding: &Binding) -> Result<Checkout> {
    let checkout = Checkout::open(&binding.checkout)?;
    ensure!(
        &checkout.binding == binding,
        "Workspace MCP checkout binding changed"
    );
    Ok(checkout)
}

fn bound_checkout(binding: &Binding) -> Result<Checkout> {
    let checkout = locate_checkout(binding)?;
    checkout.verify()?;
    Ok(checkout)
}

#[cfg(any(unix, windows))]
pub(crate) fn probe_binding(directory: &Path) -> Result<Binding> {
    Ok(Checkout::open(directory)?.binding)
}

#[cfg(any(unix, windows))]
pub(crate) fn capture_endpoint(
    directory: &Path,
    route: &model::RouteReference,
    start: bool,
    confirm_start: impl FnOnce(&Target) -> Result<()>,
) -> Result<RouteEndpoint> {
    let checkout = Checkout::open(directory)?;
    match checkout.route(route) {
        Ok(endpoint) => return Ok(endpoint),
        Err(error) if error.is::<RouteNotReady>() => {}
        Err(error) => return Err(error),
    }
    let target = Target::resolve(&checkout.binding, route)?;
    ensure!(start, "{}", target.recovery());
    confirm_start(&target)?;
    let operation = target.start()?;
    target.wait_for_route(&checkout.binding, route, &operation, || false)
}

pub(crate) struct Target {
    pub(crate) project: PathBuf,
    #[cfg(unix)]
    pub(crate) workspace: String,
    pub(crate) address: String,
    pub(crate) name: String,
    pub(crate) startup: String,
    state: PathBuf,
}

impl Target {
    pub(crate) fn resolve(binding: &Binding, route: &model::RouteReference) -> Result<Self> {
        let checkout = locate_checkout(binding)?;
        let selected = checkout.selection()?;
        let workspace = selected["workspace"]
            .as_str()
            .context("Workspace selection handle missing")?;
        let (address, enabled) = if let (Some(address), Some(enabled)) = (
            selected["address"].as_str(),
            selected["gateway_configured"].as_bool(),
        ) {
            (address.to_owned(), enabled)
        } else {
            // An older manager returns just the selected ID.
            let registry = workspaces::storage::Store::snapshot(&checkout.state)?;
            let record = registry
                .workspaces
                .get(workspace)
                .context("Workspace registration was removed")?;
            (registry.address(record), registry.gateway_port.is_some())
        };
        ensure!(
            enabled,
            "The workspace gateway is disabled. Run `hub process gateway enable` in the project, then start the target and retry."
        );
        let (name, startup) = startup_identity(&binding.checkout, route)?;
        Ok(Self {
            project: checkout.project,
            #[cfg(unix)]
            workspace: workspace.into(),
            address,
            name,
            startup,
            state: checkout.state,
        })
    }

    #[cfg_attr(
        not(unix),
        expect(clippy::unused_self, reason = "only Unix starts workspace MCP targets")
    )]
    pub(crate) fn start(&self) -> Result<String> {
        #[cfg(unix)]
        return Ok(workspaces::start_workspace_mcp_target(
            &self.state,
            &self.workspace,
            &self.name,
            &self.startup,
        )?);
        #[cfg(not(unix))]
        anyhow::bail!("On-demand workspace MCP start requires Hub's Unix runtime");
    }

    pub(crate) fn phase(&self, operation: &str) -> Result<workspaces::model::Phase> {
        let result = workspaces::request(
            &self.state,
            Action::Operation {
                operation: operation.into(),
            },
            false,
        )?;
        serde_json::from_value(result["operation"]["phase"].clone())
            .context("Runtime operation phase is unavailable")
    }

    pub(crate) fn wait_for_route(
        &self,
        binding: &Binding,
        route: &model::RouteReference,
        operation: &str,
        closed: impl Fn() -> bool,
    ) -> Result<RouteEndpoint> {
        use std::time::{Duration, Instant};
        use workspaces::model::Phase;
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            match route_endpoint(binding, route) {
                Ok(endpoint) => return Ok(endpoint),
                Err(error) if error.is::<RouteNotReady>() => {}
                Err(error) => return Err(error),
            }
            ensure!(
                !matches!(
                    self.phase(operation)?,
                    Phase::Failed | Phase::Cancelled | Phase::RecoveryRequired
                ),
                "Workspace MCP target {} could not start. Inspect `hub operation show {operation}`.",
                self.name
            );
            ensure!(
                Instant::now() < until && !closed(),
                "Workspace MCP target {} has not reached readiness. Inspect `hub operation show {operation}`.",
                self.name
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    pub(crate) fn recovery(&self) -> String {
        format!(
            "{} isn't running in workspace {}. Run `hub process run {} -w '{}' --detach`, wait for readiness and retry.",
            self.name, self.address, self.name, self.address
        )
    }
}

pub(crate) fn startup_identity(
    directory: &Path,
    route: &model::RouteReference,
) -> Result<(String, String)> {
    let config =
        crate::features::configuration::load(directory, &std::collections::BTreeMap::new())?;
    let (name, _) = config.recipe.services.iter().find(|(name, service)| {
        (name.as_str() == route.route && service.route.is_some())
            || service.routes.keys().any(|member| {
                crate::features::configuration::member_route_name(name, member) == route.route
            })
    }).with_context(|| format!("No target owns MCP route {}. Inspect `hub process url` and the project configuration", route.route))?;
    Ok((name.clone(), config.target_fingerprint(name)?))
}

/// Run a stdio server with launch-time port bindings. Unix replaces the
/// launcher so the agent owns the actual server and its exit/stop behavior.
pub(crate) fn launch(directory: &Path, encoded: &str) -> Result<ExitCode> {
    let connection = model::connection(unpack(encoded)?, "workspace MCP launch", Origin::Private)?;
    let Connection::Stdio(stdio) = connection else {
        anyhow::bail!("Workspace MCP launch requires a stdio server");
    };
    ensure!(
        stdio.uses_workspace_ports(),
        "Workspace MCP launch requires a Hub port reference"
    );
    let mut command = stdio_command(directory, &stdio)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        crate::interface::trace::finish();
        Err(command.exec()).context("Cannot launch workspace MCP server")
    }
    #[cfg(not(unix))]
    {
        let _ = &mut command;
        anyhow::bail!("Workspace MCP stdio launch requires a Unix host");
    }
}

/// Build the launch from the selected directory. Port-bound launches resolve
/// and verify the owning checkout before substituting its live Hub ports.
pub(crate) fn stdio_command(directory: &Path, stdio: &model::Stdio) -> Result<Command> {
    let checkout = stdio
        .uses_workspace_ports()
        .then(|| Checkout::open(directory))
        .transpose()?;
    if let Some(checkout) = &checkout {
        checkout.verify()?;
    }
    let root = checkout
        .as_ref()
        .map_or(directory, |checkout| checkout.binding.checkout.as_path());
    let mut command = Command::new(&stdio.command);
    match &stdio.cwd {
        Cwd::Project => command.current_dir(root),
        Cwd::Relative(path) => {
            let resolved = root.join(path).canonicalize()?;
            ensure!(
                resolved.starts_with(root),
                "MCP working directory leaves the checkout"
            );
            command.current_dir(resolved)
        }
        Cwd::Absolute(path) => command.current_dir(path),
    };
    let mut endpoints = None;
    let mut port = |reference: &PortReference| {
        let checkout = checkout.as_ref().expect("port-bound launch");
        let resolved = if checkout.binding.workspace.is_none()
            && let Some(port) = reference.fallback_port
        {
            port
        } else {
            let endpoints = match &mut endpoints {
                Some(endpoints) => endpoints,
                empty @ None => empty.insert(checkout.endpoints()?),
            };
            verified_port(reference, endpoints)?
        };
        render_port(reference, resolved)
    };
    for arg in &stdio.args {
        match arg {
            Argument::Literal(text) if text == "{project}" => command.arg(root),
            Argument::Literal(text) => command.arg(text),
            Argument::Port(reference) => command.arg(port(reference)?),
        };
    }
    if !stdio.inherit_env {
        command.env_clear();
    }
    for (name, value) in &stdio.env {
        match value {
            EnvValue::Literal(text) => command.env(name, text),
            EnvValue::Reference(reference) => {
                let inherited = std::env::var_os(&reference.from_env).with_context(|| {
                    format!(
                        "MCP environment reference {} is missing",
                        reference.from_env
                    )
                })?;
                command.env(name, inherited)
            }
            EnvValue::Port(reference) => command.env(name, port(reference)?),
        };
    }
    Ok(command)
}

fn verified_port(reference: &PortReference, endpoints: &Value) -> Result<u16> {
    endpoints["ports"][&reference.from_hub_port]
        .as_str()
        .and_then(|endpoint| endpoint.strip_prefix("127.0.0.1:"))
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .with_context(|| {
            format!(
                "Hub port {} is unavailable; inspect hub process url",
                reference.from_hub_port
            )
        })
}

fn render_port(reference: &PortReference, port: u16) -> Result<String> {
    let value = port.to_string();
    if let Some(name) = &reference.template_from_env {
        let template = std::env::var(name)
            .with_context(|| format!("MCP port template {name} is missing or invalid"))?;
        ensure!(
            PortReference::valid_template(&template),
            "MCP port template {name} must contain exactly one {{port}}"
        );
        return Ok(template.replace("{port}", &value));
    }
    if let Some(template) = &reference.template {
        return Ok(template.replace("{port}", &value));
    }
    Ok(value)
}
