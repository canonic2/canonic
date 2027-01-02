//! Named credentials and scoped, revocable access for trusted hosts.
//!
//! Keep the broker and grants inside the host. A caller asks the host to use an
//! alias. Only host code chooses the principal, approved destination and consumer.

pub mod browser;
pub mod remote;

use canonic_connection_kit_providers::{Host, Provider};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use url::Url;
use zeroize::Zeroizing;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid or duplicate binding")]
    Binding,
    #[error("credential access denied")]
    Denied,
    #[error("credential access expired")]
    Expired,
    #[error("credential source unavailable ({0})")]
    Provider(&'static str),
}

/// Password managers whose own interface or browser extension performs sign-in.
/// Hosts must implement the platform interaction and obtain any required consent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mediator {
    ApplePasswords,
    GooglePasswordManager,
    Roboform,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Credential {
    Value {
        source: Provider,
    },
    Login {
        username: Option<Provider>,
        password: Box<Provider>,
        otp: Option<Provider>,
    },
    Mediated {
        provider: Mediator,
    },
}

/// Exact, host-reviewed use of an alias. A login can never be exported as a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Use {
    Inject { recipient: String, input: String },
    SignIn { origin: String },
}

/// Borrowed only during dispatch to the trusted recipient.
pub enum Delivery<'a> {
    Value(&'a str),
    Login {
        username: Option<&'a str>,
        password: &'a str,
        otp: Option<&'a str>,
    },
    Mediated(Mediator),
}

struct Binding {
    credential: Credential,
    purpose: Use,
    active: AtomicBool,
}

/// Trusted session owner. Removing a binding invalidates all outstanding grants
/// for that binding, even if the same alias is rebound later.
pub struct Broker {
    host: Arc<dyn Host>,
    bindings: BTreeMap<String, Arc<Binding>>,
}

fn valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.contains(char::is_control)
}

fn valid_origin(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        url.origin().ascii_serialization() == value
            && (url.scheme() == "https"
                || (url.scheme() == "http"
                    && canonic_connection_kit_oauth::is_loopback(
                        url.host_str().unwrap_or_default(),
                    )))
    })
}

impl Broker {
    #[must_use]
    pub fn new(host: Arc<dyn Host>) -> Self {
        Self {
            host,
            bindings: BTreeMap::new(),
        }
    }

    /// Register configuration from a trusted source without touching a provider.
    /// # Errors
    /// Rejects duplicates, ambiguous destinations and unsupported uses.
    pub fn bind(&mut self, alias: &str, credential: Credential, purpose: Use) -> Result<(), Error> {
        let compatible = match (&credential, &purpose) {
            (Credential::Value { .. }, Use::Inject { recipient, input }) => {
                valid(recipient) && valid(input)
            }
            (Credential::Login { .. } | Credential::Mediated { .. }, Use::SignIn { origin }) => {
                valid_origin(origin)
            }
            _ => false,
        };
        if !compatible || !valid(alias) || self.bindings.contains_key(alias) {
            return Err(Error::Binding);
        }
        self.bindings.insert(
            alias.into(),
            Arc::new(Binding {
                credential,
                purpose,
                active: AtomicBool::new(true),
            }),
        );
        Ok(())
    }

    /// Grant one principal repeated use of a single binding until expiry.
    /// The host must authorize the principal and lifetime first.
    /// # Errors
    /// Refuses unknown aliases, empty principals and elapsed lifetimes.
    pub fn delegate(&self, alias: &str, principal: &str, expires: Instant) -> Result<Grant, Error> {
        let binding = self
            .bindings
            .get(alias)
            .filter(|_| valid(principal))
            .ok_or(Error::Denied)?;
        if expires <= Instant::now() {
            return Err(Error::Expired);
        }
        Ok(Grant {
            host: Arc::clone(&self.host),
            binding: Arc::clone(binding),
            principal: principal.into(),
            alias: alias.into(),
            expires,
            revoked: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn revoke(&mut self, alias: &str) {
        if let Some(binding) = self.bindings.remove(alias) {
            binding.active.store(false, Ordering::Release);
        }
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        for binding in self.bindings.values() {
            binding.active.store(false, Ordering::Release);
        }
    }
}

/// Cloneable only within the trusted application. All copies share revocation.
#[derive(Clone)]
pub struct Grant {
    host: Arc<dyn Host>,
    binding: Arc<Binding>,
    principal: String,
    alias: String,
    expires: Instant,
    revoked: Arc<AtomicBool>,
}

impl Grant {
    #[must_use]
    pub fn alias(&self) -> &str {
        &self.alias
    }

    #[must_use]
    pub fn purpose(&self) -> &Use {
        &self.binding.purpose
    }

    /// Whether an application can use the login callback for this grant.
    #[must_use]
    pub fn supplies_login(&self) -> bool {
        matches!(self.binding.credential, Credential::Login { .. })
    }

    pub fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }

    /// Check current authority without accessing the provider.
    /// # Errors
    /// Rejects revoked, expired, cross-principal and cross-destination use.
    pub fn check(&self, principal: &str, purpose: &Use) -> Result<(), Error> {
        if principal != self.principal || purpose != self.purpose() {
            return Err(Error::Denied);
        }
        self.live()
    }

    fn live(&self) -> Result<(), Error> {
        if self.revoked.load(Ordering::Acquire) || !self.binding.active.load(Ordering::Acquire) {
            return Err(Error::Denied);
        }
        if Instant::now() >= self.expires {
            return Err(Error::Expired);
        }
        Ok(())
    }

    /// Resolve current values on a blocking worker and pass them to trusted code.
    /// The callback is the dispatch boundary. Revocation cannot undo delivery.
    /// # Errors
    /// Refuses before provider I/O and again before handoff if authority lapses.
    /// A failed lookup never delivers partial credentials or falls back to another source.
    pub fn dispatch<R>(
        &self,
        principal: &str,
        purpose: &Use,
        deadline: Instant,
        deliver: impl FnOnce(Delivery<'_>) -> R,
    ) -> Result<R, Error> {
        let deadline = deadline.min(self.expires);
        let admit = || {
            self.check(principal, purpose)?;
            if Instant::now() >= deadline {
                return Err(Error::Expired);
            }
            Ok(())
        };
        let read = |provider: &Provider| {
            admit()?;
            provider
                .resolve(self.host.as_ref(), deadline)
                .map_err(|err| Error::Provider(err.code))
        };
        let field = |provider: &Provider| -> Result<Zeroizing<String>, Error> {
            let value = read(provider)?;
            if value.is_empty() || value.len() > 4096 {
                return Err(Error::Provider("secret_reference"));
            }
            Ok(value)
        };
        match &self.binding.credential {
            Credential::Value { source } => {
                let value = read(source)?;
                admit()?;
                Ok(deliver(Delivery::Value(&value)))
            }
            Credential::Login {
                username,
                password,
                otp,
            } => {
                let username = username.as_ref().map(field).transpose()?;
                let password = field(password)?;
                let otp = otp.as_ref().map(field).transpose()?;
                admit()?;
                Ok(deliver(Delivery::Login {
                    username: username.as_ref().map(|value| value.as_str()),
                    password: &password,
                    otp: otp.as_ref().map(|value| value.as_str()),
                }))
            }
            Credential::Mediated { provider } => {
                admit()?;
                Ok(deliver(Delivery::Mediated(*provider)))
            }
        }
    }
}

#[cfg(test)]
mod tests;
