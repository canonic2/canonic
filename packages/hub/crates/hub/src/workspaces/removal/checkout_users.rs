//! Live processes a checkout deletion would leave without a working directory.

use crate::execution::process::{native, working_directory};
use crate::workspaces::{closure::caller::recorded_processes, model::Registry};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// How long a preview looks for processes before it reports what it found.
const DEADLINE: Duration = Duration::from_millis(500);
/// Processes named individually; the rest are counted.
const NAMED: usize = 8;

/// Processes working in `checkout`. Hub's own processes are left out, since
/// they finish with the command or belong to the session already listed.
pub(super) fn observe(checkout: &Path) -> Vec<working_directory::User> {
    let mut users = working_directory::users(checkout, Instant::now() + DEADLINE);
    users.retain(|user| user.pid != std::process::id() && user.name != "hub");
    users
}

/// The warning for `users`, without the processes of `workspace` that its
/// removal stops first; `None` when nobody else works there.
pub(super) fn warning(
    users: Vec<working_directory::User>,
    state: &Registry,
    workspace: &str,
) -> Option<Value> {
    if users.is_empty() {
        return None;
    }
    let stopped: Vec<_> = state
        .runs
        .live()
        .filter(|(_, run)| run.workspace_id == workspace)
        .flat_map(|(_, run)| recorded_processes(run))
        .collect();
    let left: Vec<_> = users
        .into_iter()
        .filter(|user| {
            stopped.is_empty()
                || native::identity(user.pid)
                    .ok()
                    .flatten()
                    .is_none_or(|process| {
                        !native::ancestry(&process)
                            .processes
                            .iter()
                            .any(|ancestor| stopped.contains(&ancestor))
                    })
        })
        .collect();
    (!left.is_empty()).then(|| {
        json!({
            "count": left.len(),
            "processes": left
                .iter()
                .take(NAMED)
                .map(|user| json!({"pid":user.pid,"name":user.name,"directory":user.directory}))
                .collect::<Vec<_>>(),
            "recovery": "Move these sessions to the main checkout before removing this workspace; they lose their working directory when the checkout is deleted.",
        })
    })
}
