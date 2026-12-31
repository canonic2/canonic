//! Reviewed System One questions and correlated answer envelopes.
use super::{Invalid, Layout, Part};
use crate::opencode::encoding::{self, Order};
use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Deserialize)]
struct Input {
    name: String,
    instructions: String,
    #[serde(flatten)]
    kind: Kind,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Kind {
    Predicate { criteria: Option<Criteria> },
    Choice { choices: Vec<Choice> },
    Score { levels: Vec<Level> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Criteria {
    #[serde(rename = "true")]
    yes: Option<String>,
    #[serde(rename = "false")]
    no: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    value: Value,
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Level {
    label: String,
    description: Option<String>,
}

enum Expected {
    Predicate,
    Choice(Map<String, Value>),
    Score(Vec<String>),
}

/// Compiled questions with their original order, typed choices and score labels.
/// Treat instructions, descriptions and results as private data.
pub struct Questions {
    wire: Value,
    order: Vec<(String, Expected)>,
}

/// The original response is available to inspect native usage and metadata.
/// Keep the entire value private, including any per-question refusal text.
pub struct Answers<'a> {
    pub answers: Vec<Value>,
    pub usage: Option<Value>,
    pub native: &'a Value,
}

fn bound(value: &Value) -> Result<(), Invalid> {
    let bytes = usize::try_from(crate::storage::LIMIT).map_err(|_| Invalid)?;
    encoding::stringify(value, bytes, Order::JavaScript).map(|_| ())
}

impl Questions {
    /// Compile an ordered SDK question array. No default instructions or
    /// thresholds are supplied.
    ///
    /// # Errors
    /// Refuses empty lists, duplicate names, malformed questions and
    /// choices with colliding wire keys, including true and "true".
    pub fn compile(input: &Value) -> Result<Self, Invalid> {
        bound(input)?;
        let mut questions = Map::new();
        let mut order = Vec::new();
        for item in input.as_array().ok_or(Invalid)? {
            let Input {
                name,
                instructions,
                kind,
            } = serde_json::from_value(item.clone()).map_err(|_| Invalid)?;
            let (key, criteria, expected) = kind.lower()?;
            let mut question = json!({"type":key, "instructions":instructions});
            if let Some(value) = criteria {
                question["criteria"] = value;
            }
            if questions.insert(name.clone(), question).is_some() {
                return Err(Invalid);
            }
            order.push((name, expected));
        }
        if order.is_empty() {
            return Err(Invalid);
        }
        Ok(Self {
            wire: Value::Object(questions),
            order,
        })
    }

    /// Read only the question map for a custom envelope.
    #[must_use]
    pub fn fields(&self) -> &Value {
        &self.wire
    }

    /// Build a complete System One JSON body for host review.
    ///
    /// # Errors
    /// Refuses an empty model ID, invalid media or an over-budget request.
    pub fn body(&self, model: &str, layout: Layout, parts: &[Part<'_>]) -> Result<Value, Invalid> {
        if model.trim().is_empty() || model.len() as u64 > crate::storage::LIMIT {
            return Err(Invalid);
        }
        let mut body = layout.fields(parts)?;
        body["model"] = Value::from(model);
        body["questions"] = self.wire.clone();
        bound(&body)?;
        Ok(body)
    }

    /// Project the response in original question order. The caller owns
    /// transport, model alias checks and any subsequent decision.
    ///
    /// # Errors
    /// Rejects missing or extra names, wrong kinds, unoffered choices,
    /// out-of-range probabilities and invalid usage.
    pub fn read<'a>(&self, raw: &'a Value) -> Result<Answers<'a>, Invalid> {
        bound(raw)?;
        let fields = raw["answers"].as_object().ok_or(Invalid)?;
        if !raw["model"].is_string() || fields.len() != self.order.len() {
            return Err(Invalid);
        }
        let mut answers = Vec::new();
        for (name, kind) in &self.order {
            let answer = fields.get(name).ok_or(Invalid)?;
            let mut result = kind.project(answer)?;
            result["name"] = Value::from(name.as_str());
            answers.push(result);
        }
        Ok(Answers {
            answers,
            usage: raw.get("usage").map(usage).transpose()?,
            native: raw,
        })
    }
}

impl Kind {
    fn lower(self) -> Result<(&'static str, Option<Value>, Expected), Invalid> {
        Ok(match self {
            Self::Predicate { criteria } => {
                let fields = criteria.map(|value| {
                    let mut object = json!({});
                    if let Some(yes) = value.yes {
                        object["true"] = Value::String(yes);
                    }
                    if let Some(no) = value.no {
                        object["false"] = Value::String(no);
                    }
                    object
                });
                ("noul", fields, Expected::Predicate)
            }
            Self::Choice { choices } => {
                let mut criteria = Map::new();
                let mut options = Map::new();
                for option in choices {
                    let key = match &option.value {
                        Value::Bool(b) => b.to_string(),
                        Value::String(s) => s.clone(),
                        _ => return Err(Invalid),
                    };
                    if options.insert(key.clone(), option.value).is_some() {
                        return Err(Invalid);
                    }
                    criteria.insert(key, Value::String(option.description.unwrap_or_default()));
                }
                (
                    "choice",
                    Some(Value::Object(criteria)),
                    Expected::Choice(options),
                )
            }
            Self::Score { levels } => {
                let mut labels = vec![];
                let mut criteria = vec![];
                for Level { label, description } in levels {
                    criteria.push(match description {
                        Some(detail) => format!("{label}: {detail}"),
                        None => label.clone(),
                    });
                    labels.push(label);
                }
                ("score", Some(json!(criteria)), Expected::Score(labels))
            }
        })
    }
}

fn probability(value: &Value) -> Result<&Value, Invalid> {
    value
        .as_f64()
        .filter(|p| (0.0..=1.0).contains(p))
        .ok_or(Invalid)?;
    Ok(value)
}

impl Expected {
    fn project(&self, answer: &Value) -> Result<Value, Invalid> {
        let kind = answer["type"].as_str().ok_or(Invalid)?;
        if kind == "refusal" {
            let mut out = json!({"type":"error","reason":"refusal"});
            if let Some(message) = answer.get("message") {
                out["message"] = Value::from(message.as_str().ok_or(Invalid)?);
            }
            return Ok(out);
        }
        if let Self::Predicate = self {
            if kind != "noul" {
                return Err(Invalid);
            }
            return Ok(json!({"type":"predicate", "probability":probability(&answer["noul"])?}));
        }
        let scores = answer["probabilities"].as_object().ok_or(Invalid)?;
        let mut out = json!({"type":kind,"confidence":probability(&answer["confidence"])?});
        let mut values = Vec::new();
        match self {
            Self::Choice(options) if kind == "choice" => {
                let key = answer["choice"].as_str().ok_or(Invalid)?;
                out["choice"] = options.get(key).ok_or(Invalid)?.clone();
                for (key, value) in options {
                    if let Some(p) = scores.get(key) {
                        values.push(json!({"value":value,"probability":probability(p)?}));
                    }
                }
            }
            Self::Score(labels) if kind == "score" => {
                if !answer["score"].is_number() {
                    return Err(Invalid);
                }
                out["score"] = answer["score"].clone();
                for (index, label) in labels.iter().enumerate() {
                    if let Some(p) = scores.get(&index.to_string()) {
                        values.push(
                            json!({"value":index,"label":label,"probability":probability(p)?}),
                        );
                    }
                }
            }
            _ => return Err(Invalid),
        }
        if values.len() != scores.len() {
            return Err(Invalid);
        }
        out["probabilities"] = Value::Array(values);
        Ok(out)
    }
}

fn usage(value: &Value) -> Result<Value, Invalid> {
    let fields = value.as_object().ok_or(Invalid)?;
    let mut out = json!({});
    let mut total = 0u64;
    for (wire, key) in [
        ("input_tokens", "inputTokens"),
        ("output_tokens", "outputTokens"),
    ] {
        if let Some(count) = fields.get(wire) {
            total = total
                .checked_add(count.as_u64().ok_or(Invalid)?)
                .ok_or(Invalid)?;
            out[key] = count.clone();
            out["totalTokens"] = Value::from(total);
        }
    }
    if let Some(cost) = fields.get("cost") {
        if !cost.is_number() {
            return Err(Invalid);
        }
        out["cost"] = json!({"usd":cost,"source":"provider"});
    }
    Ok(out)
}
