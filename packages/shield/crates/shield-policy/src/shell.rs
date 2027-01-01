//! Owns literal operation previews and conservative policy aggregation.
//! Evaluation consumes the syntax tree and retains diagnostic evidence here.

mod arithmetic;
mod bindings;
mod brace;
mod budget;
mod cmd;
mod control;
mod cwd;
mod download;
mod expansion;
mod find_exec;
mod flow;
mod glob;
mod grep_pattern;
mod history;
mod native;
mod node;
mod output_comparison;
mod powershell;
mod provenance;
mod redirection;
mod report;
mod state;
mod structure;
mod words;
mod wrappers;

pub use crate::policy::rules::code_variables::selects_program;
use crate::{
    configuration::{CandidateEvaluation, Evaluator},
    policy::{
        Decision, Error, Request,
        resolution::normalized::{Context, Input},
    },
};
pub use history::redact_http_history;
#[cfg(test)]
use report::ReportCoverage;
pub(crate) use report::{
    ArgumentRewrite, Coverage, EnvironmentGap, Gaps, Operation, PolicyRequest, Report, SourceUnit,
    TrustGap,
};
pub(crate) use wrappers::argv_source;
pub use wrappers::literal_launcher_offset;

/// Programs whose arguments are another command line that argv policy alone
/// does not unwrap.
pub(crate) const LAUNCHERS: [&str; 12] = [
    "eval", "exec", "command", "builtin", "xargs", "env", "nohup", "nice", "timeout", "gtimeout",
    "stdbuf", "time",
];

/// Operations one request may record before its analysis is refused.
const MAX_OPERATIONS: usize = 256;
/// Bytes of source, nested source included, one request may hold.
const MAX_NESTED_BYTES: usize = 65_536;

/// One evaluated invocation and the normalized request it was decided as, if any.
type Evaluated = (CandidateEvaluation, Option<PolicyRequest>);
/// A launched program and its descendants under a trusting rule's Allow.
const TRUSTED_LAUNCH: &str = "trusted-launched-program";
/// A shell or interpreter that runs exactly what a trusted download printed.
const TRUSTED_DOWNLOAD: &str = "trusted-download";
use download::Download;
use report::{Data, Facts as ReportFacts, Invocation, Parent as SourceParent, Transition};
use serde_json::{Value, json};
use state::{
    BraceExpansion, FunctionBinding, State, may_change_files, only_reads, state_effect, taint,
};
use std::{collections::BTreeMap, rc::Rc};
use structure::Node;
use words::literal_words;

#[cfg(test)]
mod tests;

/// Explicit source dialect; unsupported dialects remain unclassified.
pub use shield_shell_syntax::{Dialect, assignment};

/// Preview structured literal shell operations, conservatively aggregating every branch.
/// No source, expansion, executable, or subprocess is executed.
///
/// # Errors
/// Rejects resource exhaustion, NUL, malformed supported quoting, and invalid contexts.
pub fn analyze(
    source: &str,
    dialect: Dialect,
    cwd: &str,
    project: &str,
    evaluator: &Evaluator,
) -> Result<Value, Error> {
    analyze_controlled(source, dialect, cwd, None, project, evaluator, &|| Ok(()))
}

pub(crate) fn analyze_controlled(
    source: &str,
    dialect: Dialect,
    cwd: &str,
    environment: Option<&BTreeMap<String, String>>,
    project: &str,
    evaluator: &Evaluator,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Value, Error> {
    analyze_with_working_files(
        source,
        dialect,
        cwd,
        environment,
        project,
        evaluator,
        checkpoint,
        None,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "adds adapter-bound artifact observations to the existing shell entry"
)]
pub(crate) fn analyze_with_working_files(
    source: &str,
    dialect: Dialect,
    cwd: &str,
    environment: Option<&BTreeMap<String, String>>,
    project: &str,
    evaluator: &Evaluator,
    checkpoint: &dyn Fn() -> Result<(), Error>,
    working_files: Option<&crate::location::WorkingFiles>,
) -> Result<Value, Error> {
    analyze_versioned_with_working_files(
        source,
        dialect,
        None,
        cwd,
        environment,
        project,
        evaluator,
        checkpoint,
        working_files,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "preserves reported dialect version alongside request-owned shell observations"
)]
///
/// # Errors
/// Returns an error if the request context or versioned analysis cannot be evaluated.
pub fn analyze_versioned_with_working_files(
    source: &str,
    dialect: Dialect,
    dialect_version: Option<&str>,
    cwd: &str,
    environment: Option<&BTreeMap<String, String>>,
    project: &str,
    evaluator: &Evaluator,
    checkpoint: &dyn Fn() -> Result<(), Error>,
    working_files: Option<&crate::location::WorkingFiles>,
) -> Result<Value, Error> {
    analyze_versioned_report_with_working_files(
        source,
        dialect,
        dialect_version,
        cwd,
        environment,
        project,
        evaluator,
        checkpoint,
        working_files,
        true,
    )?
    .into_value()
}

#[expect(
    clippy::too_many_arguments,
    reason = "preserves the existing explicit shell analysis context"
)]
pub(crate) fn analyze_versioned_report_with_working_files(
    source: &str,
    dialect: Dialect,
    dialect_version: Option<&str>,
    cwd: &str,
    environment: Option<&BTreeMap<String, String>>,
    project: &str,
    evaluator: &Evaluator,
    checkpoint: &dyn Fn() -> Result<(), Error>,
    working_files: Option<&crate::location::WorkingFiles>,
    known_cwd: bool,
) -> Result<Report, Error> {
    checkpoint()?;
    validate_version(dialect_version)?;
    validate_source(source)?;
    let context = Request {
        executable: "shield-context-validation".into(),
        arguments: vec![],
        cwd: cwd.into(),
        project: project.into(),
    };
    context.validate()?;
    let tree = parse_source(source, dialect, checkpoint)?;
    let native = matches!(dialect, Dialect::Powershell | Dialect::Cmd)
        && !matches!(tree, Node::Opaque { .. });
    // Missing inputs are inert only when nothing else in the request can
    // create them first. This observation adds no adapter file permissions.
    let direct_execution = literal_command_span(&tree);
    let text_filter = sole_filter(&tree);
    let scoped = (text_filter || direct_execution.is_some() && environment.is_some()).then(|| {
        let mut scope = working_files.cloned().unwrap_or_default();
        scope.sole_operation |= text_filter;
        if let Some(environment) = environment {
            scope.observe_environment(
                environment
                    .iter()
                    .filter(|(_, value)| !value.is_empty())
                    .map(|(name, _)| name.clone()),
            );
        }
        scope
    });
    let working_files = scoped.as_ref().or(working_files);
    let direct_node = if working_files.is_some_and(|files| files.node_options) {
        None
    } else {
        node::direct(&tree, environment)
    };
    let mut analysis = Analysis {
        evaluator,
        working_files,
        direct_node,
        other_folders: Vec::new(),
        root_argv: if matches!(dialect, Dialect::Bash | Dialect::Posix)
            && matches!(tree, Node::Sequence { .. } | Node::Binary { .. })
            && direct_command_list(&tree)
        {
            Some(RootArgv::DirectList)
        } else if let Some(span) = direct_execution {
            Some(RootArgv::StandaloneLiteral(span))
        } else {
            matches!(tree, Node::Command { .. }).then_some(RootArgv::Standalone)
        },
        trusted_launch_script: false,
        container: false,
        checkpoint,
        context,
        directories: crate::location::directory::Directories::new(),
        clients: ClientEnvironment::reported(environment),
        operations: Vec::new(),
        operation_limit: MAX_OPERATIONS,
        wildcard_loops: true,
        evidence_bytes: 0,
        complete: true,
        unrecorded_ask: false,
        dialect,
        nested_bytes: source.len(),
        source_unit: 0,
        source_units: vec![SourceUnit {
            source: source.into(),
            dialect,
            dialect_version: dialect_version.map(str::to_owned),
            parent: None,
            structure: None,
        }],
        frames: Vec::new(),
        suppressed: false,
        exit_bytes: 0,
    };
    let host_home = working_files.and_then(|files| files.shell_home.as_ref());
    let spelling = working_files.and_then(|files| files.shell_folder.as_ref());
    let mut state = State::for_request(cwd, spelling, environment, host_home, dialect);
    state.cwd_unknown = !known_cwd;
    let decision = analysis.visit(&tree, &mut state, 0)?;
    checkpoint()?;
    let result = Report::new(
        decision,
        dialect,
        dialect_version,
        source,
        analysis.operations,
        analysis.source_units,
        evaluator.revision(),
        tree,
        analysis.complete,
        analysis.unrecorded_ask,
        native,
        checkpoint,
    )?;
    budget::measure(&result, budget::MAX_EVIDENCE_BYTES, checkpoint)?;
    Ok(result)
}

/// The absolute folder a POSIX command changes to before anything else runs,
/// in a list joined by `&&` or `;`. The folder it starts in doesn't matter then.
#[must_use]
pub fn leading_folder(source: &str, dialect: Dialect) -> Option<std::path::PathBuf> {
    if !matches!(dialect, Dialect::Bash | Dialect::Posix) {
        return None;
    }
    validate_source(source).ok()?;
    cwd::leading_folder(&parse_source(source, dialect, &|| Ok(())).ok()?)
}

fn validate_source(source: &str) -> Result<(), Error> {
    if source.len() > 65_536 {
        return Err(Error::Limit);
    }
    if source.contains('\0') {
        return Err(Error::Contract("NUL in shell source"));
    }
    if source.trim().is_empty() {
        return Err(Error::Contract("empty shell source"));
    }
    Ok(())
}

fn parse_source(
    source: &str,
    dialect: Dialect,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Node, Error> {
    let opaque = || Node::Opaque {
        span: structure::Span {
            start: 0,
            end: source.len(),
        },
    };
    Ok(match dialect {
        Dialect::Posix | Dialect::Bash => structure::parse(source, dialect, checkpoint)?,
        Dialect::Powershell => powershell::parse(source, checkpoint)?.unwrap_or_else(opaque),
        Dialect::Cmd => cmd::parse(source, checkpoint)?.unwrap_or_else(opaque),
        Dialect::Unsupported => opaque(),
    })
}

pub(crate) fn validate_version(version: Option<&str>) -> Result<(), Error> {
    if version.is_some_and(|version| {
        version.is_empty() || version.len() > 64 || version.chars().any(char::is_control)
    }) {
        return Err(Error::Contract(
            "shell dialect version must be bounded reported text",
        ));
    }
    Ok(())
}

/// Only coverage produced by the complete dedicated native parser is admitted.
#[must_use]
pub fn supported_dialect(analysis: &Value) -> bool {
    match analysis["dialect"].as_str() {
        Some("bash" | "posix") => true,
        Some("powershell" | "cmd") => {
            analysis["native_coverage"] == "literal-native-v1"
                && matches!(
                    analysis["coverage"].as_str(),
                    Some("single-literal-invocation" | "structured-literal-operations")
                )
        }
        _ => false,
    }
}

/// A native dialect without complete coverage: source its parser could not
/// read, or a command that runs code no analysis vouches for, such as a script.
#[must_use]
pub fn unsupported_native(analysis: &Value) -> bool {
    native_dialect(analysis) && !supported_dialect(analysis)
}

/// Native source its dedicated parser could not read, so nothing is known
/// about the paths it reaches. Each parser reads the whole source or none of it.
#[must_use]
pub fn opaque_native(analysis: &Value) -> bool {
    native_dialect(analysis)
        && analysis["structure"]["kind"]
            .as_str()
            .is_none_or(|kind| kind == "opaque")
}

fn native_dialect(analysis: &Value) -> bool {
    matches!(
        analysis["dialect"].as_str(),
        Some("powershell" | "cmd" | "unsupported")
    )
}

/// Literal command-environment assignments whose span encloses `target` in the
/// same source unit. Returns `None` if `target` or an enclosing assignment
/// lacks span or literal `NAME=value` evidence.
#[must_use]
pub fn literal_command_assignments<'a>(
    operations: &'a [Value],
    target: &Value,
    include_code: bool,
) -> Option<Vec<(&'a str, &'a str)>> {
    let unit = target["source_unit"].as_u64()?;
    let start = target["span"]["start"].as_u64()?;
    let end = target["span"]["end"].as_u64()?;
    let mut assignments = Vec::new();
    for op in operations {
        let matched = match op["coverage"].as_str() {
            Some("literal-command-environment" | "checked-command-environment") => true,
            Some("code-environment") => include_code,
            _ => false,
        };
        if !matched || op["source_unit"].as_u64() != Some(unit) {
            continue;
        }
        let (Some(op_start), Some(op_end)) =
            (op["span"]["start"].as_u64(), op["span"]["end"].as_u64())
        else {
            return None;
        };
        if op_start <= start && end <= op_end {
            let words = op["assignments"].as_array()?;
            for word in words {
                let (name, value) = word["literal"].as_str()?.split_once('=')?;
                assignments.push((name, value));
            }
        }
    }
    Some(assignments)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RootArgv {
    StandaloneLiteral(structure::Span),
    /// One command whose own form is outside execution trust.
    Standalone,
    DirectList,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent analysis facts, each with its own lifetime"
)]
struct Analysis<'a> {
    evaluator: &'a Evaluator,
    working_files: Option<&'a crate::location::WorkingFiles>,
    direct_node: Option<structure::Span>,
    root_argv: Option<RootArgv>,
    /// Commands run by a trusted launched program, outside the host's view.
    trusted_launch_script: bool,
    /// The traversal is inside a command that a container runs.
    container: bool,
    /// Where the visited command may run instead, if an earlier `cd` can fail.
    other_folders: Vec<std::path::PathBuf>,
    checkpoint: &'a dyn Fn() -> Result<(), Error>,
    context: Request,
    directories: crate::location::directory::Directories,
    clients: ClientEnvironment<'a>,
    operations: Vec<Operation>,
    operation_limit: usize,
    /// Whether loops over wildcards are still checked for each file.
    wildcard_loops: bool,
    evidence_bytes: usize,
    complete: bool,
    unrecorded_ask: bool,
    dialect: Dialect,
    nested_bytes: usize,
    source_unit: usize,
    source_units: Vec<SourceUnit>,
    frames: Vec<control::Frame>,
    suppressed: bool,
    exit_bytes: usize,
}

/// The reported environment and its effects on shell and client analysis.
struct ClientEnvironment<'a> {
    reported: Option<&'a BTreeMap<String, String>>,
    node_preload: bool,
    http_configuration: crate::http_client::Environment,
    cdpath_empty: bool,
}

impl<'a> ClientEnvironment<'a> {
    fn reported(environment: Option<&'a BTreeMap<String, String>>) -> Self {
        Self {
            reported: environment,
            node_preload: environment
                .and_then(|environment| environment.get("NODE_OPTIONS"))
                .is_some_and(|options| node_preload_options(options)),
            http_configuration: environment
                .map_or_default(crate::http_client::Environment::reported),
            // Ordinary agent shells use cwd-relative lookup. Hidden shell-local
            // settings are outside this preview contract; reported CDPATH and
            // source-level environment changes still retain uncertainty.
            cdpath_empty: environment
                .is_none_or(|environment| environment.get("CDPATH").is_none_or(String::is_empty)),
        }
    }
}

fn redirection_actions(operator: &str) -> &'static [&'static str] {
    match operator {
        "<" => &["read"],
        "<>" => &["read", "write"],
        ">" | ">|" | ">>" | "&>" | "&>>" => &["write"],
        _ => &[],
    }
}

/// Syntax-only redirections open no ordinary path; their expansions and any
/// interpreter bodies still pass through the surrounding traversal.
fn inert_redirection(redirect: &structure::Redirection) -> Option<Coverage> {
    if matches!(redirect.operator.as_str(), "<<" | "<<-" | "<<<")
        && redirect
            .descriptor
            .as_ref()
            .is_none_or(|descriptor| descriptor.parse::<u32>().is_ok())
        && (redirect.operator == "<<<" || redirect.heredoc.is_some())
    {
        Some(Coverage::InlineInputRedirection)
    } else if !redirection_actions(&redirect.operator).is_empty()
        && redirect.target.literal.as_deref() == Some("/dev/null")
    {
        Some(Coverage::NullDeviceRedirection)
    } else if ["<&", ">&"].contains(&redirect.operator.as_str())
        && redirect.target.literal.as_deref().is_some_and(|value| {
            let number = value.strip_suffix('-').unwrap_or(value);
            value == "-" || (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
        })
    {
        Some(Coverage::DescriptorDuplication)
    } else {
        None
    }
}

impl Analysis<'_> {
    /// Expand unquoted pathname patterns as the shell will, from the folder
    /// it lists now. A word stays unresolved when an earlier part of the
    /// request may have changed the files it matches or the working folder,
    /// when its matches cannot be established, or when Bash and zsh list
    /// different files and what receives them is not `reads_only`.
    fn pathnames(
        &self,
        words: &[structure::Word],
        reads_only: bool,
        state: &State,
    ) -> Result<Option<Vec<structure::Word>>, Error> {
        let [directory] = state.cwd_paths.as_slice() else {
            return Ok(None);
        };
        if !matches!(self.dialect, Dialect::Bash | Dialect::Posix)
            || state.cwd_unknown
            || self.names_changed(state)
            || !words.iter().any(|word| glob::pattern(word).is_some())
        {
            return Ok(None);
        }
        let cwd = std::path::Path::new(&directory.physical);
        let access = crate::location::ReadAccess::new(
            std::path::Path::new(&self.context.project),
            cwd,
            self.evaluator.access_paths().clone(),
        );
        let folders = crate::location::glob::Folders {
            cwd,
            access: &access,
            scope: self.working_files,
            created: &state.created,
            checkpoint: self.checkpoint,
        };
        // A grep filter the shell would replace with file names is almost
        // never meant; keep the rewrite that quotes it.
        let grep_filter = expansion::quoted_grep_globs(words).is_some();
        let mut size = directory.physical.len() + self.context.project.len();
        let mut result = Vec::with_capacity(words.len());
        let mut readings = [Vec::new(), Vec::new()];
        let mut shells_differ = false;
        let resolve = |word: &structure::Word, path: String| {
            let mut resolved = word.clone();
            resolved.literal = Some(path);
            resolved.resolved = true;
            resolved
        };
        for word in words {
            let paths = match glob::pattern(word) {
                Some(pattern) if glob::default_settings(self.clients.reported, pattern) => {
                    folders.expand(pattern)?
                }
                _ => None,
            };
            // Either shell passes some of the listed files. Reading more of
            // them is the wider request, unless a name acts as an option.
            let paths = paths.filter(|paths| {
                paths.readings.is_none()
                    || reads_only && !paths.words.iter().any(|path| path.starts_with('-'))
            });
            let Some(paths) = paths else {
                size += word.raw.len();
                result.push(word.clone());
                for reading in &mut readings {
                    reading.push(word.clone());
                }
                continue;
            };
            if grep_filter && paths.words.first().is_some_and(|path| *path != word.raw) {
                return Ok(None);
            }
            shells_differ |= paths.readings.is_some();
            let passed = paths
                .readings
                .unwrap_or_else(|| [paths.words.clone(), paths.words.clone()]);
            for (reading, passed) in readings.iter_mut().zip(passed) {
                reading.extend(passed.into_iter().map(|path| resolve(word, path)));
            }
            size += paths.words.iter().map(String::len).sum::<usize>();
            result.extend(paths.words.into_iter().map(|path| resolve(word, path)));
            // Past the request bounds the pattern keeps its review and
            // explicit-filename guidance instead of failing validation.
            if result.len() > 257 || size > 65_536 {
                return Ok(None);
            }
        }
        if shells_differ {
            // A rule about exact arguments can restrict one shell's list and
            // not the files of both, so the strictest decision counts.
            let mut strictest = self.words_decision(&result, state)?;
            for reading in readings {
                let decision = self.words_decision(&reading, state)?;
                if decision > strictest {
                    strictest = decision;
                    result = reading;
                }
            }
        }
        Ok(Some(result))
    }

    /// Policy's decision for a command written as `words`. One with an
    /// unresolved word is decided elsewhere.
    fn words_decision(
        &self,
        words: &[structure::Word],
        state: &State,
    ) -> Result<Option<Decision>, Error> {
        let literal: Option<Vec<_>> = words.iter().map(|word| word.literal.clone()).collect();
        let Some((executable, arguments)) = literal.as_deref().and_then(<[String]>::split_first)
        else {
            return Ok(None);
        };
        let request = Request {
            executable: executable.clone(),
            arguments: arguments.to_vec(),
            ..self.context.clone()
        };
        let evaluation = self.contextual_argv(&request, state, &LiteralLaunch::default())?;
        Ok(Some(evaluation.decision))
    }

    /// Whether an earlier part of the request, other than a literal output it
    /// names, may have changed which files a folder holds.
    fn names_changed(&self, state: &State) -> bool {
        state.names_unknown
            || self
                .working_files
                .is_some_and(|scope| scope.filesystem_unknown)
    }

    /// What binding `name` to a value reaches besides this shell's later words.
    fn binding_reach(&self, name: &str, state: &State) -> bindings::Reach {
        // The shell sets `_` again for every command.
        if name == "_" {
            return bindings::Reach::Shell;
        }
        let observed = self
            .clients
            .reported
            .map(|environment| environment.contains_key(name))
            .or_else(|| {
                let files = self.working_files?;
                let names = files.nonempty_environment.as_ref()?;
                Some(names.contains(name) || files.empty_environment.contains(name))
            });
        if bindings::shell_setting(name)
            || bindings::dynamic_variable(name)
            || state.exported.contains(name)
            || observed == Some(true)
            || self.evaluator.code_variable(name).is_some()
        {
            bindings::Reach::Programs
        } else if observed.is_none() && name.bytes().any(|byte| byte.is_ascii_uppercase()) {
            bindings::Reach::Unknown
        } else {
            bindings::Reach::Shell
        }
    }

    /// Bind assignments that launch no command. Literal values that only this
    /// shell's later words use are allowed; any other needs the user's review.
    fn shell_assignments(
        &mut self,
        words: &[structure::Word],
        state: &mut State,
    ) -> Result<Decision, Error> {
        use bindings::Reach;
        let literal = AssignmentReview::literal(words);
        let names = literal.iter().flat_map(|review| &review.values);
        let reach = if literal.is_some() {
            names
                .clone()
                .map(|(name, _)| self.binding_reach(name, state))
                .max()
                .unwrap_or(Reach::Shell)
        } else {
            Reach::Programs
        };
        state.environment_unknown |= reach != Reach::Shell;
        bindings::assignments(words, state, self.dialect, false)?;
        if reach == Reach::Programs {
            self.complete = false;
            return Ok(Decision::Ask);
        }
        state
            .assigned
            .extend(names.map(|(name, _)| (*name).to_owned()));
        state.command_outcomes();
        Ok(Decision::Allow)
    }

    /// Ask when an assignment in this request names the program to run.
    fn assigned_program(
        &mut self,
        span: structure::Span,
        program: Option<&structure::Word>,
        state: &State,
    ) -> Result<Decision, Error> {
        let Some(variable) =
            program.and_then(|word| expansion::mentioned(&word.raw, &state.assigned))
        else {
            return Ok(Decision::Allow);
        };
        self.complete = false;
        self.record(
            Operation::new(
                Coverage::AssignedProgram,
                Decision::Ask,
                Data::Variable {
                    variable: variable.to_owned(),
                },
            )
            .at(span),
        )?;
        Ok(Decision::Ask)
    }

    fn simple_command(
        &mut self,
        span: structure::Span,
        words: &[structure::Word],
        redirections: &[structure::Redirection],
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        // Only the launched command reads the pipe: substitutions in redirection
        // targets and assignments, including their background jobs, do not. A
        // redirection that replaces, moves or closes descriptor 0, under any
        // spelling of its number, ends it.
        let (piped, stdin) = command_stdin(std::mem::take(&mut state.stdin), redirections, words);
        let redirects = self.redirections(redirections, words, state, depth)?;
        state.stdin_download = self.redirected_download(redirections, state.stdin_download);
        if words.is_empty() {
            // A redirect can be allowed on its own while an empty command
            // still asks. Keep this Ask in the split proof even without a row.
            self.unrecorded_ask = true;
            return Ok(redirects.max(Decision::Ask));
        }
        let prefix = words
            .iter()
            .take_while(|word| assignment(&word.raw))
            .count();
        if prefix > 0 {
            let expansions = self.expansions(&words[..prefix], state, depth)?;
            // A variable the environment already exports reaches every later
            // child, and zsh ties names such as `path` to PATH. Only a literal
            // value, unlike `$!` or `$(…)`, can be written into the commands.
            let coverage = if prefix < words.len() {
                Coverage::AssignmentPrefix
            } else if words.iter().all(|word| word.literal.is_some()) {
                Coverage::ShellAssignment
            } else {
                Coverage::ComputedAssignment
            };
            let assignment_operation = self.operations.len();
            self.record(
                Operation::new(
                    coverage,
                    Decision::Ask,
                    Data::Assignments {
                        assignments: words[..prefix].to_vec(),
                        code_variables: Vec::new(),
                        guidance_from_launch: false,
                    },
                )
                .at(span),
            )?;
            if prefix == words.len() {
                let decision = self.shell_assignments(words, state)?;
                self.operations[assignment_operation].decision = decision;
                return Ok(expansions.max(redirects).max(decision));
            }
            let mut launch = state.clone();
            launch.environment_unknown = true;
            launch.stdin = crate::location::StdinSource::from_pipe(piped);
            let operands =
                positional_words(&words[prefix..], state, self.dialect, self.checkpoint)?;
            // Operand expansion uses the parent values. Temporary assignment
            // bindings are then visible to a called function's body.
            bindings::assignments(&words[..prefix], &mut launch, self.dialect, true)?;
            let mut assignments = AssignmentReview::literal(&words[..prefix]);
            let decision = self.command(
                span,
                &operands,
                &mut launch,
                depth,
                CommandContext {
                    operand_state: Some(state),
                    assignments: assignments.as_mut(),
                    ..Default::default()
                },
            )?;
            if self.dialect == Dialect::Bash
                && operands
                    .first()
                    .and_then(|word| word.literal.as_ref())
                    .is_some_and(|name| state.functions.contains_key(name))
            {
                bindings::restore_prefix(&words[..prefix], state, &mut launch);
            }
            if words[prefix]
                .literal
                .as_deref()
                .is_none_or(|name| opaque_executable(name) || state.functions.contains_key(name))
            {
                state.join(&launch);
            }
            // The temporary bindings end with the launch, while its filesystem
            // effects can invalidate observations used by subsequent commands.
            state.subshell_effects(&launch);
            let assignment_decision =
                self.prefix_assignments(assignment_operation, assignments.as_ref());
            return Ok(decision
                .max(expansions)
                .max(redirects)
                .max(assignment_decision));
        }
        state.stdin = stdin;
        let trust_form = self.trust_form(span, words, redirections);
        Ok(self
            .command(
                span,
                words,
                state,
                depth,
                CommandContext {
                    trust_form,
                    ..Default::default()
                },
            )?
            .max(redirects))
    }

    /// Whether a command without assignments may use execution trust as a
    /// direct list member or pipeline stage, whether all of its words are
    /// directly supplied literals (for inline-code trust), and otherwise why
    /// its form is outside each trust mode.
    fn trust_form(
        &self,
        span: structure::Span,
        words: &[structure::Word],
        redirections: &[structure::Redirection],
    ) -> TrustForm {
        let all_literal = words.iter().all(|word| word.literal.is_some());
        let expanded = !literal_or_wildcards(words);
        // Piped input reaches a trusted stage as data for the code its rule
        // trusts; a rule must not trust a command that reads code from it.
        let direct_list_command = self.root_argv == Some(RootArgv::DirectList)
            && self.source_unit == 0
            && redirections.is_empty()
            && !expanded;
        let execution_gap = if !redirections.is_empty() {
            Some(TrustGap::Redirected)
        } else if direct_list_command || self.root_argv == Some(RootArgv::StandaloneLiteral(span)) {
            None
        } else if expanded
            && self.source_unit == 0
            && matches!(
                self.root_argv,
                Some(RootArgv::Standalone | RootArgv::DirectList)
            )
        {
            // In any other position, writing the words out would still ask.
            Some(TrustGap::Expanded)
        } else {
            Some(TrustGap::Form)
        };
        let inline_gap = execution_gap.or_else(|| (!all_literal).then_some(TrustGap::Wildcard));
        let direct_inline = inline_gap.is_none() && self.source_unit == 0;
        TrustForm {
            direct_list_command,
            direct_inline,
            execution_gap,
            inline_gap,
        }
    }

    /// Literal assignments to a command evaluated on its own are decided by
    /// their variables; any other prefix keeps the user's review.
    fn prefix_assignments(
        &mut self,
        operation: usize,
        review: Option<&AssignmentReview<'_>>,
    ) -> Decision {
        let Some((review, (coverage, decision))) =
            review.and_then(|review| review.outcome().map(|outcome| (review, outcome)))
        else {
            self.complete = false;
            return Decision::Ask;
        };
        let operation = &mut self.operations[operation];
        operation.coverage = coverage;
        operation.decision = decision;
        if let Data::Assignments {
            code_variables,
            guidance_from_launch,
            ..
        } = &mut operation.data
        {
            code_variables.clone_from(&review.code);
            *guidance_from_launch = review.guidance_from_launch;
        }
        self.complete &= decision == Decision::Allow;
        decision
    }

    fn define_function(
        &mut self,
        name: &str,
        body: &Node,
        state: &mut State,
    ) -> Result<Decision, Error> {
        self.complete = false;
        state.functions.insert(
            name.into(),
            vec![FunctionBinding {
                body: Rc::new(body.clone()),
                source_unit: self.source_unit,
                dialect: self.dialect,
            }],
        );
        state.defined_functions.insert(name.into());
        self.record(Operation::new(
            Coverage::FunctionDefinition,
            Decision::Ask,
            Data::Named { name: name.into() },
        ))?;
        Ok(Decision::Ask)
    }

    fn redirections(
        &mut self,
        redirections: &[structure::Redirection],
        words: &[structure::Word],
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        let flow = redirection::analyze(redirections);
        // Descriptor evidence moves into the report; traversal needs only the
        // final stdin target to find interpreter bodies supplied by redirects.
        let stdin = flow.stdin.clone();
        let mut decision = if flow.syntax_complete {
            Decision::Allow
        } else {
            Decision::Ask
        };
        if !redirections.is_empty() {
            self.record(Operation::new(
                Coverage::DescriptorFlow,
                decision,
                Data::Descriptor {
                    descriptor_flow: flow,
                },
            ))?;
        }
        for (index, redirection) in redirections.iter().enumerate() {
            let opened = self.file_redirection(redirection, state)?;
            if opened != Decision::Allow {
                self.complete = false;
            }
            decision = decision.max(opened);
            if let Some(body) = &redirection.heredoc {
                if body.expand {
                    let substitutions = structure::heredoc_substitutions(
                        &body.source,
                        body.span.start,
                        self.checkpoint,
                    )?;
                    // As for word substitutions: the nested commands may
                    // change the filesystem, and their state is discarded.
                    if !substitutions.is_empty() {
                        state.filesystem_mutation();
                    }
                    for mut substitution in substitutions {
                        substitution.span = structure::heredoc_span(body, substitution.span);
                        decision = decision.max(self.substitution(&substitution, state, depth)?);
                    }
                    if expansion::heredoc_may_mutate(body) {
                        state.variables.clear();
                        state.environment_unknown = true;
                        self.complete = false;
                        self.record(
                            Operation::new(
                                Coverage::PossibleExpansionMutation,
                                Decision::Ask,
                                Data::Empty {},
                            )
                            .at(body.span),
                        )?;
                        decision = decision.max(Decision::Ask);
                    }
                }
                if let Some(dialect) = stdin_shell(words, state)
                    && stdin == (redirection::Target::Heredoc { index })
                {
                    decision =
                        decision.max(self.heredoc_script(words, state, body, dialect, depth)?);
                }
            } else {
                decision = decision.max(self.expansions(
                    std::slice::from_ref(&redirection.target),
                    state,
                    depth,
                )?);
                if stdin == (redirection::Target::HereString { index })
                    && let Some(dialect) = stdin_shell(words, state)
                    && let Some(source) = &redirection.target.literal
                {
                    decision = decision.max(self.stdin_script(
                        words,
                        state,
                        StdinScript {
                            dialect,
                            source,
                            span: redirection.target.span,
                            kind: "interpreter-here-string",
                        },
                        depth,
                    )?);
                }
            }
        }
        Ok(decision)
    }

    fn heredoc_script(
        &mut self,
        words: &[structure::Word],
        state: &State,
        body: &structure::HereDoc,
        dialect: Dialect,
        depth: usize,
    ) -> Result<Decision, Error> {
        let limit = MAX_NESTED_BYTES.saturating_sub(self.nested_bytes);
        let mut mutated;
        let expansion_state =
            if body.expand && words.iter().any(|word| expansion::may_mutate(word, state)) {
                mutated = state.clone();
                mutated.variables.clear();
                &mutated
            } else {
                state
            };
        let expanded = expansion::heredoc_body(body, expansion_state, limit, self.checkpoint)?;
        let mut decision = Decision::Allow;
        if !expanded.complete {
            self.complete = false;
            self.record(
                Operation::new(Coverage::Opaque, Decision::Ask, Data::Empty {}).at(body.span),
            )?;
            decision = Decision::Ask;
        }
        let script = self.stdin_script(
            words,
            expansion_state,
            StdinScript {
                dialect,
                source: &expanded.source,
                span: body.span,
                kind: "interpreter-heredoc",
            },
            depth,
        )?;
        Ok(decision.max(script))
    }

    fn stdin_script(
        &mut self,
        words: &[structure::Word],
        state: &State,
        script: StdinScript<'_>,
        depth: usize,
    ) -> Result<Decision, Error> {
        if script.source.trim().is_empty() {
            return Ok(Decision::Allow);
        }
        let previous = self.dialect;
        self.dialect = script.dialect;
        let mut launch = state.clone();
        launch.environment_unknown = true;
        launch.functions.clear();
        launch.defined_functions.clear();
        launch.locals.clear();
        bindings::stdin_environment(words, &mut launch, previous)?;
        launch.positionals = Some(Vec::new());
        launch.arg0 = None;
        let result = self.embedded(script.source, script.span, script.kind, launch, depth);
        self.dialect = previous;
        result
    }

    fn file_redirection(
        &mut self,
        redirect: &structure::Redirection,
        state: &mut State,
    ) -> Result<Decision, Error> {
        use crate::policy::resolution::normalized::{Context, Input};
        if let Some(coverage) = inert_redirection(redirect) {
            self.record(
                Operation::new(
                    coverage,
                    Decision::Allow,
                    Data::Redirection {
                        redirection: redirect.clone(),
                        context: None,
                    },
                )
                .at(redirect.span),
            )?;
            return Ok(Decision::Allow);
        }
        let actions = redirection_actions(&redirect.operator);
        let Some(path) = redirect
            .target
            .literal
            .as_deref()
            .filter(|_| !state.cwd_unknown && !actions.is_empty())
        else {
            // An output whose file is unresolved can still create a name.
            if !redirect.operator.starts_with('<') || redirect.operator == "<>" {
                state.output_opening();
            }
            self.record(
                Operation::new(
                    Coverage::Redirection,
                    Decision::Ask,
                    Data::Redirection {
                        redirection: redirect.clone(),
                        context: Some(
                            ReportFacts::cwd(!state.cwd_unknown)
                                .cwd_from_cd(state.unresolved_cd.as_ref()),
                        ),
                    },
                )
                .at(redirect.span),
            )?;
            return Ok(Decision::Ask);
        };
        let context = Context {
            cwd: self.context.cwd.clone(),
            environment: None,
            working_files: self.working_files.cloned(),
        };
        let mut decision = Decision::Allow;
        for action in actions {
            let input = Input::File {
                action: (*action).into(),
                sources: if *action == "read" {
                    vec![path.into()]
                } else {
                    vec![]
                },
                destination: (*action == "write").then(|| path.into()),
                recursive: false,
                original_input: json!({"operator":redirect.operator,"target":path}),
            };
            let evaluation = self.evaluator.evaluate_resource(
                &self.context,
                &input,
                &context,
                self.checkpoint,
            )?;
            decision = decision.max(evaluation.decision);
            self.record(
                Operation::new(
                    Coverage::FileRedirection,
                    evaluation.decision,
                    Data::File {
                        normalized_request: input,
                        evaluation: Box::new(evaluation),
                        context: ReportFacts::cwd(true),
                    },
                )
                .at(redirect.span),
            )?;
        }
        if actions.contains(&"write") {
            state.output_file(&std::path::Path::new(&self.context.cwd).join(path));
        }
        Ok(decision)
    }

    fn embedded(
        &mut self,
        source: &str,
        span: structure::Span,
        kind: &str,
        mut state: State,
        depth: usize,
    ) -> Result<Decision, Error> {
        self.frames
            .push(control::Frame::new(control::Kind::Process));
        let result = self.embedded_state(source, span, kind, &mut state, depth);
        self.frames.pop();
        result
    }

    fn embedded_state(
        &mut self,
        source: &str,
        span: structure::Span,
        kind: &str,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        self.nested_bytes += source.len();
        if self.nested_bytes > MAX_NESTED_BYTES {
            return Err(Error::Limit);
        }
        let nested = structure::parse(source, self.dialect, self.checkpoint)?;
        let old_unit = self.source_unit;
        self.source_unit = self.source_units.len();
        let unit = self.source_unit;
        self.source_units.push(SourceUnit {
            source: source.into(),
            dialect: self.dialect,
            dialect_version: None,
            parent: Some(SourceParent {
                source_unit: old_unit,
                span,
                kind: kind.into(),
            }),
            structure: None,
        });
        let result = self.visit(&nested, state, depth + 1);
        self.source_units[unit].structure = Some(nested);
        self.source_unit = old_unit;
        result
    }

    fn record(&mut self, mut operation: Operation) -> Result<(), Error> {
        if self.operations.len() >= self.operation_limit {
            return Err(Error::Limit);
        }
        operation.source_unit = self.source_unit;
        operation.cwd.clone_from(match &operation.data {
            Data::Invocation { request, .. } => &request.cwd,
            _ => &self.context.cwd,
        });
        operation.dialect = self.dialect;
        self.evidence_bytes += budget::measure(
            &operation,
            budget::MAX_EVIDENCE_BYTES.saturating_sub(self.evidence_bytes),
            self.checkpoint,
        )?;
        self.operations.push(operation);
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one shell operation orders expansion, wrapper and function evaluation before argv"
    )]
    fn command(
        &mut self,
        span: structure::Span,
        words: &[structure::Word],
        state: &mut State,
        depth: usize,
        context: CommandContext<'_, '_>,
    ) -> Result<Decision, Error> {
        (self.checkpoint)()?;
        if depth > 32 {
            return Err(Error::Limit);
        }
        // Only this command reads the pipe; wrapped, nested and function
        // launches analyzed from here are treated as reading their own input.
        let stdin = std::mem::take(&mut state.stdin);
        let written = words;
        let mut resolved = positional_words(written, state, self.dialect, self.checkpoint)?;
        let reads_only = resolved
            .first()
            .and_then(|word| word.literal.as_deref())
            .is_some_and(|name| crate::location::inspects_only(name, None));
        if let Some(expanded) = self.pathnames(&resolved, reads_only, state)? {
            resolved = expanded;
        }
        let words = resolved.as_slice();
        if words.is_empty() {
            self.complete = false;
            self.record(Operation::new(Coverage::Opaque, Decision::Ask, Data::Empty {}).at(span))?;
            return Ok(Decision::Ask);
        }
        let wrapper = wrapper_offset(words).filter(|_| {
            (words[0].literal.as_deref() != Some("builtin") || self.dialect == Dialect::Bash)
                && (context.bypass_functions
                    || !words[0]
                        .literal
                        .as_ref()
                        .is_some_and(|name| state.functions.contains_key(name)))
        });
        let stdin = if wrapper.is_none() {
            stdin
        } else {
            crate::location::StdinSource::Unverified
        };
        let piped = stdin.is_pipe();
        let program = self.assigned_program(span, written.first(), state)?;
        let plain = context.assignments.is_none() && context.operand_state.is_none();
        if plain && let Some(decision) = self.output_comparison(span, words, state, depth, piped)? {
            return Ok(decision.max(program));
        }
        let mut expansions = self
            .expansions(
                &words[..wrapper.map_or(words.len(), |wrapper| wrapper.offset)],
                state,
                depth,
            )?
            .max(program);
        let mut env_wrapper = None;
        if let Some(wrapper) = wrapper {
            let mut assignments = wrapper.env_assignments(written, &words[wrapper.offset]);
            expansions = expansions.max(self.wrapper(
                span,
                words,
                state,
                wrapper,
                depth,
                CommandContext {
                    external: context.external,
                    operand_state: context.operand_state,
                    assignments: assignments.as_mut(),
                    ..Default::default()
                },
            )?);
            // An env that only sets literal values, unsets variables or
            // changes folder adds no decision of its own once its command was
            // evaluated; its assignments are decided by their variables.
            if let Some(review) = &assignments
                && let Some((coverage, decision)) = review.outcome()
            {
                env_wrapper = Some(if review.allowed {
                    "checked-command-environment"
                } else {
                    "literal-command-environment"
                });
                self.record(
                    Operation::new(
                        coverage,
                        decision,
                        Data::Assignments {
                            // Only the trailing NAME=value words: env's options
                            // come first, and an option such as
                            // `--unset=NAME` is not a value whose path native
                            // hooks should inspect.
                            assignments: words
                                [wrapper.offset - review.values.len()..wrapper.offset]
                                .to_vec(),
                            code_variables: review.code.clone(),
                            guidance_from_launch: review.guidance_from_launch,
                        },
                    )
                    .at(span),
                )?;
                if decision != Decision::Allow {
                    self.complete = false;
                    expansions = expansions.max(decision);
                }
            }
        }
        if let Some(name) = words[0].literal.as_deref()
            && !context.bypass_functions
            && !(self.dialect == Dialect::Posix && control::special_builtin(name))
            && let Some(bindings) = state.functions.get(name).cloned()
        {
            self.complete = false;
            self.record(
                Operation::new(
                    Coverage::FunctionCall,
                    Decision::Ask,
                    Data::Named { name: name.into() },
                )
                .at(span),
            )?;
            return Ok(self
                .function_calls(words, bindings, state, depth, context.operand_state)?
                .max(expansions));
        }
        let downloaded = wrapper
            .is_none()
            .then(|| self.runs_download(words, state))
            .flatten();
        if downloaded == Some(Download::Untrusted) {
            expansions = expansions.max(self.refuse_download(span)?);
        }
        let literal: Option<Vec<_>> = words.iter().map(|word| word.literal.clone()).collect();
        let Some(words) = literal else {
            // An unresolved executable can change shell state. Opaque operands
            // of a known literal name do not themselves change parent cwd/env;
            // command/process substitutions run in isolated shell environments.
            if let Some(name) = words[0].literal.as_deref() {
                // Prefix assignments affect the launch environment, not the
                // already-expanded operands (including symbolic PID origins).
                if let Some(targets) =
                    provenance::kill_targets(words, context.operand_state.unwrap_or(state))
                {
                    return Ok(expansions.max(self.background_kill(span, words, state, &targets)?));
                }
                if plain
                    && let Some(decision) =
                        self.unknown_search_pattern(span, words, state, piped)?
                {
                    return Ok(expansions.max(decision));
                }
                let decision = self.unknown_arguments(
                    span,
                    words,
                    state,
                    context.operand_state.unwrap_or(state),
                )?;
                control::transfer(
                    &[name.into(), "unknown-control-operand".into()],
                    &mut self.frames,
                    state,
                    self.suppressed,
                    &mut self.exit_bytes,
                )?;
                state_effect(name, None, state);
                // Unknown operands can still name links or renames.
                if unknown_operands_may_change(name) {
                    state.filesystem_mutation_by(Some(name));
                }
                record_env_program(
                    state,
                    Some(name),
                    context.assignments.is_some() || state.environment_unknown,
                );
                state.command_outcomes();
                return Ok(expansions.max(decision));
            }
            self.complete = false;
            state.unknown_cwd(false);
            state.filesystem_mutation();
            state.command_outcomes();
            state.environment_unknown = true;
            state.brace_expansion = BraceExpansion::Unknown;
            state.variables.clear();
            state.defined_functions.clear();
            let rewrite = expansion::unresolved_word(words, |word| word.literal.is_none());
            self.record(
                Operation::new(
                    Coverage::Opaque,
                    Decision::Ask,
                    Data::Unresolved { rewrite },
                )
                .at(span),
            )?;
            return Ok(expansions.max(Decision::Ask));
        };
        // A wrapper launches the real command itself, so the pipe is not
        // attributed to the wrapper's request.
        let assignments = context
            .assignments
            .filter(|_| !resolved[0].resolved && !control::special_builtin(&words[0]));
        // Inside a group, function or `eval`, another command may have read part
        // of the download first.
        let trusted_download = downloaded == Some(Download::Trusted)
            && piped
            && !context.external
            && !state.environment_unknown
            && download::plain_stdin_launch(&words);
        Ok(self
            .literal_command(
                span,
                &words,
                state,
                depth,
                LiteralLaunch {
                    stdin,
                    trusted_download,
                    external: context.external,
                    env_wrapper,
                    assignments,
                    // A wrapper's own review explains its launch.
                    trust_form: if wrapper.is_none() {
                        context.trust_form
                    } else {
                        TrustForm::default()
                    },
                },
            )?
            .max(expansions))
    }

    /// Refuse a command that runs downloaded output as it arrives.
    fn refuse_download(&mut self, span: structure::Span) -> Result<Decision, Error> {
        self.record(
            Operation::new(Coverage::DownloadedCode, Decision::Deny, Data::Empty {}).at(span),
        )?;
        Ok(Decision::Deny)
    }

    /// The request up to its first unknown argument, which is what a bound on
    /// unknown arguments may rely on.
    fn known_prefix(&self, words: &[structure::Word]) -> Option<Request> {
        let (name, arguments) = words.split_first()?;
        Some(Request {
            executable: name.literal.clone()?,
            arguments: arguments
                .iter()
                .map_while(|word| word.literal.clone())
                .collect(),
            ..self.context.clone()
        })
    }

    /// `operands` is the state the words expanded in, before any assignment
    /// prefix in `state`.
    fn unknown_arguments(
        &mut self,
        span: structure::Span,
        words: &[structure::Word],
        state: &State,
        operands: &State,
    ) -> Result<Decision, Error> {
        self.complete = false;
        let request = self
            .known_prefix(words)
            .ok_or(Error::Contract("known executable required"))?;
        // An unknown word may still be followed by an option for the output.
        let arguments: Vec<_> = words[1..]
            .iter()
            .map(|word| word.literal.as_deref().unwrap_or_default())
            .collect();
        let prints_download = crate::http_client::prints_download(&request.executable, &arguments);
        let evaluation = self.evaluator.evaluate_unknown_arguments(
            &request,
            self.checkpoint,
            !state.cwd_unknown,
        )?;
        budget::measure(
            &evaluation,
            budget::MAX_EVIDENCE_BYTES.saturating_sub(self.evidence_bytes),
            self.checkpoint,
        )?;
        // An opaque operand still needs ordinary shell analysis. Only a known
        // command-running action triggers the stricter find-exec decision.
        let unvalidated_find = find_exec::launches(
            &request.executable,
            words[1..]
                .iter()
                .map(|word| word.literal.as_deref().unwrap_or(".")),
        );
        let decision = if unvalidated_find {
            Decision::Deny
        } else {
            evaluation.decision.max(Decision::Ask)
        };
        let mut status_only = false;
        for word in words.iter().filter(|word| word.literal.is_none()) {
            status_only = expansion::status_only(word, self.dialect)?;
            if !status_only {
                break;
            }
        }
        self.record(
            Operation::new(
                if unvalidated_find {
                    Coverage::UnvalidatedFindExec
                } else if status_only {
                    Coverage::RuntimeStatusArguments
                } else {
                    Coverage::OpaqueArguments
                },
                decision,
                Data::Invocation {
                    request,
                    evaluation: Box::new(evaluation),
                    detail: Box::new(Invocation::Bound {
                        evaluation_model: "known-executable-restriction-bound",
                        context: self.state_facts(state).arguments(false),
                        rewrite: expansion::quoted_grep_globs(words)
                            .map(ArgumentRewrite::QuoteGrepGlob)
                            .or_else(|| {
                                words
                                    .iter()
                                    .filter(|word| expansion::grep_filter(word).is_none())
                                    .find_map(glob::pattern)
                                    .map(|pattern| ArgumentRewrite::ListFiles {
                                        pattern: pattern.to_owned(),
                                        files_changed: state.filesystem_unknown
                                            || self.names_changed(state),
                                        file_change: state.file_change_cause.clone(),
                                    })
                            })
                            .or_else(|| grep_pattern::rewrite(words, &self.context.cwd))
                            .or_else(|| expansion::unresolved_variable(words, operands))
                            .or_else(|| {
                                expansion::unresolved_word(words, |word| word.literal.is_none())
                            }),
                    }),
                },
            )
            .at(span)
            .printing_download(prints_download),
        )?;
        Ok(decision)
    }

    fn background_kill(
        &mut self,
        span: structure::Span,
        words: &[structure::Word],
        state: &State,
        targets: &[provenance::Job],
    ) -> Result<Decision, Error> {
        self.complete = false;
        let request = self.known_prefix(words).expect("known kill executable");
        let evaluation = self.evaluator.evaluate_unknown_arguments(
            &request,
            self.checkpoint,
            !state.cwd_unknown,
        )?;
        budget::measure(
            &evaluation,
            budget::MAX_EVIDENCE_BYTES.saturating_sub(self.evidence_bytes),
            self.checkpoint,
        )?;
        let decision = evaluation.decision.max(Decision::Ask);
        self.record(
            Operation::new(
                Coverage::BackgroundJobKill,
                decision,
                Data::Invocation {
                    request,
                    evaluation: Box::new(evaluation),
                    detail: Box::new(Invocation::Kill {
                        targets: targets.to_vec(),
                        runtime_ownership: "unverified",
                        evaluation_model: "known-executable-restriction-bound",
                        context: self.state_facts(state).arguments(false),
                    }),
                },
            )
            .at(span),
        )?;
        Ok(decision)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one command transition records evidence before nested code and applies cwd/status outcomes in that order"
    )]
    fn literal_command(
        &mut self,
        span: structure::Span,
        words: &[String],
        state: &mut State,
        depth: usize,
        mut launch: LiteralLaunch<'_, '_>,
    ) -> Result<Decision, Error> {
        let request = Request {
            executable: words[0].clone(),
            arguments: words[1..].to_vec(),
            ..self.context.clone()
        };
        if find_exec::launches(
            &request.executable,
            request.arguments.iter().map(String::as_str),
        ) {
            let decision = self.find_exec(span, request, state)?;
            state.filesystem_mutation_by(Some(&words[0]));
            return Ok(decision);
        }
        let loop_transfer = control::resolved_loop_transfer(words, &self.frames);
        let literal_exit = control::literal_exit(words);
        let resolved_transfer = loop_transfer || literal_exit;
        // The plain PATH `mkdir` only adds directories; any other command, or
        // one launched with a changed environment, may link or rename paths.
        let environment_changed = launch.assignments.is_some() || state.environment_unknown;
        let creates_directories = words[0] == "mkdir" && !environment_changed;
        // A sed edit in place that creates nothing only replaces existing names.
        let edits_in_place =
            !environment_changed && crate::location::text_creates_no_names(&words[0], &words[1..]);
        // Logical `cd .` changes to `$PWD` by name, so after a possible
        // mutation it is a fresh target like any other.
        // A program launched by env or nohup is never the shell's own `cd`.
        let same_directory = !launch.external
            && !state.cwd_unknown
            && !state.filesystem_unknown
            && same_directory(words, &request.cwd);
        let directory_change = words[0] == "cd" && !launch.external && !same_directory;
        let target_directory = if directory_change && !self.trusted_launch_script {
            cwd::resolve(
                words,
                state,
                self.clients.cdpath_empty,
                &request.project,
                &self.directories,
                self.checkpoint,
            )?
        } else {
            cwd::Target::default()
        };
        let resolved_directory = target_directory.directory.is_some();
        let arg_refs: Vec<_> = words[1..].iter().map(String::as_str).collect();
        let filesystem_known = self.filesystem_known(state);
        let stable = !state.cwd_unknown && filesystem_known;
        let syntax_check = !environment_changed
            && self
                .syntax_check_file(&words[0], &arg_refs, &request.cwd, stable)
                .is_some();
        let opaque = (opaque_executable(&words[0])
            && !version_query(words)
            && !builtin_query(words)
            && !syntax_check
            && !same_directory
            && !resolved_directory
            && !resolved_transfer)
            || bindings::printf_mutates(words);
        let executable_name = words[0].rsplit('/').next().unwrap_or_default();
        let shell_run = crate::location::shell_script_file(&words[0], &arg_refs);
        let shell_startup_env = shell_run
            .as_ref()
            .and_then(|run| self.shell_startup_env(&words[0], run.no_rcs));
        let interpreter = bindings::script_interpreter(executable_name) || shell_run.is_some();
        let direct_command = self.root_argv == Some(RootArgv::StandaloneLiteral(span))
            || launch.trust_form.direct_list_command;
        launch.trust_form.direct_list_command &= opaque && interpreter;
        let environment_known = !state.environment_unknown;
        let effects = crate::effects::classify(&request);
        // Cwd determines contextual rule eligibility. Submitted constructs and
        // unresolved operands have their own coverage checks.
        let unknown_context = state.cwd_unknown;
        let (mut evaluation, policy_request) =
            self.contextual_evaluation(&request, state, &launch)?;
        if let Some(review) = launch.assignments.as_deref_mut() {
            review.allowed = evaluation.evaluation().allows_command_environment();
            review.evaluated = true;
            for &(name, _) in &review.values {
                if !review.code.iter().any(|known| known.name == name)
                    && let Some(code) = self.evaluator.code_variable(name)
                {
                    review.code.push(code);
                }
            }
        }
        // The env launcher itself yields to the command it runs; authored
        // Ask and Deny rules for env still apply.
        if let Some(reason) = launch.env_wrapper
            && (evaluation.unmatched_ask()
                || evaluation.decision == Decision::Deny && evaluation.unmatched_fallback())
        {
            evaluation.allow_checked_fallback(reason, reason);
        }
        if launch.trusted_download && evaluation.evaluation().trusted_exec_fallback() {
            evaluation.allow_checked_fallback(TRUSTED_DOWNLOAD, TRUSTED_DOWNLOAD);
        }
        let trusted_node = self.direct_node == Some(span)
            && !self.evaluator.effective().explicit_access()
            && opaque
            && !unknown_context
            && !state.environment_unknown
            && node::allowed(&request, &evaluation, self.evaluator.codex_prefixes());
        let trusted_execution = (self.root_argv == Some(RootArgv::StandaloneLiteral(span))
            || launch.trust_form.direct_list_command)
            && !unknown_context
            && environment_known
            && shell_startup_env.is_none()
            && policy_request.is_none()
            && interpreter
            && evaluation.evaluation().allows_trusted_execution();
        let allows_inline = evaluation.evaluation().allows_trusted_inline_code();
        let inline_invocation = bindings::inline_code_invocation(&words[0], &arg_refs);
        let inline_startup_env = (allows_inline && inline_invocation)
            .then(|| self.inline_startup_env(&words[0]))
            .flatten();
        let trusted_inline_code = launch.trust_form.direct_inline
            && !unknown_context
            && environment_known
            && inline_startup_env.is_none()
            && policy_request.is_none()
            && opaque
            && inline_invocation
            && allows_inline;
        let agent_review = direct_command
            && !unknown_context
            && environment_known
            && shell_startup_env.is_none()
            && policy_request.is_none()
            && !trusted_execution
            && !trusted_inline_code
            && !trusted_node
            && evaluation.evaluation().allows_agent_review();
        let needs_review = (opaque
            && !trusted_node
            && !trusted_execution
            && !trusted_inline_code
            && !launch.trusted_download
            && launch.env_wrapper.is_none())
            || agent_review;
        // `allows_inline && inline_invocation` is checked alongside `interpreter`
        // because shells running `-c` are opaque without matching `shell_script_file`.
        let interpreter_needs_review = needs_review
            && evaluation.decision == Decision::Allow
            && (interpreter || (allows_inline && inline_invocation))
            && !agent_review;
        let form_gap = if allows_inline && inline_invocation {
            launch.trust_form.inline_gap
        } else {
            launch.trust_form.execution_gap
        };
        let gaps = Gaps {
            trust: form_gap.filter(|_| !unknown_context),
            environment: self.environment_gap(state),
            startup_env: inline_startup_env
                .or(shell_startup_env)
                .filter(|_| !unknown_context),
            files_unknown: state.filesystem_unknown,
            links_changed: state.links_changed,
            links_cause: state.links_cause.clone(),
            outputs_only: state.filesystem_unknown
                && !bindings::loads_files(&words[0], &arg_refs)
                && state.writes.known().is_some(),
            file_change: state.file_change_cause.clone(),
        };
        let outer_inline_literal =
            launch.trust_form.direct_inline && !unknown_context && environment_known;
        let indirect = self.tool_nested(
            effects.as_ref(),
            span,
            state,
            depth,
            Some(&evaluation),
            outer_inline_literal.then_some(words),
        )?;
        budget::measure(
            &evaluation,
            budget::MAX_EVIDENCE_BYTES.saturating_sub(self.evidence_bytes),
            self.checkpoint,
        )?;
        let mut decision = evaluation.decision;
        // A resolved loop transfer has no external invocation of its own.
        // Preserve authored Ask/Deny rules, but not the unmatched-command fallback.
        if loop_transfer && evaluation.unmatched_ask() {
            decision = Decision::Allow;
        }
        if (same_directory || resolved_directory || literal_exit) && evaluation.unmatched_fallback()
        {
            decision = Decision::Allow;
        }
        if needs_review || unknown_context {
            // The report tracks interpreter-only gaps separately so guidance
            // can require complete coverage of the rest of the compound request.
            self.complete &= (interpreter_needs_review || agent_review) && !unknown_context;
            decision = decision.max(Decision::Ask);
        }
        let transition = target_directory
            .directory
            .as_ref()
            .map(|target| Transition {
                cwd_success: target.physical.clone(),
                cwd_failure: request.cwd.clone(),
                logical_cwd_success: target.logical.clone(),
            });
        let coverage = if same_directory {
            Coverage::UnchangedWorkingDirectory
        } else if resolved_directory && target_directory.missing.is_some() {
            Coverage::MissingWorkingDirectoryChange
        } else if resolved_directory {
            Coverage::ObservedWorkingDirectoryChange
        } else if resolved_transfer && decision == Decision::Allow {
            Coverage::ResolvedControlTransfer
        } else if needs_review || unknown_context {
            Coverage::Partial
        } else {
            Coverage::LiteralArgv
        };
        let uncovered_code_variables = launch
            .assignments
            .as_deref()
            .zip(evaluation.evaluation().command_environment_ask())
            .map_or_else(Vec::new, |(review, (check, name))| {
                let unlisted = check
                    .evidence
                    .as_ref()
                    .and_then(|evidence| evidence["other_unlisted_variables"].as_array());
                review
                    .code
                    .iter()
                    .filter(|variable| {
                        variable.name == name
                            || unlisted.is_some_and(|names| {
                                names
                                    .iter()
                                    .any(|name| name.as_str() == Some(variable.name.as_str()))
                            })
                    })
                    .cloned()
                    .collect()
            });
        let mut operation = Operation::new(
            coverage,
            decision,
            Data::Invocation {
                request,
                evaluation: Box::new(evaluation),
                detail: Box::new(Invocation::Literal {
                    interpreter_needs_review,
                    agent_review,
                    gaps,
                    uncovered_code_variables,
                    effects: effects.map(Box::new),
                    evaluation_model: if state.cwd_unknown {
                        "cwd-independent-restriction-bound"
                    } else {
                        "literal-argv"
                    },
                    context: self.state_facts(state),
                    policy_request: policy_request.map(Box::new),
                    transition,
                    stdin: launch.stdin.is_pipe().then_some("pipe"),
                }),
            },
        )
        .at(span);
        operation
            .missing_folder
            .clone_from(&target_directory.missing);
        if let Some(review) = launch.assignments {
            review.guidance_from_launch = operation.command_environment_ask().is_some();
        }
        self.record(operation)?;
        decision = decision.max(self.shell_script(words, span, state, depth, "shell-c-script")?);
        let eval = self.eval_script(words, span, state, depth)?;
        if let Some(result) = eval {
            decision = decision.max(result);
        }
        if control::transfer(
            words,
            &mut self.frames,
            state,
            self.suppressed,
            &mut self.exit_bytes,
        )? && !resolved_transfer
        {
            self.complete = false;
            self.record(
                Operation::new(
                    Coverage::ControlTransfer,
                    Decision::Ask,
                    Data::Named {
                        name: words[0].clone(),
                    },
                )
                .at(span),
            )?;
            decision = decision.max(Decision::Ask);
        }
        if opaque
            && eval.is_none()
            && !directory_change
            && !(self.dialect == Dialect::Bash && bindings::local_declaration(words, state))
        {
            state_effect(&words[0], Some(&words[1..]), state);
        }
        if same_directory {
            // Even a no-op cd updates shell directory variables. Do not retain
            // old bindings for later expansions of PWD or OLDPWD.
            state.variables.remove("PWD");
            state.variables.remove("OLDPWD");
            cwd::unchanged(state);
        }
        if directory_change {
            cwd::change(state, target_directory);
            state.variables.remove("PWD");
            state.variables.remove("OLDPWD");
        } else if creates_directories {
            state.directory_creation(&words[0]);
            state.command_outcomes();
        } else if edits_in_place {
            state.in_place_edit(&words[0]);
            state.command_outcomes();
        } else if filesystem_may_change(words, syntax_check, environment_changed) {
            state.filesystem_mutation_by(Some(&words[0]));
            state.command_outcomes();
        }
        if environment_changed && !pure_shell_builtin(words) {
            state.env_program_ran = true;
        }
        Ok(decision.max(indirect))
    }

    /// Policy's answer for `written`, whose arguments are `words` with source
    /// text in place of each unknown value, when it is the same for any such
    /// value. The caller knows that no unknown word names a path.
    fn evaluated_for_any_value(
        &self,
        words: &[structure::Word],
        written: &Request,
        state: &State,
        piped: bool,
    ) -> Result<Option<CandidateEvaluation>, Error> {
        let evaluation = self.contextual_argv(
            written,
            state,
            &LiteralLaunch {
                stdin: crate::location::StdinSource::from_pipe(piped),
                ..Default::default()
            },
        )?;
        let unknown: Vec<_> = words
            .iter()
            .skip(1)
            .enumerate()
            .filter(|(_, word)| word.literal.is_none())
            .map(|(index, _)| index)
            .collect();
        let same = self
            .evaluator
            .ignores_values(written, &unknown, self.checkpoint)?;
        Ok(same.then_some(evaluation))
    }

    /// The single source file read by a recognized Node or shell syntax check.
    fn syntax_check_file<'a>(
        &self,
        executable: &str,
        arguments: &[&'a str],
        cwd: &str,
        stable: bool,
    ) -> Option<&'a str> {
        (!self.clients.node_preload)
            .then(|| crate::location::node_check_file(executable, arguments))
            .flatten()
            .or_else(|| {
                crate::location::shell_check_file_in_cwd(
                    executable,
                    arguments,
                    std::path::Path::new(cwd),
                    stable,
                )
            })
    }

    /// The first observed nonempty startup variable that can run extra code for
    /// this shell launch (`BASH_ENV`/`ENV` for `sh`/`bash`, `ZDOTDIR` for `zsh`
    /// unless `-f`/`--no-rcs` is set).
    fn shell_startup_env(&self, executable: &str, no_rcs: bool) -> Option<&'static str> {
        let name = executable.rsplit('/').next().unwrap_or_default();
        let variables: &[&'static str] = match name {
            "sh" | "bash" => &["BASH_ENV", "ENV"],
            "zsh" if !no_rcs => &["ZDOTDIR"],
            _ => return None,
        };
        self.first_nonempty_env(variables)
    }

    /// The first observed nonempty startup/preload variable that can load extra
    /// code into an inline-code interpreter launch.
    fn inline_startup_env(&self, executable: &str) -> Option<&'static str> {
        let name = executable.rsplit('/').next().unwrap_or_default();
        let variables: &[&'static str] = match name {
            "sh" | "bash" | "zsh" => return self.shell_startup_env(executable, false),
            "node" | "nodejs" => &["NODE_OPTIONS", "NODE_PATH"],
            "bun" => &["BUN_OPTIONS", "NODE_OPTIONS"],
            "deno" => &["NODE_OPTIONS"],
            _ if name.starts_with("python") || name.starts_with("pypy") => {
                &["PYTHONSTARTUP", "PYTHONPATH", "PYTHONHOME", "PYTHONINSPECT"]
            }
            _ if name.starts_with("ruby") => &["RUBYOPT", "RUBYLIB"],
            _ if name.starts_with("perl") => &["PERL5OPT", "PERL5LIB", "PERLLIB"],
            _ if name.starts_with("lua") => &[
                "LUA_INIT",
                "LUA_INIT_5_1",
                "LUA_INIT_5_2",
                "LUA_INIT_5_3",
                "LUA_INIT_5_4",
            ],
            _ => return None,
        };
        self.first_nonempty_env(variables)
    }

    fn first_nonempty_env(&self, variables: &[&'static str]) -> Option<&'static str> {
        let same = |observed: &str, target: &str| {
            if cfg!(windows) {
                observed.eq_ignore_ascii_case(target)
            } else {
                observed == target
            }
        };
        variables.iter().copied().find(|&variable| {
            self.clients.reported.is_some_and(|environment| {
                environment
                    .iter()
                    .any(|(name, value)| same(name, variable) && !value.is_empty())
            }) || self
                .working_files
                .and_then(|files| files.nonempty_environment.as_deref())
                .is_some_and(|names| names.iter().any(|name| same(name, variable)))
        })
    }

    fn filesystem_known(&self, state: &State) -> bool {
        !state.filesystem_unknown
            && self
                .working_files
                .is_none_or(|scope| !scope.filesystem_unknown)
    }

    fn operation_filesystem_known(&self, state: &State) -> bool {
        self.filesystem_known(state) && !state.env_program_ran
    }

    pub(super) fn state_facts(&self, state: &State) -> ReportFacts {
        ReportFacts::cwd(!state.cwd_unknown)
            .cwd_from_cd(state.unresolved_cd.as_ref())
            .environment(!state.environment_unknown)
            .filesystem(self.operation_filesystem_known(state))
    }

    /// Why an environment requirement of a command run in `state` could not be
    /// checked. An unresolved folder is explained first, so it has none.
    fn environment_gap(&self, state: &State) -> Option<EnvironmentGap> {
        if state.cwd_unknown {
            return None;
        }
        if state.environment_unknown {
            return Some(EnvironmentGap::Changed);
        }
        let observed = self
            .working_files
            .is_some_and(|files| files.nonempty_environment.is_some());
        (self.clients.reported.is_none() && !observed).then_some(EnvironmentGap::Unreported)
    }

    fn contextual_argv(
        &self,
        request: &Request,
        state: &State,
        launch: &LiteralLaunch<'_, '_>,
    ) -> Result<CandidateEvaluation, Error> {
        let piped = launch.stdin.is_pipe();
        // The reported environment describes every command until one may change
        // it, whatever its position. `cd` changes only PWD and OLDPWD.
        let environment_known = !state.environment_unknown;
        // Loop bodies are visited without the state their later steps leave.
        let repeated = self.frames.iter().any(control::Frame::repeats);
        let known = !state.filesystem_unknown && environment_known && !piped && !repeated;
        let changed = (!known).then(|| {
            let mut scope = self.working_files.cloned().unwrap_or_default();
            scope.repeated |= repeated;
            scope.absences_hold = (!scope.filesystem_unknown || scope.absences_hold)
                && (!state.filesystem_unknown || state.edits_only);
            // Script interpreters may import another file written earlier in
            // the same request, so disjoint literal outputs never bypass their
            // file-stability checks.
            let arg_refs: Vec<_> = request.arguments.iter().map(String::as_str).collect();
            let loads_files = bindings::loads_files(&request.executable, &arg_refs);
            let prior_known = !scope.filesystem_unknown;
            scope.filesystem_unknown |= state.filesystem_unknown;
            scope.written_files = if scope.filesystem_unknown && !loads_files {
                state.writes.known().and_then(|paths| {
                    let mut combined = if prior_known {
                        Vec::new()
                    } else {
                        scope.written_files.take()?
                    };
                    combined.extend(paths.iter().cloned());
                    Some(combined)
                })
            } else {
                None
            };
            if let Some(cause) = &state.file_change_cause {
                crate::location::FileChangeCause::record(
                    &mut scope.file_change_cause,
                    cause.clone(),
                );
            }
            scope.other_folders.clone_from(&self.other_folders);
            if piped {
                scope.stdin = launch.stdin;
            }
            if !environment_known {
                scope.nonempty_environment = None;
            }
            scope
        });
        let environment = self.clients.reported.filter(|_| {
            matches!(self.dialect, Dialect::Bash | Dialect::Posix) && environment_known
        });
        self.evaluator.evaluate_shell_argv(
            request,
            self.checkpoint,
            !state.cwd_unknown,
            changed.as_ref().or(self.working_files),
            environment,
            launch
                .assignments
                .as_deref()
                .filter(|review| !review.values.is_empty())
                .map(
                    |review| crate::policy::rules::command_environment::Assignments {
                        values: &review.values,
                        launch_cwd: &request.cwd,
                    },
                ),
        )
    }

    fn contextual_evaluation(
        &self,
        request: &Request,
        state: &State,
        launch: &LiteralLaunch<'_, '_>,
    ) -> Result<Evaluated, Error> {
        if self.trusted_launch_script {
            return self.launched_evaluation(request);
        }
        let evaluation = self.contextual_argv(request, state, launch)?;
        // The evaluator matched the command as run from the folder its declared
        // directory option chose; report that request beside the written one.
        if let Some(normalized) = evaluation.directory_request() {
            let typed = PolicyRequest::DirectoryOption {
                kind: "argv",
                request: normalized.clone(),
                directory_option: true,
            };
            return Ok((evaluation, Some(typed)));
        }
        if state.cwd_unknown {
            return Ok((evaluation, None));
        }
        let arguments: Vec<_> = request.arguments.iter().map(String::as_str).collect();
        let stable = self.filesystem_known(state);
        if (evaluation.unmatched_fallback() || evaluation.unmatched_project_scope_grant())
            && let Some(file) =
                self.syntax_check_file(&request.executable, &arguments, &request.cwd, stable)
        {
            return self.read_evaluation(request, vec![file.into()]);
        }
        if !evaluation.unmatched_fallback() {
            return Ok((evaluation, None));
        }
        if !state.environment_unknown
            && let Some(web) = self.http_evaluation(request, &arguments, false)?
        {
            return Ok(web);
        }
        if let Some(sources) = crate::location::text_read_sources(
            &request.executable,
            &request.arguments,
            std::path::Path::new(&request.cwd),
            stable,
        ) {
            return self.read_evaluation(request, sources);
        }
        Ok((evaluation, None))
    }

    /// Decide a read-only command as the file read it performs.
    fn read_evaluation(&self, request: &Request, sources: Vec<String>) -> Result<Evaluated, Error> {
        let input = Input::File {
            action: "read".into(),
            sources,
            destination: None,
            recursive: false,
            original_input: json!(request),
        };
        let context = Context {
            cwd: request.cwd.clone(),
            environment: None,
            working_files: self.working_files.cloned(),
        };
        let read = self
            .evaluator
            .evaluate_resource(request, &input, &context, self.checkpoint)?;
        Ok((read, Some(PolicyRequest::Normalized(input))))
    }

    /// Whether the reported or native environment can change the fetch, or
    /// the client would load a configuration or credentials file.
    /// Native adapters observe the home folder; previews have no such observation.
    fn http_client_config(&self, fetch: &crate::http_client::Fetch<'_>) -> bool {
        if self.clients.http_configuration.changes(fetch) {
            return true;
        }
        let Some(crate::location::WorkingFiles {
            http_environment: Some(environment),
            home,
            ..
        }) = self.working_files
        else {
            return false;
        };
        environment.changes(fetch)
            || (fetch.reads_config_or_netrc()
                && home.as_deref().is_none_or(|home| {
                    crate::location::http_client_config(home, fetch.client, fetch.reads_netrc)
                }))
    }

    /// Decide a recognized download by its typed effects: the web fetch and,
    /// when it names one, the output write. The more restrictive decides, the
    /// fetch on a tie, and its typed request is retained with the operation.
    fn http_fetch_evaluation(
        &self,
        request: &Request,
        fetch: &crate::http_client::Fetch<'_>,
        context: &Context,
    ) -> Result<Evaluated, Error> {
        let (fetched, web) = self.web_evaluation(request, fetch, None, context)?;
        let Some(output) = fetch.output else {
            return Ok((fetched, Some(web)));
        };
        let file = Input::File {
            action: "write".into(),
            sources: vec![],
            destination: Some(output.into()),
            recursive: false,
            original_input: json!(request),
        };
        let written = self
            .evaluator
            .evaluate_resource(request, &file, context, self.checkpoint)?;
        Ok(if written.decision > fetched.decision {
            (written, Some(PolicyRequest::Normalized(file)))
        } else {
            (fetched, Some(web))
        })
    }

    fn web_evaluation(
        &self,
        request: &Request,
        fetch: &crate::http_client::Fetch<'_>,
        local_request_fields: Option<Value>,
        context: &Context,
    ) -> Result<(CandidateEvaluation, PolicyRequest), Error> {
        let (action, conditions) = match local_request_fields {
            Some(fields) => ("request", fields),
            None => (
                "fetch",
                json!({"client":"shell","redirects":fetch.redirects}),
            ),
        };
        let web = Input::Web {
            action: action.into(),
            query: None,
            url: Some(fetch.url.as_ref().into()),
            method: Some(fetch.method.into()),
            conditions,
            original_input: json!(request),
        };
        let fetched = self
            .evaluator
            .evaluate_resource(request, &web, context, self.checkpoint)?;
        Ok((fetched, PolicyRequest::Normalized(web)))
    }

    fn http_evaluation(
        &self,
        request: &Request,
        arguments: &[&str],
        container: bool,
    ) -> Result<Option<Evaluated>, Error> {
        let transfers = crate::http_client::transfers(&request.executable, arguments);
        let Some(first) = transfers.iter().find_map(|transfer| {
            transfer
                .local
                .as_ref()
                .map(|local| &local.transfer)
                .or(transfer.fetch.as_ref())
        }) else {
            return Ok(None);
        };
        // Request-wide client options are shared by every transfer.
        if !container && self.http_client_config(first) {
            return Ok(None);
        }
        let context = Context {
            cwd: request.cwd.clone(),
            environment: None,
            working_files: if container {
                None
            } else {
                self.working_files.cloned()
            },
        };
        let prefer_matched = container
            || transfers
                .iter()
                .any(|transfer| transfer.local.is_some() || transfer.fetch.is_none());
        let mut selected: Option<Evaluated> = None;
        let mut complete = true;
        for transfer in transfers {
            let Some(evaluated) =
                self.http_transfer_evaluation(request, transfer, &context, container)?
            else {
                complete = false;
                continue;
            };
            if selected.as_ref().is_none_or(|(previous, _)| {
                evaluated.0.decision > previous.decision
                    || prefer_matched
                        && evaluated.0.decision == previous.decision
                        && previous.unmatched_ask()
                        && !evaluated.0.unmatched_ask()
            }) {
                selected = Some(evaluated);
            }
        }
        // An unmodeled transfer retains argv review. Still carry any matched
        // restriction from the transfers whose effects we could establish.
        Ok(selected.filter(|(evaluation, _)| {
            complete || evaluation.decision >= Decision::Ask && !evaluation.unmatched_ask()
        }))
    }

    fn http_transfer_evaluation(
        &self,
        request: &Request,
        transfer: crate::http_client::Transfer<'_>,
        context: &Context,
        container: bool,
    ) -> Result<Option<Evaluated>, Error> {
        let local = transfer
            .local
            .map(|local| {
                let (evaluation, web) =
                    self.web_evaluation(request, &local.transfer, Some(local.fields), context)?;
                Ok::<_, Error>((evaluation, Some(web)))
            })
            .transpose()?;
        let fetch = transfer
            .fetch
            .map(|fetch| {
                if container {
                    let (evaluation, web) = self.web_evaluation(request, &fetch, None, context)?;
                    Ok((evaluation, Some(web)))
                } else {
                    self.http_fetch_evaluation(request, &fetch, context)
                }
            })
            .transpose()?;
        // An unmatched local request can use fetch policy. When both actions
        // match, keep the stricter result for this transfer.
        Ok(match (local, fetch) {
            (Some(local), Some(fetch))
                if local.0.unmatched_ask()
                    || !fetch.0.unmatched_ask() && fetch.0.decision > local.0.decision =>
            {
                Some(fetch)
            }
            (Some(local), _) => Some(local),
            (None, fetch) => fetch,
        })
    }

    /// A program a command launches, such as one named by `docker exec`,
    /// runs outside the host's view: its argv and any web request it makes
    /// are evaluated without host file observations.
    fn launched_evaluation(&self, request: &Request) -> Result<Evaluated, Error> {
        let argv = self
            .evaluator
            .evaluate_foreign_argv(request, self.checkpoint)?;
        let arguments: Vec<_> = request.arguments.iter().map(String::as_str).collect();
        if let Some((web, input)) = self.http_evaluation(request, &arguments, true)?
            && !web.unmatched_ask()
            && (web.decision > argv.decision
                || (web.decision == Decision::Ask
                    && !web.fallback_only_ask()
                    && argv.fallback_only_ask()))
        {
            return Ok((web, input));
        }
        Ok((argv, None))
    }

    fn eval_script(
        &mut self,
        words: &[String],
        span: structure::Span,
        state: &mut State,
        depth: usize,
    ) -> Result<Option<Decision>, Error> {
        if words[0] != "eval" {
            return Ok(None);
        }
        let mut operands = &words[1..];
        if self.dialect == Dialect::Bash && operands.first().is_some_and(|word| word == "--") {
            operands = &operands[1..];
        } else if operands.first().is_some_and(|word| word.starts_with('-')) {
            return Ok(None);
        }
        let bytes =
            operands.iter().map(String::len).sum::<usize>() + operands.len().saturating_sub(1);
        if bytes > MAX_NESTED_BYTES.saturating_sub(self.nested_bytes) {
            return Err(Error::Limit);
        }
        let source = operands.join(" ");
        self.complete = false;
        Ok(Some(
            self.embedded_state(&source, span, "eval-script", state, depth)?
                .max(Decision::Ask),
        ))
    }

    fn function_calls(
        &mut self,
        words: &[structure::Word],
        bindings: Vec<FunctionBinding>,
        state: &mut State,
        depth: usize,
        operand_state: Option<&State>,
    ) -> Result<Decision, Error> {
        let mut decision = Decision::Ask;
        let input = state.clone();
        let definite = words[0]
            .literal
            .as_ref()
            .is_some_and(|name| input.defined_functions.contains(name));
        let mut output: Option<State> = None;
        for binding in bindings {
            let old_unit = self.source_unit;
            let old_dialect = self.dialect;
            self.source_unit = binding.source_unit;
            self.dialect = binding.dialect;
            let mut branch = input.clone();
            branch.environment_unknown = true;
            branch.locals.push(BTreeMap::new());
            self.frames
                .push(control::Frame::new(control::Kind::Function));
            branch.positionals = if words[1..].iter().any(|word| {
                word.literal.is_none() && matches!(word.raw.as_str(), "\"$@\"" | "\"${@}\"")
            }) {
                None
            } else {
                Some(words[1..].iter().map(|word| word.literal.clone()).collect())
            };
            let result = self.visit(&binding.body, &mut branch, depth + 1);
            let frame = self
                .frames
                .pop()
                .ok_or(Error::Contract("function frame missing"))?;
            frame.function(&mut branch);
            self.source_unit = old_unit;
            self.dialect = old_dialect;
            decision = decision.max(result?);
            branch.positionals.clone_from(&input.positionals);
            branch.arg0.clone_from(&input.arg0);
            if let Some(output) = &mut output {
                output.join(&branch);
            } else {
                output = Some(branch);
            }
        }
        if let Some(output) = output {
            if definite {
                *state = output;
            } else {
                state.join(&output);
            }
        }
        if !definite {
            let mut external = input;
            let span = structure::Span {
                start: words[0].span.start,
                end: words.last().map_or(words[0].span.end, |word| word.span.end),
            };
            if let Some(wrapper) = wrapper_offset(words) {
                decision = decision.max(self.wrapper(
                    span,
                    words,
                    &mut external,
                    wrapper,
                    depth,
                    CommandContext {
                        operand_state,
                        ..Default::default()
                    },
                )?);
            }
            let literal: Option<Vec<_>> = words.iter().map(|word| word.literal.clone()).collect();
            decision = decision.max(if let Some(literal) = literal {
                self.literal_command(
                    span,
                    &literal,
                    &mut external,
                    depth + 1,
                    LiteralLaunch::default(),
                )?
            } else {
                let decision = self.unknown_arguments(
                    span,
                    words,
                    &external,
                    operand_state.unwrap_or(&external),
                )?;
                // As for a plain command, unknown operands can name links.
                if words[0]
                    .literal
                    .as_ref()
                    .is_none_or(|name| unknown_operands_may_change(name))
                {
                    external.filesystem_mutation_by(words[0].literal.as_deref());
                }
                let env_changed = external.environment_unknown;
                record_env_program(&mut external, words[0].literal.as_deref(), env_changed);
                decision
            });
            state.join(&external);
        }
        Ok(decision)
    }

    fn shell_script(
        &mut self,
        words: &[String],
        span: structure::Span,
        state: &State,
        depth: usize,
        kind: &str,
    ) -> Result<Decision, Error> {
        let Some((at, dialect)) = wrappers::shell_command(words) else {
            return Ok(Decision::Allow);
        };
        let source = &words[at];
        let old_dialect = self.dialect;
        self.dialect = dialect;
        let mut launch = state.clone();
        // dash has no brace expansion.
        launch.brace_expansion = if matches!(words[0].as_str(), "dash" | "/bin/dash") {
            BraceExpansion::Off
        } else {
            BraceExpansion::On
        };
        launch.functions.clear();
        launch.defined_functions.clear();
        launch.locals.clear();
        launch
            .variables
            .retain(|name, _| launch.exported.contains(name) && !bindings::dynamic_variable(name));
        launch.environment_unknown = true;
        launch.arg0 = words.get(at + 1).cloned();
        launch.positionals = Some(
            words
                .get(at + 2..)
                .unwrap_or_default()
                .iter()
                .cloned()
                .map(Some)
                .collect(),
        );
        let result = self.embedded(source, span, kind, launch, depth);
        self.dialect = old_dialect;
        result
    }

    fn tool_nested(
        &mut self,
        effects: Option<&crate::effects::Hints>,
        span: structure::Span,
        state: &State,
        depth: usize,
        outer_evaluation: Option<&CandidateEvaluation>,
        outer_inline_words: Option<&[String]>,
    ) -> Result<Decision, Error> {
        (self.checkpoint)()?;
        if depth > 32 {
            return Err(Error::Limit);
        }
        let mut decision = Decision::Allow;
        for nested in effects.into_iter().flat_map(|effects| &effects.nested) {
            self.complete = false;
            // These forms identify the actual program. Shell source, launchers,
            // image entrypoint arguments and `git for-each-repo` require review.
            let container_program = matches!(nested.kind, "container-exec" | "container-command");
            let explicit =
                container_program || matches!(nested.kind, "git-bisect-run" | "git-command-alias");
            let image_command = nested.kind == crate::effects::DOCKER_IMAGE_COMMAND;
            let indirect_program = nested.source.is_some()
                || nested.argv.first().is_none_or(|program| {
                    let name = program.rsplit('/').next().unwrap_or(program);
                    name == "sudo" || LAUNCHERS.contains(&name)
                });
            let indirect = !explicit || indirect_program;
            // A rule that trusts execution covers the program its matched
            // invocation launches, as effect hints identify it.
            let trusted = explicit
                && nested.source.is_none()
                && !nested.argv.is_empty()
                && outer_evaluation
                    .is_some_and(|evaluation| evaluation.evaluation().allows_trusted_launch());
            if indirect && !trusted {
                self.record(
                    Operation::new(
                        Coverage::IndirectExecution,
                        Decision::Ask,
                        Data::Indirect {
                            nested: nested.into(),
                        },
                    )
                    .at(span),
                )?;
                decision = decision.max(Decision::Ask);
            }
            let mut launch = state.clone();
            launch.brace_expansion = BraceExpansion::On;
            launch.unknown_cwd(false);
            launch.environment_unknown = true;
            launch.functions.clear();
            launch.defined_functions.clear();
            launch.locals.clear();
            launch.variables.clear();
            launch.positionals = None;
            launch.arg0 = None;
            if let Some(source) = &nested.source {
                if !source.trim().is_empty() {
                    if nested.kind == "git-shell-alias" {
                        launch.positionals = Some(nested.argv.iter().cloned().map(Some).collect());
                    }
                    // Git's supported alias/foreach forms provide shell source,
                    // independent of the outer submitted shell dialect.
                    let previous = self.dialect;
                    self.dialect = Dialect::Posix;
                    let result = self.embedded(source, span, nested.kind, launch, depth + 1);
                    self.dialect = previous;
                    decision = decision.max(result?);
                }
            } else {
                let inline_literal = container_program
                    && !indirect_program
                    && outer_inline_words.is_some_and(|words| {
                        !container_launcher_overrides_context(words, nested.argument_index)
                    });
                decision = decision.max(self.foreign_argv(
                    nested,
                    span,
                    &launch,
                    depth,
                    ForeignLaunch {
                        direct_container: (container_program || image_command) && !indirect_program,
                        trusted,
                        inline_literal,
                    },
                )?);
            }
        }
        Ok(decision)
    }

    fn foreign_argv(
        &mut self,
        nested: &crate::effects::NestedExecution,
        span: structure::Span,
        launch: &State,
        depth: usize,
        foreign_launch: ForeignLaunch,
    ) -> Result<Decision, Error> {
        let Some((executable, arguments)) = nested.argv.split_first() else {
            return Ok(Decision::Allow);
        };
        let request = Request {
            executable: executable.clone(),
            arguments: arguments.to_vec(),
            ..self.context.clone()
        };
        let arg_refs: Vec<_> = arguments.iter().map(String::as_str).collect();
        let opaque = opaque_executable(executable);
        let direct_container = foreign_launch.direct_container && !opaque;
        let mut used_inline_cwd = false;
        let (mut evaluation, policy_request) = if direct_container {
            self.launched_evaluation(&request)?
        } else {
            let mut foreign = self
                .evaluator
                .evaluate_foreign_argv(&request, self.checkpoint)?;
            if !foreign_launch.trusted
                && foreign_launch.inline_literal
                && opaque
                && bindings::inline_code_invocation(executable, &arg_refs)
                && foreign.decision != Decision::Deny
            {
                let inline = self
                    .evaluator
                    .evaluate_container_inline_argv(&request, self.checkpoint)?;
                if inline.decision == Decision::Allow
                    && inline.evaluation().allows_trusted_inline_code()
                {
                    foreign = inline;
                    used_inline_cwd = true;
                }
            }
            (foreign, None)
        };
        if foreign_launch.trusted && evaluation.unmatched_fallback() {
            evaluation.allow_checked_fallback(TRUSTED_LAUNCH, TRUSTED_LAUNCH);
        }
        budget::measure(
            &evaluation,
            budget::MAX_EVIDENCE_BYTES.saturating_sub(self.evidence_bytes),
            self.checkpoint,
        )?;
        let effects = crate::effects::classify(&request).map(Rc::new);
        let decision = evaluation.decision;
        let trusted_allow = foreign_launch.trusted && decision == Decision::Allow;
        self.record(
            Operation::new(
                Coverage::Partial,
                decision,
                Data::Invocation {
                    request,
                    evaluation: Box::new(evaluation),
                    detail: Box::new(Invocation::Foreign {
                        effects: effects.clone(),
                        evaluation_model: if trusted_allow {
                            TRUSTED_LAUNCH
                        } else if used_inline_cwd {
                            "trusted-inline-code"
                        } else {
                            "cwd-independent-restriction-bound"
                        },
                        context: ReportFacts::cwd(used_inline_cwd)
                            .environment(false)
                            .filesystem(self.operation_filesystem_known(launch))
                            .namespace(nested.namespace),
                        policy_request: policy_request.map(Box::new),
                    }),
                },
            )
            .at(span),
        )?;
        if trusted_allow {
            return self.trusted_launch_descendants(
                nested,
                effects.as_deref(),
                span,
                launch,
                depth,
            );
        }
        let children = self.foreign_children(nested, effects.as_deref(), span, launch, depth)?;
        Ok(decision.max(children))
    }

    fn foreign_children(
        &mut self,
        nested: &crate::effects::NestedExecution,
        effects: Option<&crate::effects::Hints>,
        span: structure::Span,
        launch: &State,
        depth: usize,
    ) -> Result<Decision, Error> {
        let outer = self.container;
        self.container |= nested.namespace == "container";
        let result = self.container_children(nested, effects, span, launch, depth);
        self.container = outer;
        result
    }

    fn container_children(
        &mut self,
        nested: &crate::effects::NestedExecution,
        effects: Option<&crate::effects::Hints>,
        span: structure::Span,
        launch: &State,
        depth: usize,
    ) -> Result<Decision, Error> {
        let indirect = self.tool_nested(effects, span, launch, depth + 1, None, None)?;
        if nested.namespace == "container"
            && let Some(offset) = wrappers::literal_launcher_offset(&nested.argv)
        {
            let child = crate::effects::NestedExecution {
                kind: "container-launcher-child",
                source: None,
                argv: nested.argv[offset..].to_vec(),
                argument_index: nested.argument_index + offset,
                namespace: nested.namespace,
            };
            return Ok(indirect.max(self.foreign_argv(
                &child,
                span,
                launch,
                depth + 1,
                ForeignLaunch {
                    direct_container: true,
                    ..Default::default()
                },
            )?));
        }
        let script = self.shell_script(
            &nested.argv,
            span,
            launch,
            depth + 1,
            "container-shell-script",
        )?;
        Ok(indirect.max(script))
    }

    fn trusted_launch_descendants(
        &mut self,
        nested: &crate::effects::NestedExecution,
        effects: Option<&crate::effects::Hints>,
        span: structure::Span,
        launch: &State,
        depth: usize,
    ) -> Result<Decision, Error> {
        let first = self.operations.len();
        let previous = std::mem::replace(&mut self.trusted_launch_script, true);
        let result = self.foreign_children(nested, effects, span, launch, depth);
        self.trusted_launch_script = previous;
        let ordinary = result?;
        if ordinary == Decision::Deny {
            return Ok(ordinary);
        }
        // Trust supplies the review for unknown effects. Preserve explicit
        // policy decisions and all denials found in the inspected descendants.
        Ok(self.operations[first..]
            .iter_mut()
            .map(Operation::trusted_launch_decision)
            .max()
            .unwrap_or(Decision::Allow))
    }

    fn wrapper(
        &mut self,
        span: structure::Span,
        words: &[structure::Word],
        state: &mut State,
        wrapper: Wrapper,
        depth: usize,
        mut context: CommandContext<'_, '_>,
    ) -> Result<Decision, Error> {
        let mut nested_state = state.clone();
        nested_state.environment_unknown = true;
        // command bypasses shell function lookup; other wrappers start a fresh
        // executable lookup rather than invoking parent-shell functions.
        let parent_builtin = matches!(words[0].literal.as_deref(), Some("command" | "builtin"));
        if !parent_builtin {
            nested_state.functions.clear();
            nested_state.defined_functions.clear();
        }
        bindings::wrapper_environment(&words[..wrapper.offset], &mut nested_state);
        if wrapper.cwd_unknown {
            nested_state.unknown_cwd(false);
            nested_state.command_outcomes();
        }
        let offset = wrapper.offset;
        let start = words[offset].span.start;
        if !parent_builtin {
            self.frames
                .push(control::Frame::new(control::Kind::Process));
        }
        let result = self.command(
            structure::Span {
                start,
                end: span.end,
            },
            &words[offset..],
            &mut nested_state,
            depth + 1,
            CommandContext {
                assignments: context.assignments.as_deref_mut(),
                bypass_functions: true,
                external: !parent_builtin || context.external,
                ..context
            },
        );
        if !parent_builtin {
            self.frames.pop();
        }
        let decision = result?;
        let unchanged_directory = parent_builtin
            && !state.cwd_unknown
            && words
                .iter()
                .map(|word| word.literal.clone())
                .collect::<Option<Vec<_>>>()
                .is_some_and(|literal| same_directory(&literal, &self.context.cwd));
        if parent_builtin {
            *state = nested_state;
        }
        let reviewed = context
            .assignments
            .is_some_and(|review| review.outcome().is_some_and(|(_, d)| d == Decision::Allow));
        self.complete &= reviewed;
        Ok(if unchanged_directory || reviewed {
            decision
        } else {
            decision.max(Decision::Ask)
        })
    }

    fn expansions(
        &mut self,
        words: &[structure::Word],
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        let mut decision = Decision::Allow;
        if words.iter().any(|word| !word.substitutions.is_empty()) {
            state.filesystem_mutation();
        }
        let mut changing = None;
        if state.brace_expansion == BraceExpansion::Unknown {
            for word in words {
                // A word such as `{}` or `stash@{0}` reads the same whether or
                // not braceexpand is on.
                if word.resolved
                    && word.fragments.len() == 1
                    && word.fragments[0].kind == "unquoted"
                    && word.raw.contains('{')
                    && word.literal.is_some()
                    && !brace::unchanged(&word.raw, self.checkpoint)?
                {
                    changing = Some(word);
                    break;
                }
            }
        }
        if let Some(word) = changing {
            self.complete = false;
            self.record(
                Operation::new(
                    Coverage::PossibleBraceExpansion,
                    Decision::Ask,
                    Data::Syntax {
                        syntax: "braceexpand-unobserved",
                    },
                )
                .at(word.span),
            )?;
            decision = Decision::Ask;
        }
        if let Some(rewrite) =
            expansion::unresolved_word(words, |word| expansion::may_mutate(word, state))
        {
            state.variables.clear();
            state.environment_unknown = true;
            self.complete = false;
            self.record(Operation::new(
                Coverage::PossibleExpansionMutation,
                Decision::Ask,
                Data::Unresolved {
                    rewrite: Some(rewrite),
                },
            ))?;
            decision = Decision::Ask;
        }
        for substitution in words.iter().flat_map(|word| &word.substitutions) {
            decision = decision.max(self.substitution(substitution, state, depth)?);
        }
        Ok(decision)
    }

    fn substitution(
        &mut self,
        substitution: &structure::Substitution,
        state: &mut State,
        depth: usize,
    ) -> Result<Decision, Error> {
        self.complete = false;
        if substitution.kind == "current-shell-substitution" && self.dialect != Dialect::Bash {
            self.record(
                Operation::new(Coverage::Opaque, Decision::Ask, Data::Empty {})
                    .at(substitution.span),
            )?;
            return Ok(Decision::Ask);
        }
        let (decision, branch) = self.nested_commands(substitution, state, depth)?;
        if substitution.kind == "current-shell-substitution" {
            // Possible Bash 5.3 current-environment execution, never a claim
            // about the actual shell version or an evaluated expansion result.
            state.join(&branch);
            state.environment_unknown = true;
        }
        Ok(decision.max(Decision::Ask))
    }

    /// The decision for the commands a substitution runs, and the state they
    /// leave behind.
    fn nested_commands(
        &mut self,
        substitution: &structure::Substitution,
        state: &State,
        depth: usize,
    ) -> Result<(Decision, State), Error> {
        self.nested_bytes += substitution.source.len();
        if self.nested_bytes > MAX_NESTED_BYTES {
            return Err(Error::Limit);
        }
        let nested = structure::parse(&substitution.source, self.dialect, self.checkpoint)?;
        let old_unit = self.source_unit;
        self.source_unit = self.source_units.len();
        let unit = self.source_unit;
        self.source_units.push(SourceUnit {
            source: substitution.source.clone(),
            dialect: self.dialect,
            dialect_version: None,
            parent: Some(SourceParent {
                source_unit: old_unit,
                span: substitution.span,
                kind: substitution.kind.into(),
            }),
            structure: None,
        });
        let mut branch = state.clone();
        let result = if substitution.kind == "current-shell-substitution" {
            self.visit(&nested, &mut branch, depth + 1)
        } else {
            self.isolated(&nested, &mut branch, depth + 1)
        };
        self.source_units[unit].structure = Some(nested);
        self.source_unit = old_unit;
        Ok((result?, branch))
    }
}

fn stdin_shell(mut words: &[structure::Word], state: &State) -> Option<Dialect> {
    let mut external = false;
    for _ in 0..32 {
        let prefix = words
            .iter()
            .take_while(|word| assignment(&word.raw))
            .count();
        words = &words[prefix..];
        let name = words.first()?.literal.as_deref()?;
        if matches!(name, "sh" | "/bin/sh" | "bash" | "/bin/bash") {
            if (!external && state.functions.contains_key(name))
                || !(words.len() == 1
                    || (words.len() == 2 && words[1].literal.as_deref() == Some("-s")))
            {
                return None;
            }
            return Some(if matches!(name, "bash" | "/bin/bash") {
                Dialect::Bash
            } else {
                Dialect::Posix
            });
        }
        let wrapper = wrapper_offset(words)?;
        words = &words[wrapper.offset..];
        external = true;
    }
    None
}

// Only explicit, bounded shapes are inspected. Unknown option arity is never
// guessed. In particular env -S and sudo shell options are not unwrapped.
#[derive(Clone, Copy)]
struct Wrapper {
    offset: usize,
    cwd_unknown: bool,
}

impl Wrapper {
    fn env_assignments<'a>(
        self,
        words: &'a [structure::Word],
        resolved_child: &structure::Word,
    ) -> Option<AssignmentReview<'a>> {
        let child = words.get(self.offset)?;
        if words[0].resolved
            || !matches!(words[0].literal.as_deref(), Some("env" | "/usr/bin/env"))
            || child.span != resolved_child.span
            || child.literal.as_deref()?.contains('=')
        {
            return None;
        }
        // Options come first, as env parses them: -i, -u NAME and -C DIR in
        // their long forms, then literal NAME=value words. Any other word,
        // including -S, leaves env to its own rules.
        let mut values = Vec::new();
        let mut at = 1;
        while at < self.offset {
            let word = &words[at];
            let text = word.literal.as_deref().filter(|_| !word.resolved)?;
            let options = values.is_empty();
            match text {
                "-i" | "--ignore-environment" | "--" if options => at += 1,
                "-u" | "--unset" | "-C" | "--chdir" if options => {
                    words
                        .get(at + 1)
                        .filter(|value| !value.resolved && value.literal.is_some())?;
                    at += 2;
                }
                _ if options && (text.starts_with("--unset=") || text.starts_with("--chdir=")) => {
                    at += 1;
                }
                _ => {
                    values.push(AssignmentReview::assignment(word)?);
                    at += 1;
                }
            }
        }
        Some(AssignmentReview::new(values))
    }
}

/// Literal assignments for one launched command, and what was learned when
/// that command was evaluated.
struct AssignmentReview<'a> {
    values: Vec<(&'a str, &'a str)>,
    /// A matched rule's `command_environment` requirement covers every value.
    allowed: bool,
    /// The launched command was evaluated as a literal invocation.
    evaluated: bool,
    /// Assigned variables that change what a program runs.
    code: Vec<crate::policy::rules::code_variables::Match>,
    /// The launch's applied rule can explain which assignment failed its check.
    guidance_from_launch: bool,
}

impl<'a> AssignmentReview<'a> {
    fn new(values: Vec<(&'a str, &'a str)>) -> Self {
        Self {
            values,
            allowed: false,
            evaluated: false,
            code: Vec::new(),
            guidance_from_launch: false,
        }
    }

    fn assignment(word: &'a structure::Word) -> Option<(&'a str, &'a str)> {
        let (name, value) = word.literal.as_deref()?.split_once('=')?;
        (!word.resolved && words::identifier(name)).then_some((name, value))
    }

    fn literal(words: &'a [structure::Word]) -> Option<Self> {
        let values = words
            .iter()
            .map(Self::assignment)
            .collect::<Option<Vec<_>>>()?;
        Some(Self::new(values))
    }

    /// The coverage and decision for these assignments, once their command
    /// was evaluated: covered by a rule, transparent, or naming code variables.
    fn outcome(&self) -> Option<(Coverage, Decision)> {
        if self.allowed {
            Some((Coverage::CheckedCommandEnvironment, Decision::Allow))
        } else if !self.evaluated {
            None
        } else if self.code.is_empty() {
            Some((Coverage::LiteralCommandEnvironment, Decision::Allow))
        } else {
            Some((Coverage::CodeEnvironment, Decision::Ask))
        }
    }
}

#[derive(Clone, Copy)]
struct StdinScript<'a> {
    dialect: Dialect,
    source: &'a str,
    span: structure::Span,
    kind: &'static str,
}

#[derive(Clone, Copy, Default)]
struct TrustForm {
    direct_list_command: bool,
    /// All words are directly supplied literals (no wildcards or expansions)
    /// in a standalone command, `;`/`&&` list, or `|` pipeline without redirections.
    direct_inline: bool,
    /// Why this command's form is outside execution trust, when it is.
    execution_gap: Option<TrustGap>,
    /// Why this command's form is outside inline-code trust, when it is.
    inline_gap: Option<TrustGap>,
}

#[derive(Clone, Copy, Default)]
struct ForeignLaunch {
    direct_container: bool,
    trusted: bool,
    inline_literal: bool,
}

#[derive(Default)]
struct CommandContext<'a, 'b> {
    bypass_functions: bool,
    /// Another program launches this command, so it names no shell builtin.
    external: bool,
    trust_form: TrustForm,
    operand_state: Option<&'a State>,
    assignments: Option<&'a mut AssignmentReview<'b>>,
}

#[derive(Default)]
struct LiteralLaunch<'a, 'b> {
    stdin: crate::location::StdinSource,
    /// The command runs only what a trusted download printed.
    trusted_download: bool,
    external: bool,
    trust_form: TrustForm,
    /// The reason an env launcher yields to this command, when it does.
    env_wrapper: Option<&'static str>,
    assignments: Option<&'a mut AssignmentReview<'b>>,
}

fn command_stdin(
    inherited_stdin: crate::location::StdinSource,
    redirections: &[structure::Redirection],
    words: &[structure::Word],
) -> (bool, crate::location::StdinSource) {
    let stdin_kept = redirection::analyze(redirections).stdin
        == (redirection::Target::Inherited { descriptor: 0 });
    let piped = stdin_kept && inherited_stdin.is_pipe();
    let stdin = if !piped {
        crate::location::StdinSource::Unverified
    } else if inherited_stdin == crate::location::StdinSource::GitFastExport
        && redirection::discards_stderr_only(redirections)
        && words.iter().all(|word| word.literal.is_some())
    {
        crate::location::StdinSource::GitFastExport
    } else {
        crate::location::StdinSource::Pipe
    };
    (piped, stdin)
}

/// Whether a container launcher (`docker exec` / `docker compose exec`) sets
/// environment variables, an env file or a working directory before the nested
/// command at `nested_argument_index` (0-based in `request.arguments`).
fn container_launcher_overrides_context(words: &[String], nested_argument_index: usize) -> bool {
    let prefix = words.get(1..=nested_argument_index).unwrap_or_default();
    prefix.iter().any(|word| {
        if word.starts_with("--") {
            matches!(word.as_str(), "--env" | "--env-file" | "--workdir")
                || word.starts_with("--env=")
                || word.starts_with("--env-file=")
                || word.starts_with("--workdir=")
        } else {
            word.starts_with('-')
                && word.len() > 1
                && word[1..].chars().any(|flag| matches!(flag, 'e' | 'w'))
        }
    })
}

fn wrapper_offset(words: &[structure::Word]) -> Option<Wrapper> {
    // An empty name launches nothing Shield can decide.
    wrappers::offset(words).filter(|wrapper| words[wrapper.offset].literal.as_deref() != Some(""))
}

fn positional_words(
    words: &[structure::Word],
    state: &State,
    dialect: Dialect,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Vec<structure::Word>, Error> {
    let mut uncertain;
    let state = if words.iter().any(|word| expansion::may_mutate(word, state)) {
        uncertain = state.clone();
        uncertain.variables.clear();
        &uncertain
    } else {
        state
    };
    let mut result = Vec::new();
    for word in words {
        checkpoint()?;
        if word.literal.is_some() || word.resolved {
            result.push(word.clone());
            continue;
        }
        if state.brace_expansion != BraceExpansion::Off
            && word.fragments.len() == 1
            && word.fragments[0].kind == "unquoted"
            && word.raw.contains('{')
            && let Some(expanded) = brace::expand(&word.raw, checkpoint)?
        {
            for value in expanded {
                let mut resolved = word.clone();
                resolved.literal = literal_words(&value, dialect)?.and_then(|mut values| {
                    if values.len() == 1 {
                        values.pop()
                    } else {
                        None
                    }
                });
                resolved.resolved = true;
                result.push(resolved);
                if result.len() > 257 {
                    return Err(Error::Limit);
                }
            }
            continue;
        }
        let values = expansion::argument_words(word, state, dialect, checkpoint)?
            .unwrap_or_else(|| vec![None]);
        for literal in values {
            let mut resolved = word.clone();
            resolved.literal = literal;
            resolved.resolved = true;
            result.push(resolved);
        }
        if result.len() > 257 {
            return Err(Error::Limit);
        }
    }
    Ok(result)
}

/// Only descend through sequential, success-gated and plain `|` pipeline parts
/// of the source list; `|&` adds a redirection to its left stage. Individual
/// commands still need literal words or wildcards and a direct launch.
fn direct_command_list(tree: &Node) -> bool {
    match tree {
        Node::Command { .. } => true,
        Node::Sequence { children } => children.iter().all(direct_command_list),
        Node::Binary {
            operator,
            left,
            right,
        } if operator == "&&" || operator == "|" => {
            direct_command_list(left) && direct_command_list(right)
        }
        _ => false,
    }
}

/// Whether every word is literal or a pathname pattern, which runs nothing and
/// only becomes file names.
fn literal_or_wildcards(words: &[structure::Word]) -> bool {
    words
        .iter()
        .all(|word| word.literal.is_some() || glob::pattern(word).is_some())
}

fn literal_command_span(tree: &Node) -> Option<structure::Span> {
    match tree {
        Node::Command {
            span,
            words,
            redirections,
        } if redirections.is_empty()
            && (literal_or_wildcards(words)
                || words
                    .first()
                    .and_then(|word| word.literal.as_deref())
                    .is_some_and(find_exec::is_find)
                    && words
                        .iter()
                        .all(|word| word.literal.is_some() || word.raw == "{}")) =>
        {
            Some(*span)
        }
        _ => None,
    }
}

/// Whether the whole request is one literal text-filter invocation without
/// redirections or assignments, so it runs no other operation.
fn sole_filter(tree: &Node) -> bool {
    let Node::Command {
        words,
        redirections,
        ..
    } = tree
    else {
        return false;
    };
    redirections.is_empty()
        && words.iter().all(|word| word.literal.is_some())
        && words
            .first()
            .and_then(|word| word.literal.as_deref())
            .is_some_and(|name| {
                matches!(
                    name.rsplit('/').next(),
                    Some("sed" | "awk" | "jq" | "sort" | "uniq" | "cut" | "diff" | "cmp")
                )
            })
}

// An interpreter asked only for its version prints it and runs no code.
fn version_query(words: &[String]) -> bool {
    let name = words[0].rsplit('/').next().unwrap_or(&words[0]);
    let interpreter =
        bindings::script_interpreter(name) || matches!(name, "bash" | "zsh" | "ksh" | "fish");
    let flag = words.get(1).map(String::as_str);
    interpreter
        && words.len() == 2
        && (flag == Some("--version")
            || (flag == Some("-v") && ["node", "nodejs", "deno", "bun"].contains(&name))
            || (flag == Some("-V") && name.starts_with("python")))
}

/// Builtin queries that report state without running or changing anything:
/// `command -v`/`-V` describe how names resolve, and `ulimit` given only option
/// flags prints the current limits. Policy decides them like other commands.
fn builtin_query(words: &[String]) -> bool {
    let rest = &words[1..];
    match words[0].as_str() {
        "command" => {
            let options: Vec<&str> = rest
                .iter()
                .map(String::as_str)
                .take_while(|word| word.starts_with('-') && *word != "--")
                .collect();
            options.iter().any(|option| option.contains(['v', 'V']))
                && options.iter().all(|option| {
                    option.len() > 1 && option[1..].bytes().all(|b| b"pvV".contains(&b))
                })
        }
        "ulimit" => rest.iter().all(|word| {
            word.len() > 1
                && word.starts_with('-')
                && word[1..].bytes().all(|b| b.is_ascii_alphabetic())
        }),
        _ => false,
    }
}

// NODE_OPTIONS uses double-quoted words. Removing quotes and escapes may
// overclassify malformed options, but cannot hide a known preload spelling.
fn node_preload_options(options: &str) -> bool {
    options
        .replace(['"', '\\'], "")
        .replace('_', "-")
        .split_ascii_whitespace()
        .any(|option| {
            option.starts_with("-r")
                || ["--require", "--import", "--loader", "--experimental-loader"]
                    .iter()
                    .any(|flag| option == *flag || option.starts_with(&format!("{flag}=")))
        })
}

fn same_directory(words: &[String], cwd: &str) -> bool {
    let words = if words.first().is_some_and(|word| word == "command") {
        &words[1..]
    } else {
        words
    };
    if words.first().is_none_or(|word| word != "cd") {
        return false;
    }
    let arguments = &words[1..];
    let arguments = arguments.strip_prefix(&["--".into()]).unwrap_or(arguments);
    matches!(arguments, [target] if matches!(target.as_str(), "." | "./") || target == cwd)
}

fn record_env_program(state: &mut State, name: Option<&str>, environment_changed: bool) {
    if environment_changed
        && name.is_none_or(|name| {
            !matches!(
                name,
                ":" | "true" | "false" | "pwd" | "echo" | "printf" | "cd"
            )
        })
    {
        state.env_program_ran = true;
    }
}

fn pure_shell_builtin(words: &[String]) -> bool {
    matches!(
        words[0].as_str(),
        ":" | "true" | "false" | "pwd" | "echo" | "printf" | "cd"
    ) || builtin_query(words)
        || parent_directory_builtin(words)
}

/// Whether the command may change files. With `environment_changed`, variables
/// may add options that `words` don't show.
fn filesystem_may_change(words: &[String], syntax_check: bool, environment_changed: bool) -> bool {
    if pure_shell_builtin(words) || version_query(words) || syntax_check {
        return false;
    }
    // TAR_OPTIONS can hold actions that run programs.
    if environment_changed && matches!(words[0].rsplit('/').next(), Some("tar" | "gtar" | "bsdtar"))
    {
        return true;
    }
    !crate::location::text_read_only(
        &words[0],
        &words[1..].iter().map(String::as_str).collect::<Vec<_>>(),
    ) && !crate::location::inspects_only(&words[0], Some(&words[1..]))
}

/// As [`filesystem_may_change`], for a known program whose operands are not.
fn unknown_operands_may_change(name: &str) -> bool {
    !crate::location::inspects_only(name, None)
        && (matches!(
            name.rsplit('/').next(),
            Some("find" | "rg" | "git" | "date" | "hostname" | "file")
        ) || filesystem_may_change(&[name.to_owned()], false, false))
}

fn parent_directory_builtin(words: &[String]) -> bool {
    let command = words.first().is_some_and(|word| word == "command");
    if !command && words.first().is_none_or(|word| word != "builtin") {
        return false;
    }
    let mut arguments = &words[1..];
    while command && arguments.first().is_some_and(|word| word == "-p") {
        arguments = &arguments[1..];
    }
    if arguments.first().is_some_and(|word| word == "--") {
        arguments = &arguments[1..];
    }
    arguments.first().is_some_and(|word| word == "cd")
}

fn opaque_executable(executable: &str) -> bool {
    let name = executable.rsplit('/').next().unwrap_or(executable);
    executable.is_empty()
        || executable.contains('=')
        || bindings::unknown_builtin(name)
        || bindings::script_interpreter(name)
        || matches!(
            name,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "while"
                | "until"
                | "do"
                | "done"
                | "case"
                | "esac"
                | "function"
                | "select"
                | "time"
                | "eval"
                | "source"
                | "."
                | "exec"
                | "env"
                | "sudo"
                | "command"
                | "builtin"
                | "cd"
                | "pushd"
                | "popd"
                | "trap"
                | "alias"
                | "unalias"
                | "set"
                | "shift"
                | "return"
                | "break"
                | "continue"
                | "exit"
                | "export"
                | "unset"
                | "readonly"
                | "declare"
                | "local"
                | "read"
                | "sh"
                | "bash"
                | "zsh"
                | "fish"
                | "dash"
                | "ash"
                | "ksh"
                | "csh"
                | "tcsh"
                | "nohup"
                | "nice"
                | "timeout"
                | "gtimeout"
                | "stdbuf"
                | "xargs"
                | "ssh"
                | "su"
                | "doas"
                | "chroot"
                | "busybox"
                | "powershell"
                | "pwsh"
                | "cmd"
        )
}
