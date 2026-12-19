//! Conservative MCP fallback; it does not implement native hook installation.
use super::{Confirmation, Guidance, ReviewAdapter};

pub(super) struct Generic;
impl ReviewAdapter for Generic {
    fn confirmation(&self) -> Confirmation {
        Confirmation::Terminal
    }
    fn guidance(&self) -> &'static Guidance {
        &GUIDANCE
    }
}

static GUIDANCE: Guidance = Guidance {
    instructions: "This host has no supported in-session approval adapter. Inspection tools remain available; active policy is unchanged.",
    unavailable: "This host cannot obtain in-session approval.",
    required: "In-session approval is unavailable for this host. Active policy is unchanged.",
    proposed: "Inactive change prepared. This host cannot obtain in-session approval; the proposal grants no permission.",
    ask: "Suggestions are available for inspection. In-session approval is unavailable.",
};
