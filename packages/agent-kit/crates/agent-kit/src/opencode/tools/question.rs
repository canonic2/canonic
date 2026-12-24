//! A question tool that can be presented locally or bound to one session
//! form. The host chooses the title, IDs and recipient. Option labels and
//! free text are private data, never commands or authorization.
use super::Error;
use crate::opencode::{approval::Check, definitions::Resource};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Prompt {
    questions: Vec<Field>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Field {
    header: String,
    question: String,
    options: Vec<OptionText>,
    #[serde(default)]
    multiple: bool,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionText {
    label: String,
    description: Option<String>,
}

/// One host-assigned identity. Keep the original input and IDs together
/// for reattachment after a lost receipt. Never automatically resubmit.
pub struct Form {
    session: String,
    id: String,
    body: Value,
}

#[derive(PartialEq, Eq)]
pub enum State {
    Pending,
    /// One list per question, in the order presented. Preserve free text.
    Answered(Vec<Vec<String>>),
    Cancelled,
}

fn nonblank(value: &str) -> bool {
    !value.trim().is_empty() && !value.contains('\0')
}

impl Field {
    fn field(self, index: usize) -> Result<Value, Error> {
        if !nonblank(&self.header) || !nonblank(&self.question) {
            return Err(Error::Input);
        }
        let mut seen = BTreeSet::new();
        let mut options = Vec::with_capacity(self.options.len());
        for item in self.options {
            if item.description.as_ref().is_some_and(|v| v.contains('\0'))
                || !nonblank(&item.label)
                || !seen.insert(item.label.clone())
            {
                return Err(Error::Input);
            }
            let mut entry = json!({"label":item.label,"value":item.label});
            if let Some(description) = item.description {
                entry["description"] = description.into();
            }
            options.push(entry);
        }
        let mut field = json!({"key":format!("q{index}"),"title":self.header,
            "description":self.question,"options":options,"custom":true,"required":true});
        if self.multiple {
            field["type"] = "multiselect".into();
            field["minItems"] = 1.into();
        } else {
            field["type"] = "string".into();
            field["minLength"] = 1.into();
        }
        Ok(field)
    }
}

impl Form {
    #[must_use]
    pub fn schema() -> Value {
        let text = json!({"type":"string","minLength":1});
        let option = json!({"type":"object","additionalProperties":false,"required":["label"],
            "properties":{"label":text,"description":{"type":"string"}}});
        let question = json!({"type":"object","additionalProperties":false,
            "required":["header","question","options"],
            "properties":{"header":text,"question":text,"multiple":{"type":"boolean"},
            "options":{"type":"array","items":option}}});
        json!({"type":"object","additionalProperties":false,"required":["questions"],
            "properties":{"questions":{"type":"array","minItems":1,"items":question}}})
    }

    /// Bind one question batch to a stable native form identity.
    ///
    /// # Errors
    /// Rejects empty or malformed batches, duplicate labels and invalid IDs.
    pub fn new(session: &str, id: &str, title: &str, input: Value) -> Result<Self, Error> {
        let prompt: Prompt = serde_json::from_value(input).map_err(|_| Error::Input)?;
        if prompt.questions.is_empty()
            || !nonblank(title)
            || !session.starts_with("ses")
            || !id.starts_with("frm_")
            || [id, session].iter().any(|s| {
                s.contains(['/', '\\', '%', '#', '?'])
                    || s.chars().any(|c| c.is_control() || c.is_whitespace())
            })
        {
            return Err(Error::Input);
        }
        let fields = prompt
            .questions
            .into_iter()
            .enumerate()
            .map(|(index, q)| q.field(index))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            session: session.into(),
            id: id.into(),
            body: json!({"id":id,"title":title,"fields":fields}),
        })
    }

    #[must_use]
    pub fn check(&self) -> Check<'static> {
        Check {
            action: "question",
            resource: Resource::Literal("*"),
            remember: Some("*"),
        }
    }

    #[must_use]
    pub fn body(&self) -> &Value {
        &self.body
    }
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
    #[must_use]
    pub fn session(&self) -> &str {
        &self.session
    }

    pub(crate) fn matches(&self, info: &Value) -> bool {
        info["sessionID"] == self.session
            && ["id", "title", "fields", "metadata"]
                .iter()
                .all(|&key| info.get(key) == self.body.get(key))
    }

    /// Correlate a native answer and validate all values before exposing any.
    /// Custom text is valid even when a choice list was supplied.
    ///
    /// # Errors
    /// Rejects partial, repeated, blank, unknown and mistyped selections.
    pub fn answers(&self, answer: &Value) -> Result<Vec<Vec<String>>, Error> {
        let fields = self.body["fields"].as_array().ok_or(Error::Input)?;
        let map = answer.as_object().ok_or(Error::Input)?;
        if map.len() != fields.len() {
            return Err(Error::Input);
        }
        let mut result = Vec::with_capacity(fields.len());
        for field in fields {
            let key = field["key"].as_str().ok_or(Error::Input)?;
            let value = map.get(key).ok_or(Error::Input)?;
            let values = if field["type"] == "multiselect" {
                value.as_array().ok_or(Error::Input)?.as_slice()
            } else {
                std::slice::from_ref(value)
            };
            if values.is_empty() {
                return Err(Error::Input);
            }
            let mut seen = BTreeSet::new();
            let mut selected = Vec::with_capacity(values.len());
            for item in values {
                let text = item.as_str().ok_or(Error::Input)?;
                if !nonblank(text) || !seen.insert(text) {
                    return Err(Error::Input);
                }
                selected.push(text.to_owned());
            }
            result.push(selected);
        }
        Ok(result)
    }

    /// Reconcile a settled or pending server snapshot against the exact
    /// content presented. Cancelling produces no answer.
    ///
    /// # Errors
    /// Rejects changed identity, instructions, fields or invalid state.
    pub fn observe(&self, detail: &Value) -> Result<State, Error> {
        if !self.matches(detail) {
            return Err(Error::Conflict);
        }
        let state = &detail["state"];
        match state["status"].as_str() {
            Some("pending") => Ok(State::Pending),
            Some("cancelled") => Ok(State::Cancelled),
            Some("answered") => self.answers(&state["answer"]).map(State::Answered),
            _ => Err(Error::Input),
        }
    }
}
