//! Hub's native client for Canonic's project-scoped development proxy.

mod auth;
#[cfg(unix)]
pub(crate) mod connections;

use auth::Controller;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::path::PathBuf;
use ureq::http::{Method, Request, header};

use crate::{
    interface::cli::Cli,
    workspaces::{Error, Result},
};

const DEFAULT_CONTROLLER: &str = "https://app.canonic.sh";
const MAX_REPLY: u64 = 4 * 1024 * 1024;

/// Controller origin and trust settings for native Hub Proxy commands.
#[derive(Args, Clone, Debug)]
pub struct ControllerOptions {
    /// Controller origin. Loopback HTTP is supported for local development.
    #[arg(long, global = true, default_value = DEFAULT_CONTROLLER)]
    pub controller: String,
    /// Trust the specified private controller certificate authority.
    #[arg(long, global = true)]
    pub controller_ca: Option<PathBuf>,
}

/// Operations against the controller's project-level Hub Proxy API.
#[derive(Subcommand, Clone, Debug)]
pub enum ProxyCommand {
    /// Sign in using the browser or a headless device code.
    Login {
        #[command(flatten)]
        controller: ControllerOptions,
        /// Display an authorization code for a browser on another device.
        #[arg(long, conflicts_with = "show_url")]
        device: bool,
        /// Display the browser address and wait on the loopback callback.
        #[arg(long)]
        show_url: bool,
    },
    /// Revoke the controller authorization and delete its saved credentials.
    Logout {
        #[command(flatten)]
        controller: ControllerOptions,
    },
    /// List projects accessible to the signed-in user.
    Projects {
        #[command(flatten)]
        controller: ControllerOptions,
    },
    /// Show the selected project's gateway, endpoints and connectors.
    Status(Selection),
    /// List recent redacted delivery records.
    Deliveries {
        #[command(flatten)]
        selection: Selection,
        /// Filter by delivery ID, method, path, endpoint or result.
        #[arg(long)]
        query: Option<String>,
    },
    /// Manage a project's public endpoints.
    Endpoint {
        #[command(flatten)]
        selection: Selection,
        #[command(subcommand)]
        command: EndpointCommand,
    },
    /// Manage exact method and path matches and their connector assignment.
    Route {
        #[command(flatten)]
        selection: Selection,
        #[command(subcommand)]
        command: RouteCommand,
    },
    /// Permanently revoke a connector grant using its current revision.
    Revoke {
        #[command(flatten)]
        selection: Selection,
        id: String,
        #[arg(long)]
        revision: u64,
    },
    /// Enroll and run an outbound connector for an explicit local workspace.
    #[cfg(unix)]
    Connect {
        #[command(flatten)]
        selection: Selection,
        #[command(flatten)]
        connector: ConnectorOptions,
    },
}

/// The remote project selected independently of Hub's local project.
#[derive(Args, Clone, Debug)]
pub struct Selection {
    #[command(flatten)]
    pub controller: ControllerOptions,
    /// Controller project ID from `hub proxy projects`.
    #[arg(long)]
    pub remote_project: String,
}

/// Endpoint lifecycle operations.
#[derive(Subcommand, Clone, Debug)]
pub enum EndpointCommand {
    /// Create a named endpoint with a reserved route.
    Create {
        #[arg(long)]
        name: String,
        #[arg(long)]
        method: String,
        #[arg(long)]
        path: String,
        #[arg(long)]
        request_id: String,
    },
    /// Change the display name, using the current endpoint revision.
    Rename {
        id: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        revision: u64,
    },
    /// Pause forwarding for every route under the selected endpoint.
    Pause {
        id: String,
        #[arg(long)]
        revision: u64,
    },
    /// Resume the endpoint while preserving each route's pause setting.
    Resume {
        id: String,
        #[arg(long)]
        revision: u64,
    },
    /// Delete an endpoint and all of its routes.
    Delete {
        id: String,
        #[arg(long)]
        revision: u64,
    },
}

/// Route lifecycle operations.
#[derive(Subcommand, Clone, Debug)]
pub enum RouteCommand {
    /// Reserve another exact method and path under an endpoint.
    Create {
        endpoint: String,
        #[arg(long)]
        method: String,
        #[arg(long)]
        path: String,
        #[arg(long)]
        request_id: String,
    },
    /// Update a route's connector assignment, service or enabled state.
    Update(RouteUpdate),
    /// Delete a route using its current revision.
    Delete {
        id: String,
        #[arg(long)]
        revision: u64,
    },
}

/// A revisioned route edit.
#[derive(Args, Clone, Debug)]
pub struct RouteUpdate {
    pub id: String,
    #[arg(long)]
    pub revision: u64,
    /// Connector grant ID to assign.
    #[arg(long, conflicts_with = "unassign")]
    pub connector: Option<String>,
    /// Remove the current assignment.
    #[arg(long)]
    pub unassign: bool,
    /// Select a named service from the connector's allowed service list.
    #[arg(long)]
    pub service: Option<String>,
    /// Set false to pause or true to resume the route.
    #[arg(long)]
    pub enabled: Option<bool>,
}

/// Explicit local binding and enrollment options.
#[cfg(unix)]
#[derive(Args, Clone, Debug)]
pub struct ConnectorOptions {
    /// Local Hub workspace ID or name. Never inferred from the remote project.
    #[arg(short = 'w', long)]
    workspace: String,
    /// Allowed named Hub route. Repeat to allow several.
    #[arg(long, required = true)]
    service: Vec<String>,
    /// Default service when a controller route specifies only the connector.
    #[arg(long)]
    default_service: Option<String>,
    /// Select an existing grant or create a replacement ID after revocation.
    #[arg(long)]
    grant: Option<String>,
    /// Current grant revision when editing the enrolled services.
    #[arg(long)]
    grant_revision: Option<u64>,
    /// Trust this private CA for the connector's edge.
    #[arg(long)]
    edge_ca: Option<PathBuf>,
    /// Use a local HTTPS identity and exact route, with no HTTP relay fallback.
    #[arg(long)]
    private_config: Option<PathBuf>,
}

pub(crate) fn run(cli: &Cli, command: &ProxyCommand) -> Result<Value> {
    if let ProxyCommand::Login {
        controller,
        device,
        show_url,
    } = command
    {
        open(controller)?
            .login(*device, *show_url)
            .map_err(|error| local(&error))?;
        return Ok(json!({"logged_in":true}));
    }
    if let ProxyCommand::Logout { controller } = command {
        return open(controller)?
            .logout()
            .map(|revoked| json!({"logged_out":revoked}))
            .map_err(|error| local(&error));
    }
    if let ProxyCommand::Projects { controller } = command {
        return call(&open(controller)?, &Method::GET, "/api/v1/projects", None);
    }
    #[cfg_attr(
        not(unix),
        expect(clippy::manual_let_else, reason = "the Unix arm list includes Connect")
    )]
    let selection = match command {
        ProxyCommand::Status(selection)
        | ProxyCommand::Deliveries { selection, .. }
        | ProxyCommand::Endpoint { selection, .. }
        | ProxyCommand::Route { selection, .. }
        | ProxyCommand::Revoke { selection, .. } => selection,
        #[cfg(unix)]
        ProxyCommand::Connect { selection, .. } => selection,
        _ => unreachable!("login, logout and projects handled above"),
    };
    #[cfg(not(unix))]
    let _ = cli;
    let client = open(&selection.controller)?;
    let root = format!("/api/v1/projects/{}/proxy", id(&selection.remote_project)?);
    let (method, path, body) = match command {
        ProxyCommand::Status(_) => (Method::GET, root, None),
        ProxyCommand::Deliveries { query, .. } => {
            let mut path = format!("{root}/deliveries");
            if let Some(query) = query {
                use std::fmt::Write as _;
                let query = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("q", query)
                    .finish();
                write!(path, "?{query}").expect("String can be written");
            }
            (Method::GET, path, None)
        }
        ProxyCommand::Endpoint { command, .. } => endpoint(&root, command)?,
        ProxyCommand::Route { command, .. } => route(&root, command)?,
        ProxyCommand::Revoke {
            id: grant,
            revision,
            ..
        } => (
            Method::DELETE,
            format!("{root}/connectors/{}", id(grant)?),
            Some(json!({"revision": revision})),
        ),
        #[cfg(unix)]
        ProxyCommand::Connect { connector, .. } => {
            return connect(cli, &client, selection, &root, connector);
        }
        _ => unreachable!("command has a remote project"),
    };
    call(&client, &method, &path, body.as_ref())
}

fn endpoint(root: &str, command: &EndpointCommand) -> Result<(Method, String, Option<Value>)> {
    Ok(match command {
        EndpointCommand::Create {
            name,
            method,
            path,
            request_id,
        } => (
            Method::POST,
            format!("{root}/endpoints"),
            Some(json!({"name":name,"method":method,"path":path,"requestId":request_id})),
        ),
        EndpointCommand::Rename {
            id: endpoint,
            name,
            revision,
        } => (
            Method::PATCH,
            format!("{root}/endpoints/{}", id(endpoint)?),
            Some(json!({"name":name,"revision":revision})),
        ),
        EndpointCommand::Delete {
            id: endpoint,
            revision,
        } => (
            Method::DELETE,
            format!("{root}/endpoints/{}", id(endpoint)?),
            Some(json!({"revision":revision})),
        ),
        EndpointCommand::Pause {
            id: endpoint,
            revision,
        }
        | EndpointCommand::Resume {
            id: endpoint,
            revision,
        } => (
            Method::PATCH,
            format!("{root}/endpoints/{}", id(endpoint)?),
            Some(
                json!({"revision":revision,"enabled":matches!(command, EndpointCommand::Resume { .. })}),
            ),
        ),
    })
}

fn route(root: &str, command: &RouteCommand) -> Result<(Method, String, Option<Value>)> {
    Ok(match command {
        RouteCommand::Create {
            endpoint,
            method,
            path,
            request_id,
        } => (
            Method::POST,
            format!("{root}/endpoints/{}/routes", id(endpoint)?),
            Some(json!({"method":method,"path":path,"requestId":request_id})),
        ),
        RouteCommand::Update(update) => (
            Method::PATCH,
            format!("{root}/routes/{}", id(&update.id)?),
            Some(update.body()?),
        ),
        RouteCommand::Delete {
            id: route,
            revision,
        } => (
            Method::DELETE,
            format!("{root}/routes/{}", id(route)?),
            Some(json!({"revision":revision})),
        ),
    })
}

impl RouteUpdate {
    fn body(&self) -> Result<Value> {
        if self.connector.is_some() && self.unassign {
            return Err(Error::new(
                "proxy_invocation",
                "choose a connector or unassign",
            ));
        }
        let mut body = json!({"revision":self.revision});
        if let Some(connector) = &self.connector {
            body["connectorId"] = json!(id(connector)?);
        }
        if self.unassign {
            body["connectorId"] = Value::Null;
        }
        if let Some(service) = &self.service {
            body["service"] = json!(id(service)?);
        }
        if let Some(enabled) = self.enabled {
            body["enabled"] = json!(enabled);
        }
        Ok(body)
    }
}

#[cfg(unix)]
fn connect(
    cli: &Cli,
    client: &Controller,
    selection: &Selection,
    root: &str,
    options: &ConnectorOptions,
) -> Result<Value> {
    let private = options
        .private_config
        .as_deref()
        .map(|path| super::proxy_connector::Private::load(path, &options.service))
        .transpose()
        .map_err(|error| local(&error))?;
    let (registration, token) = registration(cli, client, selection, root, options)?;
    super::proxy_connector::connect(&registration, token, private)
        .map_err(|error| local(&error))?;
    Ok(json!({"connected":false}))
}

#[cfg(unix)]
fn registration(
    cli: &Cli,
    client: &Controller,
    selection: &Selection,
    root: &str,
    options: &ConnectorOptions,
) -> Result<(
    super::proxy_connector::Registration,
    zeroize::Zeroizing<String>,
)> {
    use crate::{
        integrations::proxy_connector::Registration,
        interface::hash::digest,
        workspaces::{self, project},
    };
    if options.private_config.is_none() && client.endpoint("") == DEFAULT_CONTROLLER {
        return Err(Error::new(
            "private_config_required",
            "start the hosted connector in a terminal with hub proxy connect --private-config FILE",
        ));
    }
    let location = project::locate(&cli.root, cli.root_explicit)?;
    let workspace = workspaces::select_id(&location.state, Some(&options.workspace))?;
    let grant = if let Some(grant) = &options.grant {
        id(grant)?.to_owned()
    } else {
        let identity = format!(
            "{}\n{}\n{workspace}",
            client.endpoint(""),
            selection.remote_project
        );
        format!("gr_{}", &digest(identity.as_bytes())[..24])
    };
    let Some(default) = options
        .default_service
        .as_ref()
        .or_else(|| options.service.first())
    else {
        return Err(Error::new(
            "proxy_invocation",
            "select at least one named Hub route",
        ));
    };
    if !options.service.contains(default) || options.service.iter().any(|name| id(name).is_err()) {
        return Err(Error::new(
            "proxy_invocation",
            "the default must be an allowed named Hub route",
        ));
    }
    let token = client
        .connector_secret(&selection.remote_project, &workspace, &grant)
        .map_err(|error| local(&error))?;
    let body = enrollment_body(&workspace, &digest(token.as_bytes()), default, options);
    let enrolled = call(
        client,
        &Method::PUT,
        &format!("{root}/connectors/{grant}"),
        Some(&body),
    )?;
    if enrolled["grant"]["id"] != grant || enrolled["grant"]["workspace_id"] != workspace {
        return Err(Error::new(
            "proxy_protocol",
            "controller returned a different workspace grant",
        ));
    }
    let edge = enrolled["edgeUrl"]
        .as_str()
        .and_then(|url| url.parse().ok())
        .ok_or_else(|| {
            Error::new(
                "proxy_protocol",
                "controller omitted the HTTPS connector origin",
            )
        })?;
    Ok((
        Registration {
            state: location.state,
            workspace_id: workspace,
            edge,
            project_id: selection.remote_project.clone(),
            grant_id: grant,
            services: options.service.clone(),
            root_ca: options.edge_ca.clone(),
        },
        token,
    ))
}

#[cfg(unix)]
fn enrollment_body(
    workspace: &str,
    token_sha256: &str,
    default: &str,
    options: &ConnectorOptions,
) -> Value {
    let mut body = json!({
        "workspace_id": workspace,
        "token_sha256": token_sha256, "services": options.service, "default_service": default,
    });
    if options.private_config.is_none() {
        body["workspace_label"] = json!(options.workspace);
    }
    if let Some(revision) = options.grant_revision {
        body["revision"] = json!(revision);
    }
    body
}

#[cfg(all(test, unix))]
mod tests {
    use super::{ConnectorOptions, enrollment_body};

    #[test]
    fn proxy_mcp_mutations_reuse_revisioned_cli_requests() {
        use super::*;
        let args = json!({"remote_project":"project", "endpoint_id":"endpoint", "route_id":"route",
            "connector_id":"grant", "revision":7,"name":"Events", "method":"POST", "path":"/events", "request_id":"retry-1"});
        for name in [
            "proxy_endpoint_create",
            "proxy_endpoint_rename",
            "proxy_endpoint_pause",
            "proxy_endpoint_resume",
            "proxy_endpoint_delete",
            "proxy_route_create",
            "proxy_route_delete",
            "proxy_connector_revoke",
            "proxy_logout",
        ] {
            assert!(tool(name, &args).is_some(), "{name}");
        }
        let Some(ProxyCommand::Endpoint { command, .. }) = tool("proxy_endpoint_create", &args)
        else {
            panic!("endpoint command")
        };
        let (method, path, body) = endpoint("/proxy", &command).unwrap();
        assert_eq!(method, Method::POST);
        assert_eq!(path, "/proxy/endpoints");
        assert_eq!(body.unwrap()["requestId"], "retry-1");
        let Some(ProxyCommand::Route { command, .. }) = tool("proxy_route_delete", &args) else {
            panic!("route command")
        };
        let (method, path, body) = route("/proxy", &command).unwrap();
        assert_eq!(method, Method::DELETE);
        assert_eq!(path, "/proxy/routes/route");
        assert_eq!(body.unwrap()["revision"], 7);
    }

    #[test]
    fn proxy_enrollment_omits_an_unspecified_revision() {
        let mut options = ConnectorOptions {
            workspace: "acme".into(),
            service: vec!["web".into()],
            default_service: None,
            grant: None,
            grant_revision: None,
            edge_ca: None,
            private_config: None,
        };
        let body = enrollment_body("workspace-id", "digest", "web", &options);
        assert_eq!(body["workspace_id"], "workspace-id");
        assert!(body.get("revision").is_none());
        options.grant_revision = Some(3);
        let body = enrollment_body("workspace-id", "digest", "web", &options);
        assert_eq!(body["revision"], 3);
        options.private_config = Some("private.json".into());
        let private = enrollment_body("workspace-id", "digest", "web", &options);
        assert_eq!(
            private,
            serde_json::json!({
                "workspace_id":"workspace-id", "token_sha256":"digest",
                "services":["web"], "default_service":"web", "revision":3
            })
        );
    }
}

fn open(options: &ControllerOptions) -> Result<Controller> {
    Controller::open(&options.controller, options.controller_ca.as_deref())
        .map_err(|error| local(&error))
}

fn call(client: &Controller, method: &Method, path: &str, body: Option<&Value>) -> Result<Value> {
    let (status, value) = client
        .with_bearer(|token| {
            let bearer = zeroize::Zeroizing::new(format!("Bearer {token}"));
            let mut credential = header::HeaderValue::from_str(&bearer)
                .map_err(|_| anyhow::anyhow!("invalid access credential"))?;
            credential.set_sensitive(true);
            let mut request = Request::builder()
                .method(method.clone())
                .uri(client.endpoint(path))
                .header(header::AUTHORIZATION, credential)
                .header(header::ACCEPT, "application/json");
            let bytes = if let Some(body) = body {
                request = request.header(header::CONTENT_TYPE, "application/json");
                serde_json::to_vec(body)?
            } else {
                Vec::new()
            };
            let mut response = client
                .http
                .agent()
                .run(request.body(bytes)?)
                .map_err(|_| anyhow::anyhow!("could not reach the configured controller"))?;
            let status = response.status().as_u16();
            let data = response
                .body_mut()
                .with_config()
                .limit(MAX_REPLY)
                .read_to_vec()
                .map_err(|_| anyhow::anyhow!("controller response unavailable or too large"))?;
            let value = if data.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&data).unwrap_or(Value::Null)
            };
            Ok((status, value))
        })
        .map_err(|error| local(&error))?;
    match status {
        204 => Ok(json!({"deleted":true})),
        200..=299 if !value.is_null() => Ok(value),
        _ => {
            let code = value["error"]["code"]
                .as_str()
                .filter(|code| {
                    !code.is_empty()
                        && code.len() <= 96
                        && code.bytes().all(|byte| {
                            byte.is_ascii_lowercase() || byte == b'_' || byte.is_ascii_digit()
                        })
                })
                .unwrap_or("proxy_response");
            let mut error = Error::new(code, format!("Controller returned HTTP {status}"));
            if let Some(current) = value.get("current") {
                error.context.insert("current".into(), current.clone());
            }
            Err(error)
        }
    }
}

fn id(value: &str) -> Result<&str> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(Error::new(
            "proxy_invocation",
            "select a valid project or proxy resource ID",
        ));
    }
    Ok(value)
}

fn local(error: &anyhow::Error) -> Error {
    Error::new("proxy_client", format!("{error:#}"))
}

pub(crate) fn tool(name: &str, arguments: &Value) -> Option<ProxyCommand> {
    let text = |key: &str| arguments[key].as_str().map(str::to_owned);
    let controller = ControllerOptions {
        controller: text("controller").unwrap_or_else(|| DEFAULT_CONTROLLER.to_owned()),
        controller_ca: text("controller_ca").map(PathBuf::from),
    };
    if name == "proxy_projects" {
        return Some(ProxyCommand::Projects { controller });
    }
    if name == "proxy_logout" {
        return Some(ProxyCommand::Logout { controller });
    }
    let selection = Selection {
        controller,
        remote_project: text("remote_project")?,
    };
    match name {
        "proxy_status" => Some(ProxyCommand::Status(selection)),
        "proxy_deliveries" => Some(ProxyCommand::Deliveries {
            selection,
            query: text("query"),
        }),
        "proxy_route_update" => Some(ProxyCommand::Route {
            selection,
            command: RouteCommand::Update(RouteUpdate {
                id: text("route_id")?,
                revision: arguments["revision"].as_u64()?,
                connector: text("connector"),
                unassign: arguments["unassign"].as_bool().unwrap_or(false),
                service: text("service"),
                enabled: arguments["enabled"].as_bool(),
            }),
        }),
        "proxy_endpoint_create" => Some(ProxyCommand::Endpoint {
            selection,
            command: EndpointCommand::Create {
                name: text("name")?,
                method: text("method")?,
                path: text("path")?,
                request_id: text("request_id")?,
            },
        }),
        "proxy_endpoint_rename" => Some(ProxyCommand::Endpoint {
            selection,
            command: EndpointCommand::Rename {
                id: text("endpoint_id")?,
                name: text("name")?,
                revision: arguments["revision"].as_u64()?,
            },
        }),
        "proxy_endpoint_pause" | "proxy_endpoint_resume" | "proxy_endpoint_delete" => {
            let id = text("endpoint_id")?;
            let revision = arguments["revision"].as_u64()?;
            let command = match name {
                "proxy_endpoint_pause" => EndpointCommand::Pause { id, revision },
                "proxy_endpoint_resume" => EndpointCommand::Resume { id, revision },
                _ => EndpointCommand::Delete { id, revision },
            };
            Some(ProxyCommand::Endpoint { selection, command })
        }
        "proxy_route_create" => Some(ProxyCommand::Route {
            selection,
            command: RouteCommand::Create {
                endpoint: text("endpoint_id")?,
                method: text("method")?,
                path: text("path")?,
                request_id: text("request_id")?,
            },
        }),
        "proxy_route_delete" => Some(ProxyCommand::Route {
            selection,
            command: RouteCommand::Delete {
                id: text("route_id")?,
                revision: arguments["revision"].as_u64()?,
            },
        }),
        "proxy_connector_revoke" => Some(ProxyCommand::Revoke {
            selection,
            id: text("connector_id")?,
            revision: arguments["revision"].as_u64()?,
        }),
        _ => None,
    }
}
