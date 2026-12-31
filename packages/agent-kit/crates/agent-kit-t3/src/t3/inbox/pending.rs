use super::{Context, Sender, id, invalid};
use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Choice {
    pub label: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// Only the public question fields are returned to a tool caller.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<Choice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_select: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_selections: Option<std::num::NonZeroUsize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_selections: Option<std::num::NonZeroUsize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_custom_answer: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_answer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
}

impl Question {
    fn check_count(&self, answers: &Map<String, Value>) -> Result<()> {
        let Some(selected) = answers.get(&self.id).and_then(Value::as_array) else {
            return Ok(());
        };
        if self.multi_select != Some(true) || selected.is_empty() {
            return Ok(());
        }
        let count = selected.len();
        if self.max_selections.is_some_and(|max| count > max.get())
            || self.min_selections.is_some_and(|min| count < min.get())
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
pub enum Status {
    Pending,
    Resolved,
    Withdrawn,
}

/// Populate only from a user-input turn item. A pending request can be
/// listed before the host has loaded its corresponding questions.
pub enum Kind {
    UserInput {
        item_request_id: String,
        questions: Vec<Question>,
    },
    UnloadedInput,
    Approval,
    Other,
}

pub struct Request {
    pub id: String,
    pub status: Status,
    pub kind: Kind,
}

/// A user-input response has no approval decision. The host performs
/// provider-specific validation. Preserve arbitrary values, including arrays and nested objects.
pub struct Reply<'a> {
    pub thread: &'a str,
    pub request: &'a str,
    pub questions: &'a [Question],
    pub answers: Map<String, Value>,
    pub answered_by: Option<Sender<'a>>,
}

impl Reply<'_> {
    /// Encode an authorized reply for the host's durable command outbox.
    #[must_use]
    pub fn command(&self, command_id: &str) -> Value {
        let mut command = json!({
            "type":"runtime-request.respond","threadId":self.thread,"commandId":command_id,
            "requestId":self.request,"createdBy":"agent","creationSource":"mcp","answers":self.answers
        });
        if let Some(sender) = self.answered_by {
            command["answeredBy"] = json!(sender);
        }
        command
    }
}

/// Repair one layer of quoting added by a tool harness. Preserve literal,
/// unknown and ambiguous keys for the provider's own validation.
#[must_use]
pub fn normalize(questions: &[Question], mut answers: Map<String, Value>) -> Map<String, Value> {
    let ids: BTreeSet<_> = questions.iter().map(|q| q.id.as_str()).collect();
    let mut moves = BTreeMap::new();
    for key in answers.keys() {
        if ids.contains(key.as_str()) {
            continue;
        }
        let Some(inner) = key.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
            continue;
        };
        let decoded = serde_json::from_str::<String>(key).ok();
        if let Some(&target) = decoded
            .as_deref()
            .and_then(|s| ids.get(s))
            .or_else(|| ids.get(inner))
            && !answers.contains_key(target)
        {
            moves
                .entry(target)
                .and_modify(|source| *source = None)
                .or_insert_with(|| Some(key.clone()));
        }
    }
    for (target, source) in moves {
        if let Some(value) = source.and_then(|key| answers.remove(&key)) {
            answers.insert(target.to_owned(), value);
        }
    }
    answers
}

/// Handle `t3_pending_request` against the live requests of one thread.
/// Recheck ownership and provider-specific answer validity in `commit`
/// before accepting the reply. Never interpret answers as permissions.
///
/// # Errors
/// A foreign, stale, mismatched or non-question request cannot receive an
/// answer. Failed admission leaves the request pending.
pub fn pending(
    context: &Context<'_>,
    requests: &mut [Request],
    args: &Value,
    commit: impl FnOnce(Reply<'_>) -> Result<u64>,
) -> Result<Value> {
    let action = context.authorize(args, &["requestId", "answers"])?;
    let mut ids = BTreeSet::new();
    if requests
        .iter()
        .any(|r| !super::valid(&r.id) || !ids.insert(r.id.as_str()))
    {
        return Err(invalid());
    }
    let mut inputs = requests.iter_mut().filter(|r| {
        r.status == Status::Pending
            && matches!(r.kind, Kind::UserInput { .. } | Kind::UnloadedInput)
    });
    if action == "list" {
        let request_ids: Vec<_> = inputs.map(|r| r.id.as_str()).collect();
        return Ok(json!({"requestIds":request_ids}));
    }
    let request = id(&args["requestId"])?;
    let row = inputs.find(|r| r.id == request).ok_or_else(invalid)?;
    let Kind::UserInput {
        item_request_id,
        questions,
    } = &row.kind
    else {
        return Err(invalid());
    };
    let mut seen = BTreeSet::new();
    if item_request_id != request
        || questions
            .iter()
            .any(|q| q.id.trim().is_empty() || !seen.insert(&q.id))
    {
        return Err(invalid());
    }
    match action {
        "read" => Ok(json!({"requestId":request,"questions":questions})),
        "respond" => {
            let answers = args["answers"].as_object().ok_or_else(invalid)?;
            let answers = normalize(questions, answers.clone());
            for question in questions {
                question.check_count(&answers)?;
            }
            let sequence = commit(Reply {
                thread: context.thread,
                request,
                questions,
                answers,
                answered_by: context.caller,
            })?;
            row.status = Status::Resolved;
            Ok(json!({"sequence":sequence}))
        }
        _ => Err(invalid()),
    }
}
