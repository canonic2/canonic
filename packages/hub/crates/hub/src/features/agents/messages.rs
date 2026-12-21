//! Agent reports and delivered messages, recorded with the task.
//!
//! A report or message is information. It never approves, confirms or answers
//! a prompt, and its recorded identity is only what Hub established itself.

use crate::features::task::model::{Change, Input};
#[cfg(unix)]
use crate::features::task::model::{Document, MessageKind};
use crate::workspaces::{Error, Result};
use serde_json::{Value, json};

/// The report kinds an agent can post.
pub(crate) const REPORT_KINDS: &[&str] = &["progress", "question", "blocked", "done"];

/// The request a reporting process sends; the manager adds its identity.
pub(crate) fn report(workspace: String, kind: &str, text: &str) -> Result<Input> {
    if !REPORT_KINDS.contains(&kind) {
        return Err(Error::new(
            "invalid_arguments",
            "report kind must be progress, question, blocked or done",
        ));
    }
    Ok(request(
        workspace,
        json!({"direction":"from_agent","kind":kind,"text":text}),
    ))
}

/// The record of a prompt delivered to `execution`, including its byte count.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn delivered(workspace: String, execution: &str, bytes: usize) -> Input {
    request(
        workspace,
        json!({"direction":"to_agent","kind":"message","bytes":bytes,"execution_id":execution}),
    )
}

/// The report the manager records on behalf of an agent it stopped because the
/// connection that owned its terminal ended.
#[cfg(unix)]
pub(crate) fn abandoned(workspace: String, execution: &str, kind: &str) -> Input {
    request(
        workspace,
        json!({
            "direction": "from_agent",
            "kind": "blocked",
            "text": format!("Recorded by Hub: this {kind} agent was stopped because the session or process that started it ended. Its work may be unfinished. Check the checkout, then start another agent to continue."),
            "execution_id": execution,
            "identity": "verified",
        }),
    )
}

/// Whether the last thing `doc` records for `execution` is its `done` report,
/// so its end leaves no work behind.
#[cfg(unix)]
pub(crate) fn finished(doc: &Document, execution: &str) -> bool {
    doc.messages
        .iter()
        .rev()
        .find(|message| message.execution_id.as_deref() == Some(execution))
        .is_some_and(|message| message.kind == MessageKind::Done)
}

fn request(workspace: String, fields: Value) -> Input {
    Input {
        workspace,
        changes: vec![Change {
            op: "agent_message_add".into(),
            fields,
            key: None,
        }],
        ..Input::default()
    }
}

/// Sets the identity Hub establishes for the resolved workspace in `input`.
/// A report may name a verified host. A delivery requires ownership of the
/// named live execution.
pub(crate) fn stamp(
    input: &mut Input,
    hosts: impl FnOnce(&str) -> Vec<String>,
    owns_delivery: impl FnOnce(&str, &str) -> Result<bool>,
) -> Result<()> {
    let [change] = input.changes.as_mut_slice() else {
        return Err(invalid());
    };
    let fields = change.fields.as_object_mut().ok_or_else(invalid)?;
    if change.op != "agent_message_add" || fields.contains_key("identity") {
        return Err(invalid());
    }
    match fields.get("direction").and_then(Value::as_str) {
        Some("from_agent") => {
            if ["bytes", "digest", "execution_id"]
                .iter()
                .any(|field| fields.contains_key(*field))
            {
                return Err(invalid());
            }
            if let Some(execution) = hosts(&input.workspace).first() {
                fields.insert("execution_id".into(), json!(execution));
                fields.insert("identity".into(), json!("verified"));
            }
        }
        Some("to_agent") => {
            let execution = fields
                .get("execution_id")
                .and_then(Value::as_str)
                .ok_or_else(delivery_owner_required)?;
            if !owns_delivery(&input.workspace, execution)? {
                return Err(delivery_owner_required());
            }
            fields.insert("identity".into(), json!("verified"));
        }
        _ => return Err(invalid()),
    }
    Ok(())
}

fn delivery_owner_required() -> Error {
    Error::new(
        "agent_not_found",
        "a delivery must come from the owner of a live terminal in this workspace",
    )
}

fn invalid() -> Error {
    Error::new(
        "task_invalid",
        "an agent message request carries one report or delivery and no identity",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::task::{self, model::Document};

    #[cfg(unix)]
    #[test]
    fn an_agent_is_finished_only_while_done_is_its_latest_record() {
        use crate::features::task::model::Message;
        let message = |kind, execution: &str| Message {
            kind,
            execution_id: Some(execution.into()),
            ..Message::default()
        };
        let mut doc = Document {
            messages: vec![message(MessageKind::Progress, "agent")],
            ..Document::default()
        };
        assert!(!finished(&doc, "agent"));
        doc.messages.push(message(MessageKind::Done, "agent"));
        doc.messages.push(message(MessageKind::Question, "other"));
        assert!(finished(&doc, "agent"));
        // A later message starts new work.
        doc.messages.push(message(MessageKind::Message, "agent"));
        assert!(!finished(&doc, "agent"));
    }

    fn apply(doc: &Document, mut input: Input, hosts: &[String]) -> Result<Document> {
        stamp(&mut input, |_| hosts.to_vec(), |_, _| Ok(false))?;
        input.if_revision = Some(doc.revision);
        task::apply_agent(doc, &input, "mcp").map(|(doc, _)| doc)
    }

    #[test]
    fn reports_record_verified_identity_and_bounded_retention() {
        let mut doc = Document {
            workspace_id: "a".repeat(32),
            ..Document::default()
        };
        let host = "b".repeat(32);
        let report = report(doc.workspace_id.clone(), "question", "Which API?").unwrap();
        doc = apply(&doc, report, std::slice::from_ref(&host)).unwrap();
        let recorded = &doc.messages[0];
        assert_eq!(recorded.execution_id.as_deref(), Some(host.as_str()));
        assert_eq!(recorded.identity, task::model::Identity::Verified);
        assert_eq!(recorded.text, "Which API?");
        assert_eq!(recorded.revision, doc.revision);
        assert_eq!(doc.history.as_slice(), &[]);

        // Without verified hosting the report is kept, with unknown identity.
        let unverified = report_input(&doc, "blocked", "Needs credentials");
        doc = apply(&doc, unverified, &[]).unwrap();
        assert_eq!(doc.messages[1].identity, task::model::Identity::Unknown);
        assert_eq!(doc.messages[1].execution_id, None);

        for index in 0..task::RETAINED_MESSAGES {
            let input = report_input(&doc, "progress", &format!("Step {index}"));
            doc = apply(&doc, input, &[]).unwrap();
        }
        assert_eq!(doc.messages.len(), task::RETAINED_MESSAGES);
        assert_eq!(doc.messages.last().unwrap().text, "Step 31");
        let page = task::read(
            &doc,
            "task_show",
            &Input {
                section: "messages".into(),
                limit: Some(2),
                ..Input::default()
            },
        )
        .unwrap();
        assert_eq!(page["objects"][0]["text"], "Step 31");
        assert_eq!(page["total"], task::RETAINED_MESSAGES);
        let next = task::read(
            &doc,
            "task_show",
            &Input {
                section: "messages".into(),
                limit: Some(2),
                cursor: page["next_cursor"].as_str().map(str::to_owned),
                ..Input::default()
            },
        )
        .unwrap();
        assert_eq!(next["objects"][0]["text"], "Step 29");
        let summary = task::read(
            &doc,
            "task_show",
            &Input {
                section: "summary".into(),
                ..Input::default()
            },
        )
        .unwrap();
        assert_eq!(summary["messages"][0]["text"], "Step 31");
        assert_eq!(summary["messages_total"], task::RETAINED_MESSAGES);
    }

    fn report_input(doc: &Document, kind: &str, text: &str) -> Input {
        report(doc.workspace_id.clone(), kind, text).unwrap()
    }

    #[test]
    fn identity_and_message_records_cannot_be_forged() {
        let doc = Document {
            workspace_id: "a".repeat(32),
            ..Document::default()
        };
        let mut forged = report_input(&doc, "done", "Finished");
        forged.changes[0].fields["identity"] = json!("verified");
        assert_eq!(apply(&doc, forged, &[]).unwrap_err().code, "task_invalid");
        let mut forged = report_input(&doc, "done", "Finished");
        forged.changes[0].fields["execution_id"] = json!("c".repeat(32));
        assert_eq!(apply(&doc, forged, &[]).unwrap_err().code, "task_invalid");
        assert_eq!(
            report(doc.workspace_id.clone(), "message", "x")
                .unwrap_err()
                .code,
            "invalid_arguments"
        );
        // Hosting a report does not authorize a delivery.
        let execution = "c".repeat(32);
        let delivery = delivered(doc.workspace_id.clone(), &execution, "Continue".len());
        assert_eq!(
            apply(&doc, delivery, &[execution]).unwrap_err().code,
            "agent_not_found"
        );
        // Public change lists and plugin coordination cannot add messages.
        let mut public = report_input(&doc, "done", "Finished");
        public.if_revision = Some(0);
        assert_eq!(
            task::apply(&doc, &public, "cli").unwrap_err().code,
            "task_invalid"
        );
        assert_eq!(
            task::apply_plugin(&doc, &public, "cli").unwrap_err().code,
            "task_invalid"
        );
        // Imports cannot supply messages either.
        let mut exported: Value =
            serde_json::from_str(&task::exchange(&doc, "json").unwrap()).unwrap();
        exported["messages"] = json!([]);
        let import = Input {
            if_revision: Some(0),
            document: Some(exported),
            mode: "merge".into(),
            ..Input::default()
        };
        assert_eq!(
            task::import::apply(&doc, &import, "cli").unwrap_err().code,
            "task_invalid"
        );
    }
}
