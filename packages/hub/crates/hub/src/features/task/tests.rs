use super::{apply, model::*};
use serde_json::{Value, json};

#[test]
fn summary_labels_are_counted_previews_and_export_retains_all_labels() {
    let doc = Document {
        labels: (0..32).map(|id| format!("label-{id:02}")).collect(),
        ..Document::default()
    };
    let result = super::read(
        &doc,
        "task_show",
        &Input {
            section: "summary".into(),
            ..Input::default()
        },
    )
    .unwrap();
    assert_eq!(result["labels"].as_array().unwrap().len(), 16);
    assert_eq!(result["labels_total"], 32);
    assert_eq!(result["labels_tool"], "task_export");
    assert_eq!(serde_json::from_str::<Value>(&super::query::exchange(&doc,"json").unwrap()).unwrap()["labels"].as_array().unwrap().len(),32);
}

fn document() -> Document {
    Document {
        workspace_id: "a".repeat(32),
        ..Document::default()
    }
}
fn change(op: &str, fields: Value, key: Option<&str>) -> Change {
    Change {
        op: op.into(),
        fields,
        key: key.map(str::to_owned),
    }
}
fn input(doc: &Document, changes: Vec<Change>) -> Input {
    Input {
        workspace: doc.workspace_id.clone(),
        if_revision: Some(doc.revision),
        changes,
        ..Input::default()
    }
}
fn edit(doc: &Document, changes: Vec<Change>) -> (Document, Value) {
    apply(doc, &input(doc, changes), "test").unwrap()
}
fn refuse(doc: &Document, changes: Vec<Change>) -> crate::workspaces::Error {
    apply(doc, &input(doc, changes), "test").unwrap_err()
}
fn created(reply: &Value, key: &str) -> String {
    reply["created_ids"][key].as_str().unwrap().to_owned()
}
fn read(doc: &Document, name: &str, section: &str) -> Value {
    super::read(
        doc,
        name,
        &Input {
            section: section.into(),
            ..Input::default()
        },
    )
    .unwrap()
}

#[test]
fn task_updates_carry_no_work_status_result_or_reason() {
    for field in ["work_status", "result", "reason", "completed_at"] {
        let error = refuse(
            &document(),
            vec![change("update", json!({field: "x"}), None)],
        );
        assert_eq!(error.code, "task_invalid", "{field}");
    }
    let (updated, outcome) = edit(
        &document(),
        vec![change("update", json!({"goal":"Ship the API"}), None)],
    );
    assert!(outcome["summary"].get("work_status").is_none());
    let shown = read(&updated, "task_show", "");
    for field in ["work_status", "result", "reason", "completed_at"] {
        assert!(shown.get(field).is_none(), "{field}");
    }
}

#[test]
fn public_change_lists_refuse_plugin_and_removed_mutations_before_mutation() {
    let doc = document();
    for op in [
        "plugin_operation_write",
        "plugin_binding_add",
        "plugin_check_evidence",
        "roadmap_add",
        "criterion_add",
        "evidence_add",
        "reference_add",
        "blocker_add",
        "handoff_set",
        "review_acknowledge",
    ] {
        for preview in [false, true] {
            let mut request = input(&doc, vec![change(op, json!({}), None)]);
            request.preview = preview;
            let error = apply(&doc, &request, "cli").unwrap_err();
            assert_eq!(error.code, "task_invalid", "{op}");
            assert_eq!(error.context["change_index"], 0);
        }
    }
}

#[test]
fn starting_and_completing_steps_require_done_prerequisites_including_inherited_ones() {
    let (doc, reply) = edit(
        &document(),
        vec![
            change("step_add", json!({"title":"Inspect"}), Some("inspect")),
            change(
                "step_add",
                json!({"title":"Group","depends_on":["@inspect"]}),
                Some("group"),
            ),
            change(
                "step_add",
                json!({"title":"Implement","parent_id":"@group"}),
                Some("implement"),
            ),
        ],
    );
    let (inspect, implement) = (created(&reply, "inspect"), created(&reply, "implement"));
    let error = refuse(
        &doc,
        vec![change(
            "step_update",
            json!({"id":implement,"status":"in_progress"}),
            None,
        )],
    );
    assert_eq!(error.code, "task_precondition");
    assert_eq!(error.context["readiness"]["causes"][0]["id"], inspect);
    assert_eq!(
        error.context["readiness"]["causes"][0]["origin"],
        created(&reply, "group")
    );
    let next = read(&doc, "task_step_next", "");
    assert_eq!(next["state"], "actionable");
    assert_eq!(next["steps"][0]["id"], inspect);
    let obstructed: Vec<_> = next["obstructed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["id"].as_str().unwrap())
        .collect();
    assert_eq!(obstructed, [created(&reply, "group").as_str(), &implement]);
    let (doc, reply) = edit(
        &doc,
        vec![change(
            "step_update",
            json!({"id":inspect,"status":"done","result":"Deployment inspected"}),
            None,
        )],
    );
    assert!(
        reply["effects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|effect| effect["id"] == implement && effect["readiness"]["ready"] == true)
    );
    edit(
        &doc,
        vec![change(
            "step_update",
            json!({"id":implement,"status":"in_progress"}),
            None,
        )],
    );
}

#[test]
fn reopening_a_prerequisite_keeps_dependents_and_reports_them() {
    let (doc, reply) = edit(
        &document(),
        vec![
            change(
                "step_add",
                json!({"title":"Implement","status":"done","result":"Built"}),
                Some("implement"),
            ),
            change(
                "step_add",
                json!({"title":"Verify","depends_on":["@implement"],"status":"done","result":"Verified"}),
                Some("verify"),
            ),
            change(
                "step_add",
                json!({"title":"Document","depends_on":["@implement"],"status":"in_progress"}),
                Some("document"),
            ),
        ],
    );
    let (implement, verify, docs) = (
        created(&reply, "implement"),
        created(&reply, "verify"),
        created(&reply, "document"),
    );
    let (reopened, reply) = edit(
        &doc,
        vec![change(
            "step_update",
            json!({"id":implement,"status":"in_progress","reason":"Regression found"}),
            None,
        )],
    );
    // Dependents keep their status, result and evidence; Hub records no review state.
    assert_eq!(reopened.steps[&verify].status, StepStatus::Done);
    assert_eq!(reopened.steps[&verify].result, "Verified");
    assert_eq!(reopened.steps[&docs].status, StepStatus::InProgress);
    let next = read(&reopened, "task_step_next", "");
    assert_eq!(next["done_with_open_prerequisites"], json!([verify]));
    assert_eq!(next["obstructed"][0]["id"], docs);
    let steps = read(&reopened, "task_step_list", "");
    let verify_record = steps["objects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["id"] == verify)
        .unwrap();
    assert_eq!(verify_record["readiness"]["causes"][0]["id"], implement);
    assert_eq!(verify_record["readiness"]["obstructed"], false);
    assert!(
        reply["effects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|effect| effect["id"] == docs && effect["readiness"]["obstructed"] == true)
    );
    assert_eq!(super::summary(&reopened)["obstructed_steps"], 1);
}

#[test]
fn inherited_parent_prerequisites_reject_completion_cycles_atomically() {
    let error = refuse(
        &document(),
        vec![
            change("step_add", json!({"title":"Group"}), Some("group")),
            change(
                "step_add",
                json!({"title":"Child","parent_id":"@group"}),
                Some("child"),
            ),
            change(
                "step_update",
                json!({"id":"@group","depends_on":["@child"]}),
                None,
            ),
        ],
    );
    assert_eq!(error.code, "task_invalid");
}

#[test]
fn removing_a_referenced_step_refuses_until_references_go_in_the_same_change_list() {
    let (doc, reply) = edit(
        &document(),
        vec![
            change("step_add", json!({"title":"Inspect"}), Some("inspect")),
            change(
                "step_add",
                json!({"title":"Implement","depends_on":["@inspect"]}),
                Some("implement"),
            ),
            change(
                "check_add",
                json!({"scope":{"kind":"step","step_id":"@inspect"},"text":"Logs read"}),
                Some("logs"),
            ),
            change(
                "note_add",
                json!({"text":"Inspect first","related":["@inspect"]}),
                Some("note"),
            ),
        ],
    );
    let (inspect, implement) = (created(&reply, "inspect"), created(&reply, "implement"));
    let error = refuse(
        &doc,
        vec![change("step_remove", json!({"id":inspect}), None)],
    );
    assert_eq!(error.code, "task_referenced");
    assert_eq!(error.context["referenced_by"], implement);
    let (removed, _) = edit(
        &doc,
        vec![
            change("step_remove", json!({"id":inspect}), None),
            change("step_update", json!({"id":implement,"depends_on":[]}), None),
            change("check_remove", json!({"id":created(&reply, "logs")}), None),
            change(
                "note_update",
                json!({"id":created(&reply, "note"),"related":[]}),
                None,
            ),
        ],
    );
    assert_eq!(removed.steps.len(), 1);
    assert_eq!(
        removed.checks,
        [] as [crate::features::task::model::Check; 0]
    );
}

#[test]
fn accepted_noop_retry_does_not_overwrite_a_later_goal() {
    let request = Input {
        if_revision: Some(0),
        request_id: Some("b".repeat(32)),
        changes: vec![change("update", json!({"description":""}), None)],
        ..Input::default()
    };
    let (doc, outcome) = apply(&document(), &request, "test").unwrap();
    assert_eq!(doc.revision, 0);
    let (doc, _) = edit(
        &doc,
        vec![change("update", json!({"goal":"Ship the API"}), None)],
    );
    let (retried, reply) = apply(&doc, &request, "test").unwrap();
    assert_eq!(reply, outcome);
    assert_eq!(retried.goal.as_deref(), Some("Ship the API"));
}

#[test]
fn expired_retry_identities_refuse_with_the_task_code() {
    let mut doc = document();
    doc.expired_requests.push("c".repeat(32));
    let mut request = input(&doc, vec![change("update", json!({"goal":"Ship"}), None)]);
    request.request_id = Some("c".repeat(32));
    assert_eq!(
        apply(&doc, &request, "test").unwrap_err().code,
        "task_request_expired"
    );
}

#[test]
fn previews_and_failed_change_lists_leave_the_task_unchanged() {
    let doc = document();
    let mut preview = input(
        &doc,
        vec![change(
            "step_add",
            json!({"title":"Implement"}),
            Some("work"),
        )],
    );
    preview.preview = true;
    let (next, reply) = apply(&doc, &preview, "test").unwrap();
    assert_eq!(doc, next);
    assert_eq!(reply["preview"], true);
    assert_eq!(reply["created_ids"]["work"], "@work");
    let error = refuse(
        &doc,
        vec![
            change("step_add", json!({"title":"Implement"}), None),
            change(
                "step_update",
                json!({"id":"f".repeat(32),"status":"done"}),
                None,
            ),
        ],
    );
    assert_eq!(error.code, "task_not_found");
    assert_eq!(error.context["change_index"], 1);
}

#[test]
fn a_cancelled_prerequisite_does_not_satisfy_the_edge() {
    let (doc, reply) = edit(
        &document(),
        vec![
            change(
                "step_add",
                json!({"title":"Inspect","status":"cancelled","reason":"Not needed"}),
                Some("inspect"),
            ),
            change(
                "step_add",
                json!({"title":"Implement","depends_on":["@inspect"]}),
                Some("implement"),
            ),
        ],
    );
    let causes = super::graph::causes(&doc, &created(&reply, "implement"));
    assert_eq!(causes[0].kind, "prerequisite");
    assert_eq!(doc.steps[&created(&reply, "inspect")].reason, "Not needed");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "One check's lifecycle from recording to reopening keeps its revisions in sequence"
)]
fn checks_record_state_result_and_evidence_in_one_revision() {
    let (doc, reply) = edit(
        &document(),
        vec![
            change("step_add", json!({"title":"Test"}), Some("test")),
            change(
                "check_add",
                json!({"scope":{"kind":"step","step_id":"@test"},"text":"Unit tests pass"}),
                Some("tests"),
            ),
        ],
    );
    let (step, check) = (created(&reply, "test"), created(&reply, "tests"));
    // Met needs a result or evidence; waived needs a reason.
    for fields in [
        json!({"id":check,"state":"met"}),
        json!({"id":check,"state":"waived"}),
    ] {
        assert_eq!(
            refuse(&doc, vec![change("check_update", fields, None)]).code,
            "task_invalid"
        );
    }
    let (met, reply) = edit(
        &doc,
        vec![change(
            "check_update",
            json!({"id":check,"state":"met","add_evidence":[{"summary":"cargo test passed","execution_id":"e".repeat(32)}]}),
            None,
        )],
    );
    assert_eq!(reply["revision"], doc.revision + 1);
    let recorded = met.check(&check).unwrap();
    assert_eq!(recorded.state, CheckState::Met);
    assert_eq!(recorded.evidence[0].summary, "cargo test passed");
    assert_eq!(
        recorded.evidence[0].execution_id.as_deref(),
        Some("e".repeat(32).as_str())
    );
    for evidence in [
        json!({"summary":"x","url":"https://user:secret@example.com"}),
        json!({"summary":"x","url":"javascript:alert(1)"}),
        json!({"summary":"x","path":"../outside"}),
        json!({"summary":"x","url":"https://example.com","path":"a"}),
        json!({"summary":" "}),
    ] {
        assert_eq!(
            refuse(
                &met,
                vec![change(
                    "check_update",
                    json!({"id":check,"add_evidence":[evidence]}),
                    None
                )]
            )
            .code,
            "task_invalid"
        );
    }
    let (done, _) = edit(
        &met,
        vec![change(
            "step_update",
            json!({"id":step,"status":"done"}),
            None,
        )],
    );
    // Evidence and text edits on a done step's check require reopening it.
    let evidence_id = done.check(&check).unwrap().evidence[0].id.clone();
    for fields in [
        json!({"id":check,"remove_evidence":[evidence_id]}),
        json!({"id":check,"text":"All tests pass"}),
        json!({"id":check,"add_evidence":[{"summary":"Rerun"}]}),
    ] {
        let error = refuse(&done, vec![change("check_update", fields, None)]);
        assert_eq!(error.code, "task_precondition");
        assert_eq!(error.context["step_id"], step);
    }
    let (edited, _) = edit(
        &done,
        vec![
            change(
                "step_update",
                json!({"id":step,"status":"in_progress","reason":"Tests changed"}),
                None,
            ),
            change(
                "check_update",
                json!({"id":check,"text":"All tests pass"}),
                None,
            ),
        ],
    );
    // Editing check text returns it to pending and keeps its evidence.
    assert_eq!(edited.check(&check).unwrap().state, CheckState::Pending);
    assert_eq!(edited.check(&check).unwrap().evidence.len(), 1);
    assert_eq!(
        refuse(
            &edited,
            vec![change(
                "check_update",
                json!({"id":check,"scope":{"kind":"task"}}),
                None
            )]
        )
        .code,
        "task_invalid"
    );
}

#[test]
fn changing_goal_or_description_leaves_checks_as_they_are() {
    let (doc, reply) = edit(
        &document(),
        vec![change(
            "check_add",
            json!({"text":"Deployed","state":"met","result":"Live in staging"}),
            Some("deployed"),
        )],
    );
    let (next, _) = edit(
        &doc,
        vec![change(
            "update",
            json!({"goal":"A sharper goal","description":"New context"}),
            None,
        )],
    );
    assert_eq!(
        next.check(&created(&reply, "deployed")).unwrap().state,
        CheckState::Met
    );
}

#[test]
fn new_work_under_a_done_parent_requires_reopening_it() {
    let (doc, reply) = edit(
        &document(),
        vec![change(
            "step_add",
            json!({"title":"Release","status":"done","result":"Shipped"}),
            Some("release"),
        )],
    );
    let release = created(&reply, "release");
    let error = refuse(
        &doc,
        vec![change(
            "step_add",
            json!({"title":"Hotfix","parent_id":release}),
            None,
        )],
    );
    assert_eq!(error.code, "task_precondition");
    // Title and order edits alone do not need reopening.
    edit(
        &doc,
        vec![change(
            "step_update",
            json!({"id":release,"title":"Release 1.0"}),
            None,
        )],
    );
    let (reopened, _) = edit(
        &doc,
        vec![
            change(
                "step_update",
                json!({"id":release,"status":"in_progress","reason":"Hotfix needed"}),
                None,
            ),
            change(
                "step_add",
                json!({"title":"Hotfix","parent_id":release}),
                None,
            ),
        ],
    );
    assert_eq!(reopened.steps.len(), 2);
}

#[test]
fn a_done_steps_result_cannot_be_blanked_without_checks() {
    let (doc, reply) = edit(
        &document(),
        vec![change(
            "step_add",
            json!({"title":"Verify","status":"done","result":"Verified"}),
            Some("verify"),
        )],
    );
    assert_eq!(
        refuse(
            &doc,
            vec![change(
                "step_update",
                json!({"id":created(&reply, "verify"),"result":""}),
                None
            )]
        )
        .code,
        "task_invalid"
    );
}

#[test]
fn next_steps_page_in_progress_work_first_then_to_do_by_id() {
    let (doc, reply) = edit(
        &document(),
        vec![
            change("step_add", json!({"title":"First"}), Some("first")),
            change("step_add", json!({"title":"Second"}), Some("second")),
            change("step_add", json!({"title":"Third"}), Some("third")),
            change(
                "step_add",
                json!({"title":"Resumed","status":"in_progress"}),
                Some("resumed"),
            ),
        ],
    );
    let mut todo: Vec<_> = ["first", "second", "third"]
        .map(|key| created(&reply, key))
        .to_vec();
    todo.sort();
    let mut expected = vec![created(&reply, "resumed")];
    expected.extend(todo);
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = super::read(
            &doc,
            "task_step_next",
            &Input {
                cursor: cursor.clone(),
                limit: Some(1),
                ..Input::default()
            },
        )
        .unwrap();
        seen.extend(
            page["steps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|step| step["id"].as_str().unwrap().to_owned()),
        );
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen, expected);
}

#[test]
fn leaf_progress_counts_steps_and_pending_checks_remain_visible() {
    let (doc, reply) = edit(
        &document(),
        vec![
            change("step_add", json!({"title":"Group"}), Some("group")),
            change(
                "step_add",
                json!({"title":"Child","parent_id":"@group","status":"done","result":"Completed"}),
                Some("child"),
            ),
            change(
                "check_add",
                json!({"text":"Reviewed by the owner"}),
                Some("review"),
            ),
        ],
    );
    assert_eq!(super::summary(&doc)["done"], 1);
    assert_eq!(super::summary(&doc)["total"], 1);
    let next = read(&doc, "task_step_next", "");
    assert_eq!(next["parent_steps"][0]["id"], created(&reply, "group"));
    let (all_done, _) = edit(
        &doc,
        vec![change(
            "step_update",
            json!({"id":created(&reply, "group"),"status":"done","result":"Grouped work done"}),
            None,
        )],
    );
    let next = read(&all_done, "task_step_next", "");
    assert_eq!(next["state"], "all_terminal");
    assert_eq!(next["summary"]["pending_task_checks"], 1);
    assert_eq!(read(&document(), "task_step_next", "")["state"], "no_steps");
}

#[test]
fn notes_are_plain_text_listed_newest_first_and_bounded() {
    let mut doc = document();
    for index in 0..5 {
        doc = edit(
            &doc,
            vec![change(
                "note_add",
                json!({"text":format!("Note {index}")}),
                None,
            )],
        )
        .0;
    }
    let summary = read(&doc, "task_show", "summary");
    let latest: Vec<_> = summary["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|note| note["text"].as_str().unwrap())
        .collect();
    assert_eq!(latest, ["Note 4", "Note 3", "Note 2"]);
    assert_eq!(summary["omitted_notes"], 2);
    assert_eq!(
        read(&doc, "task_show", "notes")["objects"][0]["text"],
        "Note 4"
    );
    assert_eq!(super::summary(&doc)["notes"], 5);
    for fields in [
        json!({"text":"x".repeat(16 * 1024 + 1)}),
        json!({"text":"Decision","kind":"decision"}),
        json!({"text":"Related","related":["f".repeat(32)]}),
    ] {
        let code = refuse(&doc, vec![change("note_add", fields, None)]).code;
        assert!(
            matches!(code.as_str(), "task_invalid" | "task_referenced"),
            "{code}"
        );
    }
    edit(
        &doc,
        vec![change(
            "note_add",
            json!({"text":"x".repeat(16 * 1024)}),
            None,
        )],
    );
}

#[test]
fn plugin_check_evidence_is_idempotent_and_keeps_reopening_rules() {
    let (doc, reply) = edit(
        &document(),
        vec![
            change("step_add", json!({"title":"Verify"}), Some("verify")),
            change(
                "check_add",
                json!({"scope":{"kind":"step","step_id":"@verify"},"text":"Smoke test"}),
                Some("smoke"),
            ),
        ],
    );
    let check = created(&reply, "smoke");
    let evidence = change(
        "plugin_check_evidence",
        json!({"check_id":check,"evidence":{"id":"d".repeat(32),"summary":"Hub command smoke: exit 0","recorded_at":1,"execution_id":"e".repeat(32)}}),
        None,
    );
    let (recorded, _) =
        super::apply_plugin(&doc, &input(&doc, vec![evidence.clone()]), "cli").unwrap();
    let again = super::apply_plugin(&recorded, &input(&recorded, vec![evidence.clone()]), "cli")
        .unwrap()
        .0;
    assert_eq!(again.check(&check).unwrap().evidence.len(), 1);
    assert_eq!(again.check(&check).unwrap().state, CheckState::Pending);
    let (done, _) = edit(
        &doc,
        vec![
            change(
                "check_update",
                json!({"id":check,"state":"waived","reason":"Covered elsewhere"}),
                None,
            ),
            change(
                "step_update",
                json!({"id":created(&reply, "verify"),"status":"done"}),
                None,
            ),
        ],
    );
    assert_eq!(
        super::apply_plugin(&done, &input(&done, vec![evidence]), "cli")
            .unwrap_err()
            .code,
        "task_precondition"
    );
}

#[test]
fn structured_export_import_remaps_links_and_preserves_unicode_text() {
    let (doc, reply) = edit(
        &document(),
        vec![
            change("update", json!({"goal":"Déployer l’API 🦀"}), None),
            change("step_add", json!({"title":"Inspect"}), Some("inspect")),
            change(
                "step_add",
                json!({"title":"Implement","depends_on":["@inspect"]}),
                Some("implement"),
            ),
        ],
    );
    let exported = super::read(&doc, "task_export", &Input::default()).unwrap();
    let json_text: String = exported["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let source: Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(source["schema_version"], 2);
    assert!(source.get("history").is_none());
    let target = Document {
        workspace_id: "c".repeat(32),
        ..Document::default()
    };
    let (imported, result) = super::import::apply(
        &target,
        &Input {
            if_revision: Some(0),
            mode: "replace".into(),
            document: Some(source),
            ..Input::default()
        },
        "test",
    )
    .unwrap();
    assert_eq!(imported.goal, doc.goal);
    assert_eq!(imported.steps.len(), 2);
    let old = created(&reply, "inspect");
    let new = result["id_mapping"][&old].as_str().unwrap();
    assert_ne!(old, new);
    assert!(
        imported
            .steps
            .values()
            .any(|s| s.depends_on.contains(&new.to_owned()))
    );
    let markdown = super::exchange(&doc, "markdown").unwrap();
    assert!(markdown.contains("Déployer l’API 🦀") && markdown.contains("Implement"));
}

#[test]
fn exported_chunks_do_not_split_multibyte_characters() {
    let mut doc = document();
    doc.description = "🦀".repeat(8192);
    for index in 0..16 {
        doc.notes.push(Note {
            id: crate::workspaces::model::id().unwrap(),
            text: format!("{index}: {}", "é".repeat(4000)),
            ..Note::default()
        });
    }
    let exported = super::read(&doc, "task_export", &Input::default()).unwrap();
    let text: String = exported["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let exported: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(exported["workspace_id"], doc.workspace_id);
    let restored: Document = serde_json::from_value(exported).unwrap();
    assert_eq!(restored.description, doc.description);
    assert_eq!(restored.notes, doc.notes);
}

#[test]
fn a_page_cursor_continues_only_the_workspace_that_issued_it() {
    let notes = |workspace: char| {
        edit(
            &Document {
                workspace_id: workspace.to_string().repeat(32),
                ..Document::default()
            },
            (0..3)
                .map(|index| change("note_add", json!({"text":index.to_string()}), None))
                .collect(),
        )
        .0
    };
    let (a, b) = (notes('a'), notes('b'));
    assert_eq!(a.revision, b.revision);
    let first = Input {
        section: "notes".into(),
        limit: Some(1),
        ..Input::default()
    };
    let page = super::read(&a, "task_show", &first).unwrap();
    let next = Input {
        cursor: page["next_cursor"].as_str().map(str::to_owned),
        ..first
    };
    assert_eq!(
        super::read(&b, "task_show", &next).unwrap_err().code,
        "invalid_cursor"
    );
    let continued = super::read(&a, "task_show", &next).unwrap();
    assert_eq!(continued["objects"].as_array().unwrap().len(), 1);
}

#[test]
fn note_pages_use_fifty_by_default_and_resume_after_deleted_boundary() {
    let mut doc = document();
    doc.notes = (0..65)
        .map(|id| Note {
            id: format!("{id:032x}"),
            updated_revision: id,
            text: format!("note {id}"),
            ..Note::default()
        })
        .collect();
    let first = read(&doc, "task_show", "notes");
    assert_eq!(first["objects"].as_array().unwrap().len(), 50);
    assert_eq!(first["objects"][0]["text"], "note 64");
    let boundary = first["objects"][49]["id"].as_str().unwrap();
    doc.notes.retain(|note| note.id != boundary);
    doc.revision += 1;
    doc.notes.push(Note {
        id: format!("{:032x}", 90),
        updated_revision: 90,
        text: "new".into(),
        ..Note::default()
    });
    let input = Input {
        section: "notes".into(),
        cursor: first["next_cursor"].as_str().map(str::to_owned),
        ..Input::default()
    };
    let second = super::read(&doc, "task_show", &input).unwrap();
    assert_eq!(second["objects"].as_array().unwrap().len(), 15);
    assert_eq!(second["objects"][0]["text"], "note 14");
    assert!(second["next_cursor"].is_null());
    let foreign = Input {
        section: "checks".into(),
        ..input
    };
    assert_eq!(
        super::read(&doc, "task_show", &foreign).unwrap_err().code,
        "invalid_cursor"
    );
}

#[test]
fn export_offsets_are_bound_to_exact_revision_bytes() {
    let mut doc = document();
    doc.description = "a".repeat(160_000);
    let first = super::read(
        &doc,
        "task_export",
        &Input {
            limit: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(first["next_cursor"].is_string());
    let input = Input {
        cursor: first["next_cursor"].as_str().map(str::to_owned),
        limit: Some(1),
        ..Default::default()
    };
    assert!(super::read(&doc, "task_export", &input).is_ok());
    doc.description.push('b');
    doc.revision += 1;
    assert_eq!(
        super::read(&doc, "task_export", &input).unwrap_err().code,
        "invalid_cursor"
    );
}

#[test]
fn bounded_history_preserves_previous_completion_results() {
    let (doc, reply) = edit(
        &document(),
        vec![change(
            "step_add",
            json!({"title":"Verify","status":"done","result":"Initial verification"}),
            Some("verify"),
        )],
    );
    let id = created(&reply, "verify");
    let (doc, _) = edit(
        &doc,
        vec![change(
            "step_update",
            json!({"id":id,"status":"todo","reason":"New requirement"}),
            None,
        )],
    );
    assert_eq!(
        doc.history.last().unwrap().before[&id]["result"],
        "Initial verification"
    );
}

#[test]
fn agent_reports_preserve_step_edit_history() {
    let (doc, reply) = edit(
        &document(),
        vec![change(
            "step_add",
            json!({"title":"Initial title"}),
            Some("inspect"),
        )],
    );
    let id = created(&reply, "inspect");
    let (mut doc, _) = edit(
        &doc,
        vec![change(
            "step_update",
            json!({"id":id,"title":"Revised title"}),
            None,
        )],
    );
    let step_edit_revision = doc.revision;
    for sequence in 1..=129 {
        let report = crate::features::agents::messages::report(
            doc.workspace_id.clone(),
            "progress",
            &format!("Update {sequence}"),
        )
        .unwrap();
        let report = Input {
            if_revision: Some(doc.revision),
            ..report
        };
        (doc, _) = super::apply_agent(&doc, &report, "cli").unwrap();
    }

    let history = read(&doc, "task_history", "");
    assert_eq!(history["total"], 2);
    assert_eq!(history["objects"][1]["revision"], step_edit_revision);
    assert_eq!(
        history["objects"][1]["before"][&id]["title"],
        "Initial title"
    );
    let messages = read(&doc, "task_show", "messages");
    assert_eq!(messages["total"], super::RETAINED_MESSAGES);
    assert_eq!(messages["objects"][0]["revision"], step_edit_revision + 129);
    assert_eq!(messages["objects"][0]["text"], "Update 129");
}

#[test]
fn import_retry_preserves_original_mapping_after_later_edits() {
    let (source, _) = edit(
        &document(),
        vec![change(
            "step_add",
            json!({"title":"Inspect"}),
            Some("inspect"),
        )],
    );
    let target = Document {
        workspace_id: "c".repeat(32),
        ..Default::default()
    };
    let exchange: Value = serde_json::from_str(&super::exchange(&source, "json").unwrap()).unwrap();
    let request = Input {
        if_revision: Some(0),
        request_id: Some("b".repeat(32)),
        mode: "merge".into(),
        document: Some(exchange),
        ..Default::default()
    };
    let (imported, result) = super::import::apply(&target, &request, "test").unwrap();
    let (edited, _) = edit(
        &imported,
        vec![change(
            "update",
            json!({"description":"Later context"}),
            None,
        )],
    );
    let (retried, replayed) = super::import::apply(&edited, &request, "test").unwrap();
    assert_eq!(replayed, result);
    assert_eq!(retried.description, "Later context");
    assert_eq!(retried.steps.len(), 1);
}

#[test]
fn checks_keep_insertion_order_across_exchange() {
    let (doc, _) = edit(
        &document(),
        vec![
            change("check_add", json!({"text":"First check"}), None),
            change("check_add", json!({"text":"Second check"}), None),
            change("check_add", json!({"text":"Third check"}), None),
        ],
    );
    let target = Document {
        workspace_id: "c".repeat(32),
        ..Default::default()
    };
    let exchange: Value = serde_json::from_str(&super::exchange(&doc, "json").unwrap()).unwrap();
    let (imported, _) = super::import::apply(
        &target,
        &Input {
            if_revision: Some(0),
            mode: "replace".into(),
            document: Some(exchange),
            ..Default::default()
        },
        "test",
    )
    .unwrap();
    let texts: Vec<_> = imported.checks.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, ["First check", "Second check", "Third check"]);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "The table lists every task command once"
)]
fn the_cli_exposes_only_the_task_group_with_workspace_selection() {
    use crate::interface::cli::{Cli, Command};
    use clap::Parser;
    let parse = |arguments: &[&str]| Cli::try_parse_from(arguments);
    for arguments in [
        &[
            "hub",
            "task",
            "show",
            "-w",
            "acme#api",
            "--section",
            "notes",
        ][..],
        &[
            "hub",
            "task",
            "update",
            "--if-revision",
            "0",
            "--goal",
            "Ship",
        ],
        &["hub", "task", "history", "--workspace", "acme#api"],
        &["hub", "task", "export", "--format", "markdown"],
        &[
            "hub",
            "task",
            "import",
            "--if-revision",
            "1",
            "--file",
            "c.json",
        ],
        &["hub", "task", "step", "list"],
        &["hub", "task", "step", "next", "--all"],
        &[
            "hub",
            "task",
            "step",
            "add",
            "--if-revision",
            "0",
            "--title",
            "Inspect",
        ],
        &[
            "hub",
            "task",
            "step",
            "update",
            "s",
            "--if-revision",
            "0",
            "--status",
            "done",
        ],
        &["hub", "task", "step", "remove", "s", "--if-revision", "0"],
        &[
            "hub",
            "task",
            "check",
            "add",
            "--if-revision",
            "0",
            "--step",
            "s",
            "--text",
            "Passes",
        ],
        &[
            "hub",
            "task",
            "check",
            "update",
            "c",
            "--if-revision",
            "0",
            "--state",
            "met",
            "--evidence",
            "Ran",
            "--evidence-execution",
            "e",
        ],
        &["hub", "task", "check", "remove", "c", "--if-revision", "0"],
        &[
            "hub",
            "task",
            "note",
            "add",
            "--if-revision",
            "0",
            "--text",
            "Next: deploy",
        ],
        &[
            "hub",
            "task",
            "note",
            "update",
            "n",
            "--if-revision",
            "0",
            "--related",
            "s,c",
        ],
        &["hub", "task", "note", "remove", "n", "--if-revision", "0"],
    ] {
        let cli = parse(arguments).unwrap_or_else(|error| panic!("{arguments:?}: {error}"));
        let Command::Planning(command) = cli.command else {
            panic!("expected a task command")
        };
        // Import reads its file only when the command runs.
        if arguments[2] != "import" {
            assert!(command.input().is_ok(), "{arguments:?}");
        }
    }
    for arguments in [
        &["hub", "task", "step", "next", "--all", "-w", "acme#api"][..],
        &[
            "hub",
            "task",
            "check",
            "add",
            "--if-revision",
            "0",
            "--evidence-url",
            "https://example.com",
        ],
        &[
            "hub",
            "task",
            "update",
            "--if-revision",
            "0",
            "--goal",
            "A",
            "--clear-goal",
        ],
        &["hub", "task", "note", "add", "--if-revision", "0"],
    ] {
        assert!(parse(arguments).is_err(), "{arguments:?}");
    }
}

#[test]
fn mcp_task_tools_map_to_the_same_change_operations() {
    for (tool, op) in [
        ("task_update", "update"),
        ("task_step_add", "step_add"),
        ("task_step_update", "step_update"),
        ("task_step_remove", "step_remove"),
        ("task_check_add", "check_add"),
        ("task_check_update", "check_update"),
        ("task_check_remove", "check_remove"),
        ("task_note_add", "note_add"),
        ("task_note_update", "note_update"),
        ("task_note_remove", "note_remove"),
    ] {
        let Some(crate::interface::cli::Command::Planning(command)) = super::api::tool(
            tool,
            &json!({"workspace":"acme#api","if_revision":3,"id":"x","dry_run":true}),
        ) else {
            panic!("{tool}")
        };
        let (name, mapped) = command.input().unwrap();
        assert_eq!(name, tool);
        assert_eq!(mapped.workspace, "acme#api");
        assert_eq!(mapped.if_revision, Some(3));
        assert!(mapped.preview);
        assert_eq!(mapped.changes[0].op, op);
        assert_eq!(mapped.changes[0].fields, json!({"id":"x"}));
    }
    for removed in [
        "content_show",
        "roadmap_next",
        "criterion_add",
        "handoff_set",
        "workspace_update",
        "task_review",
    ] {
        assert!(super::api::tool(removed, &json!({})).is_none(), "{removed}");
    }
}

#[test]
fn append_only_additions_allow_omitting_if_revision_and_dedupe_retries() {
    let mut doc = document();
    let request_id = "1234567890abcdef1234567890abcdef";
    let note_add = Input {
        workspace: doc.workspace_id.clone(),
        if_revision: None,
        request_id: Some(request_id.into()),
        changes: vec![change("note_add", json!({"text":"First note"}), None)],
        ..Input::default()
    };
    let (next, first_outcome) = apply(&doc, &note_add, "mcp").unwrap();
    assert_eq!(next.revision, 1);
    assert_eq!(next.notes.len(), 1);
    doc = next;

    // A step and a check can also append without if_revision.
    let (next, _) = apply(
        &doc,
        &Input {
            workspace: doc.workspace_id.clone(),
            if_revision: None,
            changes: vec![change("step_add", json!({"title":"Step one"}), None)],
            ..Input::default()
        },
        "mcp",
    )
    .unwrap();
    assert_eq!(next.revision, 2);
    doc = next;
    let (next, _) = apply(
        &doc,
        &Input {
            workspace: doc.workspace_id.clone(),
            if_revision: None,
            changes: vec![change("check_add", json!({"text":"Checks pass"}), None)],
            ..Input::default()
        },
        "mcp",
    )
    .unwrap();
    assert_eq!(next.revision, 3);
    doc = next;

    // Retrying the omitted-revision note_add with the same request_id replays
    // the original outcome even after later revisions exist.
    let (replayed_doc, replayed) = apply(&doc, &note_add, "mcp").unwrap();
    assert_eq!(replayed_doc.revision, 3);
    assert_eq!(replayed_doc.notes.len(), 1);
    assert_eq!(replayed, first_outcome);

    // Passing a stale if_revision on note_add still refuses with task_conflict.
    let stale = apply(
        &doc,
        &Input {
            workspace: doc.workspace_id.clone(),
            if_revision: Some(0),
            changes: vec![change("note_add", json!({"text":"Stale"}), None)],
            ..Input::default()
        },
        "mcp",
    )
    .unwrap_err();
    assert_eq!(stale.code, "task_conflict");

    // Edits, removals and multi-change lists still require if_revision.
    let note_id = doc.notes[0].id.clone();
    for changes in [
        vec![change(
            "note_update",
            json!({"id":note_id,"text":"Edited"}),
            None,
        )],
        vec![change("note_remove", json!({"id":note_id}), None)],
        vec![change("update", json!({"goal":"Goal"}), None)],
        vec![
            change("note_add", json!({"text":"A"}), None),
            change("note_add", json!({"text":"B"}), None),
        ],
    ] {
        let refused = apply(
            &doc,
            &Input {
                workspace: doc.workspace_id.clone(),
                if_revision: None,
                changes,
                ..Input::default()
            },
            "mcp",
        )
        .unwrap_err();
        assert_eq!(refused.code, "task_invalid");
    }

    // CLI append commands parse without --if-revision, while updates/removals require it.
    let parse = |args: &[&str]| <crate::interface::cli::Cli as clap::Parser>::try_parse_from(args);
    for ok_args in [
        &["hub", "task", "note", "add", "--text", "Milestone"][..],
        &["hub", "task", "check", "add", "--text", "Done when green"][..],
        &["hub", "task", "step", "add", "--title", "Implement"][..],
    ] {
        assert!(parse(ok_args).is_ok(), "{ok_args:?}");
    }
    for err_args in [
        &["hub", "task", "note", "update", "n1", "--text", "Edited"][..],
        &["hub", "task", "note", "remove", "n1"][..],
        &["hub", "task", "update", "--goal", "Goal"][..],
    ] {
        assert!(parse(err_args).is_err(), "{err_args:?}");
    }
}
