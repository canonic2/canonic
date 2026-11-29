//! `workspace_create`, `workspace_attach` and `workspace_prepare` without
//! `no_wait`: the call waits for the checkout and its copies, sending progress
//! when the caller supplied a progress token.

use super::executions::{Phases, report};
use crate::interface::cli::{Cli, Command, WorkspaceCommand};
use crate::workspaces;
use canonic_mcp_kit::{Control, stdio::Context};
use serde_json::Value;
use std::time::Duration;

/// How long a call observes the manager operation before returning its handle.
const WAIT: Duration = Duration::from_mins(10);

/// Whether this command waits here instead of returning after the short
/// script wait.
pub(super) fn waits(cli: &Cli) -> bool {
    matches!(
        cli.command,
        Command::Workspace {
            command: WorkspaceCommand::Create { no_wait: false, .. }
                | WorkspaceCommand::Attach { no_wait: false, .. }
                | WorkspaceCommand::Prepare { no_wait: false, .. }
        }
    )
}

/// Runs the command and observes its outcome. If the wait reaches its limit,
/// the pending view includes the `operation_show` action. Cancellation ends
/// the wait without a reply.
pub(super) fn call(cli: &Cli, context: &Context, margin: Duration) -> Value {
    let mut phases = Phases::default();
    phases.emit("Preparing the checkout", report(context));
    let stopped = || context.check().is_err();
    crate::envelope_waiting(
        cli,
        &workspaces::Wait {
            limit: reply_window(context.control(), margin),
            stopped: &stopped,
        },
        Some(&mut |result| {
            if let Some(message) = copy_message(result) {
                phases.emit(&message, report(context));
            }
        }),
    )
}

/// Bound operation observation and reserve reply time if the control is timed.
fn reply_window(control: &Control, margin: Duration) -> Duration {
    control.remaining().saturating_sub(margin).min(WAIT)
}

/// The copy position of a live operation view; saved views carry none.
pub(super) fn copy_message(result: &Value) -> Option<String> {
    let (done, total, path) = workspaces::copy_position(result)?;
    Some(format!("Copying {} of {total}: {path}", done + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn copy_positions_become_one_message_each() {
        let mut phases = Phases::default();
        let mut messages = Vec::new();
        for view in [
            json!({"operation":{"phase":"effect_pending"}}),
            json!({"copying":{"done":0,"total":2,"path":"apps/web/node_modules"}}),
            json!({"copying":{"done":0,"total":2,"path":"apps/web/node_modules"}}),
            json!({"copying":{"done":1,"total":2,"path":"vendor"}}),
            json!({"operation":{"phase":"succeeded"}}),
        ] {
            if let Some(message) = copy_message(&view) {
                phases.emit(&message, |_, message| messages.push(message.to_owned()));
            }
        }
        assert_eq!(
            messages,
            [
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
        let window = reply_window(&short, margin);
        assert!(window > Duration::ZERO);
        // Waiting the whole window still leaves the margin for the reply.
        assert!(before + window + margin <= short.deadline().unwrap());
        // A deadline already inside the margin leaves no wait at all.
        let nearly_over = Control::new(Duration::from_millis(50));
        assert_eq!(reply_window(&nearly_over, margin), Duration::ZERO);
        assert_eq!(reply_window(&Control::without_deadline(), margin), WAIT);
    }

    #[test]
    fn only_waiting_workspace_commands_wait_here() {
        let parse = |arguments: &[&str]| {
            <Cli as clap::Parser>::try_parse_from(
                std::iter::once("hub").chain(arguments.iter().copied()),
            )
            .unwrap()
        };
        assert!(waits(&parse(&["workspace", "create", "acme"])));
        assert!(!waits(&parse(&[
            "workspace",
            "create",
            "acme",
            "--no-wait"
        ])));
        assert!(!waits(&parse(&["workspace", "list"])));
    }
}
