//! Encodes one resolved connection as a host's native MCP server entry, refusing
//! any setting the catalog lacks capability evidence to represent instead of dropping it.

use super::{Feature, get};
use serde_json::Value;

pub use crate::entries::{
    Connection as NativeConnection, EnvValue as NativeEnv, OAuth as NativeOAuth,
};

/// Why a host cannot represent a connection.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{host} cannot represent {feature:?}: {reason}")]
pub struct EntryError {
    pub host: String,
    pub feature: Feature,
    pub reason: &'static str,
}

/// The host's native entry for `connection`, registered under `alias`.
///
/// # Errors
/// Returns an error when the host cannot represent the requested connection.
pub fn entry(
    host: &str,
    alias: &str,
    connection: &NativeConnection<'_>,
) -> Result<Value, EntryError> {
    let surface = get(host).ok_or_else(|| EntryError {
        host: host.into(),
        feature: match connection {
            NativeConnection::Stdio { .. } => Feature::Stdio,
            NativeConnection::Http { .. } => Feature::Http,
        },
        reason: "unknown host",
    })?;
    surface.entry(alias, connection)
}

impl super::Surface {
    /// Encode a connection using this host's reviewed features and wire format.
    ///
    /// # Errors
    /// Returns the first setting this host cannot represent.
    pub fn entry(
        &self,
        alias: &str,
        connection: &NativeConnection<'_>,
    ) -> Result<Value, EntryError> {
        let error = |feature, reason| EntryError {
            host: self.id.into(),
            feature,
            reason,
        };
        let require = |feature| match self.support(feature).reason() {
            None => Ok(()),
            Some(reason) => Err(error(feature, reason)),
        };
        match connection {
            NativeConnection::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                require(Feature::Stdio)?;
                if cwd.is_some() {
                    require(Feature::StdioCwd)?;
                }
                if env.values().any(|v| matches!(v, NativeEnv::Literal(_))) {
                    require(Feature::StdioEnv)?;
                }
                if env.values().any(|v| matches!(v, NativeEnv::Reference(_))) {
                    require(Feature::EnvReference)?;
                }
                self.schema
                    .encode_stdio(alias, command, args, *cwd, env)
                    .map_err(|reason| error(Feature::EnvReference, reason))
            }
            NativeConnection::Http {
                url,
                headers,
                oauth,
            } => {
                require(Feature::Http)?;
                if !headers.is_empty() {
                    require(Feature::HttpHeaders)?;
                }
                if oauth.is_some() {
                    require(Feature::NativeOAuth)?;
                }
                Ok(self.schema.encode_http(url, headers, *oauth))
            }
        }
    }
}
