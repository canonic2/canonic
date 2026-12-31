//! Typed normalized and nested-shell diagnostic evidence.
use crate::{
    agent_message::program_name,
    location::FileChangeCause,
    policy::{
        self, Decision,
        resolution::{
            diagnostics::{GuidanceRecord, GuidanceRequest},
            normalized::Input,
        },
    },
    shell::{
        ArgumentRewrite, Coverage, EnvironmentGap, Gaps, Operation, PolicyRequest, Report, TrustGap,
    },
};
use serde::Serialize;

const MAX_EXCERPT_CHARS: usize = 120;
const MAX_OPERAND_CHARS: usize = 160;
const MAX_NAMED_VARIABLES: usize = 3;
const RUN_SEPARATELY: &str = "Run it as a separate command in the same working directory and environment, and preserve the original order and conditions.";

pub(super) fn can_show_standalone(source: &str) -> bool {
    source.chars().count() <= MAX_EXCERPT_CHARS
        && !source.chars().any(|ch| ch.is_control() || ch == '`')
}

#[derive(Serialize)]
pub struct Evaluation {
    mode: &'static str,
    pub decision: Decision,
    disposition: &'static str,
    normalized_request: Input,
    #[serde(skip_serializing_if = "Option::is_none")]
    directory_request: Option<policy::Request>,
    pub explanation: policy::Evaluation,
    #[serde(serialize_with = "CoverageReport::serialize")]
    pub(crate) analysis_coverage: CoverageReport,
    approval_request_id: Option<&'static str>,
    #[serde(skip)]
    separate_interpreter: bool,
}

pub(crate) enum CoverageReport {
    Literal { complete: bool },
    Shell(Box<Report>),
}
impl CoverageReport {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Literal {
            complete: bool,
            model: &'static str,
            unknown: Option<&'static str>,
        }
        match self {
            Self::Literal { complete } => Literal {
                complete: *complete,
                model: "normalized-request-v1",
                unknown: (!complete)
                    .then_some("request or effect predicates extend beyond literal argv coverage"),
            }
            .serialize(serializer),
            Self::Shell(report) => report.serialize(serializer),
        }
    }
}

impl Evaluation {
    /// An applied environment requirement had no environment to check, as
    /// when a preview omits the environment that agent hooks report.
    #[must_use]
    pub fn environment_unchecked(&self) -> bool {
        let unchecked = |evaluation: &policy::Evaluation| {
            evaluation.requirement_checks.iter().any(|check| {
                check.applied
                    && check.code == "evidence_unavailable"
                    && check.predicate_path == "/requirements/environment"
            })
        };
        unchecked(&self.explanation)
            || matches!(&self.analysis_coverage, CoverageReport::Shell(report)
            if report.operations.iter().any(|operation| {
                operation
                    .evaluation()
                    .is_some_and(|evaluated| unchecked(evaluated.evaluation()))
            }))
    }

    #[must_use]
    pub fn standalone_interpreter_next_action(&self) -> Option<String> {
        if !self.separate_interpreter {
            return None;
        }
        let guidance = self.explanation.guidance.first()?;
        Some(format!(
            "{} {}",
            guidance.message.as_deref()?,
            guidance.alternatives.first()?
        ))
    }

    /// The arguments of the one command a shell source checks: the one whose
    /// assignments a rule covers, or else its only command.
    #[must_use]
    pub fn checked_arguments(&self) -> Option<&[String]> {
        fn only<'a>(
            mut requests: impl Iterator<Item = &'a policy::Request>,
        ) -> Option<&'a [String]> {
            let request = requests.next()?;
            requests
                .next()
                .is_none()
                .then_some(request.arguments.as_slice())
        }
        let CoverageReport::Shell(report) = &self.analysis_coverage else {
            return None;
        };
        let covered = report.operations.iter().filter(|operation| {
            operation
                .evaluation()
                .is_some_and(|found| found.evaluation().allows_command_environment())
        });
        only(covered.filter_map(Operation::request))
            .or_else(|| only(report.operations.iter().filter_map(Operation::request)))
    }

    /// The arguments of the command an argv wrapper finally launches.
    #[must_use]
    pub fn launched_arguments(&self) -> Option<&[String]> {
        let CoverageReport::Shell(report) = &self.analysis_coverage else {
            return None;
        };
        report
            .operations
            .iter()
            .filter_map(Operation::request)
            .find(|request| crate::shell::argv_source(request).is_none())
            .map(|request| request.arguments.as_slice())
    }

    #[must_use]
    pub fn sensitive_sources(&self) -> Vec<&str> {
        match &self.analysis_coverage {
            CoverageReport::Shell(report) => report.sensitive_sources(),
            CoverageReport::Literal { .. } => Vec::new(),
        }
    }
    pub fn annotate_rule_references(
        &mut self,
        selectors: &std::collections::BTreeMap<String, String>,
    ) {
        self.explanation.annotate_rule_references(selectors);
        if let CoverageReport::Shell(report) = &mut self.analysis_coverage {
            report.visit_evaluations_mut(|candidate| {
                candidate
                    .evaluation_mut()
                    .annotate_rule_references(selectors);
            });
        }
    }
    pub(super) fn new(input: &Input, mut explanation: policy::Evaluation, complete: bool) -> Self {
        let mut normalized_request = input.clone();
        if let Input::Mcp {
            tool,
            arguments,
            original_input,
            ..
        } = &mut normalized_request
            && crate::evidence::private_mcp_arguments(tool)
        {
            explanation.mark_private_input();
            *arguments = serde_json::json!("[REDACTED]");
            *original_input = serde_json::json!("[REDACTED]");
        }
        Self {
            mode: "diagnostic",
            decision: explanation.decision,
            disposition: "preview",
            normalized_request,
            directory_request: None,
            explanation,
            analysis_coverage: CoverageReport::Literal { complete },
            approval_request_id: None,
            separate_interpreter: false,
        }
    }

    pub(super) fn with_directory_request(mut self, request: policy::Request) -> Self {
        self.directory_request = Some(request);
        self
    }
    pub(super) fn allows_split_guidance(&self, analysis: &Report) -> bool {
        (self.decision == Decision::Allow
            || self.explanation.reason == "unmatched-normalized-request")
            && shell_decision(&self.explanation, analysis) == Decision::Ask
    }

    pub(super) fn shell(&mut self, mut analysis: Report, separate_interpreter: bool) {
        self.decision = shell_decision(&self.explanation, &analysis);
        self.separate_interpreter = separate_interpreter && self.decision == Decision::Ask;
        if !analysis.supported() {
            analysis.mark_unsupported();
        }
        self.explanation.decision = self.decision;
        self.nested(&analysis);
        let checks = &self.explanation.requirement_checks;
        let excluded = checks
            .iter()
            .find(|check| crate::location::EXCLUSION_CODES.contains(&check.code))
            .map(|check| check.code);
        let scoped = checks
            .iter()
            .find(|check| check.applied && check.branch == "scope")
            .map(|check| check.code);
        if let Some(code) = excluded {
            self.explanation.excluded_by(code);
        } else if let Some(code) = scoped
            && self.explanation.matches.is_empty()
        {
            self.explanation.reason = code;
        }
        self.guidance(&analysis);
        self.analysis_coverage = CoverageReport::Shell(Box::new(analysis));
    }
    fn nested(&mut self, analysis: &Report) {
        for operation in analysis
            .operations
            .iter()
            .filter(|operation| operation.decision == self.decision)
        {
            let Some(evaluation) = operation
                .evaluation()
                .map(super::CandidateEvaluation::evaluation)
            else {
                continue;
            };
            let unresolved_cd = operation.unresolved_cd();
            let reference = reference(operation);
            for matched in evaluation
                .matches
                .iter()
                .filter(|matched| matched.applied || matched.yielded_reason.is_some())
            {
                if !self.explanation.matches.iter().any(|existing| {
                    existing.source == matched.source
                        && existing.rule_id == matched.rule_id
                        && existing.operation_ref.as_deref() == Some(&reference)
                }) {
                    let mut annotated = matched.clone();
                    annotated.operation_ref = Some(reference.clone());
                    annotated.executable = operation
                        .request()
                        .map(|request| request.executable.clone())
                        .into();
                    self.explanation.matches.push(annotated);
                }
                if matched.applied && self.explanation.reason == "unmatched-normalized-request" {
                    self.explanation.reason = "matched-policy";
                }
            }
            self.explanation.requirement_checks.extend(
                evaluation
                    .requirement_checks
                    .iter()
                    .cloned()
                    .map(|mut item| {
                        item.operation_ref.clone_from(&reference);
                        if let Some(cd) = unresolved_cd
                            && item.code == "evidence_unavailable"
                            && let Some(evidence) = item
                                .evidence
                                .as_mut()
                                .and_then(serde_json::Value::as_object_mut)
                            && evidence.get("cwd_unknown") == Some(&serde_json::Value::Bool(true))
                        {
                            annotate_unresolved_cd(evidence, cd.blocker.as_ref());
                        }
                        if operation.after_failed_cd
                            && let Some(location) = item
                                .evidence
                                .as_mut()
                                .and_then(|evidence| evidence.get_mut("location"))
                                .and_then(serde_json::Value::as_object_mut)
                        {
                            location
                                .insert("failed_cd_folder".into(), operation.cwd.as_str().into());
                        }
                        item
                    }),
            );
            if !operation.interpreter_needs_review() {
                self.explanation
                    .guidance
                    .extend(evaluation.guidance.iter().cloned().map(|mut item| {
                        item.operation_ref.clone_from(&reference);
                        item
                    }));
            }
        }
    }
    fn guidance(&mut self, analysis: &Report) {
        let denied = self.decision == Decision::Deny;
        if self.decision != Decision::Ask && !denied {
            return;
        }
        let authored = !self.explanation.guidance.is_empty();
        // A rule that denies a command decides the request in any form, so it
        // is named instead of asking for a rewrite.
        let rule_denies = analysis.operations.iter().any(|operation| {
            operation.decision == Decision::Deny
                && operation
                    .evaluation()
                    .is_some_and(|evaluation| !evaluation.evaluation().trusted_exec_fallback())
        });
        let sources = analysis.sensitive_sources();
        let private = |operation: &Operation| {
            operation.private_input()
                || analysis
                    .source_units
                    .get(operation.source_unit)
                    .is_some_and(|unit| sources.contains(&unit.source.as_str()))
        };
        let candidates = analysis
            .operations
            .iter()
            .filter(|operation| operation.decision == self.decision)
            .filter(|operation| {
                !denied
                    || matches!(
                        operation.coverage,
                        Coverage::OpaqueArguments | Coverage::UnvalidatedFindExec
                    )
                    || operation.coverage == Coverage::DownloadedCode && !rule_denies
            })
            .filter_map(|operation| {
                reason(
                    operation,
                    &analysis.operations,
                    authored,
                    denied,
                    self.separate_interpreter,
                    if private(operation) {
                        Source::Private
                    } else {
                        Source::Shown
                    },
                )
                .map(|(rank, message, alternatives)| (rank, operation, message, alternatives))
            });
        // First, so that it explains the later command whose folder it decides.
        let candidates: Vec<_> = failing_cd(analysis, self.decision)
            .into_iter()
            .chain(candidates)
            .collect();
        let Some(chosen) = candidates.iter().min_by_key(|(rank, operation, ..)| {
            (*rank, operation.coverage != Coverage::BackgroundJobKill)
        }) else {
            return;
        };
        let (rank, operation, message, alternatives) = chosen;
        let render = |rank, operation: &Operation, message: &str, alternatives: &[String]| {
            let private = private(operation);
            let (assignment_source, assignment_arguments) =
                operation.assignment_quotes(&analysis.operations);
            let message = if operation.command_environment_ask().is_some() {
                match operation.request().filter(|_| !private) {
                    Some(request) => format!("`{}` {message}.", request.executable),
                    None => format!("This command {message}."),
                }
            } else if assignment_source {
                format!("This command {message}.")
            } else {
                let subject = subject(operation, analysis, private, self.separate_interpreter);
                format!("{subject} {message}.")
            };
            item(
                rank,
                operation,
                message,
                alternatives,
                private,
                assignment_arguments,
            )
        };
        let first = render(*rank, operation, message, alternatives);
        let others: Vec<_> = candidates
            .iter()
            .filter(|(rank, other, ..)| {
                !denied
                    && *rank == 2
                    && !std::ptr::eq(*other, *operation)
                    && (other.coverage == Coverage::LiteralArgv
                        || other.command_environment_ask().is_some())
            })
            .map(|(rank, other, message, alternatives)| render(*rank, other, message, alternatives))
            .collect();
        self.explanation.guidance.insert(0, first);
        self.explanation.guidance.extend(others);
    }
}

pub(super) fn shell_decision(evaluation: &policy::Evaluation, analysis: &Report) -> Decision {
    let decision = if evaluation.decision != Decision::Deny
        && (analysis.decision == Decision::Deny
            || (analysis.decision == Decision::Ask && evaluation.reason != "matched-exact-request")
            || evaluation.matches.is_empty())
    {
        analysis.decision
    } else {
        evaluation.decision
    };
    if analysis.supported() {
        decision
    } else {
        decision.max(Decision::Ask)
    }
}

fn reference(operation: &Operation) -> String {
    match operation.span() {
        Some((start, end)) => format!("shell:{}:{start}-{end}", operation.source_unit),
        None => format!("shell:{}:null-null", operation.source_unit),
    }
}

/// The guidance for a `cd` to a missing folder that leaves a later command,
/// decided as `decision`, running in an unknown folder. An Ask on the `cd`
/// itself has its own reason, and a denial that would stand in any folder names
/// its rule.
fn failing_cd(
    analysis: &Report,
    decision: Decision,
) -> Option<(u8, &Operation, String, Vec<String>)> {
    let denied = decision == Decision::Deny;
    let for_the_folder = |operation: &Operation| {
        operation.cwd_unknown_from_cd()
            && operation.evaluation().is_some_and(|evaluation| {
                evaluation
                    .evaluation()
                    .requirement_checks
                    .iter()
                    .any(|check| check.applied && check.code == "evidence_unavailable")
            })
    };
    if denied
        && !analysis
            .operations
            .iter()
            .filter(|operation| operation.decision == Decision::Deny)
            .all(for_the_folder)
    {
        return None;
    }
    analysis
        .operations
        .iter()
        .enumerate()
        .find_map(|(index, operation)| {
            (operation.missing_folder.is_some()
                && (denied || operation.decision == Decision::Allow)
                && analysis.operations[index + 1..].iter().any(|later| {
                    later.source_unit == operation.source_unit
                        && later.decision == decision
                        && later.cwd_unknown_from_cd()
                }))
            .then_some(operation)
        })
        .map(|operation| {
            let continues = operation.decision == Decision::Allow;
            let (message, alternatives) = missing_folder_reason(operation, continues);
            (if denied { 1 } else { 2 }, operation, message, alternatives)
        })
}

/// Why a `cd` whose own folder is unresolved asks.
fn unresolved_folder_reason(operation: &Operation) -> (String, Vec<String>) {
    if operation.missing_folder.is_some() {
        return missing_folder_reason(operation, false);
    }
    if let Some(gaps) = operation.gaps()
        && gaps.links_changed
        && let Some(cause) = gaps.links_cause.as_ref()
        && let Some(subject) = cause.subject()
    {
        let (timing, alternative) = match cause {
            FileChangeCause::EarlierCommand(_) => (
                "before `cd` runs",
                format!(
                    "Run `{}` in a separate command first, then run `cd` and the commands after it.",
                    cause.program().unwrap_or_default()
                ),
            ),
            FileChangeCause::PipelineStage(_) => ("while `cd` runs", RUN_SEPARATELY.into()),
            FileChangeCause::OutputRedirection | FileChangeCause::Unknown => {
                return (
                    "changes to a folder Shield could not resolve, so the user decides where the commands after it run".into(),
                    vec!["Check that the folder exists, then use its absolute path. If an earlier command in this request may create, move or link folders, run that command separately first.".into()],
                );
            }
        };
        return (
            format!("could not be resolved because {subject} may move or link folders {timing}"),
            vec![alternative],
        );
    }
    (
        "changes to a folder Shield could not resolve, so the user decides where the commands after it run".into(),
        vec!["Check that the folder exists, then use its absolute path. If an earlier command in this request may create, move or link folders, run that command separately first.".into()],
    )
}

/// Says where a `cd` was resolved and that its folder does not exist, with the
/// likely correction. `continues` when a later command runs regardless.
fn missing_folder_reason(operation: &Operation, continues: bool) -> (String, Vec<String>) {
    use crate::agent_message::{LOCATION_PATH_BYTES, display_location_path};
    use std::path::{Component, Path};

    let shown = |path| display_location_path(path, LOCATION_PATH_BYTES);
    let operand = operation
        .request()
        .and_then(|request| request.arguments.last())
        .map_or(Path::new(""), Path::new);
    let mut message = match shown(&operation.cwd) {
        Some(cwd) if !operand.is_absolute() => {
            format!("was resolved from `{cwd}`, where that folder does not exist")
        }
        _ => "names a folder that does not exist".to_owned(),
    };
    if continues {
        message.push_str(", and a later command runs even if it fails");
    }
    let named: std::path::PathBuf = operand
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect();
    if !operand.is_absolute() && Path::new(&operation.cwd).ends_with(&named) {
        message.push_str(
            ". The shell may already be in that folder: drop the `cd`, or use an absolute path",
        );
    } else if let Some(folder) = operation
        .missing_folder
        .as_ref()
        .and_then(|missing| missing.from_project.as_deref())
        .and_then(shown)
    {
        message.push_str(". Use `");
        message.push_str(folder);
        message.push_str("` instead");
    }
    let alternative = if continues {
        "Correct the folder, and join the commands that need it to the `cd` with `&&`."
    } else {
        "Correct the folder, or create it in a separate command first."
    };
    (message, vec![alternative.into()])
}

fn launcher(operation: &Operation) -> Option<&str> {
    operation
        .request()
        .map(|request| {
            request
                .executable
                .rsplit('/')
                .next()
                .unwrap_or(&request.executable)
        })
        .filter(|name| crate::shell::LAUNCHERS.contains(name))
}
fn unwrapped(wrapper: &Operation, operations: &[Operation]) -> bool {
    let Some((start, end)) = wrapper.span() else {
        return false;
    };
    operations.iter().any(|inner| {
        inner.source_unit == wrapper.source_unit
            && inner.request().is_some()
            && inner.span().is_some_and(|(s, e)| s > start && e <= end)
    })
}
/// `text` cut to at most `max` characters, after a whole word when one fits:
/// part of a long word could show part of a credential.
fn shorten(text: &str, max: usize) -> std::borrow::Cow<'_, str> {
    const CUT: &str = " …";
    if text.chars().count() <= max {
        return text.into();
    }
    let end = text
        .char_indices()
        .nth(max - CUT.chars().count())
        .map_or(text.len(), |(end, _)| end);
    let kept = &text[..end];
    let kept = kept.rsplit_once(' ').map_or(kept, |(words, _)| words);
    format!("{kept}{CUT}").into()
}
/// The program a wrapper or an assignment prefix finally launches.
fn launched<'a>(operation: &Operation, operations: &'a [Operation]) -> Option<&'a str> {
    let (start, end) = operation.span()?;
    operations
        .iter()
        .filter(|inner| {
            inner.source_unit == operation.source_unit
                && inner.span().is_some_and(|(s, e)| s >= start && e <= end)
                && launcher(inner).is_none()
        })
        .find_map(|inner| inner.request())
        .map(|request| request.executable.as_str())
}
/// Whether the message names environment variables. It then leaves the source
/// out, whose values can hold credentials.
fn sets_environment(operation: &Operation, operations: &[Operation]) -> bool {
    matches!(
        operation.coverage,
        Coverage::AssignmentPrefix | Coverage::CodeEnvironment | Coverage::Partial
    ) && assignment_reason(operation, operations).is_some()
}
/// Names the variables an operation sets and the program that reads them.
fn assignment_reason(operation: &Operation, operations: &[Operation]) -> Option<String> {
    let launched = launched(operation, operations);
    let names = operation.assigned_names(launched);
    if names.is_empty() {
        return None;
    }
    let shown: Vec<_> = names
        .iter()
        .take(MAX_NAMED_VARIABLES)
        .map(|name| format!("`{}`", shorten(name, 64)))
        .collect();
    let variables = listed(&shown, names.len());
    Some(match launched.and_then(program_name) {
        Some(program) => {
            format!("sets {variables} before running `{program}`, so the user decides")
        }
        None => {
            format!("sets {variables}, which can change what the command does, so the user decides")
        }
    })
}
/// Joins the shown items and counts the rest of `total`.
fn listed(shown: &[String], total: usize) -> String {
    let more = total - shown.len();
    let text = shown.join(", ");
    if more == 0 {
        text
    } else {
        format!("{text} and {more} more")
    }
}
/// How a message refers to the operation: its source when that can be shown.
fn subject(
    operation: &Operation,
    analysis: &Report,
    private: bool,
    exact_whitespace: bool,
) -> String {
    let source = analysis
        .source_units
        .get(operation.source_unit)
        .zip(operation.span())
        .and_then(|(unit, (start, end))| unit.source.get(start..end));
    let excerpt = source
        .map(|part| {
            if exact_whitespace {
                part.to_owned()
            } else {
                part.split_whitespace().collect::<Vec<_>>().join(" ")
            }
        })
        .filter(|part| !part.is_empty())
        // Private sources are masked where they appear whole, which a
        // shortened one would escape.
        .filter(|part| !private || part.chars().count() <= MAX_EXCERPT_CHARS)
        .filter(|_| !sets_environment(operation, &analysis.operations));
    match excerpt {
        Some(part) => format!("`{}`", shorten(&part, MAX_EXCERPT_CHARS)),
        None if operation.source_unit == 0 && source == Some(analysis.source.trim()) => {
            "This command".into()
        }
        None => "Part of this command".into(),
    }
}
/// Whether a message can quote words of the operation's source.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Shown,
    Private,
}
fn rewrite(message: &str, alternative: &str) -> (u8, String, Vec<String>) {
    (1, message.to_owned(), vec![alternative.to_owned()])
}
/// Names the word that keeps Shield from reading a command, and what to write.
fn unresolved_reason(operation: &Operation, source: Source) -> (u8, String, Vec<String>) {
    match operation.argument_rewrite() {
        Some(ArgumentRewrite::QuoteGrepGlob(quoted)) => rewrite(
            "has an unquoted grep wildcard that the shell may expand before grep sees it",
            &format!("Use `{quoted}` to pass the wildcard literally to grep, then retry."),
        ),
        Some(ArgumentRewrite::MarkPattern(pattern)) => rewrite(
            &format!(
                "passes `{pattern}` where grep reads a value that starts with `-` as an option"
            ),
            &format!("Put `-e {pattern}` before any path, then retry."),
        ),
        Some(ArgumentRewrite::ResolveVariable(name)) => rewrite(
            &format!(
                "uses the shell variable `${name}`, whose value Shield cannot determine before it runs"
            ),
            "If the value is known before the command runs, supply it as a quoted literal.",
        ),
        Some(ArgumentRewrite::QuoteVariable(name)) => rewrite(
            &format!("uses `${name}` without quotes, so the shell may split or expand its value"),
            &format!(
                "If the value is one argument, use `\"${name}\"`. Otherwise write the arguments out."
            ),
        ),
        Some(ArgumentRewrite::Unresolved {
            word,
            substitution: true,
        }) => rewrite(
            &format!(
                "uses {}, whose output Shield cannot know before it runs",
                word.as_deref()
                    .filter(|_| source == Source::Shown)
                    .map_or_else(
                        || "a command substitution".into(),
                        |word| format!("`{}`", shorten(word, MAX_OPERAND_CHARS)),
                    ),
            ),
            "Use literal arguments: run the inner command separately first, then retry with its output.",
        ),
        Some(ArgumentRewrite::Unresolved {
            word: Some(word), ..
        }) if source == Source::Shown => rewrite(
            &format!(
                "uses `{}`, which Shield cannot resolve before it runs",
                shorten(word, MAX_OPERAND_CHARS)
            ),
            "Use literal arguments in its place.",
        ),
        _ => rewrite(
            "has words or control flow that Shield cannot resolve before it runs",
            "Use literal arguments and separate simple commands, without command substitution, computed names or shell functions.",
        ),
    }
}
fn run_directly(name: Option<&str>) -> String {
    match name {
        Some(name) if !["eval","xargs"].contains(&name) => format!("Run each command directly as its own simple command, without `{name}`, sh -c, eval, xargs or find -exec."),
        _ => "Run each command directly as its own simple command, without sh -c, eval, xargs or find -exec.".into(),
    }
}
fn wildcard_reason(
    pattern: &str,
    files_changed: bool,
    file_change: Option<&FileChangeCause>,
    denied: bool,
) -> (u8, String, Vec<String>) {
    let (cause, alternative) = if files_changed {
        let timing = match file_change {
            Some(FileChangeCause::PipelineStage(_)) => "while the command runs",
            _ => "before the command runs",
        };
        let cause = file_change.and_then(FileChangeCause::subject).map_or_else(
            || "whose files this request may change before or while the command runs".to_owned(),
            |subject| format!("whose files {subject} may change {timing}"),
        );
        (
            cause,
            "Run the command with the wildcard on its own, or name the files.",
        )
    } else {
        (
            "whose files Shield could not list".to_owned(),
            "List the intended files, then retry with explicit filenames. If the program should receive the pattern itself, quote it.",
        )
    };
    let pattern = shorten(pattern, MAX_OPERAND_CHARS);
    // After a Deny only another form can pass; an Ask can be approved as is.
    (
        if denied { 1 } else { 3 },
        format!("uses the shell wildcard `{pattern}`, {cause}"),
        vec![alternative.into()],
    )
}
fn reason(
    operation: &Operation,
    operations: &[Operation],
    authored: bool,
    denied: bool,
    separate_interpreter: bool,
    source: Source,
) -> Option<(u8, String, Vec<String>)> {
    use Coverage as C;
    if let Some(ArgumentRewrite::ListFiles {
        pattern,
        files_changed,
        file_change,
    }) = operation.argument_rewrite()
    {
        return Some(wildcard_reason(
            pattern,
            *files_changed,
            file_change.as_ref(),
            denied,
        ));
    }
    if !denied && let Some((check, name)) = operation.command_environment_ask() {
        return Some(command_environment_reason(operation, check, name));
    }
    if !denied && let Some(reason) = trust_gap_reason(operation, separate_interpreter) {
        return Some(reason);
    }
    let launcher = launcher(operation);
    Some(match operation.coverage {
        C::Partial if operation.agent_review() => (
            3,
            "matches an Allow rule that requires agent pre-evaluation before running".into(),
            vec!["Configure a reviewer with `shield reviewer set --agent claude` (or codex/gemini), or approve this request.".into()],
        ),
        C::Partial if separate_interpreter && operation.interpreter_needs_review() => (
            3,
            "is allowed on its own under this policy and needs approval because it is part of a compound command".into(),
            vec![RUN_SEPARATELY.into()],
        ),
        C::Partial if operation.interpreter_needs_review() => (
            3,
            "requires shell analysis review because Shield cannot inspect the code the interpreter runs. The arguments match an Allow rule".into(),
            vec!["For recurring trusted commands, use the pack's execution setting if available or review a bounded rule with trust_execution (or trust_inline_code for directly supplied inline programs). For a one-off, request one-time approval.".into()],
        ),
        // Guidance for a later command cannot explain why its folder is unknown.
        C::Partial if operation.request().is_some_and(|request| request.executable == "cd") => {
            let (message, alternatives) = unresolved_folder_reason(operation);
            (2, message, alternatives)
        }
        _ if authored && !denied && operation.coverage != C::LiteralArgv => return None,
        C::IndirectExecution if operation.has_unresolved_docker_entrypoint() => (
            0,
            "uses an image whose entrypoint Shield cannot determine from the request".into(),
            vec!["If the intended executable is known and the container will behave the same, specify it with Docker's --entrypoint option.".into()],
        ),
        C::IndirectExecution => (0,"runs further commands that Shield cannot inspect".into(),vec![run_directly(launcher)]),
        C::DownloadedCode => (
            0,
            "runs downloaded code before anyone can read it".into(),
            vec!["Download it to a file, read the file, then run it as a separate command. If the user trusts the site, they can add a web rule for it with `trust_execution: true`.".into()],
        ),
        C::UnvalidatedFindExec => (0, "uses a find command whose child invocation or file inputs Shield could not validate".into(), vec!["List files with `find PATH -type f -print`, then run the intended command directly with explicit file paths, for example `wc -l FILE…`.".into()]),
        C::Partial if launcher.is_some() && unwrapped(operation,operations) => (
            2,
            assignment_reason(operation, operations).unwrap_or_else(|| {
                format!("runs its command through `{}`, so the user decides", launcher.unwrap_or_default())
            }),
            vec![],
        ),
        C::Partial if launcher.is_some() => (0,"runs further commands that Shield cannot inspect".into(),vec![run_directly(launcher)]),
        C::ShellAssignment => rewrite("sets a shell variable that later commands may inherit","Write the value directly in each command instead of assigning a variable."),
        C::AssignedProgram => rewrite("runs a program named by a variable that this request assigns","Write the program's name directly in the command."),
        C::LoopExecutionSetting => rewrite("changes executable lookup through the loop's PATH binding","Use a loop variable that does not change executable lookup."),
        C::Opaque | C::OpaqueExpression | C::OpaqueArguments | C::PossibleExpansionMutation | C::PossibleBraceExpansion | C::FunctionCall | C::ControlTransfer => {
            unresolved_reason(operation, source)
        }
        C::Partial => (2,"runs a program whose effects Shield cannot inspect, so the user decides".into(),vec![]),
        C::AssignmentPrefix => (
            2,
            assignment_reason(operation, operations).unwrap_or_else(|| {
                "sets environment variables that can change what the command does, so the user decides".into()
            }),
            vec![],
        ),
        C::CodeEnvironment if operation.assignment_guidance_from_launch() => return None,
        C::CodeEnvironment => (2, code_environment(operation.code_variables(), launched(operation, operations)), vec![
            "If the variable is not needed, run the command without it. For a recurring reviewed value, a rule's command_environment requirement can cover it.".into(),
        ]),
        C::ComputedAssignment => (2,"sets a shell variable from a value known only when it runs, so the user decides".into(),vec![]),
        C::BackgroundJobKill => (2,"signals a PID originating from a background job in this request; runtime ownership is unverified, so the user decides".into(),vec![]),
        C::RuntimeStatusArguments => (2,"uses an exit status known only when it runs, so the user decides".into(),vec![]),
        C::LiteralArgv => {
            let evaluated = operation.evaluation()?;
            if !denied && evaluated.unmatched_ask()
                && let Some(PolicyRequest::Normalized(Input::Web { action, method: Some(method), .. })) = operation.policy_request()
                && action == "request"
            {
                (
                    2,
                    format!("makes a local HTTP {method} request with no matching endpoint rule"),
                    vec!["For recurring operations, group the reviewed HTTP methods, exact routes and JSON-RPC methods or tools in one policy_propose review. See Local HTTP requests in the rule reference.".into()],
                )
            } else {
                rule_ask(evaluated.evaluation())
            }
        }
        _ => return None,
    })
}
fn item(
    rank: u8,
    operation: &Operation,
    message: String,
    alternatives: &[String],
    private_input: bool,
    assignment_arguments: bool,
) -> GuidanceRecord {
    let environment_ask = operation.command_environment_ask().filter(|_| rank == 2);
    let mut item = GuidanceRecord {
        alternatives: alternatives.into(),
        // This message contains bounded names and static rule text. The request
        // remains subject to the normal private-input projection.
        branch: environment_ask.map(|(check, _)| check.branch),
        candidate_only: true,
        message: Some(message),
        operation_ref: reference(operation),
        rule_ref: environment_ask.map(|(check, _)| check.rule_ref.clone()),
        source: Some(match rank {
            0 | 1 => "shield",
            2 => "decisive",
            _ => "shell-analysis",
        }),
        request: None,
        fetch_url: policy::resolution::diagnostics::TextField::Absent,
        private_input,
    };
    if rank == 2
        && !assignment_arguments
        && !matches!(
            operation.coverage,
            Coverage::BackgroundJobKill | Coverage::RuntimeStatusArguments
        )
        && let Some(request) = operation.request()
    {
        item.request = Some(GuidanceRequest {
            executable: request.executable.clone(),
            arguments: request.arguments.clone(),
            cwd: None,
        });
        match operation.policy_request() {
            Some(PolicyRequest::DirectoryOption {
                request,
                directory_option: true,
                ..
            }) if std::path::Path::new(&request.cwd).starts_with(&request.project)
                && !std::path::Path::new(&request.cwd)
                    .components()
                    .any(|part| part == std::path::Component::ParentDir) =>
            {
                item.request = Some(GuidanceRequest {
                    executable: request.executable.clone(),
                    arguments: request.arguments.clone(),
                    cwd: Some("project"),
                });
            }
            Some(PolicyRequest::Normalized(Input::Web { action, url, .. }))
                if action == "fetch" =>
            {
                item.fetch_url = url.clone().into();
            }
            _ => {}
        }
    }
    item
}
fn command_environment_reason(
    operation: &Operation,
    check: &policy::rules::Check,
    name: &str,
) -> (u8, String, Vec<String>) {
    let rule = check.rule_ref.rule_id();
    let mut message = if check.code == "field_missing" {
        format!("sets `{name}`, which rule `{rule}` does not name in `command_environment`")
    } else {
        format!("sets `{name}` to a value rule `{rule}` does not cover in `command_environment`")
    };
    let guidance = operation.evaluation().and_then(|candidate| {
        candidate
            .evaluation()
            .guidance
            .iter()
            .find(|item| item.rule_ref.as_ref() == Some(&check.rule_ref))
    });
    if let Some(reason) = guidance.and_then(|item| item.message.as_deref()) {
        message.push_str(". ");
        message.push_str(reason.trim_end_matches('.'));
    }
    let code_variables = operation.uncovered_code_variables();
    if !code_variables.is_empty() {
        message.push_str(". Shield also reviews this command because it ");
        message.push_str(&code_environment(code_variables, None));
    }
    if operation.coverage == Coverage::Partial {
        message.push_str(". Shell analysis also requires review for this launch");
    }
    let mut alternatives = guidance.map_or_default(|item| item.alternatives.clone());
    if alternatives.is_empty() {
        alternatives.push("If the variable is unnecessary, run the command without it. For a recurring reviewed value, update the rule's command_environment requirement.".into());
    }
    (2, message, alternatives)
}
/// Names the code variables an assignment sets, who treats each as code and
/// why, and the program that reads them.
fn code_environment(
    variables: &[policy::rules::code_variables::Match],
    launched: Option<&str>,
) -> String {
    let named: Vec<_> = variables
        .iter()
        .take(MAX_NAMED_VARIABLES)
        .map(|variable| {
            let owner = if variable.source == policy::rules::code_variables::BUILT_IN_SOURCE {
                String::new()
            } else {
                format!(", declared by the {} pack", variable.source)
            };
            format!(
                "`{}` ({}{owner})",
                variable.name,
                variable.reason.trim_end_matches('.')
            )
        })
        .collect();
    let program = launched
        .and_then(program_name)
        .map_or_else(|| "the command".into(), |name| format!("`{name}`"));
    format!(
        "sets {}, which can change what {program} runs, so the user decides",
        listed(&named, variables.len())
    )
}
/// The form execution trust needs instead of the launch's own, and how to
/// reach it.
fn trusted_form(gap: TrustGap) -> (&'static str, &'static str) {
    match gap {
        TrustGap::Form => (
            "a command that stands alone, joins a `;` or `&&` list, or is a stage of a plain `|` pipeline",
            RUN_SEPARATELY,
        ),
        TrustGap::Redirected => ("a command without a redirection of its own", RUN_SEPARATELY),
        TrustGap::Expanded => (
            "a command whose words use no expansion except file wildcards",
            "Write the expanded words out in full.",
        ),
        TrustGap::Wildcard => (
            "a command whose words are directly supplied literals without wildcards",
            "Write the literal arguments out without wildcards, or request one-time approval.",
        ),
    }
}
/// Names what kept a launch from execution trust or from the environment and
/// file evidence its rule needed, instead of uninspectable code.
fn trust_gap_reason(
    operation: &Operation,
    separate_interpreter: bool,
) -> Option<(u8, String, Vec<String>)> {
    let gaps = operation.gaps()?;
    let evaluation = operation.evaluation()?.evaluation();
    let unknown = |path: &str| {
        evaluation.requirement_checks.iter().find(|check| {
            check.applied && check.status == "unknown" && check.predicate_path == path
        })
    };
    let environment_changed = "this request may change the environment before it runs";
    let keep_environment = "Run it as a separate command, without the assignment, wrapper, loop or earlier command that can change the environment.";
    if let Some(check) = unknown("/requirements/environment") {
        let names = check
            .evidence
            .as_ref()
            .and_then(|evidence| evidence["unset_or_empty"].as_array())
            .map_or_default(|names| {
                let names: Vec<_> = names
                    .iter()
                    .filter_map(|name| name.as_str().map(|name| format!("`{name}`")))
                    .collect();
                format!(" ({} unset or empty)", names.join(", "))
            });
        let (cause, alternative) = match gaps.environment? {
            EnvironmentGap::Changed => (environment_changed, keep_environment),
            EnvironmentGap::Unreported => (
                "the request reported no environment",
                "Agent hooks report the environment. To preview with policy_evaluate, pass the agent's environment in context.environment.",
            ),
        };
        return Some((
            2,
            format!(
                "matches rule `{}`, whose environment requirement{names} could not be checked because {cause}, so the user decides",
                check.rule_ref.rule_id()
            ),
            vec![alternative.into()],
        ));
    }
    if gaps.files_unknown
        && let Some(check) = unknown("/requirements/argument_paths")
        && let Some(reason) = files_unknown_reason(gaps, check)
    {
        return Some(reason);
    }
    let trusts_inline = evaluation.allows_trusted_inline_code();
    let trusts = evaluation.allows_trusted_execution();
    let reviews = evaluation.allows_agent_review();
    if !operation.interpreter_needs_review() || (!trusts_inline && !trusts && !reviews) {
        return None;
    }
    let (subject_clause, feature) = if trusts_inline {
        ("trusts directly supplied inline code", "inline-code trust")
    } else if reviews && !trusts {
        ("requires agent pre-evaluation", "agent pre-evaluation")
    } else {
        ("trusts the code it runs", "execution trust")
    };
    let subject = if separate_interpreter {
        "is allowed on its own under this policy".into()
    } else {
        let rule = evaluation
            .matches
            .iter()
            .find(|matched| matched.applied && matched.decision == Decision::Allow)?;
        format!("matches rule `{}`, which {subject_clause}", rule.rule_id)
    };
    if let Some(variable) = gaps.startup_env {
        return Some((
            3,
            format!("{subject}, but `{variable}` is set, so the program may load other code first"),
            vec![format!(
                "Unset `{variable}` before running this command, or request one-time approval."
            )],
        ));
    }
    let (cause, alternative) = match (gaps.trust.map(trusted_form), gaps.environment) {
        (Some((form, alternative)), _) => (
            format!("Shield applies {feature} only to {form}"),
            alternative,
        ),
        (None, Some(EnvironmentGap::Changed)) => (
            format!("{environment_changed}, so {feature} does not apply"),
            keep_environment,
        ),
        _ => return None,
    };
    Some((
        3,
        format!("{subject}, but {cause}"),
        vec![alternative.into()],
    ))
}
fn annotate_unresolved_cd(
    evidence: &mut serde_json::Map<String, serde_json::Value>,
    blocker: Option<&FileChangeCause>,
) {
    evidence.insert("cwd_cause".into(), serde_json::json!("cd"));
    let Some(cause) = blocker else {
        return;
    };
    let kind = match cause {
        FileChangeCause::EarlierCommand(_) => "earlier_command",
        FileChangeCause::PipelineStage(_) => "pipeline_stage",
        FileChangeCause::OutputRedirection | FileChangeCause::Unknown => return,
    };
    if let Some(program) = cause.program() {
        evidence.insert("cwd_blocker_kind".into(), serde_json::json!(kind));
        evidence.insert("cwd_blocker".into(), serde_json::json!(program));
    }
}

fn files_unknown_reason(
    gaps: &Gaps,
    check: &policy::rules::Check,
) -> Option<(u8, String, Vec<String>)> {
    let overlap = check
        .evidence
        .as_ref()
        .is_some_and(|evidence| evidence["output_overlap"] == true);
    if gaps.outputs_only && !overlap {
        return None;
    }
    let (cause, alternative) = match (
        gaps.file_change.as_ref(),
        gaps.file_change.as_ref().and_then(FileChangeCause::subject),
    ) {
        (Some(FileChangeCause::PipelineStage(_)), Some(subject)) => (
            format!("{subject} may change files while it runs"),
            RUN_SEPARATELY,
        ),
        (Some(FileChangeCause::EarlierCommand(_)), Some(subject)) => (
            format!("{subject} may change files before it runs"),
            RUN_SEPARATELY,
        ),
        (Some(FileChangeCause::OutputRedirection), Some(subject)) if overlap => (
            format!("{subject} may overwrite a checked input file"),
            "Redirect output to a separate file, or run the command without an output redirection.",
        ),
        (Some(FileChangeCause::OutputRedirection), Some(subject)) => (
            format!("{subject} may change files before or while it runs"),
            "Run it as a separate command without an output redirection, in the same working directory and environment, and preserve the original order and conditions.",
        ),
        _ => (
            "an output redirection or another command in this request may change files before or while it runs".to_owned(),
            "Run it as a separate command without an output redirection, in the same working directory and environment, and preserve the original order and conditions.",
        ),
    };
    Some((
        2,
        format!(
            "matches rule `{}`, whose file requirement could not be checked because {cause}, so the user decides",
            check.rule_ref.rule_id()
        ),
        vec![alternative.into()],
    ))
}

fn rule_ask(evaluation: &policy::Evaluation) -> (u8, String, Vec<String>) {
    if evaluation.matches.is_empty() {
        return (
            2,
            "matches no rule, so the user decides".into(),
            vec![crate::proposal_draft::UNMATCHED_RULE.into()],
        );
    }
    let guidance = evaluation.guidance.first();
    let alternatives = guidance.map_or_default(|item| item.alternatives.clone());
    let applied = evaluation
        .matches
        .iter()
        .find(|matched| matched.applied && matched.decision == Decision::Ask);
    let why = guidance
        .and_then(|item| item.message.as_deref())
        .or_else(|| {
            applied
                .map(|matched| matched.reason.as_str())
                .filter(|reason| !reason.is_empty())
        })
        .map(|why| format!("asks for approval: {}", why.trim_end_matches('.')))
        .or_else(|| {
            applied.map(|matched| format!("asks for approval under rule {}", matched.rule_id))
        })
        .unwrap_or_else(|| "asks for approval".into());
    (2, why, alternatives)
}
