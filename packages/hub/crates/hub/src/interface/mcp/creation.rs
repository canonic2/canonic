//! Workspace tools that wait for their operation without `no_wait`: creation,
//! attachment and preparation, and a confirmed removal or data reset. The call
//! sends progress when the caller supplied a progress token.

use super::executions::{Phases, report};
use crate::interface::cli::{Cli, Command, WorkspaceCommand};
use crate::workspaces;
use canonic_mcp_kit::{Control, stdio::Context};
use serde_json::Value;
use std::time::{Duration, Instant};

/// How long a call observes its operation before returning the handle. It
/// replies before a host that allows two minutes per call gives up, which would
/// leave the caller without the operation's ID.
const WAIT: Duration = Duration::from_secs(100);

/// How long an operation confirmed late in its call is still followed.
const SETTLE: Duration = Duration::from_secs(10);

/// How long this command may wait here and what it first reports, or `None`
/// when it returns after the short script wait.
pub(super) fn waits(cli: &Cli) -> Option<(Duration, &'static str)> {
    let Command::Workspace { command } = &cli.command else {
        return None;
    };
    match command {
        WorkspaceCommand::Create { no_wait: false, .. }
        | WorkspaceCommand::Attach { no_wait: false, .. }
        | WorkspaceCommand::Prepare { no_wait: false, .. } => {
            Some((WAIT, "Preparing the checkout"))
        }
        WorkspaceCommand::Remove {
            no_wait: false,
            confirm: Some(_),
            ..
        }
        | WorkspaceCommand::DataReset {
            no_wait: false,
            confirm: Some(_),
            ..
        } => Some((WAIT, "Checking the workspace")),
        _ => None,
    }
}

/// Runs the command and observes its outcome. If the wait reaches its limit,
/// the pending view includes the `operation_show` action. Cancellation ends
/// the wait without a reply. `started` is when the tool call arrived: a host
/// also counts the review and the user's answer against its own limit.
pub(super) fn call(
    cli: &Cli,
    context: &Context,
    margin: Duration,
    started: Instant,
    (limit, first): (Duration, &str),
) -> Value {
    let mut phases = Phases::default();
    phases.emit(first, report(context));
    let stopped = || context.check().is_err();
    crate::envelope_waiting(
        cli,
        &workspaces::Wait::new(reply_window(context.control(), margin, limit), &stopped)
            .following_until(follow_end(started, Instant::now(), limit)),
        Some(&mut |result| {
            if let Some(message) = progress_message(result) {
                phases.emit(&message, report(context));
            }
        }),
    )
}

/// Whether this command reviews, removes or resets a workspace.
pub(super) fn removes(cli: &Cli) -> bool {
    matches!(
        cli.command,
        Command::Workspace {
            command: WorkspaceCommand::Remove { .. } | WorkspaceCommand::DataReset { .. }
        }
    )
}

/// Runs a removal's review or its `no_wait` request, which follow no operation
/// but can queue behind other removals. Neither reports progress: the confirmed
/// part of the same call numbers its own from the start.
pub(super) fn quiet(cli: &Cli, context: &Context, margin: Duration) -> Value {
    let stopped = || context.check().is_err();
    let window = reply_window(context.control(), margin, WAIT);
    crate::envelope_waiting(cli, &workspaces::Wait::new(window, &stopped), None)
}

/// When a command confirmed at `now` stops following its operation: `limit`
/// after its tool call arrived, or [`SETTLE`] from now when that is later, so a
/// quick operation still reports its outcome.
fn follow_end(started: Instant, now: Instant, limit: Duration) -> Instant {
    (started + limit).max(now + SETTLE)
}

/// Bound operation observation and reserve reply time if the control is timed.
fn reply_window(control: &Control, margin: Duration, limit: Duration) -> Duration {
    control.remaining().saturating_sub(margin).min(limit)
}

/// What a live operation view reports: the preparation or removal step.
fn progress_message(result: &Value) -> Option<String> {
    preparation_message(result).or_else(|| workspaces::removal_step(result).map(str::to_owned))
}

/// What a live preparation is doing: the path it copies now, or else its step.
/// Saved views carry neither.
pub(super) fn preparation_message(result: &Value) -> Option<String> {
    if let Some((done, total, path)) = workspaces::copy_position(result) {
        return Some(format!("Copying {} of {total}: {path}", done + 1));
    }
    result["preparation"]["step"].as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preparation_steps_and_copies_become_one_message_each() {
        let mut phases = Phases::default();
        let mut messages = Vec::new();
        let creating = json!({"operation":{"phase":"effect_pending"},
            "preparation":{"outcome":"pending","step":"Creating the checkout"}});
        for view in [
            creating.clone(),
            creating,
            json!({"copying":{"done":0,"total":2,"path":"apps/web/node_modules"}}),
            json!({"copying":{"done":0,"total":2,"path":"apps/web/node_modules"}}),
            json!({"copying":{"done":1,"total":2,"path":"vendor"}}),
            json!({"operation":{"phase":"succeeded"}}),
        ] {
            if let Some(message) = preparation_message(&view) {
                phases.emit(&message, |_, message| messages.push(message.to_owned()));
            }
        }
        assert_eq!(
            messages,
            [
                "Creating the checkout",
                "Copying 1 of 2: apps/web/node_modules",
                "Copying 2 of 2: vendor"
            ]
        );
    }

    #[test]
    fn the_wait_ends_before_a_short_request_deadline() {
        let margin = Duration::from_millis(200);
        let short = Control::new(Duration::from_secs(1));
        let before = std::time::Instant::now();
        let window = reply_window(&short, margin, WAIT);
        assert!(window > Duration::ZERO);
        // Waiting the whole window still leaves the margin for the reply.
        assert!(before + window + margin <= short.deadline().unwrap());
        // A deadline already inside the margin leaves no wait at all.
        let nearly_over = Control::new(Duration::from_millis(50));
        assert_eq!(reply_window(&nearly_over, margin, WAIT), Duration::ZERO);
        assert_eq!(
            reply_window(&Control::without_deadline(), margin, WAIT),
            WAIT
        );
        // Hosts end a call at two minutes at the earliest; past that, the
        // caller would lose the operation's handle.
        assert!(WAIT + margin < Duration::from_mins(2));
    }

    #[test]
    fn a_late_confirmation_shortens_the_wait_but_never_refuses_the_removal() {
        let started = Instant::now();
        let end = |confirmed: Duration| follow_end(started, started + confirmed, WAIT) - started;
        // The review and the answer count against the call's own limit.
        assert_eq!(end(Duration::ZERO), WAIT);
        assert_eq!(end(Duration::from_secs(60)), WAIT);
        // An answer after the limit still gets a moment to report the outcome.
        let late = Duration::from_mins(10);
        assert_eq!(end(late), late + SETTLE);
        let stopped = || false;
        let wait = workspaces::Wait::new(WAIT, &stopped).following_until(started);
        assert!(wait.admit_deletion().is_ok());
    }

    #[test]
    fn removal_steps_become_one_message_each() {
        let mut phases = Phases::default();
        let mut messages = Vec::new();
        // A default removal also forgets, and says so from its admission.
        let removing = |phase: &str, results: Value| {
            json!({"forget_pending":true,"operation":{"phase":phase,"cleanup":{
                "kind":"cleanup","delete_checkout":true,"results":results}}})
        };
        let deleted = json!({"deleted":1,"absent":0});
        for view in [
            removing("effect_pending", json!({})),
            removing("effect_pending", json!({"hook/0":deleted})),
            removing("effect_pending", json!({"checkout":deleted})),
            removing(
                "effect_pending",
                json!({"checkout":deleted,"branch/0":deleted}),
            ),
            removing("succeeded", json!({"checkout":deleted,"branch/0":deleted})),
            json!({"forget_pending":true}),
        ] {
            if let Some(message) = progress_message(&view) {
                phases.emit(&message, |_, message| messages.push(message.to_owned()));
            }
        }
        assert_eq!(
            messages,
            [
                "Removing the checkout",
                "Finishing the removal",
                "Forgetting the workspace record"
            ]
        );
    }

    #[test]
    fn only_waiting_workspace_commands_wait_here() {
        let parse = |arguments: &[&str]| {
            <Cli as clap::Parser>::try_parse_from(
                std::iter::once("hub").chain(arguments.iter().copied()),
            )
            .unwrap()
        };
        let limit = |arguments: &[&str]| waits(&parse(arguments)).map(|(limit, _)| limit);
        assert_eq!(limit(&["workspace", "create", "acme"]), Some(WAIT));
        assert_eq!(limit(&["workspace", "create", "acme", "--no-wait"]), None);
        assert_eq!(limit(&["workspace", "list"]), None);
        for verb in ["remove", "data-reset"] {
            let confirmed = ["workspace", verb, "-w", "acme", "--confirm", "digest"];
            assert_eq!(limit(&confirmed), Some(WAIT), "{verb}");
            // A preview records nothing to wait for.
            assert_eq!(limit(&confirmed[..4]), None, "{verb}");
            let detached = [&confirmed[..], &["--no-wait"]].concat();
            assert_eq!(limit(&detached), None, "{verb}");
            // Both can still queue, so both run under the quiet limit.
            assert!(removes(&parse(&confirmed[..4])) && removes(&parse(&detached)));
        }
        assert!(!removes(&parse(&["workspace", "list"])));
    }
}
