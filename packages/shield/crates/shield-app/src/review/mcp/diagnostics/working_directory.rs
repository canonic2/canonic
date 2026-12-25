//! Applies the hook's working-folder check to a previewed request. Folders
//! outside the project are settled by [`super::admit_cwd`]; this covers another
//! Shield project inside it.
use super::{Context, Input, RequestContext, policy};
use crate::{configuration::AccessPaths, enforcement::nested_project};
use serde::Serialize;
use std::path::Path;

/// A nested project hooks refuse to work in, except for Claude Code's own
/// tools and Bash.
pub(super) struct Nested {
    summary: String,
    /// Whether this connection names one of the refused agents.
    refuses_agent: bool,
}

/// The hook's refusal, with the decision the request would have elsewhere.
#[derive(Serialize)]
pub(super) struct Refused {
    code: &'static str,
    policy_decision: policy::Decision,
}

/// The separate project below this one that holds the request's working
/// folder, unless the hook admits it: Claude Code keeps its launch policy
/// wherever its working folder moves, and an approved or verified folder
/// admits every agent.
pub(super) fn nested(
    context: &Context,
    access: &AccessPaths,
    input: &Input,
    ctx: &RequestContext,
) -> Option<Nested> {
    let agent = context
        .agent
        .as_deref()
        .or(context.declared_agent.as_deref())
        .map(crate::review::cli::agent_id);
    // Its PowerShell tool doesn't share that persistent folder.
    let windows_shell = matches!(input, Input::Shell { dialect, .. } if dialect == "powershell" || dialect == "cmd");
    if agent == Some("claude") && !windows_shell {
        return None;
    }
    let root = Path::new(&context.project_root).canonicalize().ok()?;
    let cwd = Path::new(&ctx.cwd);
    let folder = nested_project::find(&root, cwd)?;
    let reads_only = !matches!(input, Input::Argv { .. } | Input::Shell { .. });
    if crate::review::runtime::consumer::in_access_root(&root, cwd, access, reads_only) {
        return None;
    }
    Some(Nested {
        summary: nested_project::summary(&root, folder),
        refuses_agent: agent.is_some(),
    })
}

impl Nested {
    pub(super) fn refused(&self, policy_decision: policy::Decision) -> Option<Refused> {
        self.refuses_agent.then_some(Refused {
            code: "invalid-context",
            policy_decision,
        })
    }

    pub(super) fn next_action(&self) -> String {
        let effect = if self.refuses_agent {
            "The hook refuses this request (invalid-context) before any rule decides it, unless an active session grant, which this preview leaves out, gives write access there."
        } else {
            "This preview shows only what the rules decide. Hooks admit the folder for Claude Code and refuse it for other agents (invalid-context)."
        };
        format!("{} {effect} {}", self.summary, nested_project::RECOVERY)
    }
}
