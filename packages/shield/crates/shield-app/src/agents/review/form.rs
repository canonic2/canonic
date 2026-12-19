//! MCP form confirmation; absent capability closes the attempt.
use super::{Confirmation, Guidance, ReviewAdapter};
pub(in crate::agents) struct Form;
impl ReviewAdapter for Form {
    fn confirmation(&self) -> Confirmation {
        Confirmation::Form
    }
    fn guidance(&self) -> &'static Guidance {
        &GUIDANCE
    }
}
static GUIDANCE: Guidance = Guidance {
    instructions: "Policy changes require Shield's MCP confirmation form.",
    unavailable: "MCP confirmation form unavailable. This attempt is closed; this host cannot obtain in-session approval.",
    required: "Approval required. policy_show returns the live proposal, review_action and apply_arguments; policy_apply requires apply_arguments unchanged and an MCP confirmation form. Closed attempts require fresh preparation.",
    proposed: "Inactive change prepared. policy_apply accepts apply_arguments unchanged for MCP form confirmation. Decline, cancellation or unavailable confirmation closes the attempt.",
    ask: "policy_propose supports eligible reviewed groups together; policy_apply accepts apply_arguments unchanged. Decline or cancellation ends the offer; do not retry. Unavailable forms close the attempt.",
};
