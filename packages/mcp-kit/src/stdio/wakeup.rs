//! Wakes the dispatcher without relying on its thread's park token alone.
//!
//! Writers, observers and handler callbacks run on the dispatcher thread and
//! may park it, for example in a bounded channel. Their park can consume the
//! token a worker left, so a separate flag records the wakeup.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, Thread},
    time::Duration,
};

/// A cloneable handle that wakes the thread that created it.
#[derive(Debug, Clone)]
pub(crate) struct Wakeup(Arc<State>);

#[derive(Debug)]
struct State {
    pending: AtomicBool,
    thread: Thread,
}

impl Wakeup {
    /// A handle for the calling thread, the only one that may call [`Self::wait`].
    pub(crate) fn current() -> Self {
        Self(Arc::new(State {
            pending: AtomicBool::new(false),
            thread: thread::current(),
        }))
    }

    /// Wakes the waiting thread, or makes its next wait return at once. Call it
    /// after publishing the work the thread should find.
    pub(crate) fn wake(&self) {
        self.0.pending.store(true, Ordering::Release);
        self.0.thread.unpark();
    }

    /// Waits for a wakeup since the last wait, or for `timeout`. It may return
    /// early, so the caller checks for work again.
    pub(crate) fn wait(&self, timeout: Option<Duration>) {
        if !self.0.pending.load(Ordering::Relaxed) {
            match timeout {
                Some(timeout) => thread::park_timeout(timeout),
                None => thread::park(),
            }
        }
        // Clears the flag before the caller looks for the work it announced.
        self.0.pending.swap(false, Ordering::Acquire);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wakeup_survives_another_park_on_the_same_thread() {
        let wakeup = Wakeup::current();
        wakeup.wake();
        thread::park();
        // Without the flag, this would wait forever.
        wakeup.wait(None);
        assert!(!wakeup.0.pending.load(Ordering::Relaxed));
    }
}
