//! Optional field presentation for validated ACP and relayed forms.
//! Keep requests and answers on the original authorized connection.
use super::{Client, Result, Value, invalid};
use crate::relay::Request;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn parse(method: &str, params: &Value) -> Option<Box<Request>> {
    if method != "elicitation/create" {
        return None;
    }
    if let Some(session) = params.get("sessionId") {
        super::protocol::id(session.as_str()?).ok()?;
    }
    let request = Request::from_params(params, None).ok()?;
    (request.mode() == "form").then(|| Box::new(request))
}

impl Client {
    /// Look up a supported form by its live request key. URL interactions
    /// and unrecognized schemas remain available through the raw event.
    #[must_use]
    pub fn form(&self, key: u128, session: Option<&str>) -> Option<&Request> {
        let live = self.incoming.get(&key)?;
        if live.session.as_deref() != session {
            return None;
        }
        live.form.as_deref()
    }

    /// Validate an answer against the original form before consuming its
    /// key. The caller verifies the session and authorizes the interaction.
    ///
    /// # Errors
    /// Rejects unsupported forms, stale requests and invalid answers.
    pub fn answer_form(
        &mut self,
        key: u128,
        session: Option<&str>,
        answer: &Value,
    ) -> Result<Value> {
        let response = self
            .form(key, session)
            .ok_or_else(invalid)?
            .answer(answer)
            .map_err(|_| invalid())?;
        self.reply(key, Ok(response.as_value()))
    }
}

/// An optional presentation for separate text alternatives to single choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Companions {
    Separate,
    Group,
}

/// Display as untrusted text. A missing heading leaves space for a
/// localized step number. Keep the original IDs for response content.
pub struct Question {
    pub id: String,
    pub heading: Option<String>,
    pub question: String,
    pub context: Option<String>,
    pub required: bool,
    /// The original field including choices, constraints and default.
    pub schema: Value,
    /// For custom text, use this field's key instead of the choice ID.
    pub other: Option<(String, Value)>,
}

impl Question {
    /// Permitted size of a submitted multi-select array. A field may be
    /// optional even when a supplied array has a positive minimum. Each
    /// advertised choice can occur at most once.
    #[must_use]
    pub fn selection_bounds(&self) -> Option<std::ops::RangeInclusive<u64>> {
        if self.schema["type"] != "array" {
            return None;
        }
        let items = &self.schema["items"];
        let choices = items
            .get("enum")
            .or_else(|| items.get("anyOf"))?
            .as_array()?;
        let count = u64::try_from(choices.len()).ok()?;
        let min = self.schema["minItems"].as_u64().unwrap_or(0);
        let max = self.schema["maxItems"].as_u64().unwrap_or(count);
        Some(min..=max.min(count))
    }
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn choice(field: &Value) -> bool {
    field["type"] == "string" && (field.get("enum").is_some() || field.get("oneOf").is_some())
}

/// Prepare steps in the supplied JSON map's iteration order. Grouping
/// combines an optional choice and its optional free text companion.
/// The host chooses whether to show these steps or use the raw form.
///
/// # Errors
/// Rejects a URL interaction. Empty forms return no steps.
pub fn questions(request: &Request, companions: Companions) -> Result<Vec<Question>> {
    let envelope = request.as_value();
    let params = &envelope["params"];
    let message = params["message"].as_str().ok_or_else(invalid)?;
    let schema = &params["requestedSchema"];
    let fields = schema["properties"].as_object().ok_or_else(invalid)?;
    let required: BTreeSet<_> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut others = BTreeMap::new();
    let mut grouped = BTreeSet::new();
    if companions == Companions::Group {
        for (id, field) in fields {
            if required.contains(id.as_str()) || !choice(field) {
                continue;
            }
            for suffix in ["__other", "_other"] {
                let name = format!("{id}{suffix}");
                if !required.contains(name.as_str())
                    && let Some(other) = fields.get(&name)
                    && other["type"] == "string"
                    && !choice(other)
                    && grouped.insert(name.clone())
                {
                    others.insert(id, (name, other.clone()));
                    break;
                }
            }
        }
    }
    let multiple = fields.len() - grouped.len() > 1;
    let mut introduction = Some(message);
    let mut result = Vec::new();
    for (id, field) in fields {
        if grouped.contains(id) {
            continue;
        }
        let title = text(&field["title"]);
        let (heading, question, context) = match text(&field["description"]) {
            Some(description) => (title, description, None),
            None if multiple => (None, title.unwrap_or(id), introduction.take()),
            None => (title, message, None),
        };
        result.push(Question {
            id: id.clone(),
            heading: heading.map(str::to_owned),
            question: question.to_owned(),
            context: context.map(str::to_owned),
            required: required.contains(id.as_str()),
            schema: field.clone(),
            other: others.remove(id),
        });
    }
    Ok(result)
}
