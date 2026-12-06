//! Optional read-only workspace dashboard linked to the ordinary `workspace_show` tool.
use super::{commands, envelopes};
use crate::interface::cli::Cli;
use crate::workspaces;
use canonic_mcp_kit::{AppsCatalog, UiResource};
use serde_json::{Value, json};

pub(super) const URI: &str = "ui://hub/workspace-dashboard";
const HTML: &[u8] = include_bytes!("apps/dashboard.html");

pub(super) fn catalog() -> AppsCatalog {
    AppsCatalog::new(vec![UiResource::new(URI, "Hub workspace", HTML)])
        .expect("bundled Hub dashboard is valid")
}

/// The same existing read APIs, scoped to the `workspace_show` result's exact workspace.
pub(crate) fn augment(cli: &Cli, envelope: &mut Value) {
    if envelope["ok"] != true {
        return;
    }
    let Some(workspace) = envelope["data"]["id"].as_str().map(str::to_owned) else {
        return;
    };
    let result = (|| -> workspaces::Result<Value> {
        let project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
        let (_, document) = workspaces::workflow_context(&project, Some(&workspace))?;
        let steps: Vec<_> = crate::features::task::ordered_steps(&document)
            .take(100)
            .map(|step| json!({"id":step.id,"title":step.title,"status":step.status}))
            .collect();
        let checks: Vec<_> = document
            .checks
            .iter()
            .take(100)
            .map(|check| json!({"id":check.id,"text":check.text,"state":check.state,"scope":check.scope}))
            .collect();
        let mut data = json!({
            "arguments":{"project":project.root,"workspace":workspace},
            "revision":document.revision,"goal":document.goal,"description":document.description,
            "steps":steps,"omitted_steps":document.steps.len().saturating_sub(100),
            "checks":checks,"omitted_checks":document.checks.len().saturating_sub(100)
        });
        if let Some(id) = envelope["data"]["operation_id"].as_str() {
            let command =
                commands::command("operation_show", &json!({"id":id})).expect("operation read");
            data["operation"] = crate::envelope(&Cli {
                command,
                ..cli.clone()
            });
        }
        if serde_json::to_vec(&data)?.len() > 64 * 1024 {
            return Err(workspaces::Error::new(
                "dashboard_capacity",
                "Task details exceed the dashboard limit; use paginated task_show",
            ));
        }
        Ok(data)
    })();
    envelope["data"]["dashboard"] = match result {
        Ok(data) => data,
        Err(error) => json!({"error":envelopes::workspace_error(&error)["error"]}),
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use canonic_mcp_kit::{Inbound, Session, apps, modern, rpc};
    use std::sync::Arc;

    #[test]
    fn dashboard_negotiates_links_and_reads_exact_bundled_bytes() {
        for supported in [false, true] {
            let mut session = Session::try_new(
                Arc::new(super::super::catalog::catalog().unwrap()),
                super::super::options("", crate::features::agents::ProjectSelection::Explicit)
                    .unwrap()
                    .session,
            )
            .unwrap();
            let capabilities = if supported {
                json!({"extensions":{apps::EXTENSION:{"mimeTypes":[apps::MIME_TYPE]}}})
            } else {
                json!({})
            };
            let params = |mut value: Value| {
                value["_meta"] = json!({modern::VERSION_KEY:modern::PROTOCOL_VERSION,modern::CAPABILITIES_KEY:capabilities});
                value
            };
            let mut arguments = json!({});
            loop {
                let Inbound::Reply(list) = session.receive_value(rpc::request(
                    json!(1),
                    "tools/list",
                    params(arguments.clone()),
                )) else {
                    panic!("tools")
                };
                if list["result"]["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["name"] == "workspace_show")
                {
                    break;
                }
                arguments["cursor"] = list["result"]
                    .get("nextCursor")
                    .expect("workspace_show is on a later catalog page")
                    .clone();
            }
            let Inbound::Tool { id, .. } = session.receive_value(rpc::request(
                json!(2),
                "tools/call",
                params(json!({"name":"workspace_show"})),
            )) else {
                panic!("workspace_show remains callable")
            };
            assert_eq!(session.supports_apps(Some(&id)), supported);
            assert!(session.finish(&id));
            let Inbound::BundledResource { read, .. } = session.receive_value(rpc::request(
                json!(3),
                "resources/read",
                params(json!({"uri":URI})),
            )) else {
                panic!("bundled UI")
            };
            let result = serde_json::to_value(read.result()).unwrap();
            assert_eq!(
                result["contents"][0]["text"].as_str().unwrap().as_bytes(),
                HTML
            );
            assert_eq!(result["contents"][0]["mimeType"], apps::MIME_TYPE);
        }
    }
}
