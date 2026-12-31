//! Plan a supervised server and read individual lines from its private pipe.
use super::{Arguments, Error};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    net::{IpAddr, SocketAddr},
    process::Command,
};
use url::{Host, Url};
mod registration;
mod startup;
pub use registration::{Registered, Registration};
pub use startup::{Pipe, Running, Startup};

pub(super) fn validate(text: &str) -> Result<Url, Error> {
    let url = Url::parse(text).map_err(|_| Error::Endpoint)?;
    if text.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        || !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Endpoint);
    }
    Ok(url)
}

/// The application approves the bind address and any browser origins.
/// Binding a public or wildcard address can expose the server externally.
pub struct Listener<'a> {
    pub bind: SocketAddr,
    pub cors: &'a [&'a str],
}

pub enum Notice {
    Listening(Url),
    Password(Password),
    Other,
}

/// Private to a server and the clients the application authorizes.
pub struct Password(String);

impl Password {
    /// # Errors
    /// Rejects blank and multiline credentials.
    pub fn new(value: String) -> Result<Self, Error> {
        if value.trim().is_empty() || value.contains(['\r', '\n', '\0']) {
            return Err(Error::Argument);
        }
        Ok(Self(value))
    }

    /// Set this only on the command for the chosen server or client.
    pub fn apply(&self, command: &mut Command) {
        command.env("OPENCODE_PASSWORD", &self.0);
    }

    /// Private header value for a direct request to the verified origin.
    /// Do not forward it across redirects.
    #[must_use]
    pub fn authorization(&self) -> String {
        let token = STANDARD.encode(format!("opencode:{}", self.0));
        format!("Basic {token}")
    }
}

impl Listener<'_> {
    /// # Errors
    /// Refuses credentials, query strings and paths in CORS origins.
    pub fn arguments(&self) -> Result<Arguments, Error> {
        let mut args = Arguments::default();
        args.words(&[
            "serve",
            "--hostname",
            &self.bind.ip().to_string(),
            "--port",
            &self.bind.port().to_string(),
        ]);
        for origin in self.cors {
            let url = validate(origin)?;
            if url.path() != "/" {
                return Err(Error::Endpoint);
            }
            args.words(&["--cors", &url.origin().ascii_serialization()]);
        }
        Ok(args)
    }

    /// Decode a complete private banner line. Only the specified address
    /// can establish readiness. With port zero the host accepts the assigned
    /// port. A banner does not establish the server identity.
    ///
    /// # Errors
    /// Refuses a different address, invalid password or malformed URL.
    pub fn notice(&self, line: &str) -> Result<Notice, Error> {
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(password) = line.strip_prefix("server password ") {
            return Password::new(password.into()).map(Notice::Password);
        }
        let Some(text) = line.strip_prefix("server listening on ") else {
            return Ok(Notice::Other);
        };
        let url = validate(text)?;
        let host = match url.host() {
            Some(Host::Ipv4(ip)) => IpAddr::V4(ip),
            Some(Host::Ipv6(ip)) => IpAddr::V6(ip),
            _ => return Err(Error::Endpoint),
        };
        let port = url.port_or_known_default().ok_or(Error::Endpoint)?;
        if url.scheme() != "http"
            || url.path() != "/"
            || host != self.bind.ip()
            || port == 0
            || (self.bind.port() != 0 && port != self.bind.port())
        {
            return Err(Error::Endpoint);
        }
        Ok(Notice::Listening(url))
    }
}
