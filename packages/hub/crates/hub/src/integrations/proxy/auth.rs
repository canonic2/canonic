//! Native sign-in and issuer-scoped credentials for the Canonic controller.

use crate::{
    integrations::{
        mcp_auth::{
            Home, Overrides,
            oauth::{self, Authorization, Client, DevicePoll, Http, OAuthError, Pkce, Tokens},
            store::{self, CredentialStore, Secret},
        },
        mcp_config::native::open_browser,
    },
    interface::hash::digest,
};
use anyhow::{Context as _, Result, bail, ensure};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read as _, Write as _},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use ureq::tls::{Certificate, RootCerts};
use url::Url;
use zeroize::Zeroizing;

const CLIENT_ID: &str = "hub-cli";
const SCOPES: &[&str] = &["projects:read", "proxy:read", "proxy:write"];
const WAIT: Duration = Duration::from_secs(12);
const CALLBACK: &str = "/oauth/callback";
const CALLBACK_LIMIT: u64 = 8 * 1024;

pub(super) struct Controller {
    origin: String,
    url: Url,
    resource: String,
    pub(super) http: Http,
    storage: Arc<dyn CredentialStore>,
    credential: String,
    lock: PathBuf,
}

impl Controller {
    pub(super) fn open(origin: &str, ca: Option<&Path>) -> Result<Self> {
        let url = Url::parse(origin).context("invalid controller origin")?;
        let loopback = match url.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(host)) => host == "localhost",
            None => false,
        };
        ensure!(
            url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && (url.scheme() == "https" || (url.scheme() == "http" && loopback)),
            "select an HTTPS controller origin or a loopback HTTP origin"
        );
        let origin = url.origin().ascii_serialization();
        let credential = format!("hub-proxy-controller-{}", digest(origin.as_bytes()));
        let overrides = Overrides::from_environment();
        let home = Home::locate(&overrides)?;
        let directory = home.dir().join("state/proxy");
        home.private_dir(&directory)?;
        let lock = directory.join(format!("{credential}.lock"));
        let roots = match ca {
            Some(path) => RootCerts::from([Certificate::from_pem(&std::fs::read(path)?)?]),
            None => RootCerts::WebPki,
        };
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(WAIT))
            .max_redirects(0)
            .http_status_as_error(false)
            .tls_config(crate::integrations::tls::ureq().root_certs(roots).build())
            .build()
            .new_agent();
        Ok(Self {
            resource: format!("{origin}/api/v1"),
            origin,
            url,
            http: Http { agent },
            storage: store::select(overrides.credential_store.as_deref()),
            credential,
            lock,
        })
    }

    pub(super) fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }

    pub(super) fn login(&self, device: bool, show_url: bool) -> Result<()> {
        // The login itself is interactive. Serialize only the short publication
        // so existing credentials can still serve other commands meanwhile.
        let tokens = if device {
            self.device()?
        } else {
            self.browser(show_url)?
        };
        let _guard = self.credential_guard()?;
        self.save(&tokens)
    }

    pub(super) fn logout(&self) -> Result<bool> {
        let _guard = self.credential_guard()?;
        let Some(secret) = self.storage.read(&self.credential)? else {
            return Ok(false);
        };
        let (token, kind) = secret
            .refresh_token
            .as_ref()
            .map_or((secret.access_token.as_str(), "access_token"), |token| {
                (token.as_str(), "refresh_token")
            });
        oauth::revoke(
            &self.http,
            &self.authorization(),
            &client(String::new()),
            token,
            kind,
        )?;
        self.storage.delete(&self.credential)?;
        Ok(true)
    }

    pub(super) fn with_bearer<T>(
        &self,
        mut send: impl FnMut(&str) -> Result<(u16, T)>,
    ) -> Result<(u16, T)> {
        let secret = {
            let _guard = self.credential_guard()?;
            self.storage
                .read(&self.credential)?
                .context("run hub proxy login first")?
        };
        let result = send(&secret.access_token)?;
        if result.0 != 401 {
            return Ok(result);
        }
        let guard = self.credential_guard()?;
        let current = self
            .storage
            .read(&self.credential)?
            .context("run hub proxy login first")?;
        if current.access_token != secret.access_token {
            drop(guard);
            return send(&current.access_token);
        }
        let refresh = current
            .refresh_token
            .as_deref()
            .context("run hub proxy login again")?;
        let tokens = match oauth::refresh(
            &self.http,
            &self.authorization(),
            &client(String::new()),
            refresh,
            &self.resource,
        ) {
            Ok(tokens) => tokens,
            Err(error @ (OAuthError::OutcomeUnknown | OAuthError::Grant(_))) => {
                self.storage.delete(&self.credential)?;
                return Err(error.into());
            }
            Err(error) => return Err(error.into()),
        };
        let new_access = tokens.access_token.clone();
        if let Err(error) = self.save(&tokens) {
            let _ = self.storage.delete(&self.credential);
            return Err(error);
        }
        drop(guard);
        send(&new_access)
    }

    #[cfg(any(unix, test))]
    pub(super) fn connector_secret(
        &self,
        project: &str,
        workspace: &str,
        grant: &str,
    ) -> Result<Zeroizing<String>> {
        let _guard = self.credential_guard()?;
        let binding = digest(format!("{project}\n{workspace}\n{grant}").as_bytes());
        let key = format!("{}-connector-{binding}", self.credential);
        if let Some(secret) = self.storage.read(&key)? {
            return Ok(Zeroizing::new(secret.access_token.clone()));
        }
        let token = Zeroizing::new(oauth::random_state()?);
        self.storage.write(
            &key,
            &Secret {
                access_token: token.to_string(),
                refresh_token: None,
                client_secret: None,
            },
        )?;
        Ok(token)
    }

    fn browser(&self, show_url: bool) -> Result<Tokens> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let redirect = format!(
            "http://127.0.0.1:{}{CALLBACK}",
            listener.local_addr()?.port()
        );
        let client = client(redirect);
        let pkce = Pkce::new()?;
        let state = oauth::random_state()?;
        let authorization = self.authorization();
        let scopes: Vec<_> = SCOPES.iter().map(|scope| (*scope).to_owned()).collect();
        let url = oauth::authorization_url(
            &authorization,
            &client,
            &pkce,
            &state,
            &self.resource,
            &scopes,
        )?;
        // Only the authorization URL is displayed. The PKCE verifier and
        // return code stay private to this process.
        eprintln!("Open this address to sign in to Hub Proxy\n{url}");
        if !show_url {
            open_browser(&url)?;
        }
        let deadline = Instant::now() + Duration::from_mins(5);
        let code = wait_for_callback(&listener, &state, &self.origin, deadline)?;
        Ok(oauth::exchange(
            &self.http,
            &authorization,
            &client,
            &code,
            &pkce,
            &self.resource,
        )?)
    }

    fn device(&self) -> Result<Tokens> {
        let scopes = SCOPES.join(" ");
        let device = oauth::request_device(
            &self.http,
            &self.endpoint("/oauth/device_authorization"),
            CLIENT_ID,
            &scopes,
            &self.resource,
        )?;
        let verification =
            Url::parse(&device.verification_uri).context("invalid sign-in address")?;
        ensure!(
            verification.origin() == self.url.origin()
                && verification.path() == "/device"
                && verification.username().is_empty()
                && verification.password().is_none(),
            "unexpected device sign-in address"
        );
        ensure!(
            device.user_code.len() <= 32
                && device
                    .user_code
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte == b'-'),
            "invalid device user code"
        );
        eprintln!("Open {} and enter {}", verification, device.user_code);
        let deadline = Instant::now() + Duration::from_secs(device.expires_in);
        let mut interval = Duration::from_secs(device.interval);
        let authorization = self.authorization();
        let client = client(String::new());
        loop {
            if deadline.saturating_duration_since(Instant::now()) <= interval {
                bail!("device sign-in expired");
            }
            std::thread::sleep(interval);
            match oauth::poll_device(&self.http, &authorization, &client, &device)? {
                DevicePoll::Pending => {}
                DevicePoll::SlowDown => interval += Duration::from_secs(5),
                DevicePoll::Approved(tokens) => return Ok(tokens),
            }
        }
    }

    fn authorization(&self) -> Authorization {
        Authorization {
            issuer: self.origin.clone(),
            authorization_endpoint: self.endpoint("/oauth/authorize"),
            token_endpoint: self.endpoint("/oauth/token"),
            revocation_endpoint: Some(self.endpoint("/oauth/revoke")),
        }
    }

    fn save(&self, tokens: &Tokens) -> Result<()> {
        let refresh = tokens
            .refresh_token
            .as_deref()
            .context("controller omitted the refresh credential")?;
        let secret = Secret {
            access_token: tokens.access_token.to_string(),
            refresh_token: Some(refresh.clone()),
            client_secret: None,
        };
        if let Err(error) = self.storage.write(&self.credential, &secret) {
            // A rotating refresh token must never be replayed after an
            // unsuccessful local publication.
            let _ = self.storage.delete(&self.credential);
            return Err(error.into());
        }
        Ok(())
    }

    fn credential_guard(&self) -> Result<File> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW);
        }
        let file = options.open(&self.lock)?;
        ensure!(
            file.metadata()?.is_file(),
            "invalid Hub Proxy credential lock"
        );
        let deadline = Instant::now() + WAIT;
        loop {
            match fs2::FileExt::try_lock_exclusive(&file) {
                Ok(()) => return Ok(file),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        bail!("another Hub process is updating this login");
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

fn client(redirect_uri: String) -> Client {
    Client {
        client_id: CLIENT_ID.into(),
        client_secret: None,
        redirect_uri,
    }
}

fn wait_for_callback(
    listener: &TcpListener,
    state: &str,
    issuer: &str,
    deadline: Instant,
) -> Result<Zeroizing<String>> {
    let expected_host = format!("127.0.0.1:{}", listener.local_addr()?.port());
    loop {
        ensure!(Instant::now() < deadline, "browser sign-in expired");
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false)?;
                let timeout = Some(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_secs(2)),
                );
                stream.set_read_timeout(timeout)?;
                stream.set_write_timeout(timeout)?;
                match callback(&mut stream, &expected_host, state, issuer) {
                    Ok(Some(code)) => {
                        respond(&mut stream, true);
                        return Ok(code);
                    }
                    Ok(None) => {
                        respond(&mut stream, false);
                        bail!("browser sign-in was denied");
                    }
                    Err(_) => respond(&mut stream, false),
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn callback(
    stream: &mut TcpStream,
    host: &str,
    state: &str,
    issuer: &str,
) -> Result<Option<Zeroizing<String>>> {
    let mut read = BufReader::new(stream.take(CALLBACK_LIMIT + 1));
    let mut line = Zeroizing::new(String::new());
    read.read_line(&mut line)?;
    let request = line.trim_end_matches(['\r', '\n']);
    let target = request
        .strip_prefix("GET ")
        .and_then(|line| line.strip_suffix(" HTTP/1.1"))
        .filter(|target| target.starts_with("/oauth/callback?"))
        .context("invalid callback target")?;
    let mut query = url::form_urlencoded::parse(
        target
            .split_once('?')
            .context("missing callback query")?
            .1
            .as_bytes(),
    );
    let mut code = None;
    let mut error = false;
    let mut state_ok = false;
    let mut issuer_ok = false;
    let mut seen = std::collections::HashSet::new();
    for (key, value) in &mut query {
        ensure!(seen.insert(key.to_string()), "ambiguous callback");
        match key.as_ref() {
            "state" => state_ok = value == state,
            "iss" => issuer_ok = value == issuer,
            "code" => code = Some(Zeroizing::new(value.into_owned())),
            "error" => error = true,
            _ => {}
        }
    }
    ensure!(
        state_ok && issuer_ok && error != code.is_some(),
        "unbound callback"
    );
    let mut host_found = false;
    loop {
        line.clear();
        read.read_line(&mut line)?;
        if line.as_str() == "\r\n" {
            break;
        }
        ensure!(!line.is_empty(), "incomplete callback");
        let (name, value) = line.split_once(':').context("invalid callback header")?;
        if name.eq_ignore_ascii_case("host") {
            ensure!(
                !host_found && value.trim() == host,
                "unexpected callback host"
            );
            host_found = true;
        }
    }
    ensure!(host_found, "missing callback host");
    Ok(code)
}

fn respond(stream: &mut TcpStream, ok: bool) {
    let (status, message) = if ok {
        ("200 OK", "Sign-in received. Return to Hub.")
    } else {
        (
            "400 Bad Request",
            "Hub could not accept this sign-in response.",
        )
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{message}",
        message.len()
    );
}

#[cfg(test)]
mod tests {
    use super::{Controller, Duration, Http, Instant, TcpListener, TcpStream, wait_for_callback};
    use crate::integrations::mcp_auth::store::Memory;
    use std::io::{Read as _, Write as _};
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn connector_credentials_are_scoped_to_the_remote_project_and_local_workspace() {
        let home = tempfile::tempdir().unwrap();
        let origin = "https://controller.example.com";
        let controller = Controller {
            origin: origin.into(),
            url: url::Url::parse(origin).unwrap(),
            resource: origin.into(),
            http: Http::new(Duration::from_secs(2)),
            storage: Arc::new(Memory::default()),
            credential: "fixture-controller".into(),
            lock: home.path().join("fixture.lock"),
        };
        let credential = |project, workspace| {
            controller
                .connector_secret(project, workspace, "shared-id")
                .unwrap()
        };
        let first = credential("first-project", "first-workspace");
        let reused = first.as_str() == credential("first-project", "first-workspace").as_str();
        let project_scoped =
            first.as_str() != credential("second-project", "first-workspace").as_str();
        let workspace_scoped =
            first.as_str() != credential("first-project", "second-workspace").as_str();
        assert!(reused, "the same binding must reuse its credential");
        assert!(
            project_scoped,
            "each remote project needs its own credential"
        );
        assert!(
            workspace_scoped,
            "each local workspace needs its own credential"
        );
    }

    #[test]
    fn browser_callback_checks_its_binding_and_waits_for_the_request() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let host = address.to_string();
        let valid = "state=fixture&iss=https%3A%2F%2Fcontroller.example.com&code=ok";
        thread::scope(|scope| {
            let callback = scope.spawn(|| {
                wait_for_callback(
                    &listener,
                    "fixture",
                    "https://controller.example.com",
                    Instant::now() + Duration::from_secs(5),
                )
            });
            let request = |target_host: &str, query: &str, delayed: bool| {
                let mut stream = TcpStream::connect(address).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                if delayed {
                    thread::sleep(Duration::from_millis(75));
                }
                write!(
                    stream,
                    "GET /oauth/callback?{query} HTTP/1.1\r\nHost: {target_host}\r\n\r\n"
                )
                .unwrap();
                let mut response = String::new();
                stream.read_to_string(&mut response).unwrap();
                response
            };
            for (target_host, query) in [
                ("other.example.com", valid.to_owned()),
                (host.as_str(), valid.replace("state=fixture", "state=other")),
                (
                    host.as_str(),
                    valid.replace("controller.example.com", "other.example.com"),
                ),
                (host.as_str(), format!("{valid}&code=other")),
            ] {
                assert!(request(target_host, &query, false).starts_with("HTTP/1.1 400"));
            }
            assert!(request(&host, valid, true).starts_with("HTTP/1.1 200"));
            assert_eq!(callback.join().unwrap().unwrap().as_str(), "ok");
        });
    }
}
