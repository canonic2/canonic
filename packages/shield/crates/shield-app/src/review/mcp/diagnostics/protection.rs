//! Applies the hook's fixed path protections to a previewed request.
use super::{Captured, Context, Error, Input, RequestContext, configuration, policy};
use crate::enforcement::protocol;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;

/// What a hook's fixed protection adds to the decision the rules reach.
#[derive(Serialize)]
pub(super) struct Protection {
    #[serde(flatten)]
    found: protocol::Protected,
    policy_decision: policy::Decision,
}

impl Protection {
    pub(super) fn decision(&self) -> policy::Decision {
        self.found.decision
    }

    pub(super) fn next_action(&self) -> String {
        let code = self.found.code;
        let effect = if self.found.decision == policy::Decision::Ask {
            "needs a person's approval"
        } else {
            "is refused"
        };
        format!(
            "This request {effect} under Shield's `{code}` protection, whatever its rules decide. The hook-refusal-codes.md guide gives the next step."
        )
    }
}

/// The strictest protection a hook would apply to this request. Only shell and
/// file requests carry paths to check.
pub(super) fn inspect(
    context: &Context,
    captured: &Captured,
    input: &Input,
    ctx: &RequestContext,
    evaluation: &configuration::NormalizedEvaluation,
) -> Result<Option<Protection>, Error> {
    if !matches!(input, Input::Shell { .. } | Input::File { .. }) {
        return Ok(None);
    }
    let report =
        serde_json::to_value(evaluation).map_err(|_| Error::Policy(policy::Error::Limit))?;
    let owner = Path::new(&context.project_root).canonicalize()?;
    let files = hook_files(context, &owner, ctx);
    let effective = captured.evaluator()?.effective();
    // Built as the hook records it: one receipt, repointed at each path.
    let mut receipt = match input {
        Input::Shell { .. } => json!({"_shell_analysis":report["analysis_coverage"]}),
        Input::File {
            recursive: true, ..
        } => json!({"_file_search":{"names_only":false,"globs":[],"types":[]}}),
        _ => json!({}),
    };
    receipt["_observation"] = json!({"evaluation":report});
    let mut strictest: Option<protocol::Protected> = None;
    for target in targets(input) {
        if let Some((path, access)) = target {
            receipt["_file_targets"] = json!([path]);
            receipt["_file_access"] = json!(access);
        }
        let found = protocol::preview_protection(
            &receipt,
            &owner,
            Path::new(&ctx.cwd),
            effective,
            files.as_ref(),
        )?;
        if let Some(found) = found
            && strictest
                .as_ref()
                .is_none_or(|known| found.decision > known.decision)
        {
            strictest = Some(found);
        }
    }
    // A policy Deny stands where a protection would only ask.
    Ok(strictest
        .filter(|found| found.decision >= evaluation.decision)
        .map(|found| Protection {
            found,
            policy_decision: evaluation.decision,
        }))
}

/// Each path to check with the access a hook records for it, or nothing to
/// repoint for a shell source.
fn targets(input: &Input) -> Vec<Option<(&str, &'static str)>> {
    let Input::File {
        action,
        sources,
        destination,
        ..
    } = input
    else {
        return vec![None];
    };
    let source_access = match action.as_str() {
        "read" | "copy" => "read",
        "move" | "remove" => "remove",
        _ => "write",
    };
    sources
        .iter()
        .map(|path| Some((path.as_str(), source_access)))
        .chain(
            destination
                .iter()
                .map(|path| Some((path.as_str(), "write"))),
        )
        .collect()
}

/// The folders a hook reports as open to this agent, including the skill
/// libraries that policy previews leave out. A hook protects its agent's folders
/// before the project records that agent, so a declared one counts here.
fn hook_files(
    context: &Context,
    project: &Path,
    ctx: &RequestContext,
) -> Option<crate::location::WorkingFiles> {
    let agent = context
        .agent
        .as_deref()
        .or(context.declared_agent.as_deref())
        .map(crate::review::cli::agent_id);
    let Some(adapter) = agent.and_then(crate::agents::find) else {
        return ctx.working_files.clone();
    };
    let mut files = adapter.working_files(&Value::Null, project);
    if let Some(observed) = &ctx.working_files {
        files.read.extend(observed.read.iter().cloned());
        files.shell_folder.clone_from(&observed.shell_folder);
    }
    Some(files)
}
