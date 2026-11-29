//! Connection identity and credential references. An identity binds what a
//! permission or catalog approval was reviewed for; any change to it requires
//! fresh review. Credential references select a managed-login session and
//! never carry a secret.

use super::{
    Error, Result,
    layout::Root,
    model::{Auth, Connection, CredentialScope, HttpUrl},
    resolve::Server,
};
use crate::integrations::mcp_config::bridge::BridgeArgs;
use crate::interface::hash::digest;
use serde_json::json;

/// A digest binding server ID, scope, effective connection, auth
/// owner and the native alias on `host`. It covers private values, so it is
/// kept only in private state. The containing publication ledger supplies the
/// project scope; a checkout's pathname is not a connection property.
pub(crate) fn connection(root: &Root, server: &Server, host: &str) -> String {
    let binding = json!({
        "server": server.id,
        "scope": root.scope,
        "connection": server.connection.to_value(),
        "auth_owner": match &server.connection {
            Connection::Http(http) => http.auth.owner(),
            Connection::Stdio(_) => "none",
        },
        "host": host,
        "alias": server.alias(host),
    });
    digest(binding.to_string().as_bytes())
}

/// The managed-login session a Hub-owned remote server uses, as the bridge
/// arguments that select it. `None` when the host logs in itself or no login
/// is needed.
pub(crate) fn bridge(server: &Server, project_id: Option<&str>) -> Result<Option<BridgeArgs>> {
    let Connection::Http(http) = &server.connection else {
        return Ok(None);
    };
    // A preregistered client logs in through Hub's own callback, which the app
    // registers; a callback in the definition is the agents' and does not apply.
    let (credential, client_id) = match &http.auth {
        Auth::None | Auth::NativeOAuth { .. } => return Ok(None),
        Auth::HubOAuth {
            client_id,
            scopes,
            credential,
            ..
        } => {
            if scopes.is_some() {
                return Err(Error::CapabilityUnavailable(format!(
                    "{}: requested OAuth scopes need credential-service support Hub's passthrough does not have yet; remove `scopes` to use metadata discovery",
                    server.id
                )));
            }
            (credential, client_id.clone())
        }
        Auth::HubSecret { .. } => {
            return Err(Error::CapabilityUnavailable(format!(
                "{}: Hub holds no API keys or tokens; let the agent send the key itself (auth.owner: native)",
                server.id
            )));
        }
    };
    if !http.headers.is_empty() {
        return Err(Error::CapabilityUnavailable(format!(
            "{}: Hub-owned login entries do not carry public headers yet; remove them or let the host log in",
            server.id
        )));
    }
    let project_id = match credential.scope {
        CredentialScope::Project => Some(
            credential
                .id
                .as_deref()
                .or(project_id)
                .ok_or_else(|| {
                    Error::CapabilityUnavailable(format!(
                        "{}: project-scoped credentials need a project",
                        server.id
                    ))
                })?
                .to_owned(),
        ),
        CredentialScope::User => None,
    };
    let HttpUrl::Literal(url) = &http.url else {
        return Err(Error::CapabilityUnavailable(
            "Workspace routes do not use managed OAuth".into(),
        ));
    };
    let args = BridgeArgs {
        url: url.clone(),
        client_id,
        callback_url: None,
        callback_port: None,
        project_id,
    };
    // A client ID the address cannot carry is refused before anything is written.
    args.address()
        .map_err(|error| Error::CapabilityUnavailable(format!("{}: {error:#}", server.id)))?;
    Ok(Some(args))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::agent_config::layout::Scope;
    use crate::integrations::agent_config::resolve;
    use crate::integrations::agent_config::sources::Snapshot;

    #[test]
    fn connection_identity_survives_relocation_but_tracks_connection_changes() {
        let first = assert_fs::TempDir::new().unwrap();
        let second = assert_fs::TempDir::new().unwrap();
        let files = [
            (".hub/config.yml", "schema_version: 1\n"),
            (
                ".hub/mcp/acme.yml",
                "schema_version: 1\nconnection: {transport: stdio, command: acme, args: [serve]}\n",
            ),
        ];
        resolve::tests::write(first.path(), &files);
        resolve::tests::write(second.path(), &files);
        let capture = |path: &std::path::Path| {
            resolve::resolve(
                Snapshot::capture(&Root::new(path.canonicalize().unwrap(), Scope::Project))
                    .unwrap(),
            )
            .unwrap()
        };
        let original = capture(first.path());
        let moved = capture(second.path());
        let identity = |effective: &resolve::Effective, host| {
            connection(&effective.snapshot.root, &effective.servers["acme"], host)
        };
        assert_eq!(identity(&original, "codex"), identity(&moved, "codex"));
        assert_ne!(identity(&original, "codex"), identity(&original, "claude"));
        resolve::tests::write(
            second.path(),
            &[(
                ".hub/mcp/acme.yml",
                "schema_version: 1\nconnection: {transport: stdio, command: another, args: [serve]}\n",
            )],
        );
        assert_ne!(
            identity(&original, "codex"),
            identity(&capture(second.path()), "codex")
        );
    }
}
