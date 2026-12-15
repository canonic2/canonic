//! Bounded checkout-deletion diagnostics shared by both managed providers.

use canonic_hub_foundation::Error;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Builds the bounded removal-refusal diagnostic.
///
/// # Panics
/// Panics if the generated diagnostic object cannot be decoded as a context map.
#[must_use]
pub fn refusal(mut blockers: Vec<Value>) -> Error {
    let total = blockers.len();
    let mut groups: BTreeMap<(String, String), usize> = BTreeMap::new();
    for blocker in &blockers {
        let original = blocker["path"].as_str().unwrap_or_default();
        let path = original.trim_end_matches('/');
        let components: Vec<_> = path.split('/').collect();
        let directory = components
            .iter()
            .position(|part| *part == "node_modules")
            .map_or_else(
                || {
                    if original.ends_with('/') {
                        path.to_owned()
                    } else {
                        path.rsplit_once('/')
                            .map_or(".".to_owned(), |(parent, _)| parent.to_owned())
                    }
                },
                |index| components[..=index].join("/"),
            );
        *groups
            .entry((
                blocker["kind"].as_str().unwrap_or("unknown").to_owned(),
                directory,
            ))
            .or_default() += 1;
    }
    let group_count = groups.len();
    let groups: Vec<_> = groups
        .into_iter()
        .take(16)
        .map(|((kind, directory), count)| json!({"kind":kind,"directory":directory,"count":count}))
        .collect();
    let summary = groups
        .iter()
        .map(|group| {
            format!(
                "{} {} in {}",
                group["count"],
                group["kind"].as_str().unwrap_or_default(),
                group["directory"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    blockers.truncate(64);
    let next = "Keep the work by committing or moving it, or select --discard-changes with checkout deletion to permanently discard it after confirmation. Ignored files never block deletion. To inspect independent data cleanup, select --data without --worktree.";
    let mut error = Error::new(
        "checkout_dirty",
        format!("workspace has {total} deletion blockers: {summary}; workspace preserved. {next}"),
    );
    error.context = serde_json::from_value(json!({"blockers":blockers,"blocker_count":total,"blockers_truncated":total > 64,
        "groups":groups,"group_count":group_count,"groups_truncated":group_count > 16,"next_action":next})).expect("diagnostic object");
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_count_all_blockers_even_when_file_examples_are_truncated() {
        let mut blockers: Vec<_> = (0..100).map(|index| json!({"kind":"untracked","path":format!("apps/web/node_modules/pkg/{index}.js")})).collect();
        blockers.push(json!({"kind":"tracked_change","path":"src/main.rs"}));
        let error = refusal(blockers);
        assert_eq!(error.context["blocker_count"], 101);
        assert_eq!(error.context["blockers"].as_array().unwrap().len(), 64);
        assert_eq!(
            error.context["groups"][1],
            json!({"kind":"untracked","directory":"apps/web/node_modules","count":100})
        );
        assert!(
            error
                .message
                .contains("100 untracked in apps/web/node_modules")
        );
        assert!(error.message.contains("--data without --worktree"));
    }
}
