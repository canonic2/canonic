//! Keep renderer replies from replayed output off the live terminal.
use super::{Change, Feed, Input, Write, invalid};
use crate::{
    relay::Result,
    terminal::output::{History, Retention},
};
use std::{mem, sync::Arc};

/// Which remote history may generate proposed replies. Local redraws
/// never do, regardless of the choice here.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum SnapshotReplies {
    #[default]
    Discard,
    /// Only for an authenticated server that has already removed all
    /// queries except those this viewer missed.
    Unanswered,
}

/// Render in order, with automatic input disabled in the emulator.
pub enum Draw<'a> {
    /// Start a fresh screen. Any replies generated here are discarded.
    Rebuild { history: &'a str, truncated: bool },
    /// Newly presented output eligible for host-reviewed replies.
    Fresh(&'a str),
}

/// One local renderer reply. Inspect and authorize it before starting
/// the existing conditional write protocol. Dropping it sends nothing.
pub struct Reply {
    owner: Arc<()>,
    text: String,
    used: bool,
}

impl Reply {
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// # Errors
    /// Refuses a repeated or revoked reply and the same cases as
    /// [`Feed::write`]. An unsuccessful admission does not consume it.
    pub fn write(&mut self, feed: &mut Feed) -> Result<Write<'_>> {
        if self.used || !Arc::ptr_eq(&self.owner, &feed.writable) {
            return Err(invalid());
        }
        let write = feed.write(Input::Reply(&self.text))?;
        self.used = true;
        Ok(write)
    }
}

pub(super) struct Cache {
    replies: SnapshotReplies,
    history: History,
    pending: String,
    rebuild: bool,
}

impl Cache {
    pub(super) fn retire(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        if self.history.append(self.pending.as_bytes()).is_err() {
            self.history.reset();
        }
        self.rebuild = true;
        self.pending.clear();
    }

    pub(super) fn observe(&mut self, change: &Change, snapshot: bool, limit: usize) -> Result<()> {
        match change {
            Change::Replace(text) => {
                self.history.reset();
                self.rebuild = true;
                self.pending.clear();
                if snapshot && self.replies == SnapshotReplies::Unanswered {
                    self.pending.push_str(text);
                } else {
                    self.history
                        .append(text.as_bytes())
                        .map_err(|_| invalid())?;
                }
            }
            Change::Append(text) => {
                // Remote history can contain replies from another viewer.
                // If a detached renderer falls behind, recover the display
                // without treating evicted input as a new query.
                if (snapshot && self.replies == SnapshotReplies::Discard)
                    || text.len() > limit.saturating_sub(self.pending.len())
                {
                    self.retire();
                    self.history
                        .append(text.as_bytes())
                        .map_err(|_| invalid())?;
                    self.rebuild = true;
                } else {
                    self.pending.push_str(text);
                }
            }
            Change::Closed => {
                self.history.reset();
                self.pending.clear();
                self.rebuild = true;
            }
            Change::Exited | Change::Error => self.retire(),
            Change::Activity => {}
        }
        Ok(())
    }
}

impl Feed {
    /// Enable a local renderer cache before opening the subscription.
    /// The history budget bounds the retained screen input. The frame
    /// budget separately bounds the backlog of unpresented live output.
    ///
    /// # Errors
    /// Requires a fresh feed with a nonzero history budget.
    pub fn enable_playback(&mut self, replies: SnapshotReplies) -> Result<()> {
        if self.history_bytes == 0 || self.stream.is_some() || self.view.is_some() {
            return Err(invalid());
        }
        self.playback = Some(Cache {
            replies,
            history: History::new(Retention {
                bytes: self.history_bytes,
                lines: usize::MAX,
            }),
            pending: String::new(),
            rebuild: true,
        });
        Ok(())
    }

    /// Present new output once. Set `redraw` when returning to a screen
    /// whose emulator was discarded. Return replies through the callback
    /// only. Keep the emulator disconnected from the process's input.
    /// A replacement or backlog overflow forces a silent rebuild.
    ///
    /// # Errors
    /// Refuses a disabled cache, a disconnected or uninitialized feed,
    /// empty replies or a batch exceeding the frame budget. Rebuild the
    /// view if the callback cannot faithfully render the bytes.
    pub fn present(
        &mut self,
        redraw: bool,
        mut draw: impl FnMut(Draw<'_>) -> Vec<String>,
    ) -> Result<Vec<Reply>> {
        let active = self.view().ok_or_else(invalid)?.status == super::Status::Running;
        let cache = self.playback.as_mut().ok_or_else(invalid)?;
        if redraw || cache.rebuild {
            let (history, truncated) = cache.history.tail();
            drop(draw(Draw::Rebuild {
                history: &history,
                truncated,
            }));
            cache.rebuild = false;
        }
        if cache.pending.is_empty() {
            return Ok(Vec::new());
        }
        let text = mem::take(&mut cache.pending);
        cache
            .history
            .append(text.as_bytes())
            .map_err(|_| invalid())?;
        let replies = draw(Draw::Fresh(&text));
        if !active {
            return Ok(Vec::new());
        }
        let mut space = self.frame_bytes;
        replies
            .into_iter()
            .map(|text| {
                if text.is_empty() {
                    return Err(invalid());
                }
                space = space.checked_sub(text.len()).ok_or_else(invalid)?;
                Ok(Reply {
                    owner: Arc::clone(&self.writable),
                    text,
                    used: false,
                })
            })
            .collect()
    }
}
