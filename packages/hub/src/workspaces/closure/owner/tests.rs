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
fn removing_closure_cannot_be_cancelled_even_before_its_operation_is_visible() {
    let fixture = Fixture::new();
    let mut close = fixture.close.clone();
    close.phase = Phase::Removing;
    fixture.install(close.clone());
    assert_eq!(
        fixture
            .engine
            .cancel_closure(&close.id, &close.id)
            .unwrap_err()
            .code,
        "operation_not_cancellable"
    );
    assert_eq!(fixture.state().closures[&close.workspace_id], close);
}
