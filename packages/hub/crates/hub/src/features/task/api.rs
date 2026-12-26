//! `hub task` arguments and MCP-to-CLI normalization for the workspace's task.

use super::model::{Change, Input};
use crate::workspaces::{Error, Result};
use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

/// The workspace whose task a command reads or changes.
#[derive(Debug, Clone, Default, Args)]
pub struct Selection {
    /// Workspace ID, unambiguous name or project#name; defaults to the workspace containing the current directory.
    #[arg(short = 'w', long = "workspace", value_name = "WORKSPACE")]
    pub(crate) workspace: Option<String>,
}

#[derive(Debug, Clone, Default, Args)]
pub struct Page {
    /// Continue a page with the same workspace, section and filters.
    #[arg(long)]
    pub(crate) cursor: Option<String>,
    /// Maximum objects or text chunks in one page (1–100).
    #[arg(long)]
    pub(crate) limit: Option<usize>,
}

#[derive(Debug, Clone, Default, Args)]
pub struct MutationArgs {
    /// Workspace ID, unambiguous name or project#name; defaults to the workspace containing the current directory.
    #[arg(short = 'w', long = "workspace", value_name = "WORKSPACE")]
    pub(crate) workspace: Option<String>,
    /// The task revision you read; a changed task refuses.
    #[arg(long, required = true)]
    pub(crate) if_revision: u64,
    /// Reuse a 32-digit hexadecimal ID to retrieve the same accepted change.
    #[arg(long)]
    pub(crate) request_id: Option<String>,
    /// Validate the change and return a short review and digest without writing.
    #[arg(long = "dry-run")]
    pub(crate) preview: bool,
    /// Require the digest returned by the matching dry run before applying.
    #[arg(long)]
    pub(crate) preview_digest: Option<String>,
    /// Inspect one preview item as change:INDEX (zero-based) or record:ID.
    #[arg(long, requires = "preview")]
    pub(crate) inspect: Option<String>,
    /// Continue an oversized preview item at its returned byte offset.
    #[arg(long, requires = "inspect")]
    pub(crate) offset: Option<usize>,
}

#[derive(Debug, Clone, Default, Args)]
pub struct AppendMutationArgs {
    /// Workspace ID, unambiguous name or project#name; defaults to the workspace containing the current directory.
    #[arg(short = 'w', long = "workspace", value_name = "WORKSPACE")]
    pub(crate) workspace: Option<String>,
    /// Optional task revision guard; a changed task refuses. Omit to append without checking the revision.
    #[arg(long)]
    pub(crate) if_revision: Option<u64>,
    /// Reuse a 32-digit hexadecimal ID to retrieve the same accepted change.
    #[arg(long)]
    pub(crate) request_id: Option<String>,
    /// Validate the change and return a short review and digest without writing.
    #[arg(long = "dry-run")]
    pub(crate) preview: bool,
    /// Require the digest returned by the matching dry run before applying.
    #[arg(long)]
    pub(crate) preview_digest: Option<String>,
    /// Inspect one preview item as change:INDEX (zero-based) or record:ID.
    #[arg(long, requires = "preview")]
    pub(crate) inspect: Option<String>,
    /// Continue an oversized preview item at its returned byte offset.
    #[arg(long, requires = "inspect")]
    pub(crate) offset: Option<usize>,
}

#[derive(Debug, Clone, Default, Args)]
pub struct UpdateArgs {
    #[command(flatten)]
    pub(crate) mutation: MutationArgs,
    /// Set the desired outcome; whitespace-only goals refuse.
    #[arg(long, conflicts_with = "clear_goal")]
    pub(crate) goal: Option<String>,
    /// Read the goal from a UTF-8 file.
    #[arg(long, conflicts_with_all = ["goal", "clear_goal"])]
    pub(crate) goal_file: Option<PathBuf>,
    /// Clear the goal.
    #[arg(long)]
    pub(crate) clear_goal: bool,
    /// Set Markdown context; an empty string clears it.
    #[arg(long)]
    pub(crate) description: Option<String>,
    /// Read the description from a UTF-8 file.
    #[arg(long, conflicts_with = "description")]
    pub(crate) description_file: Option<PathBuf>,
    /// Set priority: low, normal, high or urgent.
    #[arg(long, value_parser = ["low", "normal", "high", "urgent"])]
    pub(crate) priority: Option<String>,
    /// Replace the labels with this comma-separated list.
    #[arg(long, value_delimiter = ',')]
    pub(crate) labels: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Args)]
pub struct ExportArgs {
    #[command(flatten)]
    pub(crate) selection: Selection,
    /// Export versioned JSON or human-readable Markdown.
    #[arg(long, default_value = "json", value_parser = ["json", "markdown"])]
    pub(crate) format: String,
    /// Write one complete revision to this file instead of standard output.
    #[arg(long,conflicts_with_all=["cursor","limit"])]
    pub(crate) output: Option<PathBuf>,
    /// Atomically replace an existing export file.
    #[arg(long, requires = "output")]
    pub(crate) overwrite: bool,
    #[command(flatten)]
    pub(crate) page: Page,
}

#[derive(Debug, Clone, Default, Args)]
pub struct ImportArgs {
    #[command(flatten)]
    pub(crate) mutation: MutationArgs,
    /// A JSON change list (an array, or an object holding only changes), or a task export.
    #[arg(long)]
    pub(crate) file: PathBuf,
    /// For a task export: merge supplied records or replace the task.
    #[arg(long, value_parser = ["merge", "replace"])]
    pub(crate) mode: Option<String>,
}

#[derive(Debug, Clone, Default, Args)]
pub struct StepFields {
    /// Step title.
    #[arg(long)]
    pub(crate) title: Option<String>,
    /// Markdown description; an empty string clears it.
    #[arg(long)]
    pub(crate) description: Option<String>,
    /// Read the description from a UTF-8 file.
    #[arg(long, conflicts_with = "description")]
    pub(crate) description_file: Option<PathBuf>,
    /// Status: `todo`, `in_progress`, `done` or `cancelled`.
    #[arg(long, value_parser = ["todo", "in_progress", "done", "cancelled"])]
    pub(crate) status: Option<String>,
    /// Place the step under this parent step.
    #[arg(long, conflicts_with = "top_level")]
    pub(crate) parent: Option<String>,
    /// Move the step to the top level.
    #[arg(long)]
    pub(crate) top_level: bool,
    /// Replace prerequisite step IDs with this comma-separated list.
    #[arg(long, value_delimiter = ',')]
    pub(crate) depends_on: Option<Vec<String>>,
    /// Record what the completed step achieved.
    #[arg(long)]
    pub(crate) result: Option<String>,
    /// Explain a cancellation, a reopening or a return to todo.
    #[arg(long)]
    pub(crate) reason: Option<String>,
    /// Place the step before this sibling.
    #[arg(long, conflicts_with_all = ["after", "position"])]
    pub(crate) before: Option<String>,
    /// Place the step after this sibling.
    #[arg(long, conflicts_with = "position")]
    pub(crate) after: Option<String>,
    /// Place the step first or last among its siblings.
    #[arg(long, value_parser = ["first", "last"])]
    pub(crate) position: Option<String>,
    /// Additional fields as a JSON object, such as an explicit empty `depends_on`.
    #[arg(long)]
    pub(crate) fields_json: Option<String>,
}

#[derive(Debug, Clone, Default, Args)]
pub struct CheckFields {
    /// What must be true.
    #[arg(long)]
    pub(crate) text: Option<String>,
    /// State: pending, met or waived.
    #[arg(long, value_parser = ["pending", "met", "waived"])]
    pub(crate) state: Option<String>,
    /// Why the check is met.
    #[arg(long)]
    pub(crate) result: Option<String>,
    /// Why the check is waived.
    #[arg(long)]
    pub(crate) reason: Option<String>,
    /// Record an evidence entry with this summary; recording runs nothing.
    #[arg(long, value_name = "SUMMARY")]
    pub(crate) evidence: Option<String>,
    /// Link the evidence to an http(s) URL; it is not fetched.
    #[arg(long, requires = "evidence", conflicts_with_all = ["evidence_path", "evidence_execution", "evidence_operation"])]
    pub(crate) evidence_url: Option<String>,
    /// Link the evidence to a project-relative path; it is not read.
    #[arg(long, requires = "evidence", conflicts_with_all = ["evidence_execution", "evidence_operation"])]
    pub(crate) evidence_path: Option<String>,
    /// Link the evidence to a Hub execution ID.
    #[arg(long, requires = "evidence", conflicts_with = "evidence_operation")]
    pub(crate) evidence_execution: Option<String>,
    /// Link the evidence to a Hub operation ID.
    #[arg(long, requires = "evidence")]
    pub(crate) evidence_operation: Option<String>,
    /// Additional fields as a JSON object, such as several `add_evidence` entries.
    #[arg(long)]
    pub(crate) fields_json: Option<String>,
}

#[derive(Debug, Clone, Default, Args)]
pub struct NoteFields {
    /// Replace the related step and check IDs with this comma-separated list.
    #[arg(long, value_delimiter = ',')]
    pub(crate) related: Option<Vec<String>>,
}

#[derive(Debug, Clone, Subcommand)]
pub enum StepCommand {
    /// Page steps by ID with status, prerequisites and readiness.
    List {
        #[command(flatten)]
        selection: Selection,
        #[command(flatten)]
        page: Page,
    },
    /// Show steps ready to start without starting them; --all covers every workspace in the project.
    Next {
        #[command(flatten)]
        selection: Selection,
        /// Read every workspace of the project, ordered by priority.
        #[arg(long, conflicts_with = "workspace")]
        all: bool,
        /// Continue the same actionable-step query.
        #[arg(long)]
        cursor: Option<String>,
        /// Maximum steps to return (1–100; default 50).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Add a step; starts no agent or process.
    Add {
        #[command(flatten)]
        mutation: AppendMutationArgs,
        #[command(flatten)]
        fields: Box<StepFields>,
    },
    /// Edit a step's text, parent, order, prerequisites or status.
    Update {
        /// Step ID.
        step: String,
        #[command(flatten)]
        mutation: MutationArgs,
        #[command(flatten)]
        fields: Box<StepFields>,
    },
    /// Remove one or more steps; references to them must be removed first or in the same change.
    Remove {
        /// Step IDs.
        #[arg(required = true, num_args = 1.., value_name = "STEP")]
        steps: Vec<String>,
        #[command(flatten)]
        mutation: MutationArgs,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum CheckCommand {
    /// Add a "done when" check to the task, or to one step with --step.
    Add {
        #[command(flatten)]
        mutation: AppendMutationArgs,
        /// The step this check belongs to; omitted, the task.
        #[arg(long)]
        step: Option<String>,
        #[command(flatten)]
        fields: Box<CheckFields>,
    },
    /// Record a check's state, result and evidence, or edit its text.
    Update {
        /// Check ID.
        check: String,
        #[command(flatten)]
        mutation: MutationArgs,
        #[command(flatten)]
        fields: Box<CheckFields>,
        /// Remove this evidence entry; repeat for several.
        #[arg(long, value_name = "EVIDENCE")]
        remove_evidence: Vec<String>,
    },
    /// Remove one or more checks.
    Remove {
        /// Check IDs.
        #[arg(required = true, num_args = 1.., value_name = "CHECK")]
        checks: Vec<String>,
        #[command(flatten)]
        mutation: MutationArgs,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum NoteCommand {
    /// Add a note to the task.
    Add {
        #[command(flatten)]
        mutation: AppendMutationArgs,
        /// Note text.
        #[arg(long)]
        text: String,
        #[command(flatten)]
        fields: NoteFields,
    },
    /// Edit a note's text or related IDs.
    Update {
        /// Note ID.
        note: String,
        #[command(flatten)]
        mutation: MutationArgs,
        /// Note text.
        #[arg(long)]
        text: Option<String>,
        #[command(flatten)]
        fields: NoteFields,
    },
    /// Remove one or more notes.
    Remove {
        /// Note IDs.
        #[arg(required = true, num_args = 1.., value_name = "NOTE")]
        notes: Vec<String>,
        #[command(flatten)]
        mutation: MutationArgs,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum TaskCommand {
    /// Show the task: goal, description, priority and labels, or one section.
    Show {
        #[command(flatten)]
        selection: Selection,
        /// Read the summary (with the latest notes and agent messages), steps, checks, notes or agent messages.
        #[arg(long, value_parser = ["summary", "steps", "checks", "notes", "messages"])]
        section: Option<String>,
        #[command(flatten)]
        page: Page,
    },
    /// Change goal, description, priority or labels.
    Update(Box<UpdateArgs>),
    /// Read bounded revision history.
    History {
        #[command(flatten)]
        selection: Selection,
        #[command(flatten)]
        page: Page,
    },
    /// Export one revision as JSON or Markdown, to standard output or a file.
    Export(ExportArgs),
    /// Apply a change list, or merge or replace from a task export, atomically.
    Import(ImportArgs),
    /// Manage the ordered steps.
    Step {
        #[command(subcommand)]
        command: StepCommand,
    },
    /// Manage "done when" checks and their evidence.
    Check {
        #[command(subcommand)]
        command: CheckCommand,
    },
    /// Manage free-text notes.
    Note {
        #[command(subcommand)]
        command: NoteCommand,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum Commands {
    /// The workspace's task: goal, description, steps, checks and notes.
    Task {
        #[command(subcommand)]
        command: TaskCommand,
    },
    #[command(skip)]
    Tool { name: String, arguments: Value },
}

/// Task reads: they change nothing.
pub(crate) fn read_only(name: &str) -> bool {
    matches!(
        name,
        "task_show" | "task_history" | "task_export" | "task_step_list" | "task_step_next"
    )
}

impl Commands {
    pub(crate) fn input(&self) -> Result<(String, Input)> {
        match self {
            Self::Tool { name, arguments } => {
                Ok((name.clone(), super::records::decode(arguments.clone())?))
            }
            Self::Task { command } => task(command),
        }
    }
}

fn read(name: &str, selection: &Selection, page: &Page) -> (String, Input) {
    (
        name.into(),
        Input {
            workspace: selection.workspace.clone().unwrap_or_default(),
            cursor: page.cursor.clone(),
            limit: page.limit,
            ..Input::default()
        },
    )
}

pub(crate) fn mutation_input(args: &MutationArgs, changes: Vec<Change>) -> Input {
    Input {
        workspace: args.workspace.clone().unwrap_or_default(),
        if_revision: Some(args.if_revision),
        request_id: args.request_id.clone(),
        preview: args.preview,
        preview_digest: args.preview_digest.clone(),
        inspect: args.inspect.clone(),
        offset: args.offset,
        changes,
        ..Input::default()
    }
}

fn single_append(
    name: &str,
    op: &str,
    args: &AppendMutationArgs,
    fields: Map<String, Value>,
) -> (String, Input) {
    (
        name.into(),
        Input {
            workspace: args.workspace.clone().unwrap_or_default(),
            if_revision: args.if_revision,
            request_id: args.request_id.clone(),
            preview: args.preview,
            preview_digest: args.preview_digest.clone(),
            inspect: args.inspect.clone(),
            offset: args.offset,
            changes: vec![Change {
                op: op.into(),
                fields: Value::Object(fields),
                key: None,
            }],
            ..Input::default()
        },
    )
}

fn single(
    name: &str,
    op: &str,
    args: &MutationArgs,
    fields: Map<String, Value>,
) -> (String, Input) {
    (
        name.into(),
        mutation_input(
            args,
            vec![Change {
                op: op.into(),
                fields: Value::Object(fields),
                key: None,
            }],
        ),
    )
}

/// Inserts each supplied option under its wire name.
fn set(fields: &mut Map<String, Value>, entries: &[(&str, Option<Value>)]) {
    for (key, value) in entries {
        if let Some(value) = value {
            fields.insert((*key).into(), value.clone());
        }
    }
}

fn extra(fields: &mut Map<String, Value>, json: Option<&String>) -> Result<()> {
    let Some(text) = json else {
        return Ok(());
    };
    let extra: Value = serde_json::from_str(text)
        .map_err(|error| Error::new("task_invalid", format!("fields-json: {error}")))?;
    let object = extra
        .as_object()
        .ok_or_else(|| Error::new("task_invalid", "fields-json must be an object"))?;
    for (key, value) in object {
        if fields.insert(key.clone(), value.clone()).is_some() {
            return Err(Error::new(
                "task_invalid",
                format!("field {key} was supplied twice"),
            ));
        }
    }
    Ok(())
}

fn update_fields(args: &UpdateArgs) -> Result<Map<String, Value>> {
    let mut fields = Map::new();
    let goal = match &args.goal_file {
        Some(path) => Some(file_text(path)?),
        None => args.goal.clone(),
    };
    let description = match &args.description_file {
        Some(path) => Some(file_text(path)?),
        None => args.description.clone(),
    };
    set(
        &mut fields,
        &[
            ("goal", goal.map(Value::from)),
            ("clear_goal", args.clear_goal.then_some(json!(true))),
            ("description", description.map(Value::from)),
            ("priority", args.priority.clone().map(Value::from)),
            ("labels", args.labels.as_ref().map(|v| json!(v))),
        ],
    );
    Ok(fields)
}

fn step_fields(id: Option<&str>, args: &StepFields) -> Result<Map<String, Value>> {
    let mut fields = Map::new();
    let description = match &args.description_file {
        Some(path) => Some(file_text(path)?),
        None => args.description.clone(),
    };
    set(
        &mut fields,
        &[
            ("id", id.map(Value::from)),
            ("title", args.title.clone().map(Value::from)),
            ("description", description.map(Value::from)),
            ("status", args.status.clone().map(Value::from)),
            (
                "parent_id",
                if args.top_level {
                    Some(Value::Null)
                } else {
                    args.parent.clone().map(Value::from)
                },
            ),
            ("depends_on", args.depends_on.as_ref().map(|v| json!(v))),
            ("result", args.result.clone().map(Value::from)),
            ("reason", args.reason.clone().map(Value::from)),
            ("before", args.before.clone().map(Value::from)),
            ("after", args.after.clone().map(Value::from)),
            ("position", args.position.clone().map(Value::from)),
        ],
    );
    extra(&mut fields, args.fields_json.as_ref())?;
    Ok(fields)
}

fn check_fields(id: Option<&str>, args: &CheckFields) -> Result<Map<String, Value>> {
    let mut fields = Map::new();
    let evidence = args.evidence.as_ref().map(|summary| {
        let mut entry = Map::new();
        entry.insert("summary".into(), json!(summary));
        set(
            &mut entry,
            &[
                ("url", args.evidence_url.clone().map(Value::from)),
                ("path", args.evidence_path.clone().map(Value::from)),
                (
                    "execution_id",
                    args.evidence_execution.clone().map(Value::from),
                ),
                (
                    "operation_id",
                    args.evidence_operation.clone().map(Value::from),
                ),
            ],
        );
        json!([entry])
    });
    set(
        &mut fields,
        &[
            ("id", id.map(Value::from)),
            ("text", args.text.clone().map(Value::from)),
            ("state", args.state.clone().map(Value::from)),
            ("result", args.result.clone().map(Value::from)),
            ("reason", args.reason.clone().map(Value::from)),
            ("add_evidence", evidence),
        ],
    );
    extra(&mut fields, args.fields_json.as_ref())?;
    Ok(fields)
}

#[expect(
    clippy::too_many_lines,
    reason = "One exhaustive match maps every task subcommand to its change operation"
)]
fn task(command: &TaskCommand) -> Result<(String, Input)> {
    Ok(match command {
        TaskCommand::Show {
            selection,
            section,
            page,
        } => {
            let mut result = read("task_show", selection, page);
            result.1.section = section.clone().unwrap_or_default();
            result
        }
        TaskCommand::History { selection, page } => read("task_history", selection, page),
        TaskCommand::Export(args) => {
            let mut result = read("task_export", &args.selection, &args.page);
            result.1.format.clone_from(&args.format);
            result.1.output.clone_from(&args.output);
            result.1.overwrite = args.overwrite;
            result
        }
        TaskCommand::Update(args) => single(
            "task_update",
            "update",
            &args.mutation,
            update_fields(args)?,
        ),
        TaskCommand::Import(args) => import(args)?,
        TaskCommand::Step { command } => match command {
            StepCommand::List { selection, page } => read("task_step_list", selection, page),
            StepCommand::Next {
                selection,
                all,
                limit,
                cursor,
            } => {
                let mut result = read("task_step_next", selection, &Page::default());
                result.1.limit = *limit;
                result.1.cursor.clone_from(cursor);
                result.1.all = *all;
                result
            }
            StepCommand::Add { mutation, fields } => single_append(
                "task_step_add",
                "step_add",
                mutation,
                step_fields(None, fields)?,
            ),
            StepCommand::Update {
                step,
                mutation,
                fields,
            } => single(
                "task_step_update",
                "step_update",
                mutation,
                step_fields(Some(step), fields)?,
            ),
            StepCommand::Remove { steps, mutation } => {
                crate::interface::batch::validate_items(steps, "step")?;
                let changes = steps
                    .iter()
                    .map(|step| Change {
                        op: "step_remove".into(),
                        fields: json!({"id": step}),
                        key: None,
                    })
                    .collect();
                ("task_step_remove".into(), mutation_input(mutation, changes))
            }
        },
        TaskCommand::Check { command } => match command {
            CheckCommand::Add {
                mutation,
                step,
                fields,
            } => {
                let mut fields = check_fields(None, fields)?;
                if let Some(step) = step {
                    fields.insert("scope".into(), json!({"kind":"step","step_id":step}));
                }
                single_append("task_check_add", "check_add", mutation, fields)
            }
            CheckCommand::Update {
                check,
                mutation,
                fields,
                remove_evidence,
            } => {
                let mut fields = check_fields(Some(check), fields)?;
                if !remove_evidence.is_empty() {
                    fields.insert("remove_evidence".into(), json!(remove_evidence));
                }
                single("task_check_update", "check_update", mutation, fields)
            }
            CheckCommand::Remove { checks, mutation } => {
                crate::interface::batch::validate_items(checks, "check")?;
                let changes = checks
                    .iter()
                    .map(|check| Change {
                        op: "check_remove".into(),
                        fields: json!({"id": check}),
                        key: None,
                    })
                    .collect();
                (
                    "task_check_remove".into(),
                    mutation_input(mutation, changes),
                )
            }
        },
        TaskCommand::Note { command } => match command {
            NoteCommand::Add {
                mutation,
                text,
                fields,
            } => {
                let mut map = Map::from_iter([("text".into(), json!(text))]);
                set(
                    &mut map,
                    &[("related", fields.related.as_ref().map(|v| json!(v)))],
                );
                single_append("task_note_add", "note_add", mutation, map)
            }
            NoteCommand::Update {
                note,
                mutation,
                text,
                fields,
            } => {
                let mut map = Map::from_iter([("id".into(), json!(note))]);
                set(
                    &mut map,
                    &[
                        ("text", text.clone().map(Value::from)),
                        ("related", fields.related.as_ref().map(|v| json!(v))),
                    ],
                );
                single("task_note_update", "note_update", mutation, map)
            }
            NoteCommand::Remove { notes, mutation } => {
                crate::interface::batch::validate_items(notes, "note")?;
                let changes = notes
                    .iter()
                    .map(|note| Change {
                        op: "note_remove".into(),
                        fields: json!({"id": note}),
                        key: None,
                    })
                    .collect();
                ("task_note_remove".into(), mutation_input(mutation, changes))
            }
        },
    })
}

/// A file holds either a change list or a task export; only an export takes a mode.
fn import(args: &ImportArgs) -> Result<(String, Input)> {
    let value: Value = serde_json::from_str(&file_text(&args.file)?)
        .map_err(|error| Error::new("task_invalid", format!("import file: {error}")))?;
    let changes = match &value {
        Value::Array(_) => Some(value.clone()),
        Value::Object(object) if object.keys().all(|key| key == "changes") => {
            Some(object.get("changes").cloned().unwrap_or_default())
        }
        _ => None,
    };
    let mut input = mutation_input(&args.mutation, Vec::new());
    match (changes, &args.mode) {
        (Some(changes), None) => input.changes = super::records::decode(changes)?,
        (Some(_), Some(_)) => {
            return Err(Error::new(
                "task_invalid",
                "a change list takes no --mode; workspace, revision and retry flags belong to the command",
            ));
        }
        (None, Some(mode)) => {
            input.document = Some(value);
            input.mode.clone_from(mode);
        }
        (None, None) => {
            return Err(Error::new(
                "task_invalid",
                "importing a task export needs --mode merge or --mode replace",
            ));
        }
    }
    Ok(("task_import".into(), input))
}

pub(crate) fn file_text(path: &std::path::Path) -> Result<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(512 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 512 * 1024 {
        return Err(Error::new("task_capacity", "task input exceeds 512 KiB"));
    }
    String::from_utf8(bytes)
        .map_err(|_| Error::new("task_invalid", "input file must contain UTF-8"))
}

/// Maps a `task_*` MCP tool to the CLI command it mirrors.
pub(crate) fn tool(name: &str, args: &Value) -> Option<crate::interface::cli::Command> {
    // The public input is dry_run; a preview field is not an alias.
    if args.get("preview").is_some() {
        return None;
    }
    let op = match name.strip_prefix("task_")? {
        "update" => "update",
        op @ ("step_add" | "step_update" | "step_remove" | "check_add" | "check_update"
        | "check_remove" | "note_add" | "note_update" | "note_remove") => op,
        "import" | "show" | "history" | "export" | "step_list" | "step_next" => "",
        _ => return None,
    };
    let mut input = Input {
        workspace: args["workspace"].as_str().unwrap_or_default().into(),
        if_revision: args["if_revision"].as_u64(),
        request_id: args["request_id"].as_str().map(str::to_owned),
        preview: args["dry_run"].as_bool().unwrap_or(false),
        preview_digest: args["preview_digest"].as_str().map(str::to_owned),
        inspect: args["inspect"].as_str().map(str::to_owned),
        offset: args["offset"]
            .as_u64()
            .and_then(|v| usize::try_from(v).ok()),
        section: args["section"].as_str().unwrap_or_default().into(),
        cursor: args["cursor"].as_str().map(str::to_owned),
        limit: args["limit"].as_u64().and_then(|v| usize::try_from(v).ok()),
        format: args["format"].as_str().unwrap_or("json").into(),
        mode: args["mode"].as_str().unwrap_or_default().into(),
        document: args.get("document").cloned(),
        all: args["all"].as_bool().unwrap_or(false),
        ..Input::default()
    };
    if name == "task_import" {
        if let Some(changes) = args.get("changes") {
            input.changes = serde_json::from_value(changes.clone()).ok()?;
        }
    } else if matches!(op, "step_remove" | "check_remove" | "note_remove")
        && let Some(ids) = args.get("ids").and_then(Value::as_array)
    {
        input.changes = ids
            .iter()
            .filter_map(Value::as_str)
            .map(|id| Change {
                op: op.into(),
                fields: json!({"id": id}),
                key: None,
            })
            .collect();
    } else if !op.is_empty() {
        let mut fields = args.clone();
        for key in [
            "project",
            "workspace",
            "if_revision",
            "request_id",
            "dry_run",
            "preview_digest",
            "inspect",
            "offset",
        ] {
            fields.as_object_mut()?.remove(key);
        }
        input.changes = vec![Change {
            op: op.into(),
            fields,
            key: None,
        }];
    }
    Some(crate::interface::cli::Command::Planning(Commands::Tool {
        name: name.into(),
        arguments: serde_json::to_value(input).ok()?,
    }))
}
