//! Native request identities and reply envelopes for one dedicated agent stream.

use canonic_mcp_kit::elicitation::{Action, Form, Request, Response};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Codex,
    Claude,
}

impl Kind {
    pub(super) fn arguments(self, model: Option<&str>) -> Vec<String> {
        let args: &[&str] = match self {
            Self::Codex => &["app-server", "--listen", "stdio://"],
            Self::Claude => &[
                "-p",
                "--verbose",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--permission-prompt-tool",
                "stdio",
            ],
        };
        let mut args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        if let (Self::Claude, Some(model)) = (self, model) {
            args.extend(["--model".into(), model.into()]);
        }
        args
    }

    pub(super) fn initialize(self) -> Value {
        match self {
            Self::Codex => json!({"id":1,"method":"initialize","params":{
                "clientInfo":{"name":"canonic-hub","version":env!("CARGO_PKG_VERSION")}
            }}),
            Self::Claude => json!({"type":"control_request","request_id":"hub-init",
                "request":{"subtype":"initialize"}}),
        }
    }

    pub(super) fn error(self, id: &Value, reason: &str) -> Value {
        match self {
            Self::Codex => json!({"id":id,"error":{"code":-32000,"message":reason}}),
            Self::Claude => json!({"type":"control_response","response":{
                "request_id":id,"subtype":"error","error":reason}}),
        }
    }

    pub(super) fn request_id(self, frame: &Value) -> Option<&Value> {
        match self {
            Self::Codex if frame["method"].is_string() => frame
                .get("id")
                .filter(|id| id.is_string() || id.as_i64().is_some()),
            Self::Claude if frame["type"] == "control_request" => {
                frame.get("request_id").filter(|id| id.is_string())
            }
            _ => None,
        }
    }

    pub(super) fn relevant(self, frame: &Value) -> bool {
        if self.request_id(frame).is_some() {
            return true;
        }
        match self {
            Self::Codex => match frame["method"].as_str() {
                None | Some("serverRequest/resolved" | "turn/completed") => true,
                Some("item/completed") => frame["params"]["item"]["type"] == "agentMessage",
                _ => false,
            },
            Self::Claude => match frame["type"].as_str() {
                Some("control_response" | "control_cancel_request" | "result") => true,
                Some("system") => frame["subtype"] == "init",
                _ => false,
            },
        }
    }
}

#[derive(PartialEq, Eq)]
enum Reply {
    Mcp,
    CodexCommand,
    ClaudePermission(Value),
}

#[derive(PartialEq, Eq)]
pub(super) struct Source {
    pub(super) id: Value,
    reply: Reply,
}

impl Source {
    pub(super) fn response(self, kind: Kind, answer: &Response) -> Value {
        let action = answer.action;
        let result = match self.reply {
            Reply::Mcp => answer.as_value(),
            Reply::CodexCommand => json!({"decision":match action {
                Action::Accept => "accept", Action::Decline => "decline", Action::Cancel => "cancel",
            }}),
            Reply::ClaudePermission(input) => match action {
                Action::Accept => json!({"behavior":"allow","updatedInput":input}),
                Action::Decline | Action::Cancel => {
                    json!({"behavior":"deny","interrupt":action == Action::Cancel,
                    "message":if action == Action::Cancel {"Operator cancelled"} else {"Operator declined"}})
                }
            },
        };
        match kind {
            Kind::Codex => json!({"id":self.id,"result":result}),
            Kind::Claude => json!({"type":"control_response","response":{
                "request_id":self.id,"subtype":"success","response":result}}),
        }
    }
}

const UNSUPPORTED: &str = "Hub cannot relay this native request or elicitation capability";
const INVALID: &str = "Hub cannot relay the invalid or unsupported input definition";
pub(super) const MISMATCH: &str = "Native request does not match this Hub execution";

pub(super) fn request(
    kind: Kind,
    frame: &Value,
    id: &Value,
    session: &str,
    turn: Option<&str>,
    execution: &str,
    url_id: &str,
) -> Result<(Source, Request), &'static str> {
    let (question, reply) = match kind {
        Kind::Codex => codex(frame, session, turn, execution, url_id)?,
        Kind::Claude => claude(frame, session, execution, url_id)?,
    };
    Ok((
        Source {
            id: id.clone(),
            reply,
        },
        question,
    ))
}

fn codex(
    frame: &Value,
    session: &str,
    turn: Option<&str>,
    execution: &str,
    url_id: &str,
) -> Result<(Request, Reply), &'static str> {
    let params = &frame["params"];
    if params["threadId"] != session
        || (!params["turnId"].is_null() && params["turnId"].as_str() != turn)
    {
        return Err(MISMATCH);
    }
    match frame["method"].as_str() {
        Some("mcpServer/elicitation/request") => {
            let server = params["serverName"].as_str().ok_or(INVALID)?;
            let detail = params["_meta"].get("tool_params");
            let question = mcp(execution, "Codex", server, params, url_id, detail)?;
            Ok((question, Reply::Mcp))
        }
        Some("item/commandExecution/requestApproval") => {
            let description = if params["networkApprovalContext"].is_object() {
                format!(
                    "Allow this network access once?\n{}",
                    params["networkApprovalContext"]
                )
            } else {
                let command = params["command"].as_str().ok_or(UNSUPPORTED)?;
                let cwd = params["cwd"].as_str().ok_or(UNSUPPORTED)?;
                format!("Allow this command once?\nWorking directory: {cwd}\n{command}")
            };
            if params
                .get("availableDecisions")
                .and_then(Value::as_array)
                .is_some_and(|decisions| !decisions.contains(&json!("accept")))
            {
                return Err(UNSUPPORTED);
            }
            confirmation(
                execution,
                "Codex approval",
                &description,
                Reply::CodexCommand,
            )
        }
        _ => Err(UNSUPPORTED),
    }
}

fn claude(
    frame: &Value,
    session: &str,
    execution: &str,
    url_id: &str,
) -> Result<(Request, Reply), &'static str> {
    let request = &frame["request"];
    if [frame.get("session_id"), request.get("session_id")]
        .into_iter()
        .flatten()
        .any(|id| id != session)
    {
        return Err(MISMATCH);
    }
    match request["subtype"].as_str() {
        Some("elicitation") => {
            let server = request["mcp_server_name"].as_str().ok_or(INVALID)?;
            let mut params = json!({"message":request["message"]});
            for (native, standard) in [
                ("mode", "mode"),
                ("url", "url"),
                ("requested_schema", "requestedSchema"),
            ] {
                if let Some(value) = request.get(native) {
                    params[standard] = value.clone();
                }
            }
            Ok((
                mcp(execution, "Claude Code", server, &params, url_id, None)?,
                Reply::Mcp,
            ))
        }
        Some("can_use_tool") => {
            let name = request["tool_name"].as_str().ok_or(INVALID)?;
            if matches!(name, "AskUserQuestion" | "ExitPlanMode") {
                return Err(UNSUPPORTED);
            }
            let input = &request["input"];
            if !input.is_object() {
                return Err(INVALID);
            }
            let reason = request["decision_reason"].as_str().unwrap_or_default();
            let description = format!("Allow {} once?\n{reason}\n{input}", json!(name));
            confirmation(
                execution,
                "Claude Code approval",
                &description,
                Reply::ClaudePermission(input.clone()),
            )
        }
        _ => Err(UNSUPPORTED),
    }
}

fn mcp(
    execution: &str,
    host: &str,
    server: &str,
    params: &Value,
    url_id: &str,
    detail: Option<&Value>,
) -> Result<Request, &'static str> {
    let mut params = params.clone();
    let message = params["message"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or(INVALID)?;
    let mut message = format!(
        "{host} · execution {execution} · MCP server {}\n{message}",
        json!(server)
    );
    if let Some(detail) = detail {
        use std::fmt::Write as _;
        let _ = write!(message, "\nTool arguments: {detail}");
    }
    params["message"] = json!(message);
    Request::from_params(&params, Some(url_id)).map_err(|_| INVALID)
}

fn confirmation(
    execution: &str,
    title: &str,
    message: &str,
    reply: Reply,
) -> Result<(Request, Reply), &'static str> {
    let form =
        Form::new(json!({"type":"object","properties":{}})).expect("empty confirmation form");
    let question = Request::form(&format!("{title} · execution {execution}\n{message}"), form)
        .map_err(|_| INVALID)?;
    Ok((question, reply))
}
