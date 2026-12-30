//! Optional T3 header and initial catalog conventions.
use crate::mcp::exposure::Mode;
pub use crate::mcp::exposure::{Audience, CALL, Exposure, SEARCH, tools};
use serde_json::Value;

const SUMMARY: &str = "toolSummary";

pub(crate) fn target<'a>(args: &'a Value, empty: &'a Value) -> Option<(&'a str, &'a Value)> {
    crate::mcp::exposure::target(args, empty, Some(SUMMARY))
}

pub const EXPOSURE_HEADER: &str = "t3-tool-exposure";
pub const DIRECT_HEADER: &str = "t3-direct-tools";

impl<'a> Audience<'a> {
    /// Adapt T3 Code's exposure and direct headers for an authenticated
    /// session. Use `Audience::new` for a host-selected initial catalog.
    #[must_use]
    pub fn provider(session: &'a str, exposure: &str, direct: &str) -> Self {
        let mode = match exposure.trim() {
            "deferred" => Mode::Dynamic,
            "deferred-proxy" => Mode::Proxy,
            _ => Mode::Full,
        };
        let audience = if direct.trim() == "1" {
            let names: &[&str] = if mode == Mode::Full {
                &["delegate_task", "t3_thread_wait"]
            } else {
                &["delegate_task"]
            };
            Self::new(session, Mode::Fixed, names)
        } else {
            let names: &[&str] = if mode == Mode::Proxy {
                &[
                    "orchestrator_capabilities",
                    "delegate_task",
                    "task_status",
                    "t3_submit_output",
                ]
            } else {
                &["orchestrator_capabilities", "delegate_task", "task_status"]
            };
            Self::new(session, mode, names)
        };
        audience.with_metadata(SUMMARY)
    }
}
