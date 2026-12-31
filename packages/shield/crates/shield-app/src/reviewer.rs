//! Pre-execution script review using a locally configured coding agent CLI.
//!
//! When a rule sets `agent_review: true`, pure policy evaluation still yields
//! `Ask` so offline diagnostics never spawn subprocesses or silently allow.
//! Native hooks invoke [`evaluate`] only after fixed protections and explicit
//! denies pass, and fail closed to `Ask` whenever no reviewer is configured or
//! the reviewer cannot return a valid verdict.
pub(crate) mod config;
pub(crate) mod context;
pub(crate) mod invoke;
pub(crate) mod prompt;

#[cfg(test)]
mod tests;

use serde_json::{Value, json};
use std::{path::Path, time::Instant};

/// Environment marker set on spawned reviewer processes to prevent recursive
/// agent-review invocations if a reviewer ever triggers a hook.
pub(crate) const RECURSION_ENV: &str = "SHIELD_AGENT_REVIEW";

/// Structured verdict returned by the reviewer agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Allow,
    Ask,
    Deny,
}

impl Decision {
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

/// Validated reviewer decision and sanitized explanation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub(crate) decision: Decision,
    pub(crate) reason: String,
}

/// Completed agent pre-evaluation result with provenance for history and messages.
#[derive(Clone, Debug)]
pub(crate) struct Outcome {
    pub(crate) verdict: Verdict,
    pub(crate) agent: String,
    pub(crate) model: Option<String>,
    pub(crate) source: config::Source,
    pub(crate) duration_ms: u64,
    pub(crate) files_inspected: Vec<String>,
}

impl Outcome {
    /// Structured metadata safe to record in request history and receipts.
    #[must_use]
    pub(crate) fn metadata(&self) -> Value {
        json!({
            "decision": self.verdict.decision.as_str(),
            "reason": self.verdict.reason,
            "agent": self.agent,
            "model": self.model,
            "source": self.source.as_str(),
            "duration_ms": self.duration_ms,
            "files_inspected": self.files_inspected,
        })
    }
}

/// Result of attempting pre-evaluation for an eligible shell request.
#[derive(Clone, Debug)]
pub(crate) enum Evaluation {
    /// Reviewer ran and returned a valid Allow, Ask, or Deny verdict.
    Decided(Outcome),
    /// No reviewer agent is configured in `.shield/config.local.yml` or `~/.shield/reviewer.yml`.
    Unconfigured,
    /// Reviewer could not run or returned an invalid verdict; caller fails closed to Ask.
    Failed {
        reason: String,
        agent: Option<String>,
        model: Option<String>,
        source: Option<config::Source>,
    },
}

/// Inputs gathered from the native gate for one eligible shell command.
pub(crate) struct Request<'a> {
    pub(crate) project_root: &'a Path,
    pub(crate) cwd: &'a Path,
    pub(crate) shell_source: &'a str,
    pub(crate) shell_analysis: &'a Value,
    pub(crate) access_paths: &'a crate::configuration::AccessPaths,
    pub(crate) working_files: Option<&'a crate::location::WorkingFiles>,
}

/// Run single-turn, no-tools pre-evaluation for a shell request whose policy
/// evaluation deferred to `agent_review`.
pub(crate) fn evaluate(request: &Request<'_>) -> Evaluation {
    if std::env::var_os(RECURSION_ENV).is_some() {
        return Evaluation::Failed {
            reason: "nested Shield agent review is disabled".into(),
            agent: None,
            model: None,
            source: None,
        };
    }
    let effective = match config::effective(Some(request.project_root)) {
        Ok(Some(effective)) => effective,
        Ok(None) => return Evaluation::Unconfigured,
        Err(error) => {
            return Evaluation::Failed {
                reason: format!("reviewer configuration is invalid: {error}"),
                agent: None,
                model: None,
                source: None,
            };
        }
    };
    let Some(executable) = config::resolve_executable(&effective.reviewer) else {
        let missing = effective
            .reviewer
            .executable
            .as_deref()
            .unwrap_or(effective.reviewer.agent.as_str());
        return Evaluation::Failed {
            reason: format!(
                "configured reviewer `{}` was not found (`{missing}`)",
                effective.reviewer.agent
            ),
            agent: Some(effective.reviewer.agent),
            model: effective.reviewer.model,
            source: Some(effective.source),
        };
    };
    let gathered = context::gather(request);
    let files_inspected: Vec<String> = gathered
        .files
        .iter()
        .filter(|file| matches!(file.status, context::FileStatus::Read { .. }))
        .map(|file| file.display_path.clone())
        .collect();
    let user_prompt = prompt::render_user_prompt(&gathered);
    let started = Instant::now();
    let raw = match invoke::run(
        &effective.reviewer,
        &executable,
        prompt::SYSTEM_PROMPT,
        &user_prompt,
    ) {
        Ok(raw) => raw,
        Err(reason) => {
            return Evaluation::Failed {
                reason,
                agent: Some(effective.reviewer.agent),
                model: effective.reviewer.model,
                source: Some(effective.source),
            };
        }
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    match prompt::parse_verdict(&effective.reviewer.agent, &raw) {
        Ok(verdict) => Evaluation::Decided(Outcome {
            verdict,
            agent: effective.reviewer.agent,
            model: effective.reviewer.model,
            source: effective.source,
            duration_ms,
            files_inspected,
        }),
        Err(reason) => Evaluation::Failed {
            reason,
            agent: Some(effective.reviewer.agent),
            model: effective.reviewer.model,
            source: Some(effective.source),
        },
    }
}
