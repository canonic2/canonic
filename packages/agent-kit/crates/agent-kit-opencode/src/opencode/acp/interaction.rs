//! Bind replies to the reviewed live request. The application checks the
//! origin, user consent and whether form data is safe to disclose.
mod form;
use super::{Child, Error, id};
use crate::acp::Event;
use canonic_mcp_kit::elicitation::Request;
pub use form::{Elicitation, Exposure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Assemble the ordered ACP tool content for a permission request.
/// An optional hook explanation precedes every unmodified preview.
#[must_use]
pub fn permission_content(message: Option<&str>, previews: Vec<Value>) -> Vec<Value> {
    let Some(text) = message.filter(|s| !s.is_empty()) else {
        return previews;
    };
    let explanation = json!({"type":"content","content":{"type":"text","text":text}});
    std::iter::once(explanation).chain(previews).collect()
}

pub struct Permission<'a> {
    key: u128,
    tool: &'a Value,
    options: &'a [Value],
    child: Option<Child<'a>>,
}

#[derive(Clone, Copy)]
pub enum Decision {
    AllowOnce,
    AllowAlways,
    Reject,
    Cancel,
}

fn envelope<'a>(
    event: &'a Event,
    expected: &str,
    session: &str,
) -> Result<(u128, &'a Value), Error> {
    let Event::Request {
        key,
        method,
        params,
    } = event
    else {
        return Err(Error::Scope);
    };
    if method != expected
        || id(&params["sessionId"])? != session
        || params.get("requestId").is_some()
    {
        return Err(Error::Scope);
    }
    Ok((*key, params))
}

impl<'a> Permission<'a> {
    /// # Errors
    /// Rejects mismatched sessions and ambiguous or mislabeled options.
    pub fn parse(event: &'a Event, session: &str) -> Result<Self, Error> {
        let (key, params) = envelope(event, "session/request_permission", session)?;
        let tool = &params["toolCall"];
        id(&tool["toolCallId"])?;
        let child = Child::parse(tool, Some(session))?;
        let options = params["options"].as_array().ok_or(Error::Invalid)?;
        let mut seen = BTreeSet::new();
        for option in options {
            let name = id(&option["optionId"])?;
            let kind = match name {
                "once" => "allow_once",
                "always" => "allow_always",
                "reject" => "reject_once",
                _ => return Err(Error::Capability),
            };
            if option["kind"] != kind || !seen.insert(name) {
                return Err(Error::Invalid);
            }
        }
        if options.is_empty() {
            return Err(Error::Invalid);
        }
        Ok(Self {
            key,
            tool,
            options,
            child,
        })
    }

    /// Review the raw input, including all diffs. Never infer approval from
    /// a title, tool name or child label alone.
    #[must_use]
    pub fn tool(&self) -> &Value {
        self.tool
    }

    /// Leading display text, including a possible hook explanation.
    /// It is untrusted and never substitutes for reviewing the tool.
    #[must_use]
    pub fn explanation(&self) -> Option<&str> {
        let first = self.tool["content"].as_array()?.first()?;
        let block = &first["content"];
        if first["type"] != "content" || block["type"] != "text" {
            return None;
        }
        block["text"].as_str().filter(|s| !s.is_empty())
    }

    #[must_use]
    pub fn child(&self) -> Option<Child<'a>> {
        self.child
    }

    #[must_use]
    pub fn options(&self) -> &[Value] {
        self.options
    }

    /// Send the returned pair through the original client's reply method.
    ///
    /// # Errors
    /// A selected decision must be one of the advertised choices.
    pub fn answer(&self, choice: Decision) -> Result<(u128, Value), Error> {
        let selected = match choice {
            Decision::AllowOnce => "once",
            Decision::AllowAlways => "always",
            Decision::Reject => "reject",
            Decision::Cancel => return Ok((self.key, json!({"outcome":{"outcome":"cancelled"}}))),
        };
        if !self.options.iter().any(|o| o["optionId"] == selected) {
            return Err(Error::Capability);
        }
        Ok((
            self.key,
            json!({"outcome":{"outcome":"selected","optionId":selected}}),
        ))
    }
}

pub struct Question {
    key: u128,
    tool: Option<String>,
    request: Request,
    schema: Value,
}

// OpenCode can send additional presentation metadata on enum options.
// Keep that data for display. Only normalize validation keywords whose
// constraints the MCP form validator already enforces.
fn checked_form(params: &Value) -> Result<Request, Error> {
    if let Ok(valid) = Request::from_params(params, None) {
        return Ok(valid);
    }
    if serde_json::to_vec(params)
        .map_err(|_| Error::Invalid)?
        .len()
        > canonic_mcp_kit::elicitation::MAX_REQUEST_BYTES
    {
        return Err(Error::Limit);
    }
    let mut normalized = params.clone();
    let schema = normalized["requestedSchema"]
        .as_object_mut()
        .ok_or(Error::Invalid)?;
    if schema
        .get("additionalProperties")
        .is_some_and(|v| v == false)
    {
        schema.remove("additionalProperties");
    }
    let fields = schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .ok_or(Error::Invalid)?;
    for field in fields.values_mut() {
        let group = if field["type"] == "array" {
            if field["uniqueItems"] == true {
                field
                    .as_object_mut()
                    .ok_or(Error::Invalid)?
                    .remove("uniqueItems");
            }
            field
                .get_mut("items")
                .and_then(|items| items.get_mut("anyOf"))
        } else {
            field.get_mut("oneOf")
        };
        let Some(options) = group.and_then(Value::as_array_mut) else {
            continue;
        };
        for option in options {
            let object = option.as_object_mut().ok_or(Error::Invalid)?;
            if object.get("type").is_some_and(|v| v == "string") {
                object.remove("type");
            }
            if object
                .remove("description")
                .is_some_and(|v| v.as_str().is_none_or(|text| text.len() > 4096))
            {
                return Err(Error::Invalid);
            }
        }
    }
    Request::from_params(&normalized, None).map_err(|_| Error::Invalid)
}

#[derive(Clone, Copy)]
pub enum Reply<'a> {
    Submit(&'a Value),
    Decline,
    Cancel,
}

impl Question {
    /// # Errors
    /// Refuses non-form requests, other sessions and unsupported schemas.
    pub fn parse(event: &Event, session: &str) -> Result<Self, Error> {
        let (key, params) = envelope(event, "elicitation/create", session)?;
        if params["mode"] != "form" {
            return Err(Error::Capability);
        }
        let tool = params
            .get("toolCallId")
            .map(id)
            .transpose()?
            .map(str::to_owned);
        let request = checked_form(params)?;
        Ok(Self {
            key,
            tool,
            request,
            schema: params["requestedSchema"].clone(),
        })
    }

    #[must_use]
    pub fn tool(&self) -> Option<&str> {
        self.tool.as_deref()
    }

    /// Present the exact validated properties, including custom answer
    /// fields, to the user. The MCP envelope holds the form schema in
    /// `params.requestedSchema`. Never collect secrets in this form.
    #[must_use]
    pub fn form(&self) -> Value {
        let mut form = self.request.as_value();
        form["params"]["requestedSchema"] = self.schema.clone();
        form
    }

    /// # Errors
    /// Rejects submissions outside the form's declared fields or bounds.
    pub fn answer(&self, reply: Reply<'_>) -> Result<(u128, Value), Error> {
        let payload = match reply {
            Reply::Submit(content) => json!({"action":"accept","content":content}),
            Reply::Decline => json!({"action":"decline"}),
            Reply::Cancel => json!({"action":"cancel"}),
        };
        let checked = self.request.answer(&payload).map_err(|_| Error::Invalid)?;
        Ok((self.key, checked.as_value()))
    }
}
