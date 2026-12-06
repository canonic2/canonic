//! Pure accepted-operation records, concurrency and bounded retention.

use super::{
    Binding,
    model::{Invocation, Outcome},
};
use crate::features::task::model::Document;
use crate::workspaces::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) use super::workflow::{execute, tool};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Pending,
    Running,
    Paused,
    Completed,
    Failed,
    Aborted,
    Unknown,
    Abandoned,
}

impl Phase {
    pub(super) fn active(self) -> bool {
        matches!(self, Self::Pending | Self::Running | Self::Unknown)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operation {
    pub(crate) id: String,
    pub(super) version: u64,
    pub(super) binding: Binding,
    pub(super) signature: String,
    pub(super) source_digest: String,
    pub(super) workflow: Option<Invocation>,
    pub(super) target: Option<String>,
    /// The task check a plugin check records its evidence on.
    pub(super) check: Option<String>,
    pub(super) parent: Option<String>,
    pub(super) options: BTreeMap<String, String>,
    pub(super) argv: Vec<String>,
    pub(super) timeout_ms: u64,
    pub(super) phase: Phase,
    pub(super) external: Option<Outcome>,
    pub(super) evidence: Vec<String>,
    pub(super) failure: Option<String>,
    pub(super) created_at: u64,
    pub(super) updated_at: u64,
}

impl Operation {
    pub(crate) fn active(&self) -> bool {
        self.phase.active()
    }
    pub(crate) fn binding_id(&self) -> &str {
        &self.binding.id
    }

    fn valid(&self) -> Result<()> {
        self.binding.validate()?;
        let valid_hash = |s: &str| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        };
        if !crate::workspaces::model::valid_id(&self.id)
            || !valid_hash(&self.signature)
            || !valid_hash(&self.source_digest)
            || !(1..=3_600_000).contains(&self.timeout_ms)
            || self.workflow.is_some() == self.target.is_some()
            || self.target.is_some() != self.check.is_some()
            || self
                .check
                .as_ref()
                .is_some_and(|id| !crate::workspaces::model::valid_id(id))
            || self.argv.is_empty()
            || self.argv.len() > 128
            || self.argv.iter().map(String::len).sum::<usize>() > 32768
            || self.argv.iter().any(|arg| arg.contains('\0'))
            || self.evidence.len() > 8
            || self
                .evidence
                .iter()
                .any(|id| !crate::workspaces::model::valid_id(id))
            || self.failure.as_ref().is_some_and(|s| s.len() > 4096)
            || serde_json::to_vec(self)?.len() > 65536
        {
            return Err(Error::new(
                "plugin_operation",
                "operation identity, inputs or retained result exceed their bounds",
            ));
        }
        if let Some(parent) = &self.parent
            && !crate::workspaces::model::valid_id(parent)
        {
            return Err(Error::new("plugin_operation", "invalid parent operation"));
        }
        Ok(())
    }

    fn same_intent(&self, other: &Self) -> bool {
        self.id == other.id
            && self.binding == other.binding
            && self.signature == other.signature
            && self.source_digest == other.source_digest
            && self.workflow == other.workflow
            && self.target == other.target
            && self.check == other.check
            && self.parent == other.parent
            && self.options == other.options
            && self.argv == other.argv
            && self.timeout_ms == other.timeout_ms
            && self.created_at == other.created_at
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Write {
    operation: Operation,
    #[serde(default)]
    expected_version: Option<u64>,
}

pub(crate) fn update(doc: &mut Document, fields: &Value) -> Result<()> {
    let Write {
        mut operation,
        expected_version,
    } = serde_json::from_value(fields.clone())?;
    operation.valid()?;
    match (doc.workflow_operations.get(&operation.id), expected_version) {
        (None, None) => {
            if operation
                .workflow
                .as_ref()
                .is_some_and(|request| request.verb == super::model::Verb::Resume)
            {
                let parent = operation
                    .parent
                    .as_ref()
                    .and_then(|id| doc.workflow_operations.get(id))
                    .ok_or_else(|| {
                        Error::new(
                            "plugin_operation",
                            "resume requires its retained parent attempt",
                        )
                    })?;
                if !matches!(parent.phase, Phase::Paused | Phase::Failed) {
                    return Err(Error::new(
                        "plugin_operation",
                        "resume parent must remain paused or failed",
                    ));
                }
                latest_attempt(doc, parent)?;
            }
            if doc.workflow_expired.contains(&operation.id) {
                return Err(Error::new(
                    "plugin_operation_expired",
                    "operation receipt expired; reconcile externally and use a fresh identity",
                ));
            }
            if operation.phase != Phase::Pending || operation.version != 0 {
                return Err(Error::new(
                    "plugin_operation",
                    "new operations must begin pending",
                ));
            }
            if operation.workflow.is_some()
                && let Some(external) = &operation.external
            {
                unsettled_attempt(doc, &operation.binding, &external.run_id)?;
            }
            if doc
                .workflow_operations
                .values()
                .filter(|op| op.active())
                .count()
                >= 8
            {
                return Err(Error::new(
                    "plugin_capacity",
                    "eight plugin operations remain unsettled; reconcile them first",
                ));
            }
        }
        (Some(previous), Some(version))
            if previous.version == version && previous.same_intent(&operation) =>
        {
            if previous.external.as_ref().is_some_and(|old| {
                operation.external.as_ref().is_none_or(|new| {
                    old.run_id != new.run_id || old.workflow_id != new.workflow_id
                })
            }) {
                return Err(Error::new(
                    "plugin_operation",
                    "external run identity cannot change",
                ));
            }
            operation.version = version
                .checked_add(1)
                .ok_or_else(|| Error::new("plugin_capacity", "operation version exhausted"))?;
        }
        _ => {
            return Err(Error::new(
                "plugin_operation_conflict",
                "operation changed; inspect its current receipt",
            ));
        }
    }
    doc.workflow_operations
        .insert(operation.id.clone(), operation);
    retire(doc)?;
    Ok(())
}

/// One external run has at most one unsettled attempt.
pub(super) fn unsettled_attempt(doc: &Document, binding: &Binding, run_id: &str) -> Result<()> {
    if doc.workflow_operations.values().any(|other| {
        other.active()
            && other.workflow.is_some()
            && other.binding == *binding
            && other
                .external
                .as_ref()
                .is_some_and(|outcome| outcome.run_id == run_id)
    }) {
        return Err(Error::new(
            "plugin_busy",
            "an attempt for this external run remains unsettled; reconcile it first",
        ));
    }
    Ok(())
}

/// Older attempts cannot branch a run after a successor has been admitted.
pub(super) fn latest_attempt(doc: &Document, selected: &Operation) -> Result<()> {
    let Some(external) = &selected.external else {
        return Ok(());
    };
    let mut ancestors = std::collections::BTreeSet::new();
    let mut parent = selected.parent.as_ref();
    while let Some(id) = parent {
        if !ancestors.insert(id.clone()) {
            break;
        }
        parent = doc
            .workflow_operations
            .get(id)
            .and_then(|operation| operation.parent.as_ref());
    }
    if doc.workflow_operations.values().any(|other| {
        other.id != selected.id
            && other.workflow.is_some()
            && other.binding == selected.binding
            && other
                .external
                .as_ref()
                .is_some_and(|run| run.run_id == external.run_id)
            && !ancestors.contains(&other.id)
    }) {
        return Err(Error::new(
            "plugin_operation",
            "resume requires the latest attempt for this external run; inspect the workflow operations",
        ));
    }
    Ok(())
}

fn retire(doc: &mut Document) -> Result<()> {
    loop {
        let settled: Vec<_> = doc
            .workflow_operations
            .values()
            .filter(|op| !op.active())
            .collect();
        if settled.len() <= 32 && serde_json::to_vec(&doc.workflow_operations)?.len() <= 128 * 1024
        {
            break;
        }
        let oldest = settled
            .iter()
            .min_by_key(|op| (op.updated_at, &op.id))
            .map(|op| op.id.clone());
        let Some(oldest) = oldest else {
            break;
        };
        doc.workflow_operations.remove(&oldest);
        doc.workflow_expired.push(oldest);
    }
    if doc.workflow_expired.len() > 256 {
        doc.workflow_expired
            .drain(..doc.workflow_expired.len() - 256);
    }
    Ok(())
}

pub(crate) fn validate(doc: &Document) -> Result<()> {
    if doc.workflow_operations.len() > 40
        || doc
            .workflow_operations
            .values()
            .filter(|op| op.active())
            .count()
            > 8
        || doc.workflow_expired.len() > 256
    {
        return Err(Error::new(
            "plugin_capacity",
            "workflow operation retention bounds exceeded",
        ));
    }
    for (id, operation) in &doc.workflow_operations {
        if id != &operation.id {
            return Err(Error::new(
                "plugin_operation",
                "operation identity differs from its key",
            ));
        }
        operation.valid()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(index: u64) -> Operation {
        Operation {
            id: format!("{index:032x}"),
            version: 0,
            binding: Binding {
                id: "d".repeat(32),
                plugin: "speckit".into(),
                root: ".".into(),
                work: "specs/001-api".into(),
            },
            signature: "a".repeat(64),
            source_digest: "b".repeat(64),
            workflow: Some(Invocation {
                verb: super::super::model::Verb::Run,
                workflow: "review".into(),
                external_run: None,
                inputs: BTreeMap::new(),
            }),
            target: None,
            check: None,
            parent: None,
            options: BTreeMap::from([("executable".into(), "/private/local-tool".into())]),
            argv: vec!["specify".into()],
            timeout_ms: 1000,
            phase: Phase::Pending,
            external: None,
            evidence: Vec::new(),
            failure: None,
            created_at: index,
            updated_at: index,
        }
    }

    #[test]
    fn workflow_operation_versions_and_external_identity_are_preserved() {
        let mut doc = Document::default();
        let mut op = record(1);
        update(&mut doc, &json!({"operation":op})).unwrap();
        assert!(update(&mut doc, &json!({"operation":op})).is_err());
        op.phase = Phase::Paused;
        op.external = Some(Outcome {
            run_id: "run-one".into(),
            workflow_id: "review".into(),
            status: "paused".into(),
            gate: None,
            error: None,
        });
        update(&mut doc, &json!({"operation":op,"expected_version":0})).unwrap();
        assert_eq!(doc.workflow_operations[&op.id].version, 1);
        assert!(update(&mut doc, &json!({"operation":op,"expected_version":0})).is_err());
        op.external = None;
        assert!(update(&mut doc, &json!({"operation":op,"expected_version":1})).is_err());
    }

    #[test]
    fn settled_receipts_retire_without_forgetting_unresolved_effects_or_exporting_private_options()
    {
        let mut doc = Document {
            workspace_id: "f".repeat(32),
            ..Document::default()
        };
        let active = record(1000);
        update(&mut doc, &json!({"operation":active})).unwrap();
        for index in 1..=40 {
            let mut op = record(index);
            update(&mut doc, &json!({"operation":op})).unwrap();
            op.phase = Phase::Completed;
            update(&mut doc, &json!({"operation":op,"expected_version":0})).unwrap();
        }
        assert_eq!(doc.workflow_operations.len(), 33);
        assert!(doc.workflow_operations.contains_key(&active.id));
        assert_eq!(doc.workflow_expired.len(), 8);
        let export = crate::features::task::exchange(&doc, "json").unwrap();
        assert!(!export.contains("workflow_operations"));
        assert!(!export.contains("/private/local-tool"));
        assert!(update(&mut doc, &json!({"operation":record(1)})).is_err());
        validate(&doc).unwrap();
    }

    #[test]
    fn resume_admission_rejects_superseded_attempts_even_after_settlement() {
        let mut doc = Document::default();
        let mut parent = record(1);
        parent.phase = Phase::Paused;
        parent.external = Some(Outcome {
            run_id: "run-review".into(),
            workflow_id: "review".into(),
            status: "paused".into(),
            gate: None,
            error: None,
        });
        doc.workflow_operations
            .insert(parent.id.clone(), parent.clone());
        let mut child = record(2);
        child.parent = Some(parent.id.clone());
        child.workflow.as_mut().unwrap().verb = super::super::model::Verb::Resume;
        child.external = parent.external.clone();
        update(&mut doc, &json!({"operation":child})).unwrap();
        child.phase = Phase::Paused;
        update(&mut doc, &json!({"operation":child,"expected_version":0})).unwrap();
        assert!(latest_attempt(&doc, &parent).is_err());
        assert!(latest_attempt(&doc, &child).is_ok());
        let mut stale = child.clone();
        stale.id = "3".repeat(32);
        stale.phase = Phase::Pending;
        assert!(update(&mut doc, &json!({"operation":stale})).is_err());
        let mut next = stale;
        next.parent = Some(child.id.clone());
        update(&mut doc, &json!({"operation":next})).unwrap();
    }

    #[test]
    fn an_external_run_admits_one_unsettled_attempt() {
        let mut doc = Document::default();
        let mut first = record(1);
        first.external = Some(Outcome {
            run_id: "run-review".into(),
            workflow_id: "review".into(),
            status: "paused".into(),
            gate: None,
            error: None,
        });
        update(&mut doc, &json!({"operation":first})).unwrap();
        let mut second = first.clone();
        second.id = "2".repeat(32);
        let refused = update(&mut doc, &json!({"operation":second})).unwrap_err();
        assert_eq!(refused.code, "plugin_busy");
        first.phase = Phase::Paused;
        update(&mut doc, &json!({"operation":first,"expected_version":0})).unwrap();
        update(&mut doc, &json!({"operation":second})).unwrap();
    }

    #[test]
    fn malformed_binding_removals_return_errors_without_unwinding() {
        for fields in [
            json!({"x":1}),
            json!({}),
            json!({"id":1}),
            json!({"id":null}),
        ] {
            let doc = Document {
                workspace_id: "f".repeat(32),
                ..Document::default()
            };
            let input = crate::features::task::model::Input {
                if_revision: Some(0),
                changes: vec![crate::features::task::model::Change {
                    op: "plugin_binding_remove".into(),
                    fields,
                    key: None,
                }],
                ..Default::default()
            };
            assert_eq!(
                crate::features::task::apply_plugin(&doc, &input, "cli")
                    .unwrap_err()
                    .code,
                "plugin_binding"
            );
        }
    }

    #[test]
    fn operation_writes_keep_private_payloads_out_of_task_history() {
        use crate::features::task;
        use crate::features::task::model::{Change, Input};
        let mut doc = Document {
            workspace_id: "f".repeat(32),
            ..Document::default()
        };
        let op = record(1);
        for version in 0..12 {
            let mut operation = op.clone();
            operation.phase = if version == 0 {
                Phase::Pending
            } else {
                Phase::Running
            };
            let mut changes = vec![Change {
                op: "plugin_operation_write".into(),
                fields: json!({"operation":operation,"expected_version":if version==0 {None} else {Some(version-1)}}),
                key: None,
            }];
            if version == 0 {
                changes.push(Change {
                    op: "note_add".into(),
                    fields: json!({"text":"Ordinary edit survives."}),
                    key: None,
                });
            }
            (doc, _) = task::apply_plugin(
                &doc,
                &Input {
                    if_revision: Some(doc.revision),
                    changes,
                    ..Input::default()
                },
                "cli",
            )
            .unwrap();
        }
        assert_eq!(doc.history.len(), 1);
        let history = task::read(&doc, "task_history", &Input::default())
            .unwrap()
            .to_string();
        assert!(history.contains("Ordinary edit survives."));
        assert!(!history.contains("executable"));
        assert!(!history.contains("/private/local-tool"));
        assert!(!history.contains("plugin_operation_write"));
        assert!(doc.history[0].changed_ids.iter().all(|id| id != &op.id));
    }

    #[test]
    fn task_import_refuses_internal_plugin_mutations_even_on_retry() {
        use crate::features::task;
        use crate::features::task::model::{Change, Input};
        let operation = record(1);
        for (op, fields) in [
            ("plugin_operation_write", json!({"operation":operation})),
            (
                "plugin_binding_add",
                json!({"plugin":"speckit","root":".","work":"specs/002-api"}),
            ),
            ("plugin_binding_remove", json!({"id":operation.binding.id})),
        ] {
            let mut doc = Document {
                workspace_id: "f".repeat(32),
                ..Document::default()
            };
            doc.workflow_bindings
                .insert(operation.binding.id.clone(), operation.binding.clone());
            let mut input = Input {
                if_revision: Some(0),
                request_id: Some("e".repeat(32)),
                changes: vec![Change {
                    op: op.into(),
                    fields,
                    key: None,
                }],
                ..Input::default()
            };
            // The internal coordinator can commit these complete, valid records.
            let (accepted, _) = task::apply_plugin(&doc, &input, "cli").unwrap();
            assert_ne!(accepted, doc);
            for preview in [false, true] {
                input.preview = preview;
                for source in [&doc, &accepted] {
                    let error = task::apply(source, &input, "cli").unwrap_err();
                    assert_eq!(error.code, "task_invalid", "{op}");
                    assert_eq!(error.context["change_index"], 0);
                    // MCP's change list reaches the same rejecting public path.
                    let args = json!({"if_revision":input.if_revision,"request_id":input.request_id,"dry_run":preview,"changes":input.changes});
                    let crate::interface::cli::Command::Planning(command) =
                        task::api::tool("task_import", &args).unwrap()
                    else {
                        panic!("expected task command")
                    };
                    let (name, mcp_input) = command.input().unwrap();
                    assert_eq!(name, "task_import");
                    assert_eq!(
                        task::apply(source, &mcp_input, "mcp").unwrap_err().code,
                        "task_invalid"
                    );
                }
            }
        }
        assert!(crate::features::task::api::tool("plugin_apply", &json!({})).is_none());
        assert!(crate::features::task::api::tool("content_apply", &json!({})).is_none());
    }

    #[test]
    fn pending_effects_block_unbinding_until_their_outcome_is_reconciled() {
        let mut doc = Document {
            workspace_id: "f".repeat(32),
            ..Document::default()
        };
        let op = record(1);
        doc.workflow_bindings
            .insert(op.binding.id.clone(), op.binding.clone());
        update(&mut doc, &json!({"operation":op})).unwrap();
        let input = crate::features::task::model::Input {
            if_revision: Some(0),
            changes: vec![crate::features::task::model::Change {
                op: "plugin_binding_remove".into(),
                fields: json!({"id":op.binding.id}),
                key: None,
            }],
            ..Default::default()
        };
        assert_eq!(
            crate::features::task::apply_plugin(&doc, &input, "cli")
                .unwrap_err()
                .code,
            "plugin_busy"
        );
    }
}
