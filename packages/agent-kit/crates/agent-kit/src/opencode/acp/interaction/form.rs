//! Translate a reviewed question tool call for a peer that negotiated
//! ACP form support. Never ask for sensitive information over this channel.
use super::{Error, id};
use crate::opencode::tools::question::{Form, State};
use canonic_mcp_kit::elicitation::Request;
use serde_json::{Value, json};

/// The host must review the entire question, including labels. Even a
/// fixed-choice selection can disclose private data.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Exposure {
    Withhold,
    Choices,
    Text,
}

/// One private outbound elicitation. Store it under the exact request
/// ID and connection. Drop it on disconnection or cancellation.
pub struct Elicitation<'a> {
    form: &'a Form,
    tool: Option<&'a str>,
    request: Request,
}

fn choice(field: &Value, multiple: bool) -> Result<Value, Error> {
    let choices = field["options"]
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .map(|option| json!({"const":option["value"],"title":option["label"]}))
        .collect::<Vec<_>>();
    let mut property = if multiple {
        json!({"type":"array","items":{"anyOf":choices}})
    } else {
        json!({"type":"string","oneOf":choices})
    };
    property["title"] = field["title"].clone();
    property["description"] = field["description"].clone();
    Ok(property)
}

impl<'a> Elicitation<'a> {
    /// Check the title, scope and peer before calling. The callback
    /// authorizes each field. Withholding one field suppresses the entire
    /// form. Only include a tool ID already sent to this peer.
    ///
    /// # Errors
    /// Refuses invalid IDs, missing choices under a choices-only policy,
    /// unsupported fields and definitions outside the MCP limits.
    pub fn review(
        form: &'a Form,
        tool: Option<&'a str>,
        mut expose: impl FnMut(&Value) -> Exposure,
    ) -> Result<Option<Self>, Error> {
        if let Some(value) = tool {
            id(&json!(value))?;
        }
        let body = form.body();
        let mut properties = json!({});
        let mut required = Vec::new();
        for field in body["fields"].as_array().ok_or(Error::Invalid)? {
            let policy = expose(field);
            if policy == Exposure::Withhold {
                return Ok(None);
            }
            let key = id(&field["key"])?;
            let multiple = field["type"] == "multiselect";
            let free = policy == Exposure::Text && field["custom"] == true;
            if field["options"]
                .as_array()
                .ok_or(Error::Invalid)?
                .is_empty()
            {
                if !free {
                    return Err(Error::Capability);
                }
                properties[key] = json!({"type":"string","title":field["title"],"description":field["description"],"minLength":1});
                required.push(key);
                continue;
            }
            properties[key] = choice(field, multiple)?;
            if free {
                properties[format!("{key}_custom")] =
                    json!({"type":"string","title":field["title"]});
            } else {
                if multiple {
                    properties[key]["minItems"] = json!(1);
                }
                required.push(key);
            }
        }
        let request = Request::from_params(
            &json!({"mode":"form","message":body["title"],
            "requestedSchema":{"type":"object","properties":properties,"required":required}}),
            None,
        )
        .map_err(|_| Error::Invalid)?;
        Ok(Some(Self {
            form,
            tool,
            request,
        }))
    }

    /// Send as `elicitation/create` using an application-assigned ID.
    #[must_use]
    pub fn params(&self) -> Value {
        let mut value = self.request.as_value()["params"].take();
        value["sessionId"] = self.form.session().into();
        if let Some(tool) = self.tool {
            value["toolCallId"] = tool.into();
        }
        value
    }

    /// Resolve a correlated result for this exact local question.
    /// Nonblank custom text replaces a single choice or joins a multiple
    /// selection. No answer is delivered for a refusal or cancellation.
    ///
    /// # Errors
    /// Rejects a different session or form, undeclared options, blank,
    /// missing, duplicate or unauthorized values and malformed results.
    pub fn finish(self, session: &str, form: &str, result: &Value) -> Result<State, Error> {
        if self.form.session() != session || self.form.id() != form {
            return Err(Error::Scope);
        }
        let answer = self.request.answer(result).map_err(|_| Error::Invalid)?;
        let Some(mut fields) = answer.content else {
            return Ok(State::Cancelled);
        };
        let mut normalized = json!({});
        for field in self.form.body()["fields"]
            .as_array()
            .ok_or(Error::Invalid)?
        {
            let key = id(&field["key"])?;
            let selected = fields[key].take();
            let extra = fields[format!("{key}_custom")]
                .as_str()
                .filter(|v| !v.trim().is_empty());
            normalized[key] = match extra {
                None if field["type"] == "multiselect" && selected.is_string() => {
                    Value::Array(vec![selected])
                }
                None => selected,
                Some(value) if field["type"] == "multiselect" => {
                    let mut values = match selected {
                        Value::Array(items) => items,
                        _ => Vec::new(),
                    };
                    values.push(value.into());
                    Value::Array(values)
                }
                Some(value) => value.into(),
            };
        }
        self.form
            .answers(&normalized)
            .map(State::Answered)
            .map_err(|_| Error::Invalid)
    }
}
