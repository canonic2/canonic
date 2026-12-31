//! Preflight for a bounded physical walk that hands regular files to wc.

use super::{
    Analysis, CandidateEvaluation, Coverage, Data, Decision, Dialect, Error, Gaps, Invocation,
    LiteralLaunch, Operation, ReportFacts, Request, RootArgv, State, structure::Span,
};
use std::path::Path;

#[cfg(all(test, unix))]
mod tests;

pub(super) fn is_find(executable: &str) -> bool {
    executable.rsplit('/').next() == Some("find")
}

pub(super) fn launches<'a>(executable: &str, arguments: impl Iterator<Item = &'a str>) -> bool {
    is_find(executable) && crate::location::find_launch_action(arguments)
}

impl Analysis<'_> {
    pub(super) fn find_exec(
        &mut self,
        span: Span,
        request: Request,
        state: &mut State,
    ) -> Result<Decision, Error> {
        // Discovered argv is ineligible for grants based on submitted words.
        self.complete = false;
        state.command_outcomes();
        let launch = LiteralLaunch::default();
        let (mut outer, _) = self.contextual_evaluation(&request, state, &launch)?;
        if outer.decision == Decision::Deny {
            return self.find_operation(span, request, outer, "literal-argv");
        }
        let Some((start, program)) = self.find_exec_shape(span, &request, state) else {
            return self.unvalidated_find_exec(span);
        };
        let walk = Request {
            arguments: [start, "-type", "f", "-print"].map(str::to_owned).into(),
            ..request.clone()
        };
        let walk_policy = self.contextual_argv(&walk, state, &launch)?;
        let walk_unmatched = walk_policy.fallback_only_ask();
        let walk_decision = self.find_operation(span, walk, walk_policy, "find-exec-walk")?;
        if walk_decision == Decision::Deny {
            return Ok(Decision::Deny);
        }
        if walk_unmatched {
            return self.unvalidated_find_exec(span);
        }
        let Some(files) = crate::location::find::regular_files(
            Path::new(&request.project),
            Path::new(&request.cwd),
            start,
            self.working_files,
            self.checkpoint,
        )?
        else {
            return self.unvalidated_find_exec(span);
        };
        let child = Request {
            executable: program.into(),
            arguments: std::iter::once("-l".into()).chain(files).collect(),
            ..request.clone()
        };
        if child.validate().is_err() {
            return self.unvalidated_find_exec(span);
        }
        let child_policy = self.contextual_argv(&child, state, &launch)?;
        let checked = (child.arguments.len() == 2
            || self
                .evaluator
                .find_batch_invariant(&child.executable, self.checkpoint)?)
            && !child_policy.fallback_only_ask();
        let child_decision = self.find_operation(span, child, child_policy, "find-exec-child")?;
        if child_decision == Decision::Deny {
            return Ok(Decision::Deny);
        }
        if !checked {
            return self.unvalidated_find_exec(span);
        }
        outer.yield_stock_find_launch_review();
        if outer.fallback_only_ask() {
            return self.unvalidated_find_exec(span);
        }
        let outer_decision = self.find_operation(span, request, outer, "literal-argv")?;
        Ok(outer_decision.max(walk_decision).max(child_decision))
    }

    fn find_exec_shape<'a>(
        &self,
        span: Span,
        request: &'a Request,
        state: &State,
    ) -> Option<(&'a str, &'a str)> {
        if !cfg!(unix)
            || !matches!(self.dialect, Dialect::Bash | Dialect::Posix)
            || self.root_argv != Some(RootArgv::StandaloneLiteral(span))
            || self.source_unit != 0
            || state.cwd_unknown
            || state.environment_unknown
            || state.filesystem_unknown
            || self
                .working_files
                .is_some_and(|scope| scope.filesystem_unknown)
            || !matches!(
                request.executable.as_str(),
                "find" | "/usr/bin/find" | "/bin/find"
            )
        {
            return None;
        }
        let args: Vec<_> = request.arguments.iter().map(String::as_str).collect();
        let [
            start,
            "-type",
            "f",
            "-exec",
            program @ ("wc" | "/usr/bin/wc" | "/bin/wc"),
            "-l",
            "{}",
            "+",
        ] = args.as_slice()
        else {
            return None;
        };
        // A starting path and every path emitted below it must be a file
        // operand, never an option or a find expression token.
        if start.starts_with('-')
            || ["!", "(", ")", ","].contains(start)
            || start
                .strip_prefix('/')
                .unwrap_or(start)
                .split('/')
                .any(|part| part.is_empty() || part == "..")
        {
            return None;
        }
        Some((start, program))
    }

    fn find_operation(
        &mut self,
        span: Span,
        request: Request,
        evaluation: CandidateEvaluation,
        model: &'static str,
    ) -> Result<Decision, Error> {
        let decision = evaluation.decision;
        self.record(
            Operation::new(
                Coverage::LiteralArgv,
                decision,
                Data::Invocation {
                    request,
                    evaluation: Box::new(evaluation),
                    detail: Box::new(Invocation::Literal {
                        uncovered_code_variables: Vec::new(),
                        interpreter_needs_review: false,
                        agent_review: false,
                        gaps: Gaps::default(),
                        effects: None,
                        evaluation_model: model,
                        context: ReportFacts::cwd(true).environment(true),
                        policy_request: None,
                        transition: None,
                        stdin: None,
                    }),
                },
            )
            .at(span),
        )?;
        Ok(decision)
    }

    fn unvalidated_find_exec(&mut self, span: Span) -> Result<Decision, Error> {
        self.record(
            Operation::new(
                Coverage::UnvalidatedFindExec,
                Decision::Deny,
                Data::Empty {},
            )
            .at(span),
        )?;
        Ok(Decision::Deny)
    }
}
