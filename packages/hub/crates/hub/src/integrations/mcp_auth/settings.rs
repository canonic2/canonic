//! Parses `~/.hub/settings.yml` and resolves each server's refresh and logout policy.

use super::key::canonical_resource;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path, time::Duration};

pub(crate) use crate::integrations::mcp_config::bridge::PORT as DEFAULT_PORT;

const DAY: u64 = 24 * 60 * 60;
const DEFAULT_REFRESH_REMAINING: u8 = 20;
const DEFAULT_LOGOUT_AFTER: Duration = Duration::from_secs(90 * DAY);

/// How agents use the manager's remote login.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SessionMode {
    /// Same-user connections reuse a login without a local OAuth grant.
    #[default]
    Shared,
    /// Each agent obtains its own local OAuth grant.
    Native,
}

/// The effective policy for one server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Policy {
    pub(crate) session_mode: SessionMode,
    /// Percentage of an access token's lifetime left when it is refreshed.
    pub(crate) refresh_remaining: u8,
    /// Longest time between refreshes, for tokens that never or rarely expire.
    pub(crate) idle_refresh: Option<Duration>,
    /// Time without use after which the session is logged out.
    pub(crate) logout_after: Duration,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Overrides {
    session_mode: Option<SessionMode>,
    refresh_remaining: Option<u8>,
    idle_refresh: Option<Duration>,
    logout_after: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    port: u16,
    defaults: Policy,
    servers: BTreeMap<String, Overrides>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            defaults: Policy {
                session_mode: SessionMode::Shared,
                refresh_remaining: DEFAULT_REFRESH_REMAINING,
                idle_refresh: None,
                logout_after: DEFAULT_LOGOUT_AFTER,
            },
            servers: BTreeMap::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema_version: u32,
    #[serde(default)]
    mcp_auth: Option<Section>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Section {
    session_mode: Option<SessionMode>,
    port: Option<u16>,
    refresh_remaining: Option<String>,
    logout_after: Option<String>,
    #[serde(default)]
    servers: BTreeMap<String, Server>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Server {
    session_mode: Option<SessionMode>,
    refresh_remaining: Option<String>,
    idle_refresh: Option<String>,
    logout_after: Option<String>,
}

impl Settings {
    /// Read the settings file; a missing file means every default.
    pub(crate) fn load(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Self::parse(&bytes).with_context(|| format!("Invalid {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).with_context(|| format!("Read {}", path.display())),
        }
    }

    pub(crate) fn parse(bytes: &[u8]) -> Result<Self> {
        let file: File =
            serde_saphyr::from_slice(bytes).map_err(|error| anyhow::anyhow!("{error}"))?;
        ensure!(
            file.schema_version == 1,
            "Unsupported settings schema_version"
        );
        let mut settings = Self::default();
        let Some(section) = file.mcp_auth else {
            return Ok(settings);
        };
        if let Some(mode) = section.session_mode {
            settings.defaults.session_mode = mode;
        }
        if let Some(port) = section.port {
            ensure!(port != 0, "The passthrough port cannot be 0");
            settings.port = port;
        }
        if let Some(value) = &section.refresh_remaining {
            settings.defaults.refresh_remaining = percent(value)?;
        }
        if let Some(value) = &section.logout_after {
            settings.defaults.logout_after = duration(value)?;
        }
        for (url, server) in section.servers {
            let resource = canonical_resource(&url)?;
            let overrides = Overrides {
                session_mode: server.session_mode,
                refresh_remaining: server
                    .refresh_remaining
                    .as_deref()
                    .map(percent)
                    .transpose()?,
                idle_refresh: server.idle_refresh.as_deref().map(duration).transpose()?,
                logout_after: server.logout_after.as_deref().map(duration).transpose()?,
            };
            ensure!(
                settings
                    .servers
                    .insert(resource.clone(), overrides)
                    .is_none(),
                "Server {resource} is listed twice"
            );
        }
        Ok(settings)
    }

    /// The loopback port of the passthrough.
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn policy(&self, resource: &str) -> Policy {
        let mut policy = self.defaults;
        if let Some(server) = self.servers.get(resource) {
            if let Some(mode) = server.session_mode {
                policy.session_mode = mode;
            }
            policy.refresh_remaining = server.refresh_remaining.unwrap_or(policy.refresh_remaining);
            policy.idle_refresh = server.idle_refresh.or(policy.idle_refresh);
            policy.logout_after = server.logout_after.unwrap_or(policy.logout_after);
        }
        policy
    }
}

fn percent(value: &str) -> Result<u8> {
    let number = value
        .trim()
        .strip_suffix('%')
        .with_context(|| format!("Expected a percentage such as 20%, got {value:?}"))?;
    let number: u8 = number
        .trim()
        .parse()
        .with_context(|| format!("Expected a whole percentage, got {value:?}"))?;
    ensure!(
        (1..=99).contains(&number),
        "A refresh percentage must be greater than 0% and less than 100%"
    );
    Ok(number)
}

/// A duration such as `90d`, `12h`, `30m` or `45s`.
pub(crate) fn duration(value: &str) -> Result<Duration> {
    let value = value.trim();
    let split = value
        .find(|c: char| !c.is_ascii_digit())
        .with_context(|| format!("Expected a unit (d, h, m or s) in {value:?}"))?;
    let (number, unit) = value.split_at(split);
    let number: u64 = number
        .parse()
        .with_context(|| format!("Expected a whole number in {value:?}"))?;
    let seconds = match unit {
        "d" => DAY,
        "h" => 60 * 60,
        "m" => 60,
        "s" => 1,
        _ => bail!("Unknown duration unit in {value:?}; use d, h, m or s"),
    };
    ensure!(number > 0, "A duration must be greater than zero");
    Ok(Duration::from_secs(
        number
            .checked_mul(seconds)
            .context("Duration is too long")?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_apply_without_a_file() {
        let settings = Settings::default();
        let policy = settings.policy("https://mcp.example.com/mcp");
        assert_eq!(policy.refresh_remaining, 20);
        assert_eq!(policy.idle_refresh, None);
        assert_eq!(policy.logout_after, Duration::from_secs(90 * DAY));
        assert_eq!(settings.port(), DEFAULT_PORT);
        assert_eq!(policy.session_mode, SessionMode::Shared);
    }

    #[test]
    fn session_mode_inherits_and_servers_can_override_it() {
        let settings = Settings::parse(
            b"schema_version: 1\nmcp_auth:\n  session_mode: native\n  servers:\n    https://mcp.example.com/mcp:\n      session_mode: shared\n",
        ).unwrap();
        assert_eq!(
            settings
                .policy("https://other.example.com/mcp")
                .session_mode,
            SessionMode::Native
        );
        assert_eq!(
            settings.policy("https://mcp.example.com/mcp").session_mode,
            SessionMode::Shared
        );
        assert!(
            Settings::parse(b"schema_version: 1\nmcp_auth:\n  session_mode: unknown\n").is_err()
        );
    }

    #[test]
    fn the_passthrough_port_can_be_moved_but_not_to_zero() {
        let settings = Settings::parse(b"schema_version: 1\nmcp_auth:\n  port: 4900\n").unwrap();
        assert_eq!(settings.port(), 4900);
        assert!(Settings::parse(b"schema_version: 1\nmcp_auth:\n  port: 0\n").is_err());
    }

    #[test]
    fn server_settings_override_the_defaults() {
        let settings = Settings::parse(
            b"schema_version: 1\nmcp_auth:\n  refresh_remaining: 25%\n  logout_after: 30d\n  servers:\n    HTTPS://MCP.example.com/mcp:\n      refresh_remaining: 30%\n      idle_refresh: 12h\n",
        )
        .unwrap();
        let server = settings.policy("https://mcp.example.com/mcp");
        assert_eq!(server.refresh_remaining, 30);
        assert_eq!(server.idle_refresh, Some(Duration::from_hours(12)));
        assert_eq!(server.logout_after, Duration::from_hours(30 * 24));
        let other = settings.policy("https://other.example.com/mcp");
        assert_eq!(other.refresh_remaining, 25);
        assert_eq!(other.idle_refresh, None);
    }

    #[test]
    fn invalid_values_and_unknown_fields_are_refused() {
        for text in [
            "schema_version: 1\nmcp_auth:\n  refresh_remaining: 0%\n",
            "schema_version: 1\nmcp_auth:\n  refresh_remaining: 100%\n",
            "schema_version: 1\nmcp_auth:\n  refresh_remaining: 20\n",
            "schema_version: 1\nmcp_auth:\n  logout_after: 3w\n",
            "schema_version: 1\nmcp_auth:\n  refresh: 20%\n",
            "schema_version: 2\n",
            "schema_version: 1\nmcp_auth:\n  servers:\n    http://mcp.example.com/mcp: {}\n",
        ] {
            assert!(Settings::parse(text.as_bytes()).is_err(), "{text}");
        }
    }
}
