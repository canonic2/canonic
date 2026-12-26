//! Task tools share the same mutations and constraints as `hub task`.

use super::{Property, tool};
use canonic_mcp_kit::Tool;
use serde_json::{Value, json};

const CHANGES: &[(&str, &str)] = &[
    (
        "task_update",
        "Change the task's goal, description, priority or labels at the revision you read.",
    ),
    (
        "task_import",
        "Apply an ordered change list, or merge or replace from a task_export JSON document, atomically.",
    ),
    ("task_step_add", "Add a step; starts no agent or process."),
    (
        "task_step_update",
        "Edit a step's text, parent, order or prerequisites, or start, complete, cancel or reopen it.",
    ),
    (
        "task_step_remove",
        "Remove explicitly selected steps; references to them must be removed in the same change.",
    ),
    (
        "task_check_add",
        "Add a \"done when\" check to the task or to one step.",
    ),
    (
        "task_check_update",
        "Record a check's state, result and evidence together, or edit its text; recording evidence runs nothing.",
    ),
    ("task_check_remove", "Remove a check."),
    (
        "task_note_add",
        "Add a note to the task; task_show returns saved notes.",
    ),
    ("task_note_update", "Edit a note's text or related IDs."),
    ("task_note_remove", "Remove a note."),
];

fn text(description: &str) -> Value {
    json!({"type":"string","description":description})
}
fn strings(description: &str) -> Value {
    json!({"type":"array","items":{"type":"string"},"description":description})
}
fn limit() -> Property {
    (
        "limit",
        canonic_mcp_kit::page::Limits::STANDARD.properties()["limit"].clone(),
    )
}
fn cursor() -> Property {
    (
        "cursor",
        canonic_mcp_kit::page::Limits::STANDARD.properties()["cursor"].clone(),
    )
}

/// The workspace selector of task tools.
fn workspace() -> Property {
    (
        "workspace",
        text(
            "Workspace ID, name or project#workspace; defaults to the workspace checkout given as project, otherwise the one containing the server's working directory.",
        ),
    )
}

fn common(optional_revision: bool) -> Vec<Property> {
    let revision_description = if optional_revision {
        "Optional task revision guard; a changed task refuses. Omit to append without checking the revision."
    } else {
        "The task revision you read; a changed task refuses."
    };
    vec![
        workspace(),
        (
            "if_revision",
            json!({"type":"integer","minimum":0,"description":revision_description}),
        ),
        (
            "request_id",
            json!({"type":"string","minLength":32,"maxLength":32,"pattern":"^[0-9a-f]{32}$","description":"32 lowercase hexadecimal digits identifying a retry."}),
        ),
        (
            "dry_run",
            json!({"type":"boolean","description":"Validate and review effects without writing the task, history or retry records."}),
        ),
        (
            "preview_digest",
            text("Digest returned by the matching dry run; a different proposal refuses."),
        ),
    ]
}

pub(super) fn tools() -> Vec<Tool> {
    let mut tools = vec![
        tool(
            "task_show",
            "Read the current workspace's saved task; section: summary returns its goal, description, progress, next steps, pending checks and latest notes without starting work.",
            &[
                workspace(),
                (
                    "section",
                    json!({"type":"string","enum":["summary","steps","checks","notes","messages"],"description":"Omit for the task's own fields; messages lists agent reports and delivered messages, newest first."}),
                ),
                cursor(),
                limit(),
            ],
            &[],
        ),
        tool(
            "task_history",
            "Read bounded task revision history.",
            &[workspace(), cursor(), limit()],
            &[],
        ),
        tool(
            "task_export",
            "Export one task revision as paginated JSON or Markdown text.",
            &[
                workspace(),
                (
                    "format",
                    json!({"type":"string","enum":["json","markdown"],"description":"Versioned JSON, importable with task_import, or human-readable Markdown."}),
                ),
                cursor(),
                limit(),
            ],
            &[],
        ),
        tool(
            "task_step_list",
            "Page steps by ID with status, prerequisites, checks and derived readiness.",
            &[workspace(), cursor(), limit()],
            &[],
        ),
        tool(
            "task_step_next",
            "Read steps ready to start, without claiming them; a task with no steps can still have a goal in task_show with section: summary.",
            &[
                workspace(),
                (
                    "all",
                    json!({"type":"boolean","description":"Cover every workspace in the project, ordered by priority; excludes workspace."}),
                ),
                cursor(),
                limit(),
            ],
            &[],
        ),
    ];
    for (name, description) in CHANGES {
        let optional_revision =
            matches!(*name, "task_note_add" | "task_check_add" | "task_step_add");
        let mut properties = common(optional_revision);
        let mut required = if optional_revision {
            Vec::new()
        } else {
            vec!["if_revision"]
        };
        if *name == "task_import" {
            properties.extend([
                ("changes",json!({"type":"array","minItems":1,"maxItems":128,"description":"A change list applied together or not at all; give this or document. op names a task mutation (update, step_add, step_update, step_remove, check_add, check_update, check_remove, note_add, note_update, note_remove), fields holds the arguments of its task_* tool, and an addition's key lets later changes refer to it as @key.","items":{"type":"object","properties":{"op":{"type":"string","minLength":1},"fields":{"type":"object"},"key":{"type":"string"}},"required":["op","fields"],"additionalProperties":false}})),
                (
                    "document",
                    json!({"type":"object","description":"A task_export JSON document; give this or changes, with mode."}),
                ),
                (
                    "mode",
                    json!({"type":"string","enum":["merge","replace"],"description":"With document: merge supplied records or replace the task."}),
                ),
            ]);
        } else {
            for field in fields(name) {
                properties.push((field, schema(field)));
            }
            if name.ends_with("_update") && *name != "task_update" {
                required.push("id");
            }
            match *name {
                "task_step_add" => required.push("title"),
                "task_check_add" | "task_note_add" => required.push("text"),
                _ => {}
            }
        }
        tools.push(tool(name, description, &properties, &required));
    }
    tools
}

fn fields(name: &str) -> &'static [&'static str] {
    match name {
        "task_update" => &["goal", "clear_goal", "description", "priority", "labels"],
        "task_step_add" => &[
            "title",
            "description",
            "status",
            "parent_id",
            "depends_on",
            "result",
            "reason",
            "before",
            "after",
            "position",
        ],
        "task_step_update" => &[
            "id",
            "title",
            "description",
            "status",
            "parent_id",
            "depends_on",
            "result",
            "reason",
            "before",
            "after",
            "position",
        ],
        "task_check_add" => &["scope", "text", "state", "result", "reason", "add_evidence"],
        "task_check_update" => &[
            "id",
            "text",
            "state",
            "result",
            "reason",
            "add_evidence",
            "remove_evidence",
        ],
        "task_note_add" => &["text", "related"],
        "task_note_update" => &["id", "text", "related"],
        _ => &["id", "ids"],
    }
}

fn schema(field: &str) -> Value {
    match field {
        "ids" => {
            super::batch_strings("IDs of steps, checks or notes to remove atomically; excludes id.")
        }
        "clear_goal" => {
            json!({"type":"boolean","description":"Clear the goal explicitly; excludes goal."})
        }
        "parent_id" => {
            json!({"type":["string","null"],"description":"Parent step ID; null moves the step to the top level."})
        }
        "scope" => {
            json!({"type":"object","description":"The task, or one step by step_id; omitted means the task.","properties":{"kind":{"type":"string","enum":["task","step"]},"step_id":{"type":"string"}},"required":["kind"],"additionalProperties":false})
        }
        "add_evidence" => {
            json!({"type":"array","maxItems":16,"description":"Evidence entries to record on the check: a summary and at most one reference. Hub never treats a recorded claim as verified.","items":{"type":"object","properties":{
                "summary":{"type":"string","description":"What was observed."},
                "url":{"type":"string","description":"An http(s) URL; it is not fetched."},
                "path":{"type":"string","description":"A project-relative path; it is not read."},
                "execution_id":{"type":"string","description":"A Hub execution ID."},
                "operation_id":{"type":"string","description":"A Hub operation ID."}
            },"required":["summary"],"additionalProperties":false}})
        }
        "remove_evidence" => strings("Evidence entry IDs to remove from the check."),
        "depends_on" => strings("Replace prerequisite step IDs."),
        "labels" => strings("Replace the labels."),
        "related" => strings("Replace related step and check IDs."),
        "priority" => {
            json!({"type":"string","enum":["low","normal","high","urgent"],"description":"Priority."})
        }
        "status" => {
            json!({"type":"string","enum":["todo","in_progress","done","cancelled"],"description":"Step status; cancelling, reopening or returning to todo needs a reason."})
        }
        "state" => {
            json!({"type":"string","enum":["pending","met","waived"],"description":"met needs a result or evidence; waived needs a reason."})
        }
        "position" => {
            json!({"type":"string","enum":["first","last"],"description":"First or last among the step's siblings."})
        }
        _ => text(match field {
            "id" => "ID of the step, check or note.",
            "goal" => "Desired outcome; whitespace-only goals refuse.",
            "description" => "Markdown context; an empty string clears it.",
            "result" => "What the work achieved, or why the check is met.",
            "reason" => "Why work is cancelled or reopened, or why a check is waived.",
            "title" => "Step title.",
            "text" => "Check or note text.",
            "before" => "Place the step before this sibling ID.",
            "after" => "Place the step after this sibling ID.",
            _ => "Field value.",
        }),
    }
}
