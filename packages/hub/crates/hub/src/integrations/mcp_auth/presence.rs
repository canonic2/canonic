//! Manager residence for work owned by the retained transport. A credential
//! dispatch marks it busy before acknowledgement; only a newer empty resource
//! observation releases that obligation. Failed observations retain it.
use canonic_supervisor_kit::core::{Admission, Hold};
use std::sync::{Arc, Mutex};
pub(super) struct Presence {
    gate: Admission,
    state: Mutex<State>,
}

struct State {
    hold: Option<Hold>,
    generation: u64,
    paused: bool,
}
impl Presence {
    pub(super) fn new(gate: &Admission) -> canonic_supervisor_kit::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            gate: gate.clone(),
            state: Mutex::new(State {
                hold: Some(gate.hold()?),
                generation: 0,
                paused: false,
            }),
        }))
    }
    pub(super) fn admitted(&self, hold: Hold) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.generation = state.generation.saturating_add(1);
        if !state.paused && state.hold.is_none() {
            state.hold = Some(hold);
        }
    }
    pub(super) fn generation(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation
    }
    pub(super) fn observe(&self, generation: u64, busy: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.paused && state.generation == generation {
            if busy {
                if state.hold.is_none() {
                    state.hold = self.gate.hold().ok();
                }
            } else {
                state.hold.take();
            }
        }
    }
    pub(super) fn pause(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.paused = true;
        state.hold.take();
    }
    pub(super) fn resume(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.paused = false;
        if state.hold.is_none() {
            state.hold = self.gate.hold().ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_observation_cannot_release_a_newer_transport_obligation() {
        let gate = Admission::new();
        let presence = Presence::new(&gate).unwrap();
        gate.ready();
        let stale = presence.generation();
        presence.observe(stale, false);
        assert_eq!(gate.snapshot().held, 0);

        presence.admitted(gate.hold().unwrap());
        presence.observe(stale, false);
        assert_eq!(gate.snapshot().held, 1);
        presence.observe(presence.generation(), true);
        assert_eq!(gate.snapshot().held, 1);
        presence.observe(presence.generation(), false);
        assert_eq!(gate.snapshot().held, 0);

        presence.pause();
        presence.admitted(gate.hold().unwrap());
        presence.observe(presence.generation(), true);
        assert_eq!(gate.snapshot().held, 0);
        presence.resume();
        assert_eq!(gate.snapshot().held, 1);
    }
}
