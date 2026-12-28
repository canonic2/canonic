//! Hosted proxy mutations share the native CLI's revision and retry contracts.
use super::{text, tool};
use canonic_mcp_kit::Tool;
use serde_json::json;

const RESOURCES: [(&str, &str, &str, bool, bool); 8] = [
    (
        "proxy_endpoint_create",
        "Create a public endpoint with its initial exact route using request_id for retries.",
        "",
        false,
        true,
    ),
    (
        "proxy_endpoint_rename",
        "Rename a public endpoint using its current revision.",
        "endpoint_id",
        true,
        false,
    ),
    (
        "proxy_endpoint_pause",
        "Pause an endpoint and its routes using its current revision.",
        "endpoint_id",
        true,
        false,
    ),
    (
        "proxy_endpoint_resume",
        "Resume an endpoint while preserving its routes' pause settings.",
        "endpoint_id",
        true,
        false,
    ),
    (
        "proxy_endpoint_delete",
        "Delete an endpoint and all its routes using its current revision.",
        "endpoint_id",
        true,
        false,
    ),
    (
        "proxy_route_create",
        "Create another exact route under an endpoint using request_id for retries.",
        "endpoint_id",
        false,
        true,
    ),
    (
        "proxy_route_delete",
        "Delete an exact public route using its current revision.",
        "route_id",
        true,
        false,
    ),
    (
        "proxy_connector_revoke",
        "Permanently revoke a connector grant using its current revision.",
        "connector_id",
        true,
        false,
    ),
];

pub(super) fn mutations() -> Vec<Tool> {
    let mut tools = Vec::new();
    for (name, description, identity, revision, creating) in RESOURCES {
        let mut fields = vec![
            (
                "controller",
                text("Controller origin. Defaults to Canonic. Requires a saved Hub login."),
            ),
            (
                "remote_project",
                text("Explicit controller project ID from proxy_projects."),
            ),
        ];
        let mut required = vec!["remote_project"];
        if !identity.is_empty() {
            fields.push((identity, text("ID returned by proxy_status.")));
            required.push(identity);
        }
        if revision {
            fields.push(("revision", json!({"type":"integer","minimum":1,"description":"Current resource revision from proxy_status."})));
            required.push("revision");
        }
        if name == "proxy_endpoint_create" || name == "proxy_endpoint_rename" {
            fields.push(("name", text("Endpoint display name.")));
            required.push("name");
        }
        if creating {
            fields.extend([
                ("method", text("Exact HTTP method, such as GET or POST.")),
                ("path", text("Exact absolute request path.")),
                (
                    "request_id",
                    text("Stable retry identity for this create operation."),
                ),
            ]);
            required.extend(["method", "path", "request_id"]);
        }
        tools.push(tool(name, description, &fields, &required));
    }
    tools.extend(authentication());
    #[cfg(unix)]
    tools.extend(connections());
    tools
}

fn authentication() -> [Tool; 2] {
    [
        tool(
            "proxy_logout",
            "Revoke the controller login and remove its saved native credentials.",
            &[(
                "controller",
                text("Controller origin. Defaults to Canonic."),
            )],
            &[],
        ),
        tool(
            "proxy_login",
            "Return the terminal command for native browser sign-in with credentials saved in the OS credential store.",
            &[
                (
                    "controller",
                    text("Controller origin. Defaults to Canonic."),
                ),
                (
                    "device",
                    json!({"type":"boolean","description":"Use a device code instead of a loopback browser callback."}),
                ),
            ],
            &[],
        ),
    ]
}

#[cfg(unix)]
fn connections() -> [Tool; 2] {
    [
        tool(
            "proxy_connect",
            "Connect an explicit local workspace to a self-hosted HTTP relay until proxy_disconnect or MCP connection close, or use the terminal command hub proxy connect --private-config FILE for hosted private delivery.",
            &[
                (
                    "controller",
                    text("Controller origin. Defaults to Canonic."),
                ),
                ("remote_project", text("Explicit controller project ID.")),
                ("workspace", text("Explicit local workspace ID or name.")),
                (
                    "services",
                    json!({"type":"array","minItems":1,"items":{"type":"string"},"description":"Allowed named Hub routes from process_url."}),
                ),
                (
                    "default_service",
                    text("Default allowed service. Defaults to the first service."),
                ),
                ("grant", text("Existing or replacement connector grant ID.")),
                (
                    "edge_ca",
                    text("Absolute PEM path for a private connector edge CA."),
                ),
                (
                    "grant_revision",
                    json!({"type":"integer","minimum":1,"description":"Current grant revision when changing allowed services."}),
                ),
            ],
            &["remote_project", "workspace", "services"],
        ),
        tool(
            "proxy_disconnect",
            "Stop one or more connectors owned by this MCP connection while preserving their grants for reconnection.",
            &[
                (
                    "connection_id",
                    text("Connection ID returned by proxy_connect; give this or connection_ids."),
                ),
                (
                    "connection_ids",
                    super::batch_strings(
                        "Connection IDs returned by proxy_connect; excludes connection_id.",
                    ),
                ),
            ],
            &[],
        ),
    ]
}
