//! Outbound relay for one explicitly selected workspace and set of named routes.

mod private;
mod transport;
pub(super) use private::Private;

use anyhow::{Context as _, Result, bail, ensure};
use canonic_hub_proxy_protocol::{
    self as protocol, Attachment, Bytes, Completion, Delivery, Headers, Outcome, Poll,
};
use clap::Parser;
use std::{
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};
use ureq::{
    Agent,
    http::{Request, StatusCode, Uri, header},
};

use crate::{
    execution::routing::gateway::proxy::{self, Binding},
    workspaces::{self, Action, project},
};

const EDGE_WAIT: Duration = Duration::from_secs(6);
const UPSTREAM_WAIT: Duration = Duration::from_secs(3);
const RETRY_DELAY: Duration = Duration::from_secs(1);

#[derive(Parser)]
#[command(about = "Attach one Hub workspace to a seeded Hub Proxy gateway")]
struct Arguments {
    #[arg(long)]
    project: PathBuf,
    #[arg(long)]
    workspace: String,
    #[arg(long)]
    edge: Uri,
    #[arg(long)]
    project_id: String,
    #[arg(long)]
    grant: String,
    #[arg(long, required = true)]
    service: Vec<String>,
    #[arg(long)]
    token_file: PathBuf,
    #[arg(long)]
    root_ca: Option<PathBuf>,
}

struct Workspace {
    state: PathBuf,
    services: Vec<String>,
    attachment: Attachment,
}

struct Connector {
    local: Workspace,
    edge: Agent,
    origin: String,
    credential: header::HeaderValue,
}

pub(super) struct Registration {
    pub(super) state: PathBuf,
    pub(super) workspace_id: String,
    pub(super) edge: Uri,
    pub(super) project_id: String,
    pub(super) grant_id: String,
    pub(super) services: Vec<String>,
    pub(super) root_ca: Option<PathBuf>,
}

pub(super) fn connect(
    registration: &Registration,
    token: zeroize::Zeroizing<String>,
    private: Option<Private>,
) -> Result<()> {
    if let Some(private) = private {
        let (local, credential) = registration.prepare(&token)?;
        return private.run(
            &local,
            &registration.edge,
            registration.root_ca.as_deref(),
            credential,
        );
    }
    let connector = Connector::registered(&registration, &token)?;
    drop(token);
    connector.run()
}

pub(super) fn connect_until(
    registration: &Registration,
    token: zeroize::Zeroizing<String>,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    let connector = Connector::registered(&registration, &token)?;
    drop(token);
    connector.run_until(|| stop.load(std::sync::atomic::Ordering::Acquire))
}

/// Runs the foreground connector executable until interrupted or refused.
pub fn main() -> ExitCode {
    let result = Connector::open(Arguments::parse()).and_then(|connector| connector.run());
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!(
                "hub-proxy-connector: {}",
                crate::escape_controls(&format!("{error:#}"))
            );
            ExitCode::FAILURE
        }
    }
}

impl Connector {
    fn open(args: Arguments) -> Result<Self> {
        let location = project::locate(&args.project, true)?;
        let workspace_id = workspaces::select_id(&location.state, Some(&args.workspace))?;
        let token = zeroize::Zeroizing::new(std::fs::read_to_string(args.token_file)?);
        Self::registered(
            &Registration {
                state: location.state,
                workspace_id,
                edge: args.edge,
                project_id: args.project_id,
                grant_id: args.grant,
                services: args.service,
                root_ca: args.root_ca,
            },
            &token,
        )
    }
}

impl Registration {
    fn prepare<'a>(&self, token: &'a str) -> Result<(Workspace, &'a str)> {
        let authority = self
            .edge
            .authority()
            .context("select an HTTPS edge origin")?;
        ensure!(
            self.edge.scheme_str() == Some("https")
                && self.edge.path() == "/"
                && self.edge.query().is_none()
                && !authority.as_str().contains('@'),
            "select an HTTPS edge origin"
        );
        let trimmed = token.trim_end_matches(['\r', '\n']);
        ensure!(
            (32..=512).contains(&trimmed.len())
                && trimmed.bytes().all(|byte| byte.is_ascii_graphic()),
            "invalid connector credential"
        );
        let mut random = [0; 16];
        getrandom::fill(&mut random)
            .map_err(|_| anyhow::anyhow!("cannot create connector session"))?;
        Ok((
            Workspace {
                state: self.state.clone(),
                services: self.services.clone(),
                attachment: Attachment {
                    project_id: self.project_id.clone(),
                    workspace_id: self.workspace_id.clone(),
                    grant_id: self.grant_id.clone(),
                    session_id: format!("{:032x}", u128::from_be_bytes(random)),
                },
            },
            trimmed,
        ))
    }
}

impl Connector {
    fn registered(registration: &Registration, token: &str) -> Result<Self> {
        let (local, trimmed) = registration.prepare(token)?;
        let authority = registration
            .edge
            .authority()
            .context("missing edge origin")?;
        let bearer = zeroize::Zeroizing::new(format!("Bearer {trimmed}"));
        let mut credential = header::HeaderValue::from_str(&bearer)?;
        credential.set_sensitive(true);
        let edge = agent(EDGE_WAIT)
            .https_only(true)
            .tls_config(crate::integrations::tls::proxy(
                registration.root_ca.as_deref(),
            )?)
            .build()
            .new_agent();
        Ok(Self {
            local,
            edge,
            origin: format!("https://{authority}"),
            credential,
        })
    }

    fn run(&self) -> Result<()> {
        self.run_until(|| false)
    }

    fn run_until(&self, stopped: impl Fn() -> bool) -> Result<()> {
        while !stopped() {
            let ready = self
                .local
                .workspace_routes()
                .map_or_else(Vec::new, |routes| {
                    self.local
                        .services
                        .iter()
                        .filter(|service| route_binding(&routes, service).is_some())
                        .cloned()
                        .collect()
                });
            let poll = Poll::new(&self.local.attachment, ready);
            let Some(mut response) = self.post(protocol::POLL_PATH, &poll)? else {
                continue;
            };
            match response.status() {
                StatusCode::NO_CONTENT => {}
                StatusCode::OK => {
                    let payload = match response
                        .body_mut()
                        .with_config()
                        .limit(protocol::MAX_MESSAGE as u64)
                        .read_to_vec()
                    {
                        Ok(payload) => payload,
                        Err(error @ (ureq::Error::Io(_) | ureq::Error::Timeout(_))) => {
                            wait_after_edge_error(&error)?;
                            continue;
                        }
                        Err(error) => return Err(error.into()),
                    };
                    let delivery: Delivery = serde_json::from_slice(&payload)
                        .map_err(|_| anyhow::anyhow!("invalid edge delivery"))?;
                    let outcome = self.local.deliver(&delivery);
                    let completion = Completion {
                        attachment: self.local.attachment.clone(),
                        id: delivery.id,
                        outcome,
                    };
                    if let Some(response) = self.post(protocol::COMPLETE_PATH, &completion)? {
                        match response.status() {
                            StatusCode::NO_CONTENT | StatusCode::CONFLICT => {}
                            status if status.is_server_error() => std::thread::sleep(RETRY_DELAY),
                            status => bail!("edge refused delivery completion ({status})"),
                        }
                    }
                }
                status if status.is_server_error() || status == StatusCode::CONFLICT => {
                    std::thread::sleep(RETRY_DELAY);
                }
                status => bail!("edge refused connector attachment ({status})"),
            }
        }
        Ok(())
    }

    fn post(
        &self,
        path: &str,
        message: &impl serde::Serialize,
    ) -> Result<Option<ureq::http::Response<ureq::Body>>> {
        let request = Request::post(format!("{}{path}", self.origin))
            .header(header::AUTHORIZATION, self.credential.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(message)?)?;
        match self.edge.run(request) {
            Ok(response) => Ok(Some(response)),
            Err(error) => {
                wait_after_edge_error(&error)?;
                Ok(None)
            }
        }
    }
}

impl Workspace {
    fn deliver(&self, delivery: &Delivery) -> Outcome {
        if !self.services.contains(&delivery.service)
            || delivery.id.is_empty()
            || delivery.id.len() > 128
        {
            return Outcome::UpstreamFailure;
        }
        let wire = &delivery.request;
        let (Some(mut headers), Ok(delivery_id)) = (
            wire.validated_headers(),
            header::HeaderValue::from_str(&delivery.id),
        ) else {
            return Outcome::UpstreamFailure;
        };
        headers.insert(protocol::DELIVERY_ID_HEADER, delivery_id);
        let Some(binding) = self
            .workspace_routes()
            .and_then(|routes| route_binding(&routes, &delivery.service))
        else {
            return Outcome::Offline;
        };
        let deadline = Instant::now() + UPSTREAM_WAIT;
        let stream = match proxy::open(&self.state, &binding, deadline) {
            Ok(stream) => stream,
            Err(error) if error.code == "upstream_timeout" => return Outcome::Timeout,
            Err(error) if error.code == "upstream_unreachable" => return Outcome::UpstreamFailure,
            Err(_) => return Outcome::Offline,
        };
        let mut request = Request::builder()
            .method(wire.method.as_str())
            .uri(format!("http://127.0.0.1{}", wire.target));
        if let Some(destination) = request.headers_mut() {
            *destination = headers;
        }
        let Ok(request) = request.body(wire.body.0.as_slice()) else {
            return Outcome::UpstreamFailure;
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Outcome::Timeout;
        }
        let upstream = transport::agent(agent(remaining).max_idle_connections(0).build(), stream);
        let response = upstream.run(request).and_then(|mut response| {
            let body = response
                .body_mut()
                .with_config()
                .limit(protocol::MAX_BODY as u64)
                .read_to_vec()?;
            Ok(Outcome::Response {
                status: response.status().as_u16(),
                headers: Headers::capture(response.headers()),
                body: Bytes(body),
            })
        });
        match response {
            Ok(outcome) => outcome,
            Err(ureq::Error::Timeout(_)) => Outcome::Timeout,
            Err(_) => Outcome::UpstreamFailure,
        }
    }

    fn workspace_routes(&self) -> Option<serde_json::Value> {
        let urls = workspaces::request(
            &self.state,
            Action::Urls {
                workspace: self.attachment.workspace_id.clone(),
            },
            false,
        )
        .ok()?;
        (urls["workspace_id"] == self.attachment.workspace_id).then_some(urls)
    }
}

fn route_binding(urls: &serde_json::Value, service: &str) -> Option<Binding> {
    let route = &urls["routes"][service];
    if route["state"] != "published" {
        return None;
    }
    Some(Binding {
        workspace: urls["workspace_id"].as_str()?.into(),
        host: route["host"].as_str()?.into(),
        generation: route["generation_id"].as_str()?.into(),
    })
}

fn wait_after_edge_error(error: &ureq::Error) -> Result<()> {
    let tls = match error {
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => true,
        // Rustls performs the handshake inside the first transport I/O.
        ureq::Error::Io(error) => error
            .get_ref()
            .is_some_and(<dyn std::error::Error + Send + Sync>::is::<rustls::Error>),
        _ => false,
    };
    ensure!(!tls, "edge TLS verification failed");
    std::thread::sleep(RETRY_DELAY);
    Ok(())
}

fn agent(timeout: Duration) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .tls_config(crate::integrations::tls::ureq().build())
}
