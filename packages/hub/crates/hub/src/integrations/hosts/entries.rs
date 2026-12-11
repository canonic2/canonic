//! Encodes one resolved connection as a host's native MCP server entry, refusing
//! any setting Hub lacks capability evidence to represent instead of dropping it.

use super::{Feature, get};
use serde_json::Value;

pub(crate) use canonic_agent_kit::entries::{
    Connection as NativeConnection, EnvValue as NativeEnv, OAuth as NativeOAuth,
};

/// Why a host cannot represent a connection.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{host} cannot represent {feature:?}: {reason}")]
pub(crate) struct EntryError {
    pub(crate) host: String,
    pub(crate) feature: Feature,
    pub(crate) reason: &'static str,
}

fn require(host: &str, feature: Feature) -> Result<(), EntryError> {
    let support = get(host).map_or(
        super::Support::Unavailable {
            reason: "unknown host",
        },
        |surface| surface.support(feature),
    );
    match support.reason() {
        None => Ok(()),
        Some(reason) => Err(EntryError {
            host: host.into(),
            feature,
            reason,
        }),
    }
}

/// The host's native entry for `connection`, registered under `alias`.
pub(crate) fn entry(
    host: &str,
    alias: &str,
    connection: &NativeConnection<'_>,
) -> Result<Value, EntryError> {
    match connection {
        NativeConnection::Stdio {
            command,
            args,
            cwd,
            env,
        } => {
            require(host, Feature::Stdio)?;
            if cwd.is_some() {
                require(host, Feature::StdioCwd)?;
            }
            if env.values().any(|v| matches!(v, NativeEnv::Literal(_))) {
                require(host, Feature::StdioEnv)?;
            }
            if env.values().any(|v| matches!(v, NativeEnv::Reference(_))) {
                require(host, Feature::EnvReference)?;
            }
            canonic_agent_kit::entries::encode_stdio(host, alias, command, args, *cwd, env).map_err(
                |_| EntryError {
                    host: host.into(),
                    feature: Feature::EnvReference,
                    reason: "Codex forwards a variable only under its own name",
                },
            )
        }
        NativeConnection::Http {
            url,
            headers,
            oauth,
        } => {
            require(host, Feature::Http)?;
            if !headers.is_empty() {
                require(host, Feature::HttpHeaders)?;
            }
            if oauth.is_some() {
                require(host, Feature::NativeOAuth)?;
            }
            Ok(canonic_agent_kit::entries::encode_http(
                host, url, headers, *oauth,
            ))
        }
    }
}
