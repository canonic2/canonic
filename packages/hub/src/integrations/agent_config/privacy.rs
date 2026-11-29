//! Privacy of resolved values in reviews. A server is private when any
//! effective value comes from the local layer; reviews and JSON show private
//! connections redacted, without digests, keeping their provenance. Native
//! files receive the exact values.

use super::{
    model::{Auth, Connection, Cwd, EnvValue},
    resolve::Server,
};
use serde_json::{Value, json};

const PRIVATE: &str = "<private>";

/// A connection for review: public values as written, private ones replaced
/// by a marker that keeps only the field's presence.
pub(crate) fn connection(server: &Server) -> Value {
    let value = server.connection.to_value();
    if server.connection_from.is_local() {
        redact(&server.connection)
    } else {
        value
    }
}

fn redact(connection: &Connection) -> Value {
    match connection {
        Connection::Stdio(stdio) => {
            let mut value = json!({"transport":"stdio","command":PRIVATE});
            if !stdio.args.is_empty() {
                value["args"] = json!(vec![PRIVATE; stdio.args.len()]);
            }
            value["cwd"] = json!(match stdio.cwd {
                Cwd::Project => "project",
                Cwd::Relative(_) | Cwd::Absolute(_) => PRIVATE,
            });
            if !stdio.env.is_empty() {
                value["env"] = stdio
                    .env
                    .iter()
                    .map(|(name, value)| {
                        (
                            name.clone(),
                            match value {
                                EnvValue::Literal(_) => json!(PRIVATE),
                                EnvValue::Reference(_) => json!({"from_env":PRIVATE}),
                                EnvValue::Port(_) => json!({"from_hub_port":PRIVATE}),
                            },
                        )
                    })
                    .collect::<serde_json::Map<_, _>>()
                    .into();
            }
            value
        }
        Connection::Http(http) => {
            let mut value = json!({"transport":"http","url":PRIVATE});
            if !http.headers.is_empty() {
                value["headers"] = http
                    .headers
                    .keys()
                    .map(|name| (name.clone(), json!(PRIVATE)))
                    .collect::<serde_json::Map<_, _>>()
                    .into();
            }
            value["auth"] = json!({"owner":http.auth.owner()});
            if !matches!(http.auth, Auth::None) {
                value["auth"]["method"] = json!(match http.auth {
                    Auth::HubSecret { .. } => "secret",
                    _ => "oauth",
                });
            }
            value
        }
    }
}

/// One server for setup reviews.
pub(crate) fn server(server: &Server) -> Value {
    json!({
        "id": server.id,
        "definition": server.definition,
        "activation": server.activation,
        "private": server.private(),
        "connection": connection(server),
        "connection_from": server.connection_from,
        "enabled": server.enabled,
        "agents": server.agents,
        "permissions": server.permissions,
        "exposure": server.exposure,
        "targets": server.targets,
    })
}
