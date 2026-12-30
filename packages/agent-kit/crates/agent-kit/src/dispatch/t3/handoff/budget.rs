//! Optional T3 Code sizing for context carried into a native session.
//! The caller supplies authorized measurements and decides what to send.

/// Counts from a single active provider thread. Capacity can be unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Occupancy {
    pub used: u64,
    pub limit: Option<u64>,
    pub compact_at: Option<u64>,
}

#[derive(Clone, Copy)]
pub enum Selection {
    NewSession,
    Unchanged,
    /// Keep only the occupied tokens on a model change. The host decides
    /// whether the last reported capacity still applies.
    Changed {
        model_limit: Option<u64>,
        reuse_reported: bool,
    },
}

/// The latest completed user run in this same native thread. Exclude
/// rollbacks, ongoing work, failed commands and unrelated children.
pub struct Completed<'a> {
    pub id: &'a str,
    pub text: &'a str,
    pub has_attachments: bool,
}

impl Occupancy {
    /// A completed bare compaction invalidates older occupancy. Reserve
    /// no tokens for stale history, preserving provider limits. Prefer
    /// telemetry from the compaction run itself when available.
    #[must_use]
    pub fn after_compaction(mut self, latest: &Completed<'_>, measured_run: Option<&str>) -> Self {
        if !latest.id.trim().is_empty()
            && measured_run != Some(latest.id)
            && latest.text.trim() == "/compact"
            && !latest.has_attachments
        {
            self.used = 0;
        }
        self
    }

    #[must_use]
    pub fn select(self, selection: Selection) -> Option<Self> {
        match selection {
            Selection::NewSession => None,
            Selection::Unchanged => Some(self),
            Selection::Changed {
                model_limit,
                reuse_reported,
            } => {
                let reported = self.limit.filter(|n| *n > 0);
                let limit = if reuse_reported {
                    reported
                } else {
                    model_limit.filter(|n| *n > 0).or(reported)
                };
                Some(Self {
                    used: self.used,
                    limit,
                    compact_at: None,
                })
            }
        }
    }
}

/// All content in the new turn, excluding the proposed handoff itself.
pub struct Request<'a> {
    pub text: &'a str,
    pub images: u64,
    pub other_files: u64,
}

/// Count JSON string bytes without allocating another copy of the prompt.
fn encoded_size(text: &str) -> u64 {
    text.bytes().fold(2_u64, |size, byte| {
        size.saturating_add(match byte {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 2,
            0..=7 | 11 | 14..=31 => 6,
            _ => 1,
        })
    })
}

impl Request<'_> {
    /// Maximum bytes of additional history after the prompt, attachments,
    /// native usage and work reserve. Zero leaves the choice to omit
    /// history or start a new session with the host. A missing measured
    /// count uses the supplied estimate and a larger work reserve.
    #[must_use]
    pub fn history_bytes(
        &self,
        usage: Option<Occupancy>,
        model_limit: Option<u64>,
        native_estimate: u64,
        token_cap: u64,
    ) -> usize {
        let reported = usage.and_then(|u| u.limit);
        let threshold = usage.and_then(|u| u.compact_at);
        let window = model_limit
            .or(reported)
            .unwrap_or(128_000)
            .min(reported.unwrap_or(u64::MAX))
            .min(threshold.unwrap_or(u64::MAX));
        let reserve = if usage.is_some() {
            16_000
        } else {
            window.div_ceil(4).max(16_000)
        };
        let available = window
            .saturating_sub(usage.map_or(native_estimate, |u| u.used))
            .saturating_sub(reserve.min(window.div_ceil(2)))
            .saturating_sub(self.images.saturating_mul(8192))
            .saturating_sub(self.other_files.saturating_mul(4096));
        if available <= self.text.len() as u64 {
            return 0;
        }
        let bytes = available
            .saturating_sub(encoded_size(self.text))
            .min(token_cap.saturating_mul(4))
            .min(64_000);
        usize::try_from(bytes).unwrap_or(0)
    }
}
