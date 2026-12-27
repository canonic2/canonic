//! The operator's proposal and its terminal choices.
use canonic_tui_kit::{
    permission_review::{self, Kind, Resource},
    tool_call_card::Output,
};

/// A pending proposal as the operator reviews it: what it changes, why the agent
/// asked, what it was doing, and the complete review behind Details.
pub(super) struct Card {
    pub(super) title: String,
    pub(super) summary: String,
    pub(super) reason: String,
    pub(super) resources: Vec<(String, String)>,
    pub(super) details: String,
    /// Why it can no longer be accepted, when it was made against older policy.
    pub(super) stale: Option<String>,
}

pub(super) fn request(card: &Card) -> permission_review::Request {
    let choice = |id: &str, label: &str, detail: &str, kind| {
        let mut choice = permission_review::Choice::new(id, label, kind);
        choice.detail = detail.into();
        choice
    };
    let mut accept = choice(
        "accept",
        "Accept",
        "write this change to the policy files now",
        Kind::Allow,
    );
    accept.wider = true;
    accept.scope.clone_from(&card.summary);
    accept.prompt = "This changes the project's active policy right away:".into();
    accept.disabled.clone_from(&card.stale);
    permission_review::Request {
        id: "proposal".into(),
        revision: 1,
        run: "shield policy review".into(),
        title: card.title.clone(),
        summary: card.summary.clone(),
        reason: card.reason.clone(),
        resources: card
            .resources
            .iter()
            .map(|(name, detail)| Resource {
                name: name.clone(),
                detail: detail.clone(),
            })
            .collect(),
        details_label: "complete change and rules".into(),
        details: Output::Text(card.details.clone()),
        choices: vec![
            accept,
            choice("reject", "Reject", "discard this proposal", Kind::Deny),
            choice(
                "cancel",
                "Cancel review",
                "close without applying",
                Kind::Skip,
            ),
        ],
        default: Some("cancel".into()),
    }
}
