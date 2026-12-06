//! Closure indexing reuses unchanged revisions without dropping cleanup obligations.

use super::*;

#[test]
fn closure_idle_ticks_reuse_only_the_selected_workspaces_unsettled_executions() {
    let mut state = Registry::default();
    for n in 0..72 {
        let id = format!("session-{n}");
        state.executions = state
            .executions
            .admit_command(&crate::execution::graph::CommandAdmission {
                id: &id,
                operation_id: &id,
                workspace: if n == 71 { "other" } else { "workspace" },
                manager: "manager",
                request_digest: "digest",
                generation: &format!("node-{n}"),
                kind: "exec",
                timeout_ms: 1000,
                binding: None,
                agent_kind: None,
            })
            .unwrap();
        let execution = state.executions.executions.get_mut(&id).unwrap();
        if n < 70 {
            execution.phase = ExecutionPhase::Succeeded;
            execution.references_released = true;
        }
    }
    let mut live = ClosureIndex::default();
    assert!(live.refresh(&state, "workspace"));
    assert_eq!(live.executions, ["session-70"]);
    for _ in 0..100 {
        assert!(!live.refresh(&state, "workspace"));
    }
    let execution = state.executions.executions.get_mut("session-70").unwrap();
    execution.phase = ExecutionPhase::Succeeded;
    state.sequence += 1;
    assert!(live.refresh(&state, "workspace"));
    assert_eq!(
        live.executions,
        ["session-70"],
        "unreleased cleanup must remain visible"
    );
    state
        .executions
        .executions
        .get_mut("session-70")
        .unwrap()
        .references_released = true;
    state.sequence += 1;
    assert!(live.refresh(&state, "workspace"));
    assert_eq!(live.executions, [] as [String; 0]);
}
