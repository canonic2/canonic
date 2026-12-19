//! Generation checks and cancellation must preserve irreversible cleanup authority.

use super::*;
use crate::workspaces::closure::tests::Fixture;

#[test]
fn stale_closure_generation_cannot_cancel_or_recover_a_newer_request() {
    let fixture = Fixture::new();
    let close = fixture.close.clone();
    fixture.install(close.clone());
    let before = fixture.state();
    assert_eq!(
        fixture
            .engine
            .cancel_closure(&close.id, &id().unwrap())
            .unwrap_err()
            .code,
        "stale_generation"
    );
    assert_eq!(
        fixture
            .engine
            .recover_closure(&close.id, &id().unwrap())
            .unwrap_err()
            .code,
        "stale_generation"
    );
    assert_eq!(fixture.state().closures, before.closures);
}

#[test]
fn closure_cancellation_is_idempotent_and_recovery_does_not_restart_it() {
    let fixture = Fixture::new();
    let close = fixture.close.clone();
    fixture.install(close.clone());
    let cancelled = fixture
        .engine
        .cancel_closure(&close.id, &close.id)
        .unwrap()
        .unwrap();
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(cancelled["closing"], false);
    assert_eq!(
        fixture
            .engine
            .cancel_closure(&close.id, &close.id)
            .unwrap()
            .unwrap(),
        cancelled
    );
    assert_eq!(
        fixture
            .engine
            .recover_closure(&close.id, &close.id)
            .unwrap()
            .unwrap(),
        cancelled
    );
    assert_eq!(
        fixture.state().closures[&close.workspace_id].removal_request,
        close.removal_request
    );
}

#[test]
fn a_closure_whose_confirmed_inventory_changed_names_its_cancellation() {
    for code in ["inventory_changed", "checkout_changed"] {
        let fixture = Fixture::new();
        let mut close = fixture.close.clone();
        close.phase = Phase::Blocked;
        close.failure = Some(Error::new(code, "the inventory differs"));
        fixture.install(close.clone());
        let view = close.view(&fixture.state());
        let cancel = format!("hub operation cancel {0} --generation {0}", close.id);
        assert!(
            view["message"].as_str().unwrap().contains(&cancel),
            "{view}"
        );
        let cancelled = fixture
            .engine
            .cancel_closure(&close.id, &close.id)
            .unwrap()
            .unwrap();
        assert_eq!(cancelled["state"], "cancelled");
    }
}

#[test]
fn a_retry_keeps_the_stale_approval_its_settled_removal_recorded() {
    for (phase, expected) in [
        (OperationPhase::Failed, "checkout_changed"),
        (OperationPhase::Cancelled, "recovery_required"),
    ] {
        let fixture = Fixture::new();
        let mut close = fixture.close.clone();
        close.phase = Phase::Blocked;
        close.failure = Some(Error::new("recovery_required", "recover the session"));
        let mut state = fixture.state();
        let registered = &state.workspaces[&close.workspace_id].operation_id;
        let mut removal = state.operations[registered].clone();
        removal.id.clone_from(&close.removal_request);
        removal.phase = phase;
        removal.detail = Some("checkout_changed".into());
        state
            .requests
            .insert(removal.id.clone(), removal.id.clone());
        state.operations.insert(removal.id.clone(), removal);
        state
            .closures
            .insert(close.workspace_id.clone(), close.clone());
        lock(&fixture.engine.store).unwrap().commit(state).unwrap();
        // Holding the worker's slot keeps the retry from running.
        lock(&fixture.engine.closure_workers)
            .unwrap()
            .insert(close.workspace_id.clone());
        fixture
            .engine
            .recover_closure(&close.id, &close.id)
            .unwrap();
        let retried = &fixture.state().closures[&close.workspace_id];
        assert_eq!(retried.phase, Phase::AwaitingSessionExit);
        assert_ne!(retried.removal_request, close.removal_request);
        assert_eq!(retried.failure.as_ref().unwrap().code, expected);
    }
}

#[test]
fn a_closure_can_be_cancelled_until_its_removal_is_recorded() {
    for recorded in [false, true] {
        let fixture = Fixture::new();
        let mut close = fixture.close.clone();
        close.phase = Phase::Removing;
        fixture.install(close.clone());
        if recorded {
            let mut state = fixture.state();
            let registered = &state.workspaces[&close.workspace_id].operation_id;
            let mut removal = state.operations[registered].clone();
            removal.id.clone_from(&close.removal_request);
            removal.phase = OperationPhase::EffectPending;
            state
                .requests
                .insert(removal.id.clone(), removal.id.clone());
            state.operations.insert(removal.id.clone(), removal);
            lock(&fixture.engine.store).unwrap().commit(state).unwrap();
        }
        let cancelled = fixture.engine.cancel_closure(&close.id, &close.id);
        if recorded {
            assert_eq!(cancelled.unwrap_err().code, "operation_not_cancellable");
            assert_eq!(fixture.state().closures[&close.workspace_id], close);
            continue;
        }
        assert_eq!(cancelled.unwrap().unwrap()["state"], "cancelled");
        // A removal its worker already sent is refused when it is admitted, also
        // once a newer closure of the workspace was accepted and cancelled too.
        let mut newer = close.clone();
        newer.id = id().unwrap();
        newer.removal_request = id().unwrap();
        fixture.install(newer.clone());
        fixture.engine.cancel_closure(&newer.id, &newer.id).unwrap();
        let late = fixture.engine.remove_workspace(
            &close.workspace_id,
            false,
            false,
            None,
            &close.removal_request,
        );
        assert_eq!(late.unwrap_err().code, "operation_cancelled");
        assert!(
            fixture.state().workspaces[&close.workspace_id]
                .removal
                .is_none()
        );
    }
}
