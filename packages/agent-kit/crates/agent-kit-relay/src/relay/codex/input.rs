//! Native Codex forms and file decisions for one bound foreground turn.
use super::{
    Action, Context, INVALID, Offer, Reply, Request, Response, Scope, UNSUPPORTED, Value,
    confirmation, json,
};
use canonic_mcp_kit::elicitation::{Form, MAX_REQUESTS};
use serde::Deserialize;
use serde_json::Map;
use std::{collections::BTreeMap, fmt::Write};

type Offered = Result<(Request, Reply), &'static str>;

/// A file approval only names the item. Keep its complete proposed changes
/// until the first matching request, replacement or completion.
#[derive(Default)]
pub(super) struct Edits(BTreeMap<String, String>);

impl Edits {
    pub(super) fn observe(&mut self, item: &Value, started: bool, ctx: &mut Context<'_>) {
        let Some(id) = item["id"]
            .as_str()
            .filter(|id| !id.trim().is_empty() && id.len() <= 512)
        else {
            return;
        };
        self.0.remove(id);
        ctx.questions.withdraw(|source| {
            matches!(&source.reply,
            Reply::CodexFile(key) | Reply::CodexScoped {file:Some(key),..} if key == id)
        });
        if !started || self.0.len() >= MAX_REQUESTS || item["status"] != "inProgress" {
            return;
        }
        let Some(changes) = item["changes"]
            .as_array()
            .filter(|changes| !changes.is_empty())
        else {
            return;
        };
        if changes.iter().any(|change| {
            change["path"]
                .as_str()
                .is_none_or(|path| path.trim().is_empty())
                || !change["diff"].is_string()
                || !matches!(
                    change["kind"]["type"].as_str(),
                    Some("add" | "delete" | "update")
                )
        }) {
            return;
        }
        let text = item["changes"].to_string();
        if text.len() <= 16_384 {
            self.0.insert(id.to_owned(), text);
        }
    }

    pub(super) fn approval(
        &mut self,
        item: &str,
        params: &Value,
        execution: &str,
        scopes: Option<&[Scope]>,
    ) -> Offered {
        let changes = self.0.remove(item).ok_or(UNSUPPORTED)?;
        let mut message = format!("Item: {}\nChanges: {changes}", json!(item));
        for (name, label) in [("reason", "Reason"), ("grantRoot", "Requested root")] {
            if !params[name].is_null() {
                let value = params[name].as_str().ok_or(INVALID)?;
                let _ = write!(message, "\n{label}: {}", json!(value));
            }
        }
        if let Some(scopes) = scopes {
            let offer =
                Offer::parse("item/fileChange/requestApproval", params).ok_or(UNSUPPORTED)?;
            return scoped(
                scopes,
                offer,
                Some(item.to_owned()),
                None,
                format!("Codex file approval · execution {execution}\n{message}"),
            );
        }
        confirmation(
            execution,
            "Codex file approval",
            &format!("Allow this file change once?\n{message}"),
            Reply::CodexFile(item.to_owned()),
        )
    }
}

pub(super) fn scoped(
    scopes: &[Scope],
    mut approval: Offer,
    file: Option<String>,
    mcp: Option<(&str, &str)>,
    mut message: String,
) -> Offered {
    approval.restrict(scopes);
    let choices: Vec<_> = approval
        .choices()
        .map(|(scope, label)| {
            let name = scope.name();
            let title = label.map_or_else(
                || name.to_owned(),
                |label| format!("{name} · {}", json!(label)),
            );
            json!({"const":name,"title":title})
        })
        .collect();
    if choices.is_empty() {
        return Err(UNSUPPORTED);
    }
    if let Some(app) = approval.application() {
        let _ = write!(message, "\nApplication: {}", json!(app));
    }
    if let Some(tool) = approval.persistable_tool() {
        let _ = write!(message, "\nTool: {}", json!(tool));
    }
    let form = Form::new(json!({"type":"object","required":["scope"],"properties":{
        "scope":{"type":"string","title":"Approval scope","oneOf":choices}
    }}))
    .map_err(|_| INVALID)?;
    let request = Request::form(&message, form).map_err(|_| INVALID)?;
    let tool = mcp.and_then(|(server, nonce)| {
        approval.grant(Scope::Once)?;
        Some(Box::new(super::CodexTool {
            server: server.to_owned(),
            name: approval.persistable_tool()?.to_owned(),
            nonce: nonce.to_owned(),
        }))
    });
    Ok((
        request,
        Reply::CodexScoped {
            approval: Box::new(approval),
            file,
            tool,
        },
    ))
}

pub(super) fn decision(offer: &Offer, answer: &Response) -> Value {
    if answer.action == Action::Accept
        && let Some(content) = &answer.content
        && let Some((scope, _)) = offer
            .choices()
            .find(|(scope, _)| content["scope"] == scope.name())
        && let Some(result) = offer.grant(scope)
    {
        return result.clone();
    }
    offer.refuse(answer.action != Action::Decline)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolQuestion {
    id: String,
    header: String,
    question: String,
    #[serde(default)]
    is_secret: bool,
    #[serde(default)]
    is_other: bool,
    options: Option<Vec<Choice>>,
}

#[derive(Deserialize)]
struct Choice {
    label: String,
    description: String,
}

impl ToolQuestion {
    fn field(&self) -> Result<Value, &'static str> {
        if self.is_secret {
            // Ordinary forms can be logged or restored by the host.
            return Err(UNSUPPORTED);
        }
        if self.question.trim().is_empty()
            || self.id.trim().is_empty()
            || self
                .options
                .as_ref()
                .is_some_and(|choices| choices.len() > 128)
        {
            return Err(INVALID);
        }
        let mut value = json!({"type":"string","title":self.header,"minLength":1});
        let mut prompt = self.question.clone();
        let mut labels = Vec::new();
        for choice in self.options.iter().flatten() {
            if choice.label.trim().is_empty() || labels.contains(&choice.label.as_str()) {
                return Err(INVALID);
            }
            labels.push(choice.label.as_str());
            let _ = write!(
                prompt,
                "\n{}: {}",
                json!(choice.label),
                json!(choice.description)
            );
            if prompt.len() > 4096 {
                return Err(INVALID);
            }
        }
        if !labels.is_empty() {
            if self.is_other {
                prompt.push_str("\nYou may also enter another answer.");
            } else {
                value["enum"] = json!(labels);
            }
        }
        value["description"] = Value::String(prompt);
        Ok(value)
    }
}

pub(super) fn questions(item: &str, params: &Value, execution: &str) -> Offered {
    let list = params["questions"]
        .as_array()
        .filter(|list| (1..=3).contains(&list.len()))
        .ok_or(INVALID)?;
    let mut properties = Map::new();
    let mut required = Vec::new();
    for value in list {
        let question = ToolQuestion::deserialize(value).map_err(|_| INVALID)?;
        let field = question.field()?;
        if properties.insert(question.id.clone(), field).is_some() {
            return Err(INVALID);
        }
        required.push(question.id);
    }
    let form = Form::new(json!({"type":"object","properties":properties,"required":required}))
        .map_err(|_| INVALID)?;
    let mut message = format!(
        "Codex tool input · execution {execution}\nItem: {}",
        json!(item)
    );
    if let Some(ms) = params["autoResolutionMs"].as_u64() {
        let _ = write!(message, "\nAutomatic resolution interval: {ms} ms");
    }
    let request = Request::form(&message, form).map_err(|_| INVALID)?;
    Ok((request, Reply::CodexQuestions))
}

pub(super) fn response(answer: &Response) -> Value {
    let mut answers = Map::new();
    if answer.action == Action::Accept
        && let Some(fields) = answer.content.as_ref().and_then(Value::as_object)
    {
        for (key, value) in fields {
            if let Some(text) = value.as_str() {
                answers.insert(key.clone(), json!({"answers":[text]}));
            }
        }
    }
    json!({"answers": answers})
}
