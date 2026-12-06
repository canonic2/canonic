use super::*;

#[test]
fn live_assignment_cannot_make_replay_history_unbounded_or_reopen_closed_work() {
    let state = State::default();
    let control = Arc::new(canonic_mcp_kit::Control::until(Instant::now() + BUDGET));
    assert!(state.admit(1, control.clone()).is_err());
    state.active.store(true, Ordering::Release);
    state.admit(1, control.clone()).unwrap();
    for sequence in 2..1000 {
        state.admit(sequence, control.clone()).unwrap();
        state.controls.lock().unwrap().remove(&sequence);
    }
    assert_eq!(state.seen.lock().unwrap().1.len(), 128);
    assert_eq!(state.controls.lock().unwrap().len(), 1);
    assert!(state.admit(1, control.clone()).is_err());
    state.close();
    assert!(control.check().is_err());
    assert!(state.admit(1001, control).is_err());
}
