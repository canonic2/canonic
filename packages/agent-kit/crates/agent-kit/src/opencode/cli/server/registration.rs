//! Explicit service registration. The host supplies the private record,
//! confirms the owner, and decides whether to reuse or replace a process.
use super::{Error, Password, validate};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

#[derive(Deserialize)]
struct Record {
    id: Option<String>,
    version: Option<String>,
    pid: u32,
    url: String,
    password: Option<String>,
}

/// Identity from a private local service registration. Verify independently
/// before sending any credential. Never stop a process based on a PID alone.
pub struct Registration {
    pub id: Option<String>,
    pub version: Option<String>,
    pub pid: u32,
    pub url: Url,
    password: Option<Password>,
}

/// A local service checked at one point in time. Revalidate the registration
/// and the listener on reconnect or before reusing saved credentials.
pub struct Registered {
    pub registration: Registration,
    pub info: Value,
}

impl Registered {
    #[must_use]
    pub fn password(&self) -> Option<&Password> {
        self.registration.password.as_ref()
    }
}

impl Registration {
    /// Parse a single host-bounded private record. No I/O is performed.
    ///
    /// # Errors
    /// Rejects malformed records, ambiguous identity and non-loopback origins.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > 65_536 {
            return Err(Error::Limit);
        }
        let record: Record = serde_json::from_slice(bytes).map_err(|_| Error::Output)?;
        let url = validate(&record.url)?;
        let local = match url.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
        if !local || url.path() != "/" || url.port_or_known_default() == Some(0) {
            return Err(Error::Endpoint);
        }
        if record.pid == 0
            || [&record.id, &record.version]
                .into_iter()
                .flatten()
                .any(|s| s.trim().is_empty() || s.chars().any(char::is_control))
        {
            return Err(Error::Output);
        }
        Ok(Self {
            id: record.id,
            version: record.version,
            pid: record.pid,
            url,
            password: record.password.map(Password::new).transpose()?,
        })
    }

    #[must_use]
    pub fn authenticated(&self) -> bool {
        self.password.is_some()
    }

    /// Look up one local service. No default path, retry, launch, stop or
    /// version policy is implied. Read a bounded, operator-owned record,
    /// approve the exact listening socket and process, then probe server
    /// info without redirects. The registration must remain unchanged.
    ///
    /// # Errors
    /// Rejects an unapproved service, an unavailable probe, a changed
    /// registration or disagreement between reported and recorded identity.
    pub fn discover(
        mut read: impl FnMut() -> Result<Option<Vec<u8>>, Error>,
        approve: impl FnOnce(&Self) -> bool,
        probe: impl FnOnce(&Url, Option<&Password>) -> Result<Value, Error>,
        accept: impl FnOnce(&Value) -> bool,
    ) -> Result<Option<Registered>, Error> {
        let Some(bytes) = read()? else {
            return Ok(None);
        };
        let registration = Self::parse(&bytes)?;
        if !approve(&registration) {
            return Err(Error::Endpoint);
        }
        let info = probe(&registration.url, registration.password.as_ref())?;
        let version = info["version"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(Error::Output)?;
        if info["pid"] != registration.pid
            || registration
                .version
                .as_ref()
                .is_some_and(|expected| expected != version)
            || !accept(&info)
            || read()?.as_ref() != Some(&bytes)
        {
            return Err(Error::Endpoint);
        }
        Ok(Some(Registered { registration, info }))
    }
}
