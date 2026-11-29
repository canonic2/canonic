//! Imports never touch agents and preserve evidence and explicit sibling ordering.

use super::*;
use crate::features::task::model::{
    Change, Check, CheckState, Evidence, Priority, Scope, Step, StepStatus, WorkStatus,
};

/// A task with an agent whose message is still in flight.
fn with_agent() -> Document {
    use crate::features::agents::model::{Agent, HostInfo, State, Verification};
    let mut doc = Document {
        workspace_id: "a".repeat(32),
        ..Default::default()
    };
    let agent = Agent {
        id: "b".repeat(32),
        workspace_id: doc.workspace_id.clone(),
        kind: "codex".into(),
        host: Some("unix:///tmp/acme-host.sock".into()),
        host_id: "acme-host".into(),
        thread_id: "thread".into(),
        session_id: Some("session".into()),
        checkout: crate::workspaces::model::Binding {
            path: "/tmp/acme-checkout".into(),
            identity: crate::workspaces::model::Identity::default(),
        },
        model: None,
        state: State::Active,
        verification: Verification::Verified,
        operation_sequence: 7,
        started_at: 10,
        updated_at: 11,
    };
    let checkout = agent.checkout.clone();
    doc.agents.insert(agent.id.clone(), agent);
    let (doc, _) = crate::features::agents::operations::admit(
        &doc,
        "agent_message",
        &crate::features::agents::model::Input {
            id: Some("b".repeat(32)),
            prompt: Some("Inspect the fixture".into()),
            ..Default::default()
        },
        &checkout,
        "codex",
        &HostInfo {
            id: "acme-host".into(),
            user_agent: "fixture".into(),
            capabilities: crate::features::agents::capabilities::unsupported(),
            details: json!({}),
        },
        &"d".repeat(32),
        "fixture context",
    )
    .unwrap();
    doc
}

fn exchange(doc: &Document) -> Value {
    serde_json::from_str(&crate::features::task::exchange(doc, "json").unwrap()).unwrap()
}

fn input(doc: &Document, mode: &str, source: Value) -> Input {
    Input {
        if_revision: Some(doc.revision),
        mode: mode.into(),
        document: Some(source),
        ..Default::default()
    }
}

fn task_context() -> Document {
    let mut doc = Document {
        workspace_id: "a".repeat(32),
        goal: Some("Keep the desired outcome".into()),
        description: "Keep the agreed scope".into(),
        priority: Priority::High,
        labels: vec!["important".into()],
        ..Default::default()
    };
    doc.checks.push(Check {
        id: "b".repeat(32),
        text: "Agreed exception".into(),
        state: CheckState::Waived,
        reason: "Accepted by the user".into(),
        ..Default::default()
    });
    let step = Step {
        id: "c".repeat(32),
        title: "Finished work".into(),
        status: StepStatus::Done,
        result: "Delivered".into(),
        ..Default::default()
    };
    doc.order.push(step.id.clone());
    doc.steps.insert(step.id.clone(), step);
    doc
}

#[test]
fn merge_preserves_omitted_task_context_and_checks() {
    let doc = task_context();
    for source in [
        json!({"schema_version":2}),
        json!({"schema_version":2,"priority":"urgent"}),
        json!({"schema_version":2,"labels":[]}),
    ] {
        let (next, _) = apply(&doc, &input(&doc, "merge", source.clone()), "test").unwrap();
        assert_eq!(next.goal, doc.goal);
        assert_eq!(next.description, doc.description);
        assert_eq!(
            next.priority,
            if source.get("priority").is_some() {
                Priority::Urgent
            } else {
                doc.priority
            }
        );
        assert_eq!(
            next.labels,
            if source.get("labels").is_some() {
                Vec::<String>::new()
            } else {
                doc.labels.clone()
            }
        );
        assert_eq!(next.checks, doc.checks);
        assert_eq!(next.steps, doc.steps);
    }
}

#[test]
fn merge_applies_explicit_task_context_without_resetting_checks() {
    let doc = task_context();
    for source in [
        json!({"schema_version":2,"goal":null}),
        json!({"schema_version":2,"description":""}),
        json!({"schema_version":2,"goal":"New outcome","description":"New scope","priority":"low","labels":["new"]}),
    ] {
        let (next, _) = apply(&doc, &input(&doc, "merge", source.clone()), "test").unwrap();
        let expected_goal = source
            .get("goal")
            .map_or(doc.goal.clone(), |goal| goal.as_str().map(str::to_owned));
        assert_eq!(next.goal, expected_goal);
        assert_eq!(
            next.description,
            source
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or(&doc.description)
        );
        // Changing the goal or description leaves checks and done steps alone.
        assert_eq!(next.checks[0].state, CheckState::Waived);
        assert_eq!(next.steps[&doc.order[0]].status, StepStatus::Done);
        if source.get("priority").is_some() {
            assert_eq!(next.priority, Priority::Low);
            assert_eq!(next.labels, ["new"]);
        }
    }
}

#[test]
fn replacement_still_defaults_omitted_task_context() {
    let doc = task_context();
    let (next, _) = apply(
        &doc,
        &input(&doc, "replace", json!({"schema_version":2})),
        "test",
    )
    .unwrap();
    assert_eq!(next.goal, None);
    assert_eq!(next.description, "");
    assert_eq!(next.priority, Priority::Normal);
    assert_eq!(next.labels, Vec::<String>::new());
    assert!(next.checks.is_empty() && next.steps.is_empty());
}

#[test]
fn another_workspace_imports_checks_evidence_and_note_relations_with_new_identities() {
    let mut source = Document {
        workspace_id: "d".repeat(32),
        ..Default::default()
    };
    let step = Step {
        id: "e".repeat(32),
        title: "Verify the release".into(),
        status: StepStatus::Done,
        ..Default::default()
    };
    source.order.push(step.id.clone());
    source.steps.insert(step.id.clone(), step.clone());
    source.checks.push(Check {
        id: "f".repeat(32),
        scope: Scope::Step {
            step_id: step.id.clone(),
        },
        text: "Smoke test passes — ✓".into(),
        state: CheckState::Met,
        evidence: vec![Evidence {
            id: "1".repeat(32),
            summary: "Health endpoint returned 200".into(),
            recorded_at: 5,
            url: Some("https://staging.example.com/health".into()),
            ..Default::default()
        }],
        ..Default::default()
    });
    source.notes.push(crate::features::task::model::Note {
        id: "2".repeat(32),
        text: "Release verified; deploy next".into(),
        related: vec![step.id.clone(), "f".repeat(32)],
        ..Default::default()
    });
    let target = Document {
        workspace_id: "c".repeat(32),
        ..Default::default()
    };
    for mode in ["merge", "replace"] {
        let (next, result) =
            apply(&target, &input(&target, mode, exchange(&source)), "test").unwrap();
        let mapping = &result["id_mapping"];
        let step_id = mapping[&step.id].as_str().unwrap();
        let check_id = mapping["f".repeat(32)].as_str().unwrap();
        assert_ne!(step_id, step.id);
        assert_eq!(next.steps[step_id].status, StepStatus::Done);
        let check = next.check(check_id).unwrap();
        assert_eq!(
            check.scope,
            Scope::Step {
                step_id: step_id.into()
            }
        );
        assert_eq!(check.text, "Smoke test passes — ✓");
        assert_eq!(check.state, CheckState::Met);
        assert_eq!(check.evidence.len(), 1);
        assert_ne!(check.evidence[0].id, "1".repeat(32));
        assert_eq!(
            check.evidence[0].url.as_deref(),
            Some("https://staging.example.com/health")
        );
        assert_eq!(next.notes[0].related, [step_id, check_id]);
        // A re-import into the same workspace recognizes its own evidence.
        let (again, _) = apply(&next, &input(&next, "merge", exchange(&next)), "test").unwrap();
        assert_eq!(again.check(check_id).unwrap().evidence.len(), 1);
        assert_eq!(again.notes.len(), 1);
    }
}

#[test]
fn matching_status_import_copies_and_clears_task_result_and_reason() {
    let target = Document {
        workspace_id: "a".repeat(32),
        work_status: WorkStatus::Active,
        result: "Destination result".into(),
        reason: "Destination reason".into(),
        ..Default::default()
    };
    for workspace in [&target.workspace_id, &"c".repeat(32)] {
        for (result, reason) in [
            ("Source result", "Source reason"),
            ("Source result", ""),
            ("", "Source reason"),
            ("", ""),
        ] {
            let source = Document {
                workspace_id: workspace.clone(),
                work_status: WorkStatus::Active,
                result: result.into(),
                reason: reason.into(),
                ..Default::default()
            };
            for mode in ["merge", "replace"] {
                let (next, _) =
                    apply(&target, &input(&target, mode, exchange(&source)), "test").unwrap();
                assert_eq!(next.work_status, WorkStatus::Active);
                assert_eq!(next.result, result, "{mode}");
                assert_eq!(next.reason, reason, "{mode}");
            }
        }
    }
}

#[test]
fn matching_terminal_status_import_keeps_ordinary_reopen_requirements() {
    for status in [WorkStatus::Complete, WorkStatus::Cancelled] {
        let target = Document {
            workspace_id: "a".repeat(32),
            work_status: status,
            result: "Destination result".into(),
            reason: "Destination reason".into(),
            completed_at: Some(1),
            ..Default::default()
        };
        let source = Document {
            workspace_id: "c".repeat(32),
            result: "Source result".into(),
            reason: "Source reason".into(),
            ..target.clone()
        };
        for mode in ["merge", "replace"] {
            let error =
                apply(&target, &input(&target, mode, exchange(&source)), "test").unwrap_err();
            assert_eq!(error.code, "work_terminal");
            assert!(error.message.contains("reopen"));
        }
    }
}

#[test]
fn export_and_import_never_carry_or_change_agents() {
    let doc = with_agent();
    let exported = exchange(&doc);
    for field in ["agents", "agent_operations", "agent_expired"] {
        assert!(exported.get(field).is_none(), "{field}");
    }
    let target = Document {
        workspace_id: "c".repeat(32),
        ..Default::default()
    };
    for mode in ["merge", "replace"] {
        // Even with a request in flight, task imports keep the agents as they are.
        let (next, _) = apply(&doc, &input(&doc, mode, exchange(&doc)), "test").unwrap();
        assert_eq!(next.agents, doc.agents);
        assert_eq!(next.agent_operations, doc.agent_operations);
        let (next, _) = apply(&target, &input(&target, mode, exchange(&doc)), "test").unwrap();
        assert!(next.agents.is_empty());
        for field in ["agents", "agent_operations", "agent_expired"] {
            let mut source = exchange(&doc);
            source[field] = json!({});
            let error = apply(&doc, &input(&doc, mode, source), "test").unwrap_err();
            assert_eq!(error.code, "task_invalid", "{field}");
        }
    }
}

#[test]
fn same_workspace_import_reorders_existing_roots_and_children_in_merge_and_replace() {
    let (doc, result) = crate::features::task::apply(
        &Document {
            workspace_id: "a".repeat(32),
            ..Default::default()
        },
        &Input {
            if_revision: Some(0),
            changes: vec![
                Change {
                    op: "step_add".into(),
                    key: Some("parent".into()),
                    fields: json!({"title":"Parent"}),
                },
                Change {
                    op: "step_add".into(),
                    key: Some("root".into()),
                    fields: json!({"title":"Root"}),
                },
                Change {
                    op: "step_add".into(),
                    key: Some("first".into()),
                    fields: json!({"title":"First child","parent_id":"@parent"}),
                },
                Change {
                    op: "step_add".into(),
                    key: Some("second".into()),
                    fields: json!({"title":"Second child","parent_id":"@parent"}),
                },
            ],
            ..Default::default()
        },
        "test",
    )
    .unwrap();
    let ids = &result["created_ids"];
    let parent = ids["parent"].as_str().unwrap();
    let mut source = exchange(&doc);
    source["order"] = json!([ids["root"], ids["parent"], ids["second"], ids["first"]]);
    for mode in ["merge", "replace"] {
        let (next, result) = apply(&doc, &input(&doc, mode, source.clone()), "test").unwrap();
        assert_eq!(
            crate::features::task::graph::children(&next, None),
            [ids["root"].as_str().unwrap(), parent]
        );
        assert_eq!(
            crate::features::task::graph::children(&next, Some(parent)),
            [
                ids["second"].as_str().unwrap(),
                ids["first"].as_str().unwrap()
            ]
        );
        assert_eq!(result["id_mapping"][parent], parent);
        assert_eq!(
            crate::features::task::graph::ordered(&next),
            serde_json::from_value::<Vec<String>>(source["order"].clone()).unwrap()
        );
    }
}
