//! Per-tool approvals: a built-in default for each tool, configured overrides,
//! and the question the driver asks before a tool runs.
//!
//! Every tool declares a [`ToolApproval`]. A server's configuration can then set
//! each tool to [`Approval::Ask`] or [`Approval::Allow`] with
//! [`Catalog::with_approvals`](crate::Catalog::with_approvals), except that a
//! [`ToolApproval::Required`] tool keeps asking. For tools whose effective
//! approval asks and whose handler shows no review of its own, the stdio and
//! HTTP drivers ask the user before the handler runs, with a legacy
//! confirmation or a modern input-required round. Declined, cancelled and
//! unavailable answers end the call with an error result; the handler never
//! runs. Tools that show their own review read [`Catalog::asks`](crate::Catalog::asks)
//! to decide whether to show it.
//!
//! A server with its own transport asks the same way: [`Catalog::driver_asks`](crate::Catalog::driver_asks)
//! selects the calls, [`message`] words the legacy confirmation and [`refused`]
//! ends a call the user did not approve. [`Approvals`] keeps a connection's
//! modern questions.

use crate::{
    Content, Decision, RequestContext, RpcError, ToolCall, ToolResult,
    pending::{Call, Store},
    rpc,
    stdio::{Outcome, PendingInput},
};
use serde::{Deserialize, Serialize};

/// A configured approval for one tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    /// The tool runs without asking.
    Allow,
    /// The user approves each call before the tool runs.
    Ask,
}

/// A tool's built-in approval, used when configuration names no setting for it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ToolApproval {
    /// Runs without asking. Configuration can make the driver ask first.
    #[default]
    Allow,
    /// The driver asks before each call. Configuration can turn the question off.
    Ask,
    /// The handler shows its own review when the call needs one. Configuration
    /// can turn the review off; the driver never asks for these tools.
    Review,
    /// The handler always shows its own review. Configuration cannot turn it off.
    Required,
}

impl ToolApproval {
    pub(crate) fn asks(self) -> bool {
        self != Self::Allow
    }

    /// Whether the driver asks for this tool, rather than its handler.
    pub(crate) fn driver_asks(self) -> bool {
        matches!(self, Self::Allow | Self::Ask)
    }
}

/// Why configured approvals do not fit a catalog.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApprovalError {
    /// The configuration names a tool the server does not publish.
    #[error("approvals names {0:?}, which is not a tool of this server")]
    UnknownTool(String),
    /// The configuration allows a tool that always asks.
    #[error("{0} always asks before it runs, so its approval cannot be allow")]
    Required(String),
}

/// The prefix of every `requestState` [`Approvals`] issues.
pub const STATE_PREFIX: &str = "approval-";
const ARGUMENT_PREVIEW_CHARS: usize = 2000;

/// The question shown before `call` runs: its tool and a bounded view of its arguments.
#[must_use]
pub fn message(call: &ToolCall) -> String {
    let empty = call
        .arguments
        .as_object()
        .is_none_or(serde_json::Map::is_empty);
    if empty {
        return format!("Run {}?", call.name);
    }
    let mut arguments = serde_json::to_string_pretty(&call.arguments)
        .unwrap_or_else(|_| call.arguments.to_string());
    if let Some((index, _)) = arguments.char_indices().nth(ARGUMENT_PREVIEW_CHARS) {
        arguments.truncate(index);
        arguments.push_str("\n…");
    }
    format!("Run {} with these arguments?\n\n{arguments}", call.name)
}

/// The error result of a call the user did not approve. Nothing ran.
#[must_use]
pub fn refused(tool: &str, decision: Decision) -> ToolResult {
    let text = match decision {
        Decision::Declined => format!("The user declined {tool}. Nothing ran."),
        Decision::Cancelled => format!("The approval for {tool} was cancelled. Nothing ran."),
        // An accepted call runs; a caller that passes it refuses like Unavailable.
        Decision::Accepted | Decision::Unavailable => format!(
            "{tool} needs the user's approval, but this client cannot show approval forms, or another question is open. Nothing ran. The server's approvals configuration can let {tool} run without asking."
        ),
    };
    ToolResult::error(vec![Content::text(text)])
}

/// What one open modern question holds.
enum Question {
    /// The approval of a call that has not run.
    Approval(Call),
    /// A handler's own input round, issued after its call was approved.
    Continued(Call),
}

/// One connection's modern approvals.
///
/// A question stays answerable until it is answered, its reply is abandoned
/// before delivery or [`Self::disconnect`] ends the connection. A retry must
/// repeat the original tool, arguments and client.
#[derive(Default)]
pub struct Approvals(Store<Question>);

/// What a modern call that needs approval does next.
pub enum Step {
    /// Run the tool: the user accepted, or this retry answers the tool's own question.
    Run,
    /// Reply with this input-required round. Deliver it, then mark it delivered.
    Ask(PendingInput),
    /// Reply with this error result. Nothing ran.
    Refuse(ToolResult),
    /// Reply with this protocol error, such as a retry that does not match. Nothing ran.
    Fail(RpcError),
}

impl From<Step> for Option<Outcome> {
    fn from(step: Step) -> Self {
        match step {
            Step::Run => None,
            Step::Ask(pending) => Some(Outcome::PendingInput(pending)),
            Step::Refuse(result) => Some(Outcome::Tool(result)),
            Step::Fail(error) => Some(Outcome::Method(Err(error))),
        }
    }
}

fn invalid(message: &str) -> RpcError {
    RpcError::new(rpc::INVALID_PARAMS, message)
}

impl Approvals {
    /// Ends the connection: forgets every open question and asks no new one.
    pub fn disconnect(&self) {
        self.0.disconnect();
    }

    /// Asks before `call` runs, or answers a retry that carries the question's state.
    #[must_use]
    pub fn check(&self, context: &RequestContext, call: &ToolCall) -> Step {
        let Some(state) = &context.request_state else {
            return self.ask(context, call);
        };
        let answered = self.0.answer(state, |question| {
            let (Question::Approval(original) | Question::Continued(original)) = question;
            if !original.matches(context, &call.name, &call.arguments) {
                return Err(invalid(
                    "Approval does not match the original call and client",
                ));
            }
            match question {
                Question::Approval(_) => context.confirmation_decision()?.ok_or_else(|| {
                    invalid("Approval response missing; retry with the user's answer or cancel")
                }),
                Question::Continued(_) => Ok(Decision::Accepted),
            }
        });
        match answered {
            Ok(Some((_, Decision::Accepted))) => Step::Run,
            Ok(Some((_, decision))) => Step::Refuse(refused(&call.name, decision)),
            Ok(None) => Step::Fail(invalid(
                "Unknown or consumed requestState; the tool may already have run. Check its effects before calling it again",
            )),
            Err(error) => Step::Fail(error),
        }
    }

    fn ask(&self, context: &RequestContext, call: &ToolCall) -> Step {
        let state = match crate::pending::state(STATE_PREFIX) {
            Ok(state) => state,
            Err(error) => return Step::Fail(error),
        };
        let Ok(interim) = context.confirmation(&message(call), &state) else {
            return Step::Refuse(refused(&call.name, Decision::Unavailable));
        };
        let bytes = crate::pending::measure(&call.arguments);
        let question = Question::Approval(Call::new(context, &call.name, &call.arguments));
        match self.0.offer(state, question, bytes, interim) {
            Some(pending) => Step::Ask(pending),
            None => Step::Refuse(ToolResult::error(vec![Content::text(format!(
                "{} needs the user's approval, but this connection has too many open questions. Answer or cancel one, then retry. Nothing ran.",
                call.name
            ))])),
        }
    }

    /// Lets the tool of an approved call ask its own questions: a retry that
    /// carries the state of `interim` then runs the tool again.
    /// Use [`Self::keep_continuation`] to check that the state was retained.
    pub fn continued(
        &self,
        context: &RequestContext,
        call: &ToolCall,
        interim: &crate::InputRequiredResult,
    ) {
        let _ = self.keep_continuation(context, call, interim);
    }

    /// Retains an approved handler's retry state. Returns false if the state is
    /// already taken or the store is full or closed. Withhold the interim reply
    /// in that case. A result without state needs no entry.
    #[must_use]
    pub fn keep_continuation(
        &self,
        context: &RequestContext,
        call: &ToolCall,
        interim: &crate::InputRequiredResult,
    ) -> bool {
        let Some(state) = interim.as_value()["requestState"].as_str() else {
            return true;
        };
        let call = Call::new(context, &call.name, &call.arguments);
        let bytes = crate::pending::measure(&call.arguments);
        self.0
            .keep(state.to_owned(), Question::Continued(call), bytes)
    }
}

#[cfg(test)]
mod tests;
