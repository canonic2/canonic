//! Follow a specific primary prompt across the end of its steering window.
use super::{Client, Steering};
use std::sync::{Arc, OnceLock};

/// Evidence about the primary prompt only. Check delivery of every
/// follow-up already written on the connection independently.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SteerEnd {
    /// A normal `end_turn` reply. The host may schedule unsent input after
    /// recording completion and draining outstanding work.
    Finished,
    /// Local cancellation or retirement, or a cancelled prompt reply.
    Stopped,
    /// A provider error or another stop reason. Inspect the original reply.
    Other,
}

/// Remains bound to one prompt even after the session is reused.
#[derive(Clone)]
pub struct SteerWatch(Arc<OnceLock<SteerEnd>>);

impl SteerWatch {
    pub(super) fn finish(&self, end: SteerEnd) {
        // A late normal reply must not undo an earlier stop.
        let _ = self.0.set(end);
    }

    /// `None` means there is no conclusive evidence, including after loss
    /// of the connection. It does not imply that a steer is permitted.
    #[must_use]
    pub fn end(&self) -> Option<SteerEnd> {
        self.0.get().copied()
    }
}

impl Client {
    /// Capture a watch while an Antigravity, fx, Kiro or `OpenCode` primary prompt
    /// is still pending. Rejects ordinary prompts, steers and stale IDs.
    /// Keep this with the attempt, before admitting any follow-up.
    #[must_use]
    pub fn steer_watch(&self, session: &str, first: u64) -> Option<SteerWatch> {
        let pending = self.pending.get(&first)?;
        if pending.session.as_deref() != Some(session)
            || matches!(pending.steering, Steering::Disabled)
        {
            return None;
        }
        Some(
            pending
                .watch
                .get_or_init(|| SteerWatch(Arc::default()))
                .clone(),
        )
    }
}
