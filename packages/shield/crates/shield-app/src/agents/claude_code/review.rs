//! Claude's existing form confirmation and canonical approval arguments.
use crate::agents::review::{Confirmation, Guidance, ReviewAdapter};

impl ReviewAdapter for super::ClaudeCode {
    fn confirmation(&self) -> Confirmation {
        Confirmation::Form
    }
    fn guidance(&self) -> &'static Guidance {
        &GUIDANCE
    }
}

static GUIDANCE: Guidance = Guidance {
    instructions: "Policy changes require Shield's MCP confirmation form.",
    unavailable: "MCP confirmation unavailable and this attempt is closed. This session's host settings control confirmation prompts; closed attempts require fresh preparation.",
    required: "Approval required. policy_show with proposal_id returns the proposal, review_action and apply_arguments; policy_apply requires apply_arguments unchanged.",
    proposed: "Inactive change prepared. policy_apply accepts apply_arguments unchanged for MCP confirmation. An undecided proposal grants no permission; policy_withdraw abandons it.",
    ask: "policy_propose supports a bounded batch of eligible reviewed groups. policy_apply accepts apply_arguments unchanged for MCP form confirmation. Do not repeat unchanged proposed/deferred offers. Decline or cancellation ends the offer; do not retry.",
};
