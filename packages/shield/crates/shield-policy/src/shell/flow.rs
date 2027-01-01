//! Conservative control-flow traversal, scope joins and bounded loop evaluation.
use super::structure::Node;
use super::{
    Analysis, BraceExpansion, Coverage, Data, Decision, Dialect, Error, LiteralLaunch, Operation,
    State, bindings, control, may_change_files, only_reads, positional_words, redirection,
    structure, taint,
};

impl Analysis<'_> {
    pub(super) fn visit(
        &mut self,
        node: &Node,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        if matches!(node, Node::Command { .. } | Node::Redirected { .. })
            && !state.cwd_unknown
            && state.cwd_paths.len() > 1
        {
            let unlikely = if only_reads(node, state) {
                state.take_unlikely_folders()
            } else {
                super::cwd::Set::default()
            };
            let mut joined: Option<State> = None;
            let mut decision = Decision::Allow;
            for directory in &state.cwd_paths {
                let mut branch = state.clone();
                branch.cwd_paths = vec![directory.clone()];
                let others = state
                    .cwd_paths
                    .iter()
                    .filter(|other| other.physical != directory.physical)
                    .map(|other| other.physical.clone().into())
                    .collect();
                let enclosing = std::mem::replace(&mut self.other_folders, others);
                let start = self.operations.len();
                let visited = self.visit(node, &mut branch, depth);
                self.other_folders = enclosing;
                if directory.after_failed_cd {
                    for operation in &mut self.operations[start..] {
                        operation.after_failed_cd = true;
                    }
                }
                decision = decision.max(visited?);
                if let Some(joined) = &mut joined {
                    joined.join(&branch);
                } else {
                    joined = Some(branch);
                }
            }
            if let Some(joined) = joined {
                *state = joined;
            }
            state.restore_folders(&unlikely);
            return Ok(decision);
        }
        let previous = self.context.cwd.clone();
        if !state.cwd_unknown
            && let [directory] = state.cwd_paths.as_slice()
        {
            self.context.cwd.clone_from(&directory.physical);
        }
        let result = self.visit_inner(node, state, depth);
        self.context.cwd = previous;
        result
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one exhaustive AST dispatch preserves ordered status endpoints and isolated versus shared cwd effects"
    )]
    fn visit_inner(
        &mut self,
        node: &Node,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        (self.checkpoint)()?;
        if depth > 32 {
            return Err(Error::Limit);
        }
        if state.stopped {
            let previous = self.suppressed;
            self.suppressed = true;
            let mut isolated = state.clone();
            isolated.stopped = false;
            let result = self.visit(node, &mut isolated, depth + 1);
            self.suppressed = previous;
            return result;
        }
        if !matches!(
            node,
            Node::Sequence { .. }
                | Node::Binary { .. }
                | Node::Group { .. }
                | Node::Decorated { .. }
                | Node::Redirected { .. }
        ) {
            state.command_outcomes();
        }
        match node {
            Node::Opaque { span } => {
                self.complete = false;
                state.brace_expansion = BraceExpansion::Unknown;
                state.unknown_cwd(false);
                state.filesystem_mutation();
                state.command_outcomes();
                state.environment_unknown = true;
                state.variables.clear();
                state.defined_functions.clear();
                self.record(
                    Operation::new(Coverage::Opaque, Decision::Ask, Data::Empty {}).at(*span),
                )?;
                Ok(Decision::Ask)
            }
            Node::Command {
                span,
                words,
                redirections,
            } => {
                let start = self.operations.len();
                let before = state.directories();
                let decision = if matches!(self.dialect, Dialect::Powershell | Dialect::Cmd) {
                    // The PowerShell parser admits only a whole native command
                    // with resolved arguments and no parent-shell effects. Do
                    // not reinterpret its quoting as POSIX expansion/bindings.
                    let words = words
                        .iter()
                        .map(|word| word.literal.clone())
                        .collect::<Option<Vec<_>>>()
                        .ok_or(Error::Contract("unresolved PowerShell native argument"))?;
                    self.literal_command(*span, &words, state, depth, LiteralLaunch::default())?
                } else {
                    let downloaded = state.stdin_download;
                    if !matches!(
                        redirection::analyze(redirections).stdin,
                        redirection::Target::Inherited { descriptor: 0 }
                    ) {
                        state.stdin_download = None;
                    }
                    let decision = self.simple_command(*span, words, redirections, state, depth)?;
                    state.stdin_download = downloaded;
                    decision
                };
                self.discard_saved_output(node, start);
                if !redirections.is_empty() {
                    state.include_failure(&before);
                }
                Ok(decision)
            }
            Node::Sequence { children } => {
                if children.is_empty() {
                    state.command_outcomes();
                }
                let mut decision = Decision::Allow;
                for child in children {
                    decision = decision.max(self.visit(child, state, depth + 1)?);
                }
                Ok(decision)
            }
            Node::Group { subshell, body } => {
                if *subshell {
                    let mut isolated = state.clone();
                    let decision = self.isolated(body, &mut isolated, depth + 1)?;
                    state.subshell_effects(&isolated);
                    state.command_outcomes();
                    Ok(decision)
                } else {
                    self.visit(body, state, depth + 1)
                }
            }
            Node::Background { body } => self.background(body, state, depth),
            Node::Decorated { operator, body } if operator == "!" => {
                let decision = self.visit(body, state, depth + 1)?;
                std::mem::swap(&mut state.cwd_success, &mut state.cwd_failure);
                state.expect_failed_cd();
                Ok(decision)
            }
            Node::Decorated { operator, body } if operator.starts_with("coproc") => {
                // The command still runs; its pipes, NAME array and PID
                // variable are not modeled.
                self.complete = false;
                let mut launch = state.clone();
                launch.filesystem_mutation();
                let decision = self.isolated(body, &mut launch, depth + 1)?;
                state.filesystem_mutation();
                state.command_outcomes();
                state.variables.clear();
                state.environment_unknown = true;
                self.record(Operation::new(
                    Coverage::Coprocess,
                    Decision::Ask,
                    Data::Operator {
                        operator: operator.clone(),
                    },
                ))?;
                Ok(decision.max(Decision::Ask))
            }
            Node::Decorated { body, .. } => self.visit(body, state, depth + 1),
            Node::Redirected { body, redirections } => {
                let before = state.directories();
                let start = self.operations.len();
                let redirects = self.redirections(redirections, &[], state, depth)?;
                let inherited = state.stdin_download;
                state.stdin_download = self.redirected_download(redirections, inherited);
                let decision = self.visit(body, state, depth + 1)?;
                state.stdin_download = inherited;
                self.discard_saved_output(node, start);
                state.include_failure(&before);
                Ok(redirects.max(decision))
            }
            Node::Binary {
                operator,
                left,
                right,
            } => self.binary(operator, left, right, state, depth),
            Node::Conditional { condition, yes, no } => {
                let a = self.visit(condition, state, depth + 1)?;
                let mut yes_state = state.outcome(true);
                let mut no_state = state.outcome(false);
                no_state.expect_failed_cd();
                let b = self.visit(yes, &mut yes_state, depth + 1)?;
                let c = if let Some(no) = no {
                    self.visit(no, &mut no_state, depth + 1)?
                } else {
                    Decision::Allow
                };
                yes_state.join(&no_state);
                *state = yes_state;
                Ok(a.max(b).max(c))
            }
            Node::Loop {
                condition, body, ..
            } => self.conditional_loop(condition, body, state, depth),
            Node::Function { name, body } => self.define_function(name, body, state),
            Node::For { .. } => self.for_values(node, state, depth),
            Node::ArithmeticLoop {
                header: values,
                body,
            } => self.arithmetic_loop(values, body, state, depth),
            Node::Case { subject, arms } => self.case(subject, arms, state, depth),
            Node::Expression { syntax, words } => self.expression(syntax, words, state, depth),
        }
    }

    /// A pipeline runs both sides isolated; a list joins the right side's state.
    fn binary(
        &mut self,
        operator: &str,
        left: &Node,
        right: &Node,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        if matches!(operator, "|" | "|&") {
            return self.pipeline(operator, left, right, state, depth);
        }
        let a = self.visit(left, state, depth + 1)?;
        let success = operator == "&&";
        let skipped = state.outcome(!success);
        let mut branch = state.outcome(success);
        if !success {
            branch.expect_failed_cd();
        }
        let b = self.visit(right, &mut branch, depth + 1)?;
        let mut combined = skipped.clone();
        combined.join(&branch);
        combined.cwd_success = if success {
            branch.cwd_success.clone()
        } else {
            let mut directories = skipped.directories();
            directories.join(&branch.outcome(true).directories());
            Some(directories)
        };
        combined.cwd_failure = if success {
            let mut directories = skipped.directories();
            directories.join(&branch.outcome(false).directories());
            Some(directories)
        } else {
            branch.cwd_failure.clone()
        };
        *state = combined;
        Ok(a.max(b))
    }

    fn pipeline(
        &mut self,
        operator: &str,
        left: &Node,
        right: &Node,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        // The sides run at the same time, so a change by one makes what the
        // other observes uncertain. Visiting each side applies its own
        // changes, as it does outside a pipeline.
        let left_changes = may_change_files(left, state);
        let right_changes = may_change_files(right, state);
        let left_env_program = super::state::may_run_env_program(left, state);
        let right_env_program = super::state::may_run_env_program(right, state);
        let left_stage = left_changes
            .then(|| super::state::changing_stage(left))
            .flatten();
        let right_stage = right_changes
            .then(|| super::state::changing_stage(right))
            .flatten();
        let mut lhs = state.clone();
        if right_changes {
            lhs.sibling_mutation(right_stage);
        }
        if right_env_program {
            lhs.env_program_ran = true;
        }
        let mut rhs = state.clone();
        if left_changes {
            rhs.sibling_mutation(left_stage);
        }
        if left_env_program {
            rhs.env_program_ran = true;
        }
        // Only a simple command directly after the pipe is known
        // to read it; groups and subshells are not modeled.
        let start = self.operations.len();
        let a = self.isolated(left, &mut lhs, depth + 1)?;
        rhs.stdin = if matches!(right, Node::Command { .. }) {
            if self.verified_git_fast_export(operator, left, start, a, &lhs) {
                crate::location::StdinSource::GitFastExport
            } else {
                crate::location::StdinSource::Pipe
            }
        } else {
            crate::location::StdinSource::Unverified
        };
        rhs.stdin_download = self.downloaded(operator, left, start);
        let b = self.isolated(right, &mut rhs, depth + 1)?;
        rhs.stdin_download = state.stdin_download;
        self.discard_saved_output(right, start);
        if rhs.stopped && self.dialect == Dialect::Bash {
            state.variables.clear();
            state.environment_unknown = true;
        }
        // Bash lastpipe may propagate the last command's state. The
        // filesystem uncertainty carries over even if that command stopped.
        let changes =
            left_changes || right_changes || lhs.filesystem_unknown && !state.filesystem_unknown;
        // Once the pipeline finishes, concurrent stage causes become
        // earlier-command causes for commands that follow. Record any
        // named pipeline blocker before joining `rhs`, whose sibling
        // mutation may be `Unknown` for compound left stages.
        lhs.file_change_cause = lhs
            .file_change_cause
            .map(crate::location::FileChangeCause::finished);
        lhs.links_cause = lhs
            .links_cause
            .map(crate::location::FileChangeCause::finished);
        rhs.file_change_cause = rhs
            .file_change_cause
            .map(crate::location::FileChangeCause::finished);
        rhs.links_cause = rhs
            .links_cause
            .map(crate::location::FileChangeCause::finished);
        if changes {
            let blocker = left_stage
                .or(right_stage)
                .or_else(|| {
                    lhs.file_change_cause
                        .as_ref()
                        .and_then(crate::location::FileChangeCause::program)
                })
                .or_else(|| {
                    rhs.file_change_cause
                        .as_ref()
                        .and_then(crate::location::FileChangeCause::program)
                })
                .map(str::to_owned);
            state.filesystem_mutation_by(blocker.as_deref());
        }
        state.env_program_ran |= lhs.env_program_ran;
        state.join(&rhs);
        state.command_outcomes();
        Ok(a.max(b))
    }

    fn background(
        &mut self,
        body: &Node,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        let launch = self.operations.len();
        let blocker = super::state::changing_command(body);
        let mut launch_state = state.clone();
        launch_state.filesystem_mutation_by(blocker);
        let decision = self.isolated(body, &mut launch_state, depth + 1)?;
        state.filesystem_mutation_by(blocker);
        state.command_outcomes();
        state.variables.remove("!");
        if let Node::Command { span, .. } = body {
            let job = super::provenance::Job {
                source_unit: self.source_unit,
                span: *span,
                launch,
            };
            state
                .variables
                .insert("!".into(), super::provenance::Binding::BackgroundJob(job));
            self.record(
                Operation::new(
                    Coverage::BackgroundJob,
                    Decision::Allow,
                    Data::Background { origin: job },
                )
                .at(*span),
            )?;
        }
        Ok(decision)
    }

    pub(super) fn conditional_loop(
        &mut self,
        condition: &Node,
        body: &Node,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        let mut branch = state.clone();
        self.frames.push(control::Frame::new(control::Kind::Loop));
        taint(condition, &mut branch);
        taint(body, &mut branch);
        let a = self.visit(condition, &mut branch, depth + 1)?;
        // The condition can end the loop before the body runs. Its effects
        // remain even when every path through the body exits.
        let condition_exit = branch.clone();
        let b = self.visit(body, &mut branch, depth + 1)?;
        let frame = self
            .frames
            .pop()
            .ok_or(Error::Contract("loop frame missing"))?;
        frame.merge(&mut branch);
        state.join(&condition_exit);
        state.join(&branch);
        Ok(a.max(b))
    }

    pub(super) fn isolated(
        &mut self,
        node: &Node,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        state.variables.remove("!");
        self.frames
            .push(control::Frame::new(control::Kind::Process));
        let result = self.visit(node, state, depth);
        // A path that exits ends only this process. The files it changed
        // outlive it, unlike its variables and directory.
        if let Some(frame) = self.frames.pop() {
            for exit in frame.exit_states() {
                state.subshell_effects(exit);
            }
        }
        result
    }

    pub(super) fn arithmetic_loop(
        &mut self,
        values: &[structure::Word],
        body: &Node,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        self.complete = false;
        let expansions = self.expansions(values, state, depth)?;
        let mut branch = state.clone();
        self.frames.push(control::Frame::new(control::Kind::Loop));
        branch.environment_unknown = true;
        branch.variables.clear();
        taint(body, &mut branch);
        let decision = self.visit(body, &mut branch, depth + 1)?;
        let frame = self
            .frames
            .pop()
            .ok_or(Error::Contract("loop frame missing"))?;
        frame.merge(&mut branch);
        state.join(&branch);
        Ok(decision.max(expansions).max(Decision::Ask))
    }

    pub(super) fn for_values(
        &mut self,
        node: &Node,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        let Node::For {
            variable,
            values,
            implicit_positionals,
            keyword,
            body,
        } = node
        else {
            return Err(Error::Contract("loop binding node required"));
        };
        self.complete = false;
        let expansions = self.expansions(values, state, depth)?;
        let resolved = positional_words(values, state, self.dialect, self.checkpoint)?;
        // The shell lists a wildcard's files once, before the first pass. Bash
        // and zsh, which agents may use for either, list different ones for `**/`.
        if keyword == "for"
            && self.wildcard_loops
            && !resolved
                .iter()
                .any(|word| super::glob::pattern(word).is_some_and(|word| word.contains("**/")))
            && let Some(files) = self.pathnames(&resolved, false, state)?
            && files.iter().all(|word| word.literal.is_some())
        {
            let files = files.into_iter().map(|word| word.literal).collect();
            if let Some(decision) = self.file_passes(variable, files, body, state, depth)? {
                return Ok(decision.max(expansions));
            }
        }
        let mut candidates: Vec<_> = if *implicit_positionals {
            state.positionals.clone().unwrap_or_else(|| vec![None])
        } else {
            resolved.iter().map(|word| word.literal.clone()).collect()
        };
        if keyword == "select" && !candidates.is_empty() {
            // Invalid selections leave the selected variable empty; EOF may
            // skip the body. Never simulate user interaction or infinite loops.
            candidates.push(Some(String::new()));
        }
        if keyword == "for" && candidates.iter().all(Option::is_some) {
            return self
                .finite_loop(variable, candidates, body, state, depth)
                .map(|decision| decision.max(expansions));
        }
        let input = state.clone();
        let mut decision = Decision::Ask;
        for value in candidates {
            let mut branch = input.clone();
            self.frames.push(control::Frame::new(control::Kind::Loop));
            branch.environment_unknown = true;
            taint(body, &mut branch);
            if let Some(value) = value.filter(|_| !bindings::dynamic_variable(variable)) {
                branch.variables.insert(variable.into(), value.into());
            } else {
                branch.variables.remove(variable);
            }
            decision = decision.max(self.visit(body, &mut branch, depth + 1)?);
            let frame = self
                .frames
                .pop()
                .ok_or(Error::Contract("loop frame missing"))?;
            frame.merge(&mut branch);
            state.join(&branch);
        }
        Ok(decision.max(expansions))
    }

    /// Check `body` once per file and keep the result when it leaves at least
    /// half of each budget to the rest of the request. Otherwise undo it, so a
    /// loop over many files stays unresolved instead of refusing the request.
    /// Later wildcard loops then stay unresolved too, which bounds the work.
    fn file_passes(
        &mut self,
        variable: &str,
        files: Vec<Option<String>>,
        body: &Node,
        state: &mut State,
        depth: usize,
    ) -> Result<Option<Decision>, Error> {
        let before = Snapshot::take(self);
        let limit = self.operation_limit;
        self.operation_limit = half(before.operations, limit);
        let mut after = state.clone();
        let result = self.finite_loop(variable, files, body, &mut after, depth);
        self.operation_limit = limit;
        match result {
            Ok(decision)
                if self.nested_bytes <= half(before.nested_bytes, super::MAX_NESTED_BYTES)
                    && self.evidence_bytes
                        <= half(before.evidence_bytes, super::budget::MAX_EVIDENCE_BYTES) =>
            {
                *state = after;
                Ok(Some(decision))
            }
            Ok(_) | Err(Error::Limit) => {
                before.restore(self);
                self.wildcard_loops = false;
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn finite_loop(
        &mut self,
        variable: &str,
        values: Vec<Option<String>>,
        body: &Node,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        let mut decision = Decision::Allow;
        let reach = self.binding_reach(variable, state);
        if variable == "PATH" && !values.is_empty() {
            // This binding changes which executable each literal name selects.
            // Keep inspecting the body, but do not treat the binding as inert.
            decision = Decision::Ask;
            self.record(Operation::new(
                Coverage::LoopExecutionSetting,
                Decision::Ask,
                Data::Variable {
                    variable: variable.into(),
                },
            ))?;
        } else if !values.is_empty() && matches!(reach, bindings::Reach::Programs) {
            // Like a plain assignment, a binding of an exported name reaches
            // every command launched in or after the loop, such as HOME
            // selecting a client's configuration file.
            decision = Decision::Ask;
            self.record(Operation::new(
                Coverage::ShellAssignment,
                Decision::Ask,
                Data::Variable {
                    variable: variable.into(),
                },
            ))?;
        }
        let mut breaks = Vec::new();
        for value in values {
            self.frames.push(control::Frame::new(control::Kind::Loop));
            let result = if state.stopped {
                let mut isolated = state.clone();
                bindings::loop_value(variable, value, &mut isolated);
                self.visit(body, &mut isolated, depth + 1)
            } else {
                state.environment_unknown |= reach != bindings::Reach::Shell;
                bindings::loop_value(variable, value, state);
                self.visit(body, state, depth + 1)
            };
            let frame = self
                .frames
                .pop()
                .ok_or(Error::Contract("loop frame missing"))?;
            decision = decision.max(result?);
            breaks.extend(frame.iteration(state));
        }
        for exit in breaks {
            state.join(&exit);
        }
        Ok(decision)
    }

    pub(super) fn expression(
        &mut self,
        syntax: &str,
        words: &[structure::Word],
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        self.complete = false;
        state.environment_unknown = true;
        state.variables.clear();
        let decision = self.expansions(words, state, depth)?.max(Decision::Ask);
        self.record(Operation::new(
            Coverage::OpaqueExpression,
            decision,
            Data::Expression {
                syntax: syntax.into(),
                words: words.to_vec(),
                rewrite: super::expansion::unresolved_word(words, |word| word.literal.is_none()),
            },
        ))?;
        Ok(decision)
    }

    pub(super) fn case(
        &mut self,
        subject: &structure::Word,
        arms: &[structure::CaseArm],
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        self.complete = false;
        let mut decision = self
            .expansions(std::slice::from_ref(subject), state, depth)?
            .max(Decision::Ask);
        let input = state.clone();
        let mut fallthrough = None;
        for arm in arms {
            let mut branch = input.clone();
            if let Some(previous) = &fallthrough {
                branch.join(previous);
            }
            decision = decision.max(self.expansions(&arm.patterns, &mut branch, depth)?);
            decision = decision.max(self.visit(&arm.body, &mut branch, depth + 1)?);
            state.join(&branch);
            fallthrough = matches!(arm.terminator.as_str(), ";&" | ";;&").then_some(branch);
        }
        Ok(decision)
    }

    /// Whether `left` is an allowed, bounded local `git fast-export` producer
    /// whose stdout reaches the right stage of a plain `|` pipe without
    /// redirection tampering or Git environment overrides.
    fn verified_git_fast_export(
        &self,
        operator: &str,
        left: &Node,
        start: usize,
        decision: Decision,
        lhs: &State,
    ) -> bool {
        if operator != "|" || decision != Decision::Allow || lhs.environment_unknown {
            return false;
        }
        let Node::Command {
            words,
            redirections,
            ..
        } = left
        else {
            return false;
        };
        if words.is_empty()
            || super::assignment(&words[0].raw)
            || !super::redirection::discards_stderr_only(redirections)
        {
            return false;
        }
        let Some(literals) = words
            .iter()
            .map(|word| word.literal.clone())
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        let mut literal_ops = 0usize;
        for operation in &self.operations[start..] {
            if operation.decision != Decision::Allow {
                return false;
            }
            match operation.coverage {
                Coverage::LiteralArgv => literal_ops += 1,
                Coverage::DescriptorFlow | Coverage::NullDeviceRedirection => {}
                _ => return false,
            }
        }
        if literal_ops != 1 {
            return false;
        }
        let nonempty = self
            .working_files
            .and_then(|scope| scope.nonempty_environment.as_deref());
        if !crate::effects::git_env_clean(self.clients.reported, nonempty) {
            return false;
        }
        crate::effects::is_verified_fast_export_producer(&literals)
    }
}

/// The use of a budget that leaves half of what `used` left.
fn half(used: usize, limit: usize) -> usize {
    used + limit.saturating_sub(used) / 2
}

/// What one part of an analysis adds to it, so that part can be undone.
#[expect(
    clippy::struct_excessive_bools,
    reason = "copies the analysis's independent flags"
)]
struct Snapshot {
    operations: usize,
    source_units: usize,
    source_unit: usize,
    evidence_bytes: usize,
    nested_bytes: usize,
    exit_bytes: usize,
    complete: bool,
    unrecorded_ask: bool,
    suppressed: bool,
    trusted_launch_script: bool,
    dialect: Dialect,
    cwd: String,
    frames: Vec<control::Frame>,
}

impl Snapshot {
    fn take(analysis: &Analysis<'_>) -> Self {
        Self {
            operations: analysis.operations.len(),
            source_units: analysis.source_units.len(),
            source_unit: analysis.source_unit,
            evidence_bytes: analysis.evidence_bytes,
            nested_bytes: analysis.nested_bytes,
            exit_bytes: analysis.exit_bytes,
            complete: analysis.complete,
            unrecorded_ask: analysis.unrecorded_ask,
            suppressed: analysis.suppressed,
            trusted_launch_script: analysis.trusted_launch_script,
            dialect: analysis.dialect,
            cwd: analysis.context.cwd.clone(),
            frames: analysis.frames.clone(),
        }
    }

    fn restore(self, analysis: &mut Analysis<'_>) {
        analysis.operations.truncate(self.operations);
        analysis.source_units.truncate(self.source_units);
        analysis.source_unit = self.source_unit;
        analysis.evidence_bytes = self.evidence_bytes;
        analysis.nested_bytes = self.nested_bytes;
        analysis.exit_bytes = self.exit_bytes;
        analysis.complete = self.complete;
        analysis.unrecorded_ask = self.unrecorded_ask;
        analysis.suppressed = self.suppressed;
        analysis.trusted_launch_script = self.trusted_launch_script;
        analysis.dialect = self.dialect;
        analysis.context.cwd = self.cwd;
        analysis.frames = self.frames;
    }
}
