//! Operator confirmation pages shared with the offline Workbench renderer.
use canonic_tui_kit::{output::Role, picker::Choice, runtime::prompts::PickerPrompt};
use std::io;

#[derive(Clone, Copy)]
pub(crate) enum Stage {
    Review,
    InspectFirst,
    Inspected,
}

pub(crate) fn prompt(stage: Stage) -> io::Result<PickerPrompt<'static>> {
    let choice = |id: &str, name: &str, detail: &str| {
        let mut item = Choice::new(id, name);
        item.detail = detail.into();
        item
    };
    let cancel = choice("cancel", "Cancel", "Keep settings");
    let apply = choice("apply", "Apply change", "Use reviewed plan");
    let details = choice("details", "Inspect details", "View settings");
    let (context, role, choices) = match stage {
        Stage::Review => (
            "Details may show private values.",
            Role::Warning,
            vec![cancel, apply, details],
        ),
        Stage::InspectFirst => (
            "Inspect before applying. Details may show private values.",
            Role::Warning,
            vec![cancel, details],
        ),
        Stage::Inspected => (
            "Apply the captured change?",
            Role::Muted,
            vec![cancel, apply],
        ),
    };
    Ok(
        PickerPrompt::single("Review and confirm", context, choices, Some("cancel"))?
            .context_role(role),
    )
}
