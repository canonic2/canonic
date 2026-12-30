//! Resolve the v2 MCP settings for one server. No path expansion,
//! credential discovery or command launch is implicit.
use super::Error;
use crate::opencode::{
    config::watch::{Live, Revision},
    policy::Action,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub enum Mode {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "legacy")]
    Legacy,
    #[serde(rename = "2026-07-28")]
    Discover,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    pub startup: Duration,
    pub catalog: Duration,
    pub execution: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            startup: Duration::from_secs(30),
            catalog: Duration::from_secs(30),
            execution: Duration::from_hours(12),
        }
    }
}

impl Timeouts {
    pub(super) fn apply(mut self, overrides: Option<&Value>) -> Result<Self, Error> {
        if let Some(fields) = overrides {
            for (key, value) in fields.as_object().ok_or(Error::Settings)? {
                let Some(ms @ 1..=9_007_199_254_740_991) = value.as_u64() else {
                    return Err(Error::Settings);
                };
                let slot = match key.as_str() {
                    "startup" => &mut self.startup,
                    "catalog" => &mut self.catalog,
                    "execution" => &mut self.execution,
                    _ => return Err(Error::Settings),
                };
                *slot = Duration::from_millis(ms);
            }
        }
        Ok(self)
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Endpoint {
    Local {
        command: Vec<String>,
        #[serde(default)]
        cwd: PathBuf,
        #[serde(default)]
        environment: BTreeMap<String, String>,
    },
    Remote {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default)]
        oauth: Value,
        identity: Option<String>,
    },
}

impl Endpoint {
    fn resolve(
        &mut self,
        directory: impl FnOnce(Option<&Path>) -> Option<PathBuf>,
    ) -> Result<(), Error> {
        match self {
            Self::Local {
                command,
                cwd,
                environment,
            } => {
                if command.first().is_none_or(|s| s.trim().is_empty())
                    || command.iter().any(|part| part.contains('\0'))
                    || environment.iter().any(|(key, value)| {
                        key.is_empty() || key.contains(['=', '\0']) || value.contains('\0')
                    })
                {
                    return Err(Error::Settings);
                }
                let resolved = directory((!cwd.as_os_str().is_empty()).then_some(cwd.as_path()))
                    .filter(|path| path.is_absolute())
                    .ok_or(Error::Settings)?;
                *cwd = resolved;
            }
            Self::Remote {
                url,
                headers,
                oauth,
                identity,
            } => {
                let endpoint = Url::parse(url).map_err(|_| Error::Settings)?;
                if !matches!(endpoint.scheme(), "http" | "https")
                    || endpoint.host().is_none()
                    || endpoint.fragment().is_some()
                    || !endpoint.username().is_empty()
                    || endpoint.password().is_some()
                    || !(oauth.is_null() || oauth.is_object() || *oauth == false)
                    || identity.as_ref().is_some_and(|id| id.trim().is_empty())
                {
                    return Err(Error::Settings);
                }
                for (key, value) in std::mem::take(headers) {
                    if key.is_empty()
                        || !key.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_\x60|~".contains(&b)
                        })
                        || value.contains(['\r', '\n', '\0'])
                        || headers.insert(key.to_ascii_lowercase(), value).is_some()
                    {
                        return Err(Error::Settings);
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Plan {
    pub(super) revision: Option<Revision>,
    pub(super) name: String,
    pub(super) endpoint: Endpoint,
    pub(super) dial: Option<String>,
    pub timeouts: Timeouts,
    pub mode: Mode,
    pub pool: bool,
    pub disabled: bool,
    pub codemode: bool,
}

impl Plan {
    /// Names available for configuration review, including disabled entries.
    /// Absent server maps supply no names. Resolve a plan again
    /// before use and check its admission separately.
    pub fn visible(live: &Live) -> impl Iterator<Item = &str> {
        live.settings().into_iter().flat_map(|settings| {
            settings.values()["mcp"]["servers"]
                .as_object()
                .into_iter()
                .flat_map(serde_json::Map::keys)
                .map(String::as_str)
                .filter(move |name| !settings.policies().blocked(Action::Mcp, name))
        })
    }

    /// Resolve from the latest published settings. Check administrative
    /// policy before directory lookup. Reloading or dropping the settings
    /// retires all plans and leases bound to this revision. This does not
    /// grant permission to connect, execute a tool or read a credential.
    ///
    /// # Errors
    /// Rejects unavailable settings, denied servers and invalid endpoints.
    pub fn from_live(
        live: &Live,
        name: &str,
        directory: impl FnOnce(Option<&Path>) -> Option<PathBuf>,
    ) -> Result<Self, Error> {
        let settings = live.settings().ok_or(Error::Closed)?;
        if settings.policies().blocked(Action::Mcp, name) {
            return Err(Error::Denied);
        }
        let mut plan = Self::parse(&settings.values()["mcp"], name, directory)?;
        plan.revision = Some(live.revision().ok_or(Error::Closed)?);
        Ok(plan)
    }

    /// Plans parsed without a configuration monitor have host-managed
    /// lifetimes. Recheck at effect boundaries, including OAuth callbacks.
    #[must_use]
    pub fn current(&self) -> bool {
        self.revision.as_ref().is_none_or(Revision::current)
    }

    pub(super) fn same_revision(&self, other: &Self) -> bool {
        match (&self.revision, &other.revision) {
            (None, None) => true,
            (Some(a), Some(b)) => a.same(b),
            _ => false,
        }
    }

    /// Use an expanded `mcp` object. Resolve the actual local working
    /// directory against the caller's workspace and home. Validate the
    /// complete configuration separately, including OAuth fields.
    ///
    /// # Errors
    /// Rejects missing servers, invalid options and unresolved locations.
    pub fn parse(
        mcp: &Value,
        name: &str,
        directory: impl FnOnce(Option<&Path>) -> Option<PathBuf>,
    ) -> Result<Self, Error> {
        let mut plan = Self::decode(mcp, name)?;
        plan.endpoint.resolve(directory)?;
        Ok(plan)
    }

    pub(super) fn decode(mcp: &Value, name: &str) -> Result<Self, Error> {
        if name.trim().is_empty() {
            return Err(Error::Settings);
        }
        let mut fields = mcp["servers"][name]
            .as_object()
            .ok_or(Error::Settings)?
            .clone();
        let timeouts = Timeouts::default()
            .apply(mcp.get("timeout"))?
            .apply(fields.remove("timeout").as_ref())?;
        let mode = fields
            .remove("protocol")
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| Error::Settings)?
            .unwrap_or_default();
        let remote = fields.get("type").is_some_and(|kind| kind == "remote");
        let mut flag = |key, fallback| {
            fields
                .remove(key)
                .map_or(Ok(fallback), |v| v.as_bool().ok_or(Error::Settings))
        };
        let pool = flag("pool", remote)?;
        let disabled = flag("disabled", false)?;
        let codemode = flag("codemode", true)?;
        let endpoint: Endpoint =
            serde_json::from_value(Value::Object(fields)).map_err(|_| Error::Settings)?;
        Ok(Self {
            revision: None,
            name: name.into(),
            endpoint,
            dial: None,
            timeouts,
            mode,
            pool,
            disabled,
            codemode,
        })
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Includes private environment, header and OAuth settings.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// HTTP request address for this attempt. For OAuth, storage and
    /// application identity, keep using the configured endpoint instead.
    #[must_use]
    pub fn transport_url(&self) -> Option<&str> {
        let Endpoint::Remote { url, .. } = &self.endpoint else {
            return None;
        };
        Some(if self.codemode {
            self.dial.as_deref().unwrap_or(url)
        } else {
            url
        })
    }

    /// Opt into the native client's direct-tool negotiation for local
    /// Code Mode. Review the actual URL on every acquisition and always
    /// build the HTTP channel from the attempt's plan. An HTTP 400 or
    /// 404 at startup can offer a fresh attempt at the original address.
    /// Keep signed URLs and servers with strict query policies unchanged.
    #[must_use]
    pub fn with_direct_tools(&self) -> Self {
        let mut next = self.clone();
        next.dial = None;
        if let Endpoint::Remote { url, .. } = &self.endpoint
            && self.codemode
            && let Ok(mut target) = Url::parse(url)
            && !target.query_pairs().any(|(key, _)| key == "codemode")
            && accepts_query(&target)
        {
            target.query_pairs_mut().append_pair("codemode", "false");
            next.dial = Some(target.to_string());
        }
        next
    }
}

fn accepts_query(target: &Url) -> bool {
    match target.host() {
        Some(url::Host::Domain(name)) => {
            !matches!(
                name,
                "localhost" | "mcp.dropbox.com" | "agenttools.wolfram.com" | "mcp.launchdarkly.com"
            ) && !name.ends_with(".googleapis.com")
                && !name.split_once("zohomcp.").is_some_and(|(prefix, tld)| {
                    (prefix.is_empty() || prefix.ends_with('.'))
                        && !tld.is_empty()
                        && tld.bytes().all(|c| c.is_ascii_lowercase() || c == b'.')
                })
        }
        Some(url::Host::Ipv4(ip)) => !ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => !ip.is_loopback(),
        None => false,
    }
}
