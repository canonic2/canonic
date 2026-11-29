//! Closure admission, frozen removal authority and offline recovery views.

use super::*;
use crate::workspaces::{
    engine::{Engine, lock},
    model::id,
};
use std::sync::Arc;

pub(super) struct Fixture {
    pub(super) engine: Arc<Engine>,
    pub(super) close: Record,
    _temp: assert_fs::TempDir,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let temp = assert_fs::TempDir::new().unwrap();
        let source = temp.path().join("source");
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&checkout).unwrap();
        let engine = Arc::new(Engine::open(&temp.path().join("state")).unwrap());
        let (operation, _) = engine
            .reserve_attachment("acme".into(), &source, &checkout, &id().unwrap(), None)
            .unwrap();
        engine
            .work(&operation.id, &operation.generation_id, true)
            .unwrap();
        let root_execution = id().unwrap();
        let close = Record {
            id: id().unwrap(),
            workspace_id: operation.workspace_id,
            manager_id: engine.manager_id.clone(),
            removal_request: id().unwrap(),
            root_execution: root_execution.clone(),
            family: vec![root_execution],
            delete_checkout: true,
            discard_changes: false,
            selection: None,
            confirm: Some("a".repeat(64)),
            allow_self_stop: false,
            phase: Phase::AwaitingSessionExit,
            failure: None,
        };
        Self {
            engine,
            close,
            _temp: temp,
        }
    }

    pub(super) fn install(&self, close: Record) {
        let mut store = lock(&self.engine.store).unwrap();
        let mut state = store.state.clone();
        state.closures.insert(close.workspace_id.clone(), close);
        store.commit(state).unwrap();
    }

    pub(super) fn state(&self) -> Registry {
        lock(&self.engine.store).unwrap().state.clone()
    }
}

#[test]
fn a_refused_removal_names_cancellation_only_for_a_closure_cancellation_can_end() {
    let fixture = Fixture::new();
    let workspace = fixture.close.workspace_id.clone();
    let message = |close: Record| {
        fixture.install(close);
        crate::workspaces::removal::pending_message(&fixture.state(), &workspace)
    };
    let cancel = format!("hub operation cancel {}", fixture.close.id);
    // A healthy closure finishes by itself, and an active removal cannot be cancelled.
    for phase in [Phase::AwaitingSessionExit, Phase::Removing] {
        let mut close = fixture.close.clone();
        close.phase = phase;
        let text = message(close);
        assert!(
            !text.contains(&cancel) && text.contains("hub workspace show"),
            "{text}"
        );
    }
    // A blocked closure whose removal is still registered and unsettled refuses cancellation.
    let mut close = fixture.close.clone();
    close.phase = Phase::Blocked;
    close.removal_request = fixture.state().workspaces[&workspace].operation_id.clone();
    assert!(!message(close).contains(&cancel));
    // A blocked closure with no removal left running can be cancelled.
    let mut close = fixture.close.clone();
    close.phase = Phase::Blocked;
    assert!(message(close).contains(&cancel));
}

#[test]
fn offline_active_closures_await_the_next_owner_and_preserve_frozen_selection() {
    let fixture = Fixture::new();
    let mut close = fixture.close.clone();
    for phase in [
        Phase::AwaitingSessionExit,
        Phase::DrainingSession,
        Phase::VerifyingCleanup,
        Phase::Removing,
    ] {
        close.phase = phase;
        let observed = close.offline_view(&fixture.state());
        assert_eq!(observed["state"], json!(phase));
        assert_eq!(observed["reconciliation"], "pending");
        assert!(
            observed["message"]
                .as_str()
                .unwrap()
                .contains("the next Hub command resumes"),
            "{observed}"
        );
        assert_eq!(observed["saved_state"], json!(phase));
        assert_eq!(observed["live"], false);
        assert_eq!(observed["closing"], true);
        assert_eq!(observed["request_id"], close.id);
        assert_eq!(observed["resources"]["checkout"], "delete");
    }
    for phase in [Phase::Blocked, Phase::Cancelled, Phase::Succeeded] {
        close.phase = phase;
        let observed = close.offline_view(&fixture.state());
        assert_eq!(observed["state"], json!(phase));
        assert!(observed.get("saved_state").is_none());
    }
}

#[test]
fn reserved_closure_removal_identity_cannot_change_inventory_or_run_before_drain() {
    let fixture = Fixture::new();
    let mut close = fixture.close.clone();
    let mut state = fixture.state();
    state
        .closures
        .insert(close.workspace_id.clone(), close.clone());
    let check = |state: &Registry, delete, discard, confirm| {
        removal_request(
            state,
            &close.removal_request,
            &close.workspace_id,
            delete,
            None,
            discard,
            confirm,
        )
    };
    assert_eq!(
        check(&state, true, false, close.confirm.as_deref())
            .unwrap_err()
            .code,
        "request_conflict"
    );
    state.closures.get_mut(&close.workspace_id).unwrap().phase = Phase::Removing;
    check(&state, true, false, close.confirm.as_deref()).unwrap();
    for (delete, discard, confirm) in [
        (false, false, close.confirm.as_deref()),
        (true, true, close.confirm.as_deref()),
        (true, false, Some("different")),
    ] {
        assert_eq!(
            check(&state, delete, discard, confirm).unwrap_err().code,
            "request_conflict"
        );
    }
    close.phase = Phase::Blocked;
    state
        .closures
        .insert(close.workspace_id.clone(), close.clone());
    assert_eq!(
        admit(&state, &close.workspace_id).unwrap_err().code,
        "cleanup_pending"
    );
    state.closures.get_mut(&close.workspace_id).unwrap().phase = Phase::Cancelled;
    admit(&state, &close.workspace_id).unwrap();
}

#[test]
fn invalid_closure_receipts_cannot_authorize_checkout_disposal() {
    let fixture = Fixture::new();
    let mut state = fixture.state();
    state
        .closures
        .insert(fixture.close.workspace_id.clone(), fixture.close.clone());
    assert!(valid(&state));
    for mutation in 0..4 {
        let mut changed = state.clone();
        let close = changed
            .closures
            .get_mut(&fixture.close.workspace_id)
            .unwrap();
        match mutation {
            0 => close.confirm = None,
            1 => close.family.clear(),
            2 => close.root_execution = id().unwrap(),
            _ => {
                close.delete_checkout = false;
                close.discard_changes = true;
            }
        }
        assert!(!valid(&changed));
    }
}
