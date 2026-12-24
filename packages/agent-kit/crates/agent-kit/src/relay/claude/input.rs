//! Optional Claude Code interaction forms. No tool grants are persisted.
use super::{Action, INVALID, Reply, Request, Response, UNSUPPORTED, Value, json};
use canonic_mcp_kit::elicitation::{Form, MAX_REQUEST_BYTES};
use serde_json::Map;
use std::{collections::BTreeSet, fmt::Write};

/// How to present Claude's native clarifying questions.
#[derive(Clone, Copy, Default)]
pub enum ClaudeQuestions {
    #[default]
    Off,
    /// One exact label or an array of distinct labels.
    Choices,
    /// One free-form answer per question. Suggestions remain visible.
    Text,
}

/// The host must explicitly enable plan review.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ClaudePlans {
    #[default]
    Off,
    /// Show the plan and accept feedback. Never grant a mode change.
    Capture,
    /// Also offer an explicit one-time exit decision.
    Review,
}

#[derive(Clone, Copy, Default)]
pub struct ClaudeInputs {
    pub questions: ClaudeQuestions,
    pub plans: ClaudePlans,
}

impl ClaudeInputs {
    pub(crate) const NONE: Self = Self {
        questions: ClaudeQuestions::Off,
        plans: ClaudePlans::Off,
    };
}

#[derive(PartialEq, Eq)]
enum Proposal {
    Questions(Value),
    Plan { input: Value, allow_exit: bool },
}

#[derive(PartialEq, Eq)]
pub(in crate::relay) struct Interaction {
    proposal: Proposal,
    tool: Option<String>,
}

type Offered = Result<(Request, Reply), &'static str>;

fn text(value: &Value) -> Result<&str, &'static str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(INVALID)
}

fn field(question: &Value, mode: ClaudeQuestions) -> Result<Value, &'static str> {
    let header = text(&question["header"])?;
    let mut description = text(&question["question"])?.to_owned();
    let multiple = question["multiSelect"].as_bool().ok_or(INVALID)?;
    let options = question["options"]
        .as_array()
        .filter(|values| (2..=4).contains(&values.len()))
        .ok_or(INVALID)?;
    let mut labels = Vec::new();
    for option in options {
        let label = text(&option["label"])?;
        if labels.contains(&label) {
            return Err(INVALID);
        }
        labels.push(label);
        let detail = option["description"].as_str().ok_or(INVALID)?;
        let _ = write!(description, "\n{} — {}", json!(label), json!(detail));
        if let Some(preview) = option.get("preview") {
            let _ = write!(description, "\n{}", json!(preview.as_str().ok_or(INVALID)?));
        }
    }
    let mut schema = match mode {
        ClaudeQuestions::Choices if multiple => json!({
            "type":"array","items":{"type":"string","enum":labels},"minItems":1
        }),
        ClaudeQuestions::Choices => json!({"type":"string","enum":labels}),
        ClaudeQuestions::Text => {
            if multiple {
                description.push_str("\nEnter one or more answers separated by commas.");
            }
            json!({"type":"string","minLength":1})
        }
        ClaudeQuestions::Off => return Err(UNSUPPORTED),
    };
    schema["title"] = json!(header);
    schema["description"] = Value::String(description);
    Ok(schema)
}

fn questions(input: &Value, mode: ClaudeQuestions) -> Result<(Form, Proposal), &'static str> {
    let list = input["questions"]
        .as_array()
        .filter(|qs| (1..=4).contains(&qs.len()))
        .ok_or(INVALID)?;
    let mut seen = BTreeSet::new();
    let mut properties = Map::new();
    let mut required = Vec::new();
    for (index, question) in list.iter().enumerate() {
        if !seen.insert(text(&question["question"])?) {
            return Err(INVALID);
        }
        if ["isSecret", "is_secret"]
            .iter()
            .any(|name| question.get(*name).is_some_and(|flag| flag != false))
        {
            return Err(UNSUPPORTED);
        }
        let key = format!("q{}", index + 1);
        properties.insert(key.clone(), field(question, mode)?);
        required.push(key);
    }
    let form = Form::new(json!({"type":"object","properties":properties,"required":required}))
        .map_err(|_| INVALID)?;
    Ok((form, Proposal::Questions(input["questions"].clone())))
}

fn plan(input: &Value, mode: ClaudePlans) -> Result<(Form, Proposal), &'static str> {
    text(&input["plan"])?;
    let allow_exit = mode == ClaudePlans::Review;
    let mut properties = json!({
        "feedback":{"type":"string","title":"Feedback if staying in plan mode","minLength":1}
    });
    let mut required = Vec::new();
    if allow_exit {
        properties["decision"] = json!({
            "type":"string","title":"Allow Claude Code to leave plan mode?",
            "oneOf":[{"const":"stay","title":"Stay in plan mode"},{"const":"exit","title":"Allow exit once"}]
        });
        required.push("decision");
    }
    let form = Form::new(json!({"type":"object","properties":properties,"required":required}))
        .map_err(|_| INVALID)?;
    Ok((
        form,
        Proposal::Plan {
            input: input.clone(),
            allow_exit,
        },
    ))
}

pub(super) fn offer(request: &Value, execution: &str, options: ClaudeInputs) -> Offered {
    let input = &request["input"];
    if !input.is_object() || input.to_string().len() > MAX_REQUEST_BYTES {
        return Err(INVALID);
    }
    let tool = request
        .get("tool_use_id")
        .filter(|id| !id.is_null())
        .map(text)
        .transpose()?;
    if tool.is_some_and(|id| id.len() > 512 || id.contains(char::is_control)) {
        return Err(INVALID);
    }
    let (message, (form, proposal)) = match request["tool_name"].as_str() {
        Some("AskUserQuestion") if !matches!(options.questions, ClaudeQuestions::Off) => (
            format!("Claude Code questions · execution {execution}"),
            questions(input, options.questions)?,
        ),
        Some("ExitPlanMode") if options.plans != ClaudePlans::Off => (
            format!("Claude Code proposed plan · execution {execution}\n{input}"),
            plan(input, options.plans)?,
        ),
        _ => return Err(UNSUPPORTED),
    };
    let question = Request::form(&message, form).map_err(|_| INVALID)?;
    Ok((
        question,
        Reply::ClaudeInput(Interaction {
            proposal,
            tool: tool.map(str::to_owned),
        }),
    ))
}

impl Interaction {
    pub(in crate::relay) fn kind(&self) -> crate::relay::InputKind {
        match self.proposal {
            Proposal::Questions(_) => crate::relay::InputKind::Question,
            Proposal::Plan { .. } => crate::relay::InputKind::Approval,
        }
    }

    pub(super) fn respond(self, answer: &Response) -> Value {
        let mut result = super::denial(answer.action);
        if answer.action == Action::Accept
            && let Some(fields) = answer.content.as_ref()
        {
            match self.proposal {
                Proposal::Questions(list) => {
                    let mut answers = Map::new();
                    for (index, question) in list.as_array().into_iter().flatten().enumerate() {
                        let Some(field) = fields.get(format!("q{}", index + 1)) else {
                            return result;
                        };
                        let Some(key) = question["question"].as_str() else {
                            return result;
                        };
                        answers.insert(key.to_owned(), field.clone());
                    }
                    result = json!({"behavior":"allow","updatedInput":{"questions":list,"answers":answers}});
                }
                Proposal::Plan { input, allow_exit } => {
                    if allow_exit && fields["decision"] == "exit" {
                        result = json!({"behavior":"allow","updatedInput":input});
                    } else if let Some(feedback) = fields["feedback"].as_str() {
                        result["message"] = json!(feedback);
                    }
                }
            }
        }
        if let Some(id) = self.tool {
            result["toolUseID"] = Value::String(id);
        }
        result
    }
}
