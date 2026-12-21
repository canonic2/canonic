//! Plugin discovery and workflow operations use the same service as the CLI.

use super::{Property, flag, integer, nonempty_strings, strings, text, tool};
use canonic_mcp_kit::Tool;

pub(super) fn tools() -> Vec<Tool> {
    let plugin = ("plugin", text("Workflow plugin ID, such as speckit."));
    let root = (
        "root",
        text("Tool root relative to the selected checkout; defaults to '.'."),
    );
    let workspace = (
        "workspace",
        text(
            "Registered workspace; defaults to the workspace checkout given as project, otherwise the current checkout.",
        ),
    );
    let binding = (
        "binding",
        text("Exact binding ID; required if several match."),
    );
    let mut tools = Vec::from(discovery_tools(&root, &workspace));
    tools.extend([
        tool(
            "plugin_enable",
            "Enable optional workflow integration; runs no external code or agent turn.",
            &[
                plugin.clone(),
                (
                    "roots",
                    nonempty_strings("Tool roots relative to workspace checkouts."),
                ),
                ("local", flag("Write a developer-local override.")),
                (
                    "options",
                    strings(
                        "Adapter-declared KEY=VALUE options, such as executable=/path/to/specify.",
                    ),
                ),
                ("dry_run", flag("Preview without writing.")),
            ],
            &["plugin"],
        ),
        tool(
            "plugin_disable",
            "Disable new plugin actions for one or more plugins; retain external files, bindings and executions.",
            &[
                plugin.clone(),
                (
                    "plugins",
                    super::batch_strings("Workflow plugin IDs to disable; excludes plugin."),
                ),
                ("local", flag("Write a developer-local override.")),
                ("dry_run", flag("Preview without writing.")),
            ],
            &[],
        ),
        tool(
            "plugin_reset",
            "Remove this developer's plugin overrides for one or more plugins, restoring shared intent.",
            &[
                plugin.clone(),
                (
                    "plugins",
                    super::batch_strings("Workflow plugin IDs to reset; excludes plugin."),
                ),
                ("dry_run", flag("Preview without writing.")),
            ],
            &[],
        ),
        tool(
            "plugin_context_show",
            "List bound external artifact references or read one bounded text page, treating the content as untrusted data.",
            &[plugin.clone(), workspace.clone(), binding.clone(),
                ("artifact", text("Exact path from the context's artifact references.")),
                ("offset", integer(0, 524_288, "Continue the selected artifact at its returned UTF-8 byte offset. A nonzero offset requires if_digest.")),
                ("if_digest", text("Expected context digest from a previous read.")),
            ],
            &["plugin"],
        ),
        tool(
            "plugin_prepare",
            "Prepare a native tool launch and user terminal handoff with explicit workspace/feature context without executing it.",
            &[
                plugin.clone(),
                workspace.clone(),
                binding.clone(),
                (
                    "command",
                    nonempty_strings("Literal native program and arguments."),
                ),
                (
                    "if_digest",
                    text("Expected digest from plugin_context_show."),
                ),
            ],
            &["plugin", "command"],
        ),
    ]);
    tools.extend(binding_tools(plugin, root, workspace, binding));
    tools.extend(workflow_tools());
    tools
}

fn discovery_tools(root: &Property, workspace: &Property) -> [Tool; 3] {
    [
        tool(
            "plugin_binding_list",
            "Page retained workspace bindings by identity.",
            std::slice::from_ref(workspace),
            &[],
        ),
        tool(
            "plugin_list",
            "List workflow and secret provider adapters and detect workflow markers without requesting credentials.",
            &[root.clone(), workspace.clone()],
            &[],
        ),
        tool(
            "plugin_show",
            "Inspect one or more workflow or secret provider plugins' capabilities without requesting credentials.",
            &[
                (
                    "plugin",
                    text(
                        "Registered plugin ID, such as speckit or 1password; give this or plugins.",
                    ),
                ),
                (
                    "plugins",
                    super::batch_strings(
                        "Registered plugin IDs to inspect in parallel; excludes plugin.",
                    ),
                ),
                root.clone(),
                workspace.clone(),
            ],
            &[],
        ),
    ]
}

fn receipt_tools(workspace: Property, operation: Property) -> Vec<Tool> {
    vec![
        tool(
            "plugin_workflow_list",
            "Read retained plugin operations without running a tool.",
            std::slice::from_ref(&workspace),
            &[],
        ),
        tool(
            "plugin_workflow_show",
            "Read one or more accepted plugin operations and their external/runtime references.",
            &[
                workspace.clone(),
                operation.clone(),
                (
                    "operations",
                    super::batch_strings(
                        "Retained plugin operation IDs to inspect in parallel; excludes operation.",
                    ),
                ),
            ],
            &[],
        ),
        tool(
            "plugin_workflow_reconcile",
            "Recover an accepted outcome from runtime receipts or an explicitly selected external run without replaying its effects.",
            &[
                workspace.clone(),
                operation.clone(),
                (
                    "external_run",
                    text(
                        "Explicit external run ID when the interrupted attempt has no run receipt.",
                    ),
                ),
            ],
            &["operation"],
        ),
        tool(
            "plugin_workflow_abandon",
            "Acknowledge one or more unresolved stopped operations without deleting external artifacts or replaying effects.",
            &[
                workspace,
                operation,
                (
                    "operations",
                    super::batch_strings(
                        "Retained plugin operation IDs to abandon in parallel; excludes operation.",
                    ),
                ),
                (
                    "reason",
                    text("Reason for acknowledging the retained outcome."),
                ),
            ],
            &["reason"],
        ),
    ]
}

fn workflow_tools() -> Vec<Tool> {
    let workspace = (
        "workspace",
        text(
            "Registered workspace; defaults to the workspace checkout given as project, otherwise the current checkout.",
        ),
    );
    let operation = ("operation", text("Retained plugin operation ID."));
    let mut tools = receipt_tools(workspace.clone(), operation.clone());
    let effect = vec![
        workspace,
        (
            "binding",
            text("Exact feature binding; required when ambiguous."),
        ),
        (
            "request_id",
            text(
                "Fresh 32-digit lowercase hexadecimal operation ID; retries never replay accepted effects.",
            ),
        ),
        (
            "timeout_ms",
            integer(
                1,
                3_600_000,
                "Execution deadline in milliseconds; defaults to 600000.",
            ),
        ),
        (
            "dry_run",
            flag("Prepare the operation without state or process effects."),
        ),
        ("if_digest", text("Expected feature-context digest.")),
    ];
    let mut run = effect.clone();
    run.extend([
        ("plugin", text("Workflow adapter ID, such as speckit.")),
        (
            "workflow",
            text("Installed workflow ID or tool-relative local YAML file."),
        ),
        (
            "inputs",
            strings("Workflow KEY=VALUE inputs, including explicitly reviewed gate decisions."),
        ),
    ]);
    tools.push(tool("plugin_workflow_run", "Run an explicitly requested external workflow through Hub's owned runtime, retaining its identity and review-gate outcome.", &run, &["plugin", "workflow", "request_id"]));
    let mut resume = effect.clone();
    resume.extend([
        operation,
        (
            "inputs",
            strings("Updated workflow KEY=VALUE inputs, including explicit review decisions."),
        ),
    ]);
    tools.push(tool("plugin_workflow_resume", "Resume the exact known paused or failed external run as a new owned attempt without automatically retrying uncertain effects.", &resume, &["operation", "request_id"]));
    let mut check = effect;
    check.extend([
        ("plugin", text("Enabled workflow adapter ID.")),
        ("target", text("Finite named Hub command to execute.")),
        (
            "check",
            text("Task check of open work that receives the evidence; a check of a done step refuses before running."),
        ),
        (
            "workflow_operation",
            text("Optional related workflow operation using the same feature binding."),
        ),
    ]);
    tools.push(tool("plugin_check", "Run one finite Hub command and atomically record its result as evidence on a task check; never marks the check met.", &check, &["plugin", "target", "check", "request_id"]));
    tools
}

fn binding_tools(
    plugin: Property,
    root: Property,
    workspace: Property,
    binding: Property,
) -> Vec<Tool> {
    let mut tools = Vec::new();
    let edits: Vec<Property> = vec![
        workspace,
        (
            "if_revision",
            integer(0, i64::MAX, "Exact task revision last read."),
        ),
        (
            "request_id",
            text("Retry ID: 32 lowercase hexadecimal digits."),
        ),
        ("dry_run", flag("Validate binding change without writing.")),
        (
            "preview_digest",
            text("Digest of the binding preview to apply."),
        ),
    ];
    let mut bind = edits.clone();
    bind.extend([
        plugin,
        root,
        (
            "work",
            text("Explicit external work identity/path relative to tool root."),
        ),
    ]);
    tools.push(tool("plugin_binding_add", "Bind selected external work through a revisioned task change; never imports external tasks.", &bind, &["plugin", "work", "if_revision"]));
    let mut unbind = edits;
    unbind.push(binding);
    unbind.push((
        "bindings",
        super::batch_strings("Exact binding IDs to remove atomically; excludes binding."),
    ));
    tools.push(tool(
        "plugin_binding_remove",
        "Remove one or more bindings through a revisioned task change without touching the external tool.",
        &unbind,
        &["if_revision"],
    ));
    tools
}

#[cfg(test)]
mod tests {
    use super::super::{catalog, read_only};
    use serde_json::json;

    #[test]
    fn plugins_have_valid_tools_and_normalize_through_the_cli() {
        let catalog = catalog().unwrap();
        for (name, arguments) in [
            ("plugin_list", json!({})),
            ("plugin_show", json!({"plugin":"speckit","workspace":"api"})),
            (
                "plugin_binding_add",
                json!({"plugin":"speckit","work":"specs/001-api","if_revision":0}),
            ),
            (
                "plugin_prepare",
                json!({"plugin":"speckit","command":["codex"]}),
            ),
            (
                "plugin_workflow_run",
                json!({"plugin":"speckit","workflow":"review","request_id":"11111111111111111111111111111111","inputs":["verdict=approve"]}),
            ),
            (
                "plugin_workflow_resume",
                json!({"operation":"11111111111111111111111111111111","request_id":"22222222222222222222222222222222"}),
            ),
            ("plugin_workflow_list", json!({})),
            (
                "plugin_workflow_show",
                json!({"operation":"11111111111111111111111111111111"}),
            ),
            (
                "plugin_workflow_reconcile",
                json!({"operation":"11111111111111111111111111111111","external_run":"run-review"}),
            ),
            (
                "plugin_workflow_abandon",
                json!({"operation":"11111111111111111111111111111111","reason":"Reviewed native state"}),
            ),
            (
                "plugin_check",
                json!({"plugin":"speckit","target":"verify","check":"44444444444444444444444444444444","request_id":"33333333333333333333333333333333"}),
            ),
        ] {
            let tool = catalog.get(name).unwrap();
            canonic_mcp_kit::schema::validate(&tool.input_schema, &arguments).unwrap();
            assert!(crate::interface::mcp::commands::command(name, &arguments).is_some());
        }
        assert!(read_only("plugin_prepare"));
        assert!(!read_only("plugin_binding_add"));
        assert!(read_only("plugin_workflow_show"));
        assert!(!read_only("plugin_workflow_reconcile"));
        assert!(catalog.get("plugin_launch").is_none());
    }
}
