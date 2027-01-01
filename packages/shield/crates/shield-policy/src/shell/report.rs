//! Typed raw shell evidence. JSON is only a compatibility/display boundary.
use super::{Dialect, download::Download, provenance, redirection, structure};
use crate::{
    configuration::CandidateEvaluation,
    effects, http_client,
    policy::{Decision, Request, resolution::normalized::Input},
};
use serde::{Serialize, ser::SerializeStruct};
mod projection;

pub(crate) struct Report {
    pub(crate) decision: Decision,
    pub(crate) dialect: Dialect,
    pub(crate) dialect_version: Option<String>,
    pub(crate) source: String,
    pub(crate) operations: Vec<Operation>,
    pub(crate) source_units: Vec<SourceUnit>,
    pub(crate) policy_revision: String,
    pub(crate) coverage: ReportCoverage,
    pub(super) structure: structure::Node,
    pub(super) native: bool,
    unsupported: bool,
    sensitive_units: Vec<bool>,
    complete_except_interpreter_review: bool,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ReportCoverage {
    SingleLiteralInvocation,
    StructuredLiteralOperations,
    Partial,
}
impl Report {
    #[expect(
        clippy::too_many_arguments,
        reason = "collects the existing bounded analysis products without a JSON intermediate"
    )]
    pub(super) fn new(
        decision: Decision,
        dialect: Dialect,
        dialect_version: Option<&str>,
        source: &str,
        mut operations: Vec<Operation>,
        mut source_units: Vec<SourceUnit>,
        policy_revision: &str,
        mut structure: structure::Node,
        complete: bool,
        unrecorded_ask: bool,
        native: bool,
        checkpoint: &dyn Fn() -> Result<(), crate::policy::Error>,
    ) -> Result<Self, crate::policy::Error> {
        let sensitive_units = mark_private_evidence(
            &mut structure,
            &mut source_units,
            &mut operations,
            checkpoint,
        )?;
        let coverage = if !complete
            || operations
                .iter()
                .any(|op| op.interpreter_needs_review() || op.agent_review())
        {
            ReportCoverage::Partial
        } else if matches!(structure, structure::Node::Command { .. })
            && !operations.iter().any(|op| {
                op.coverage.literal_environment()
                    || matches!(
                        op.coverage,
                        Coverage::ComparedOutput
                            | Coverage::UnknownSearchPattern
                            | Coverage::ShellAssignment
                    )
            })
        {
            ReportCoverage::SingleLiteralInvocation
        } else {
            ReportCoverage::StructuredLiteralOperations
        };
        Ok(Self {
            decision,
            dialect,
            dialect_version: dialect_version.map(str::to_owned),
            source: source.into(),
            operations,
            source_units,
            policy_revision: policy_revision.into(),
            coverage,
            structure,
            native,
            unsupported: false,
            sensitive_units,
            complete_except_interpreter_review: complete && !unrecorded_ask,
        })
    }
    pub(crate) fn supported(&self) -> bool {
        match self.dialect {
            Dialect::Bash | Dialect::Posix => true,
            Dialect::Powershell | Dialect::Cmd => {
                self.native && self.coverage != ReportCoverage::Partial
            }
            Dialect::Unsupported => false,
        }
    }
    /// Whether running downloaded code is the only thing this analysis refuses.
    pub(crate) fn refuses_only_downloads(&self) -> bool {
        self.decision == Decision::Deny
            && self.operations.iter().all(|operation| {
                operation.decision != Decision::Deny
                    || operation.coverage == Coverage::DownloadedCode
            })
    }
    pub(crate) fn mark_unsupported(&mut self) {
        self.unsupported = true;
    }
    pub(crate) fn allows_literal_invocation(&self) -> bool {
        self.decision == Decision::Allow && self.coverage == ReportCoverage::SingleLiteralInvocation
    }
    pub(crate) fn separate_interpreter(&self, cwd: &str) -> Option<&str> {
        use structure::Node;

        // Follow only list and conditional-list boundaries. A pipe, redirect,
        // wrapper or nested script can change what the extracted command does.
        fn is_list_command(node: &Node, target: structure::Span) -> bool {
            match node {
                Node::Sequence { children } => {
                    children.iter().any(|child| is_list_command(child, target))
                }
                Node::Binary {
                    operator,
                    left,
                    right,
                } if matches!(operator.as_str(), "&&" | "||") => {
                    is_list_command(left, target) || is_list_command(right, target)
                }
                _ => super::literal_command_span(node) == Some(target),
            }
        }

        if self.decision != Decision::Ask
            || !self.complete_except_interpreter_review
            || !self.supported()
            || self.sensitive_units.first() == Some(&true)
            || !matches!(self.structure, Node::Sequence { .. } | Node::Binary { .. })
            || self.operations.iter().any(|operation| {
                matches!(
                    operation.coverage,
                    Coverage::UnchangedWorkingDirectory
                        | Coverage::ObservedWorkingDirectoryChange
                        | Coverage::MissingWorkingDirectoryChange
                )
            })
        {
            return None;
        }
        let mut unresolved = self
            .operations
            .iter()
            .filter(|op| op.decision != Decision::Allow);
        let operation = unresolved.next()?;
        let Data::Invocation {
            request, detail, ..
        } = &operation.data
        else {
            return None;
        };
        let span = operation.span?;
        if unresolved.next().is_some()
            || operation.source_unit != 0
            || operation.private_input()
            || request.cwd != cwd
            || !matches!(
                detail.as_ref(),
                Invocation::Literal {
                    interpreter_needs_review: true,
                    context: Facts {
                        cwd_known: true,
                        environment_known: Some(true),
                        ..
                    },
                    policy_request: None,
                    ..
                }
            )
            || !is_list_command(&self.structure, span)
        {
            return None;
        }
        self.source.get(span.start..span.end)
    }
    #[cfg(test)]
    pub(crate) fn complete(&self) -> bool {
        !self.unsupported && self.coverage != ReportCoverage::Partial
    }
    /// Only complete source-unit strings with owner-proven credential-bearing
    /// words become echo masks. Individual policy scalar values are not masks.
    pub(crate) fn sensitive_sources(&self) -> Vec<&str> {
        self.source_units
            .iter()
            .zip(&self.sensitive_units)
            .filter_map(|(unit, private)| private.then_some(unit.source.as_str()))
            .collect()
    }
    pub(crate) fn visit_evaluations_mut(
        &mut self,
        mut visitor: impl FnMut(&mut CandidateEvaluation),
    ) {
        for operation in &mut self.operations {
            match &mut operation.data {
                Data::Invocation { evaluation, .. } | Data::File { evaluation, .. } => {
                    visitor(evaluation);
                }
                _ => {}
            }
        }
    }
    pub(crate) fn into_value(self) -> Result<serde_json::Value, crate::policy::Error> {
        serde_json::to_value(self)
            .map_err(|_| crate::policy::Error::Contract("cannot encode shell evidence"))
    }
}

fn mark_private_evidence(
    root: &mut structure::Node,
    units: &mut [SourceUnit],
    operations: &mut [Operation],
    checkpoint: &dyn Fn() -> Result<(), crate::policy::Error>,
) -> Result<Vec<bool>, crate::policy::Error> {
    use structure::evidence;
    evidence::mark(root);
    let mut private = vec![false; units.len()];
    if let Some(root_private) = private.first_mut() {
        *root_private = evidence::opaque(root) || !evidence::spans(root).is_empty();
    }
    for (index, unit) in units.iter_mut().enumerate().skip(1) {
        checkpoint()?;
        if let Some(node) = &mut unit.structure {
            evidence::mark(node);
            private[index] = evidence::opaque(node) || !evidence::spans(node).is_empty();
        }
    }
    // Child source units are appended after their parents. A private child
    // masks its enclosing source span, including escaped/quoted source echoes.
    for index in (1..units.len()).rev() {
        if !private[index] {
            continue;
        }
        checkpoint()?;
        let parent = units[index]
            .parent
            .as_ref()
            .ok_or(crate::policy::Error::Contract(
                "shell source parent missing",
            ))?;
        let (parent_unit, span) = (parent.source_unit, parent.span);
        if parent_unit >= index {
            return Err(crate::policy::Error::Contract(
                "shell source parent invalid",
            ));
        }
        if parent_unit == 0 {
            evidence::mark_span(root, span);
        } else if let Some(node) = &mut units[parent_unit].structure {
            evidence::mark_span(node, span);
        }
        private[parent_unit] = true;
    }
    let private_input = private_descendants(root, units, checkpoint)?;
    for (source, descendant) in private.iter_mut().zip(&private_input) {
        *source |= *descendant;
    }
    let mut spans = Vec::with_capacity(units.len());
    spans.push(evidence::spans(root));
    for unit in units.iter_mut().skip(1) {
        spans.push(
            unit.structure
                .as_mut()
                .map_or_else(Vec::new, evidence::spans),
        );
    }
    for operation in operations {
        checkpoint()?;
        let Some(ranges) = spans.get(operation.source_unit) else {
            return Err(crate::policy::Error::Contract(
                "shell operation source invalid",
            ));
        };
        operation.private_input = private_input[operation.source_unit];
        if operation.private_input {
            match &mut operation.data {
                Data::Invocation { evaluation, .. } | Data::File { evaluation, .. } => {
                    evaluation.mark_private_input();
                }
                _ => {}
            }
        }
        match &mut operation.data {
            Data::Assignments { assignments, .. }
            | Data::Expression {
                words: assignments, ..
            } => {
                for word in assignments {
                    evidence::mark_ranges(word, ranges);
                }
            }
            Data::Redirection { redirection, .. } => {
                evidence::mark_ranges(&mut redirection.target, ranges);
                if let Some(body) = &mut redirection.heredoc {
                    body.private_evidence |= evidence::intersects(body.span, ranges);
                }
            }
            _ => {}
        }
    }
    Ok(private)
}

/// Parent-first source geometry, independent of values or process output.
fn private_descendants(
    root: &mut structure::Node,
    units: &mut [SourceUnit],
    checkpoint: &dyn Fn() -> Result<(), crate::policy::Error>,
) -> Result<Vec<bool>, crate::policy::Error> {
    use structure::evidence;
    let mut private = vec![false; units.len()];
    for index in 1..units.len() {
        checkpoint()?;
        let parent = units[index]
            .parent
            .as_ref()
            .ok_or(crate::policy::Error::Contract(
                "shell source parent missing",
            ))?;
        let (parent_unit, span) = (parent.source_unit, parent.span);
        if parent_unit >= index {
            return Err(crate::policy::Error::Contract(
                "shell source parent invalid",
            ));
        }
        let ranges = if parent_unit == 0 {
            evidence::spans(root)
        } else {
            units[parent_unit]
                .structure
                .as_mut()
                .map_or_else(Vec::new, evidence::spans)
        };
        if private[parent_unit] || evidence::intersects(span, &ranges) {
            private[index] = true;
            let end = units[index].source.len();
            if let Some(node) = &mut units[index].structure {
                evidence::mark_span(node, structure::Span { start: 0, end });
            }
        }
    }
    Ok(private)
}
impl Serialize for Report {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let fields = 15
            + usize::from(self.native && self.coverage != ReportCoverage::Partial)
            + usize::from(self.dialect_version.is_some())
            + if self.unsupported { 2 } else { 0 };
        let mut report = serializer.serialize_struct("ShellReport", fields)?;
        report.serialize_field("schema_version", &2u8)?;
        report.serialize_field("mode", "preview")?;
        report.serialize_field("model", "structured-literal-shell-v2")?;
        report.serialize_field("dialect", &self.dialect)?;
        report.serialize_field("source", &self.source)?;
        report.serialize_field(
            "span",
            &structure::Span {
                start: 0,
                end: self.source.len(),
            },
        )?;
        report.serialize_field("coverage", &self.coverage)?;
        report.serialize_field("decision", &self.decision)?;
        let single = (self.coverage == ReportCoverage::SingleLiteralInvocation)
            .then(|| self.operations.first())
            .flatten();
        report.serialize_field(
            "request",
            &single.and_then(|operation| {
                operation.request().map(|request| {
                    crate::policy::resolution::diagnostics::RequestEvidence::new(
                        request,
                        operation.private_input(),
                    )
                })
            }),
        )?;
        report.serialize_field("evaluation", &single.and_then(Operation::evaluation))?;
        report.serialize_field("structure", &self.structure)?;
        report.serialize_field("operations", &self.operations)?;
        report.serialize_field("source_units", &self.source_units)?;
        report.serialize_field("policy_revision", &self.policy_revision)?;
        report.serialize_field("permission_domain", "literal-argv")?;
        if self.native && self.coverage != ReportCoverage::Partial {
            report.serialize_field("native_coverage", "literal-native-v1")?;
        }
        if let Some(version) = &self.dialect_version {
            report.serialize_field("dialect_version", version)?;
        }
        if self.unsupported {
            report.serialize_field("complete", &false)?;
            report.serialize_field("unknown", "shell dialect analysis is unsupported")?;
        }
        report.end()
    }
}

#[derive(Serialize)]
pub(crate) struct SourceUnit {
    pub(crate) source: String,
    pub(crate) dialect: Dialect,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) dialect_version: Option<String>,
    pub(super) parent: Option<Parent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) structure: Option<structure::Node>,
}
#[derive(Serialize)]
pub(super) struct Parent {
    pub(super) source_unit: usize,
    pub(super) span: structure::Span,
    pub(super) kind: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Coverage {
    AssignmentPrefix,
    CheckedCommandEnvironment,
    /// Literal assignments of variables that do not change what runs; the
    /// launched command is decided on its own.
    LiteralCommandEnvironment,
    /// Literal assignments that include a variable Shield or a pack treats as code.
    CodeEnvironment,
    ShellAssignment,
    ComputedAssignment,
    FunctionDefinition,
    DescriptorFlow,
    InlineInputRedirection,
    NullDeviceRedirection,
    DescriptorDuplication,
    Redirection,
    FileRedirection,
    Opaque,
    FunctionCall,
    RuntimeStatusArguments,
    OpaqueArguments,
    /// A `test` that only compares the quoted output of commands decided on
    /// their own.
    ComparedOutput,
    /// A `grep` whose unknown words can only be the text to search for.
    UnknownSearchPattern,
    /// A variable assigned in the request names the program to run.
    AssignedProgram,
    BackgroundJobKill,
    UnchangedWorkingDirectory,
    ObservedWorkingDirectoryChange,
    /// The folder does not exist, so the `cd` fails unless something creates it.
    MissingWorkingDirectoryChange,
    ResolvedControlTransfer,
    Partial,
    LiteralArgv,
    ControlTransfer,
    IndirectExecution,
    UnvalidatedFindExec,
    /// A shell or interpreter runs downloaded output as it arrives.
    DownloadedCode,
    PossibleBraceExpansion,
    PossibleExpansionMutation,
    Coprocess,
    BackgroundJob,
    LoopExecutionSetting,
    OpaqueExpression,
}

impl Coverage {
    /// Literal launch assignments a native host passes to the command, whose
    /// values still go through protected-path checks.
    pub(crate) fn literal_environment(self) -> bool {
        matches!(
            self,
            Self::CheckedCommandEnvironment
                | Self::LiteralCommandEnvironment
                | Self::CodeEnvironment
        )
    }
}

pub(crate) struct Operation {
    span: Option<structure::Span>,
    pub(crate) coverage: Coverage,
    pub(crate) decision: Decision,
    pub(crate) source_unit: usize,
    pub(crate) cwd: String,
    pub(crate) dialect: Dialect,
    pub(super) data: Data,
    private_input: bool,
    /// The command prints what it downloads where its reader can receive it.
    pub(super) prints_download: bool,
    /// The command is a `cd` whose folder does not exist.
    pub(crate) missing_folder: Option<super::cwd::MissingFolder>,
    /// The check covers the folder the command runs in if an earlier `cd` fails.
    pub(crate) after_failed_cd: bool,
}
impl Operation {
    pub(super) fn new(coverage: Coverage, decision: Decision, data: Data) -> Self {
        let prints_download = matches!(&data, Data::Invocation { request, .. }
        if http_client::prints_download(
            &request.executable,
            &request.arguments.iter().map(String::as_str).collect::<Vec<_>>(),
        ));
        Self {
            span: None,
            coverage,
            decision,
            source_unit: 0,
            cwd: String::new(),
            dialect: Dialect::Unsupported,
            data,
            private_input: false,
            prints_download,
            missing_folder: None,
            after_failed_cd: false,
        }
    }
    /// Replaces what the known arguments alone suggest.
    pub(super) fn printing_download(mut self, prints: bool) -> Self {
        self.prints_download = prints;
        self
    }
    pub(super) fn at(mut self, span: structure::Span) -> Self {
        self.span = Some(span);
        self
    }
    pub(crate) fn span(&self) -> Option<(usize, usize)> {
        self.span.map(|span| (span.start, span.end))
    }
    pub(crate) fn private_input(&self) -> bool {
        self.private_input
    }
    pub(crate) fn has_unresolved_docker_entrypoint(&self) -> bool {
        matches!(&self.data, Data::Indirect { nested } if nested.kind == effects::DOCKER_IMAGE_COMMAND)
    }
    pub(crate) fn request(&self) -> Option<&Request> {
        match &self.data {
            Data::Invocation { request, .. } => Some(request),
            _ => None,
        }
    }
    /// Whether the command prints what it downloads, and whether the web rule
    /// deciding this one fetch trusts the content as code.
    pub(super) fn download(&self) -> Option<Download> {
        let Data::Invocation {
            request,
            evaluation,
            detail,
        } = &self.data
        else {
            return None;
        };
        if !self.prints_download {
            return None;
        }
        let arguments: Vec<_> = request.arguments.iter().map(String::as_str).collect();
        let trusted = matches!(
            detail.as_ref(),
            Invocation::Literal {
                policy_request: Some(policy_request),
                context: Facts { environment_known: Some(true), .. },
                ..
            } if matches!(policy_request.as_ref(), PolicyRequest::Normalized(Input::Web { .. }))
        ) && self.decision == Decision::Allow
            && evaluation.evaluation().allows_trusted_execution()
            && http_client::fetch(&request.executable, &arguments).is_some()
            && http_client::prints_only_body(&arguments);
        Some(if trusted {
            Download::Trusted
        } else {
            Download::Untrusted
        })
    }
    pub(crate) fn evaluation(&self) -> Option<&CandidateEvaluation> {
        match &self.data {
            Data::Invocation { evaluation, .. } | Data::File { evaluation, .. } => Some(evaluation),
            _ => None,
        }
    }
    pub(crate) fn command_environment_ask(&self) -> Option<(&crate::policy::rules::Check, &str)> {
        self.evaluation()?.evaluation().command_environment_ask()
    }
    pub(crate) fn uncovered_code_variables(
        &self,
    ) -> &[crate::policy::rules::code_variables::Match] {
        if let Data::Invocation { detail, .. } = &self.data
            && let Invocation::Literal {
                uncovered_code_variables,
                ..
            } = detail.as_ref()
        {
            return uncovered_code_variables;
        }
        &[]
    }
    /// The decision under a trusted launched program: fallback and review
    /// Asks yield, while explicit Asks and every Deny remain.
    pub(super) fn trusted_launch_decision(&mut self) -> Decision {
        if self.decision != Decision::Ask {
            return self.decision;
        }
        if let Data::Invocation { evaluation, .. } | Data::File { evaluation, .. } = &mut self.data
        {
            if evaluation.decision == Decision::Ask && !evaluation.fallback_only_ask() {
                return Decision::Ask;
            }
            if evaluation.fallback_only_ask() {
                evaluation.allow_checked_fallback(super::TRUSTED_LAUNCH, super::TRUSTED_LAUNCH);
            }
        }
        self.decision = Decision::Allow;
        self.decision
    }
    pub(crate) fn interpreter_needs_review(&self) -> bool {
        matches!(&self.data, Data::Invocation { detail, .. } if matches!(
            detail.as_ref(),
            Invocation::Literal { interpreter_needs_review: true, .. }
        ))
    }
    pub(crate) fn agent_review(&self) -> bool {
        matches!(&self.data, Data::Invocation { detail, .. } if matches!(
            detail.as_ref(),
            Invocation::Literal { agent_review: true, .. }
        ))
    }
    /// What this launch lacks for execution trust or its rule's requirements.
    pub(crate) fn gaps(&self) -> Option<&Gaps> {
        if let Data::Invocation { detail, .. } = &self.data
            && let Invocation::Literal { gaps, .. } = detail.as_ref()
        {
            return Some(gaps);
        }
        None
    }
    /// The assigned variables that change what a program runs.
    pub(crate) fn code_variables(&self) -> &[crate::policy::rules::code_variables::Match] {
        match &self.data {
            Data::Assignments { code_variables, .. } => code_variables,
            _ => &[],
        }
    }
    pub(crate) fn assignment_guidance_from_launch(&self) -> bool {
        matches!(
            self.data,
            Data::Assignments {
                guidance_from_launch: true,
                ..
            }
        )
    }
    /// Whether source and literal argv would quote assignments explained by a launch.
    pub(crate) fn assignment_quotes(&self, operations: &[Self]) -> (bool, bool) {
        let Some(span) = self.span else {
            return (false, false);
        };
        let arguments = self
            .request()
            .map_or(&[][..], |request| request.arguments.as_slice());
        let mut source = false;
        for operation in operations
            .iter()
            .filter(|operation| operation.source_unit == self.source_unit)
        {
            if let Data::Assignments {
                assignments,
                guidance_from_launch: true,
                ..
            } = &operation.data
            {
                for word in assignments
                    .iter()
                    .filter(|word| word.span.start < span.end && span.start < word.span.end)
                {
                    source = true;
                    if word
                        .literal
                        .as_ref()
                        .is_some_and(|assignment| arguments.contains(assignment))
                    {
                        return (true, true);
                    }
                }
            }
        }
        (source, false)
    }
    pub(crate) fn argument_rewrite(&self) -> Option<&ArgumentRewrite> {
        match &self.data {
            Data::Invocation { detail, .. } => match detail.as_ref() {
                Invocation::Bound { rewrite, .. } => rewrite.as_ref(),
                _ => None,
            },
            Data::Unresolved { rewrite } | Data::Expression { rewrite, .. } => rewrite.as_ref(),
            _ => None,
        }
    }
    /// The variables this operation assigns for the command it launches: its
    /// assignment prefix, or the NAME=value words `env` reads before `launched`.
    pub(crate) fn assigned_names(&self, launched: Option<&str>) -> Vec<&str> {
        fn name(word: &str) -> Option<&str> {
            let (name, _) = word.split_once('=')?;
            let name = name.strip_suffix('+').unwrap_or(name);
            super::words::identifier(name).then_some(name)
        }
        match &self.data {
            Data::Assignments { assignments, .. } => assignments
                .iter()
                .filter_map(|word| name(&word.raw))
                .collect(),
            Data::Invocation { request, .. }
                if matches!(request.executable.as_str(), "env" | "/usr/bin/env") =>
            {
                request
                    .arguments
                    .iter()
                    .take_while(|argument| Some(argument.as_str()) != launched)
                    .filter_map(|argument| name(argument))
                    .collect()
            }
            _ => Vec::new(),
        }
    }
    pub(crate) fn unresolved_cd(&self) -> Option<&super::state::UnresolvedCd> {
        let context = match &self.data {
            Data::Invocation { detail, .. } => match detail.as_ref() {
                Invocation::Literal { context, .. }
                | Invocation::Bound { context, .. }
                | Invocation::Kill { context, .. } => Some(context),
                Invocation::Foreign { .. } => None,
            },
            Data::File { context, .. } => Some(context),
            Data::Redirection { context, .. } => context.as_ref(),
            _ => None,
        }?;
        context.unresolved_cd.as_ref()
    }
    pub(crate) fn cwd_unknown_from_cd(&self) -> bool {
        self.unresolved_cd().is_some()
    }
    pub(crate) fn policy_request(&self) -> Option<&PolicyRequest> {
        match &self.data {
            Data::Invocation { detail, .. } => match detail.as_ref() {
                Invocation::Literal { policy_request, .. }
                | Invocation::Foreign { policy_request, .. } => policy_request.as_deref(),
                _ => None,
            },
            _ => None,
        }
    }
}

pub(super) enum Data {
    Invocation {
        request: Request,
        evaluation: Box<CandidateEvaluation>,
        detail: Box<Invocation>,
    },
    File {
        normalized_request: Input,
        evaluation: Box<CandidateEvaluation>,
        context: Facts,
    },
    Redirection {
        redirection: structure::Redirection,
        context: Option<Facts>,
    },
    Assignments {
        assignments: Vec<structure::Word>,
        /// The assigned variables that change what a program runs.
        code_variables: Vec<crate::policy::rules::code_variables::Match>,
        guidance_from_launch: bool,
    },
    Named {
        name: String,
    },
    Operator {
        operator: String,
    },
    Descriptor {
        descriptor_flow: redirection::Flow,
    },
    Indirect {
        nested: Nested,
    },
    Background {
        origin: provenance::Job,
    },
    Variable {
        variable: String,
    },
    Expression {
        syntax: String,
        words: Vec<structure::Word>,
        rewrite: Option<ArgumentRewrite>,
    },
    Syntax {
        syntax: &'static str,
    },
    /// Words that keep a command from being read; serialized like `Empty`.
    Unresolved {
        rewrite: Option<ArgumentRewrite>,
    },
    Empty {},
}
pub(crate) enum ArgumentRewrite {
    QuoteGrepGlob(String),
    ListFiles {
        pattern: String,
        /// An earlier part of the request may change what the pattern matches.
        files_changed: bool,
        /// What may change the files when `files_changed` is true.
        file_change: Option<crate::location::FileChangeCause>,
    },
    /// The quoted pattern that grep could read as an option.
    MarkPattern(String),
    ResolveVariable(String),
    QuoteVariable(String),
    /// Another word only the shell can resolve.
    Unresolved {
        /// Its source, unless that could show a credential.
        word: Option<String>,
        /// It runs a command for its value.
        substitution: bool,
    },
}

/// Evidence a launch lacks, so guidance can name the actual reason a rule's
/// execution trust or requirement does not hold.
#[derive(Default)]
pub(crate) struct Gaps {
    pub(crate) trust: Option<TrustGap>,
    pub(crate) environment: Option<EnvironmentGap>,
    /// A nonempty startup/preload variable (such as `BASH_ENV`, `ENV`,
    /// `ZDOTDIR`, `NODE_OPTIONS` or `PYTHONSTARTUP`) blocking execution or
    /// inline-code trust.
    pub(crate) startup_env: Option<&'static str>,
    /// Another command may change files before or while this one runs.
    pub(crate) files_unknown: bool,
    /// An earlier mutation may have linked, renamed or removed folders.
    pub(crate) links_changed: bool,
    /// What first made `links_changed` true, when known.
    pub(crate) links_cause: Option<crate::location::FileChangeCause>,
    /// Every file change so far was a verified literal output redirection.
    pub(crate) outputs_only: bool,
    /// What first made files uncertain here, when known.
    pub(crate) file_change: Option<crate::location::FileChangeCause>,
}

/// Why the form of an interpreter launch is outside execution trust.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrustGap {
    /// Not a standalone command, a `;` or `&&` list member or a `|` stage.
    Form,
    /// The command has a redirection of its own.
    Redirected,
    /// A word has an expansion other than a file wildcard.
    Expanded,
    /// A word has a file wildcard, which is not a directly supplied literal.
    Wildcard,
}

/// Why no environment evidence describes a launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnvironmentGap {
    /// The request may change the environment before the command runs.
    Changed,
    /// The request reported no environment.
    Unreported,
}

pub(super) enum Invocation {
    Literal {
        interpreter_needs_review: bool,
        agent_review: bool,
        gaps: Gaps,
        uncovered_code_variables: Vec<crate::policy::rules::code_variables::Match>,
        effects: Option<Box<effects::Hints>>,
        evaluation_model: &'static str,
        context: Facts,
        policy_request: Option<Box<PolicyRequest>>,
        transition: Option<Transition>,
        stdin: Option<&'static str>,
    },
    Bound {
        evaluation_model: &'static str,
        context: Facts,
        rewrite: Option<ArgumentRewrite>,
    },
    Kill {
        targets: Vec<provenance::Job>,
        runtime_ownership: &'static str,
        evaluation_model: &'static str,
        context: Facts,
    },
    Foreign {
        effects: Option<std::rc::Rc<effects::Hints>>,
        evaluation_model: &'static str,
        context: Facts,
        policy_request: Option<Box<PolicyRequest>>,
    },
}
#[derive(Serialize)]
pub(super) struct Transition {
    pub(super) cwd_success: String,
    pub(super) cwd_failure: String,
    pub(super) logical_cwd_success: Option<String>,
}
#[derive(Serialize)]
pub(super) struct Facts {
    pub(super) cwd_known: bool,
    #[serde(skip)]
    pub(super) unresolved_cd: Option<super::state::UnresolvedCd>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) environment_known: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) arguments_known: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) filesystem_known: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) namespace: Option<&'static str>,
}
impl Facts {
    pub(super) fn cwd(known: bool) -> Self {
        Self {
            cwd_known: known,
            unresolved_cd: None,
            environment_known: None,
            arguments_known: None,
            filesystem_known: None,
            namespace: None,
        }
    }
    pub(super) fn cwd_from_cd(mut self, unresolved: Option<&super::state::UnresolvedCd>) -> Self {
        self.unresolved_cd = (!self.cwd_known).then(|| unresolved.cloned()).flatten();
        self
    }
    pub(super) fn environment(mut self, known: bool) -> Self {
        self.environment_known = Some(known);
        self
    }
    pub(super) fn arguments(mut self, known: bool) -> Self {
        self.arguments_known = Some(known);
        self
    }
    /// Omitted when known; an absent field means no prior mutation was observed.
    pub(super) fn filesystem(mut self, known: bool) -> Self {
        if !known {
            self.filesystem_known = Some(false);
        }
        self
    }
    pub(super) fn namespace(mut self, namespace: &'static str) -> Self {
        self.namespace = Some(namespace);
        self
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum PolicyRequest {
    Normalized(Input),
    DirectoryOption {
        kind: &'static str,
        #[serde(flatten)]
        request: Request,
        directory_option: bool,
    },
}
#[derive(Serialize)]
pub(super) struct Nested {
    kind: &'static str,
    source: Option<String>,
    argv: Vec<String>,
    argument_index: usize,
    namespace: &'static str,
}
impl From<&effects::NestedExecution> for Nested {
    fn from(nested: &effects::NestedExecution) -> Self {
        Self {
            kind: nested.kind,
            source: nested.source.clone(),
            argv: nested.argv.clone(),
            argument_index: nested.argument_index,
            namespace: nested.namespace,
        }
    }
}
