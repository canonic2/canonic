//! Validated selection rounds. These retain inputs, never mutation authority:
//! an answer about checkout hooks is saved, and the call it belongs to then
//! starts over and checks it again.
use super::{commands, configuration, envelopes, input};
use crate::checkout::hooks::approval::{Decision, Review};
use crate::interface::{cli::Cli, hook_approval};
use crate::workspaces;
use canonic_mcp_kit::{
    RequestContext, RpcError,
    elicitation::{Action, Answer, Form, Request, Requests},
    stdio::Outcome,
};
use serde_json::{Value, json};

pub(super) struct Selection {
    pub question: Request,
    arguments: Value,
    purpose: Purpose,
}

enum Purpose {
    /// The answer supplies these arguments of the call.
    Arguments(Vec<&'static str>),
    /// The answer says whether checkouts run these hook commands.
    Hooks(Box<Review>),
}

/// The form field for [`Purpose::Hooks`] and its choices.
const HOOKS: &str = "commands";
const RUN: &str = "run";
const SKIP: &str = "skip";

impl Selection {
    pub(super) fn answer(&self, answer: Answer) -> Result<Value, Value> {
        let fields = match &self.purpose {
            Purpose::Arguments(fields) => fields,
            Purpose::Hooks(review) => {
                return decide(review, &answer).map(|()| self.arguments.clone());
            }
        };
        match answer {
            Answer::Response(response) if response.action == Action::Accept => {
                let Some(content) = response.content else {
                    return Err(fallback());
                };
                let mut arguments = self.arguments.clone();
                for field in fields {
                    let Some(value) = content.get(*field) else {
                        return Err(fallback());
                    };
                    arguments[*field] = value.clone();
                }
                let object = arguments.as_object_mut().expect("tool arguments");
                object.remove("select");
                object.remove("select_servers");
                Ok(arguments)
            }
            Answer::Unavailable | Answer::Invalid => Err(fallback()),
            Answer::Response(_) => Err(envelopes::failure(
                2,
                "cancelled",
                "Selection cancelled; nothing changed",
            )),
        }
    }

    /// The result when the host cannot show the question.
    pub(super) fn unavailable(&self) -> Value {
        match &self.purpose {
            Purpose::Arguments(_) => fallback(),
            Purpose::Hooks(review) => envelopes::workspace_error(&review.refusal()),
        }
    }
}

/// Saves an explicit choice only. Some hosts decline or cancel every form
/// without showing it, so neither says what the user wants.
fn decide(review: &Review, answer: &Answer) -> Result<(), Value> {
    let choice = match answer {
        Answer::Response(response) if response.action == Action::Accept => response
            .content
            .as_ref()
            .and_then(|content| content[HOOKS].as_str()),
        _ => None,
    };
    match choice {
        Some(RUN) => review.save(Decision::Approved),
        Some(SKIP) => review.save(Decision::Declined),
        _ => Err(review.refusal()),
    }
    .map_err(|error| envelopes::workspace_error(&error))
}

/// Asks about the checkout hook commands a call would run and the user hasn't
/// decided on. A call that cannot be read is left to its own refusal.
fn hooks(cli: &Cli, name: &str, arguments: &Value) -> Result<Option<Selection>, Value> {
    if commands::conflict(name, arguments).is_some() {
        return Ok(None);
    }
    let Some(command) = commands::command(name, arguments) else {
        return Ok(None);
    };
    let Ok(Some(review)) = hook_approval::pending(&Cli {
        command,
        ..cli.clone()
    }) else {
        return Ok(None);
    };
    let form = Form::new(
        json!({"type":"object","required":[HOOKS],"properties":{HOOKS:{
        "type":"string","title":hook_approval::QUESTION,"oneOf":[
            {"const":RUN,"title":hook_approval::RUN},
            {"const":SKIP,"title":hook_approval::CONTINUE}]}}}),
    );
    match form.and_then(|form| Request::form(&review.text(), form)) {
        Ok(question) => Ok(Some(Selection {
            question,
            arguments: arguments.clone(),
            purpose: Purpose::Hooks(Box::new(review)),
        })),
        // Too long for a form, which must show all of it.
        Err(_) => Err(envelopes::workspace_error(&review.refusal())),
    }
}

fn fallback() -> Value {
    envelopes::failure(
        2,
        "selection_required",
        "This host cannot collect these selections. Pass explicit agents or servers to setup, or an exact workspace ID to a workspace tool. Nothing changed.",
    )
}

fn question(
    properties: Value,
    fields: &[&'static str],
    message: &str,
    arguments: Value,
) -> Result<Selection, Value> {
    let mut schema = json!({"type":"object","required":fields});
    schema["properties"] = properties;
    Form::new(schema)
        .and_then(|form| Request::form(message, form))
        .map(|question| Selection {
            question,
            arguments,
            purpose: Purpose::Arguments(fields.to_vec()),
        })
        .map_err(|_| fallback())
}

/// The agent picker, marking `marked`. With no agent installed nothing is
/// marked, and an empty default would violate `minItems`.
fn agents_field(agents: &[String], marked: &[String]) -> Value {
    let mut field = json!({"type":"array","items":{"type":"string","enum":agents},"minItems":1});
    if !marked.is_empty() {
        field["default"] = json!(marked);
    }
    field
}

pub(super) fn prepare(
    cli: &Cli,
    name: &str,
    arguments: &Value,
) -> Result<Option<Selection>, Value> {
    if arguments["dry_run"] == true {
        return Ok(None);
    }
    if runs_hooks(name) {
        return hooks(cli, name, arguments);
    }
    if name == "setup" && (arguments["select"] == true || arguments["select_servers"] == true) {
        let root = configuration::choice_root(cli, arguments)?;
        let mut properties = json!({});
        let mut fields = Vec::new();
        if arguments["select"] == true {
            let scoped = arguments["select_servers"] == true || arguments["servers"].is_array();
            let (agents, marked) = configuration::choices(&root, scoped)?;
            if agents.is_empty() {
                return Err(fallback());
            }
            fields.push("agents");
            properties["agents"] = agents_field(&agents, &marked);
        }
        if arguments["select_servers"] == true {
            let servers = configuration::server_choices(&root)?;
            if servers.is_empty() {
                return Err(fallback());
            }
            fields.push("servers");
            properties["servers"] =
                json!({"type":"array","items":{"type":"string","enum":servers},"minItems":1});
        }
        let mut pinned = arguments.clone();
        if root.scope == crate::integrations::agent_config::layout::Scope::Project {
            pinned["project"] = json!(root.path);
            pinned["agent_config"] = json!(root.path.join(root.config()));
        }
        return question(
            properties,
            &fields,
            "Choose what to publish. Changes require a separate review and confirmation.",
            pinned,
        )
        .map(Some);
    }
    Ok(None)
}

/// Tools that run a project's checkout hooks.
fn runs_hooks(name: &str) -> bool {
    matches!(name, "workspace_create" | "workspace_prepare")
}

/// The workspace whose checkout a call's `project` names, unless the call selects
/// workspaces itself. A project root or an unlinked folder names none.
pub(super) fn linked_workspace(arguments: &Value) -> workspaces::Result<Option<String>> {
    let selects = arguments["workspace"].is_string()
        || arguments["workspaces"]
            .as_array()
            .is_some_and(|workspaces| !workspaces.is_empty())
        || arguments["all"] == true;
    let Some(project) = arguments["project"].as_str().filter(|_| !selects) else {
        return Ok(None);
    };
    let project = workspaces::project::locate(std::path::Path::new(project), true)?;
    let Some(linked) = project.linked_checkout else {
        return Ok(None);
    };
    // A copied link still names a live workspace, so the registry must agree
    // that the workspace's checkout is this folder.
    match workspaces::select_directory(&project.state, linked.path) {
        Ok(selected) if selected == linked.workspace_id => Ok(Some(selected)),
        Err(error) if error.code != "workspace_selection" => Err(error),
        _ => Err(workspaces::Error::new(
            "workspace_link",
            "The project path does not match its registered workspace checkout. Pass workspace explicitly to select a registered checkout.",
        )),
    }
}

/// Revalidate the answer against the pinned target before entering the tool.
pub(super) fn revalidate(
    cli: &Cli,
    name: &str,
    original: &Value,
    selected: &Value,
) -> Result<(), Value> {
    if runs_hooks(name) {
        // The answer is saved and the arguments are the caller's own.
        return Ok(());
    }
    let actions = if name == "setup" {
        "Request setup selection again for the intended project or scope."
    } else {
        "Call workspace_list, then give the tool a current workspace ID."
    };
    let changed = || {
        envelopes::failure(
            2,
            "selection_changed",
            &format!("The selected options are no longer available. {actions}"),
        )
    };
    if name == "setup" {
        let root = configuration::choice_root(cli, selected).map_err(|_| changed())?;
        for (flag, field) in [("select", "agents"), ("select_servers", "servers")] {
            if original[flag] != true {
                continue;
            }
            let offered = if field == "agents" {
                configuration::choices(&root, selected["servers"].is_array())
                    .map(|(agents, _)| agents)
            } else {
                configuration::server_choices(&root)
            }
            .map_err(|_| changed())?;
            if !selected[field].as_array().is_some_and(|values| {
                !values.is_empty()
                    && values.iter().all(|value| {
                        value
                            .as_str()
                            .is_some_and(|value| offered.iter().any(|id| id == value))
                    })
            }) {
                return Err(changed());
            }
        }
        return Ok(());
    }
    let root = workspaces::state_root(cli).map_err(|_| changed())?;
    let state = workspaces::storage::Store::snapshot(&root).map_err(|_| changed())?;
    let original = original["workspace"].as_str();
    if selected["workspace"]
        .as_str()
        .and_then(|id| state.workspaces.get(id))
        .is_some_and(|workspace| {
            workspace.removal.is_none()
                && original.is_none_or(|selector| state.selects(workspace, selector))
        })
    {
        return Ok(());
    }
    Err(changed())
}

/// Called only after ordinary command admission reports `workspace_selection`.
pub(super) fn workspace(
    cli: &Cli,
    name: &str,
    arguments: &Value,
) -> Result<Option<Selection>, Value> {
    if ![
        "process_run",
        "process_exec",
        "process_restart",
        "process_recreate",
        "process_pause",
        "process_resume",
        "process_stats",
        "workspace_show",
        "task_show",
        "task_step_list",
        "task_step_next",
    ]
    .contains(&name)
    {
        return Ok(None);
    }
    let root = workspaces::state_root(cli).map_err(|error| envelopes::workspace_error(&error))?;
    let explicit = arguments["workspace"].as_str();
    if explicit.is_some_and(workspaces::model::valid_id) {
        return Ok(None);
    }
    let state = workspaces::storage::Store::snapshot(&root)
        .map_err(|error| envelopes::workspace_error(&error))?;
    let candidates: Vec<_> = state
        .workspaces
        .values()
        .filter(|workspace| {
            workspace.removal.is_none()
                && explicit.is_none_or(|selector| state.selects(workspace, selector))
        })
        .collect();
    if candidates.len() <= 1 {
        return Ok(None);
    }
    let choices: Vec<_> = candidates.iter().map(|workspace| json!({"const":workspace.id,"title":format!("{} ({})",state.address(workspace),workspace.id)})).collect();
    let mut pinned = arguments.clone();
    pinned["project"] = json!(workspaces::project::root_of(&root));
    question(
        json!({"workspace":{"type":"string","oneOf":choices}}),
        &["workspace"],
        "Choose the workspace for this call. Selection starts no work by itself.",
        pinned,
    )
    .map(Some)
}

struct Pending {
    call: input::Call,
    selection: Selection,
}

#[derive(Default)]
pub(super) struct Selections(input::Store<Pending>);

impl Selections {
    pub(super) fn disconnect(&self) {
        self.0.disconnect();
    }

    pub(super) fn ask(
        &self,
        context: &RequestContext,
        name: &str,
        original: &Value,
        selection: Selection,
    ) -> Outcome {
        let state = match input::state("selection:") {
            Ok(state) => state,
            Err(error) => return Outcome::Method(Err(error)),
        };
        let requests = Requests::new(vec![("selection".into(), selection.question.clone())])
            .expect("one validated selection");
        let Ok(interim) = context.elicitation(requests, Some(&state)) else {
            return Outcome::Tool(envelopes::result(selection.unavailable()));
        };
        let bytes = input::measure(&(
            original,
            &context.client_info,
            interim.as_value(),
            &selection.arguments,
        ));
        let offered = self.0.offer(
            state,
            Pending {
                call: input::Call::new(context, name, original),
                selection,
            },
            bytes,
            interim,
        );
        offered.map_or_else(|| Outcome::Tool(envelopes::result(envelopes::failure(
            2,
            "selection_capacity",
            "This connection cannot retain another selection. Answer or cancel an existing form, then retry, or supply the explicit selection. Nothing changed.",
        ))), Outcome::PendingInput)
    }

    pub(super) fn retry(
        &self,
        context: &RequestContext,
        name: &str,
        arguments: &Value,
    ) -> Result<Value, Box<Outcome>> {
        let unknown = || {
            RpcError::new(
                -32602,
                "Unknown or consumed selection; request a fresh selection",
            )
        };
        let resolve = || {
            let state = context.request_state.as_deref().ok_or_else(unknown)?;
            self.0
                .answer(state, |entry| {
                    if !entry.call.matches(context, name, arguments) {
                        return Err(RpcError::new(
                            -32602,
                            "Selection does not match the original call and client",
                        ));
                    }
                    let requests =
                        Requests::new(vec![("selection".into(), entry.selection.question.clone())])
                            .expect("retained question");
                    let mut answers = context.elicitation_answers(&requests)?;
                    answers.remove("selection").ok_or_else(|| {
                        RpcError::new(
                            -32602,
                            "Selection response missing; retry with the user's answer or cancel",
                        )
                    })
                })?
                .ok_or_else(unknown)
        };
        let (entry, answer) = resolve().map_err(|error| Box::new(Outcome::Method(Err(error))))?;
        entry
            .selection
            .answer(Answer::Response(answer))
            .map_err(|envelope| Box::new(Outcome::Tool(envelopes::result(envelope))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canonic_mcp_kit::{Inbound, Session};
    use std::sync::Arc;

    fn selection() -> Selection {
        question(json!({"agents":{"type":"array","items":{"type":"string","enum":["codex","claude"]},"minItems":1},"servers":{"type":"array","items":{"type":"string","enum":["docs","git"]},"minItems":1}}), &["agents","servers"], "Choose targets", json!({"select":true,"project":"/project"})).unwrap()
    }
    fn context(extra: &Value) -> Arc<RequestContext> {
        let mut session = Session::try_new(
            Arc::new(super::super::catalog::catalog().unwrap()),
            super::super::options("", crate::features::agents::ProjectSelection::Explicit)
                .unwrap()
                .session,
        )
        .unwrap();
        let mut params = json!({"name":"setup","arguments":{"select":true},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"elicitation":{"form":{}}}}});
        for (key, value) in extra.as_object().unwrap() {
            params[key] = value.clone();
        }
        assert!(matches!(
            session.receive_value(
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params})
            ),
            Inbound::Tool { .. }
        ));
        session.request_context(&json!(1)).unwrap()
    }
    #[test]
    fn ordinary_workspace_calls_skip_selection_preflight() {
        let temp = tempfile::tempdir().unwrap();
        let absent = temp.path().join("absent");
        let cli = Cli {
            root: absent.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        for name in [
            "process_run",
            "process_exec",
            "workspace_show",
            "task_show",
            "task_step_list",
            "task_step_next",
        ] {
            assert!(matches!(prepare(&cli, name, &json!({})), Ok(None)));
        }
        assert!(!absent.exists());
    }

    #[test]
    fn the_agent_picker_asks_even_when_no_agent_is_installed() {
        let agents = ["claude".to_owned(), "codex".to_owned()];
        for marked in [vec![], vec!["codex".to_owned()]] {
            let field = agents_field(&agents, &marked);
            assert_eq!(field.get("default").is_some(), !marked.is_empty());
            question(json!({"agents":field}), &["agents"], "Choose", json!({}))
                .unwrap_or_else(|_| panic!("a valid picker with {marked:?} marked"));
        }
    }

    #[test]
    fn selection_validates_choices_and_never_treats_defaults_or_decline_as_input() {
        let selection = selection();
        for content in [
            json!({"agents":[],"servers":["docs"]}),
            json!({"agents":["other"],"servers":["docs"]}),
            json!({"agents":["codex","codex"],"servers":["docs"]}),
            json!({"agents":["codex"]}),
        ] {
            assert!(
                selection
                    .question
                    .answer(&json!({"action":"accept","content":content}))
                    .is_err()
            );
        }
        let answer = selection
            .question
            .answer(
                &json!({"action":"accept","content":{"agents":["codex"],"servers":["git","docs"]}}),
            )
            .unwrap();
        let arguments = selection.answer(Answer::Response(answer)).unwrap();
        assert_eq!(
            arguments,
            json!({"project":"/project","agents":["codex"],"servers":["git","docs"]})
        );
        for action in ["decline", "cancel"] {
            let answer = selection
                .question
                .answer(&json!({"action":action}))
                .unwrap();
            assert!(selection.answer(Answer::Response(answer)).is_err());
        }
        assert_eq!(
            selection.answer(Answer::Unavailable).unwrap_err()["error"]["code"],
            "selection_required"
        );
    }
    #[test]
    fn modern_selection_is_single_use_and_bound_to_call_client_and_connection() {
        let store = Selections::default();
        let ask = || {
            let Outcome::PendingInput(interim) = store.ask(
                &context(&json!({})),
                "setup",
                &json!({"select":true}),
                selection(),
            ) else {
                panic!("selection")
            };
            let state = interim.result().as_value()["requestState"]
                .as_str()
                .unwrap()
                .to_owned();
            interim.mark_delivered();
            state
        };
        let state = ask();
        let response = context(
            &json!({"requestState":state,"inputResponses":{"selection":{"action":"accept","content":{"agents":["codex"],"servers":["docs"]}}}}),
        );
        assert!(
            Selections::default()
                .retry(&response, "setup", &json!({"select":true}))
                .is_err()
        );
        let resolved = store
            .retry(&response, "setup", &json!({"select":true}))
            .unwrap_or_else(|_| panic!("valid selection"));
        assert_eq!(resolved["agents"], json!(["codex"]));
        assert!(
            store
                .retry(&response, "setup", &json!({"select":true}))
                .is_err()
        );
        let state = ask();
        let response = context(&json!({"requestState":state}));
        assert!(
            store
                .retry(&response, "workspace_show", &json!({"select":true}))
                .is_err()
        );
        assert!(
            store
                .retry(&response, "setup", &json!({"select":true}))
                .is_err()
        );
        let cancel = context(
            &json!({"requestState":state,"inputResponses":{"selection":{"action":"cancel"}}}),
        );
        let result = store
            .retry(&cancel, "setup", &json!({"select":true}))
            .unwrap_err();
        assert!(
            matches!(*result, Outcome::Tool(tool) if tool.structured_content.as_ref().unwrap()["error"]["code"] == "cancelled")
        );
        let replay = store
            .retry(&cancel, "setup", &json!({"select":true}))
            .unwrap_err();
        assert!(matches!(*replay, Outcome::Method(Err(_))));
        let state = ask();
        let mut response = (*context(&json!({"requestState":state}))).clone();
        response.client_info = Some(json!({"name":"different"}));
        assert!(
            store
                .retry(&response, "setup", &json!({"select":true}))
                .is_err()
        );
    }
}
