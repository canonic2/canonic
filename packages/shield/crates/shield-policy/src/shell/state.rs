//! Branch state, function binding identity and conservative mutation invalidation.
use super::{Dialect, assignment, bindings, structure::Node};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    rc::Rc,
};

/// Whether the shell expands literal lists such as `{a,b}`. The shells agents
/// run commands in start with the option on, whatever dialect the host reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum BraceExpansion {
    #[default]
    On,
    Off,
    /// The source ran something that may have changed the option.
    Unknown,
}

/// Why an earlier `cd` left the working directory unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct UnresolvedCd {
    /// The earlier command or pipeline stage whose possible link/folder
    /// mutation prevented `cd` from resolving, when known.
    pub(crate) blocker: Option<crate::location::FileChangeCause>,
}

/// Bounded set of canonical destinations written by verified literal output
/// redirections, or unknown once any unverified write or limit is reached.
#[derive(Clone, Default)]
pub(super) struct Writes {
    unknown: bool,
    paths: BTreeSet<PathBuf>,
}

impl Writes {
    const LIMIT: usize = 32;

    pub(super) fn is_unknown(&self) -> bool {
        self.unknown
    }

    pub(super) fn known(&self) -> Option<&BTreeSet<PathBuf>> {
        (!self.unknown).then_some(&self.paths)
    }

    pub(super) fn insert(&mut self, path: PathBuf) {
        if self.unknown {
            return;
        }
        self.paths.insert(path);
        if self.paths.len() > Self::LIMIT {
            self.forget();
        }
    }

    pub(super) fn forget(&mut self) {
        self.unknown = true;
        self.paths.clear();
    }

    pub(super) fn merge(&mut self, other: &Self) {
        if other.unknown {
            self.forget();
            return;
        }
        if self.unknown {
            return;
        }
        self.paths.extend(other.paths.iter().cloned());
        if self.paths.len() > Self::LIMIT {
            self.forget();
        }
    }
}

#[derive(Clone, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about the analyzed shell, each with its own lifetime"
)]
pub(super) struct State {
    pub(super) stopped: bool,
    pub(super) brace_expansion: BraceExpansion,
    pub(super) cwd_unknown: bool,
    /// Present when every path that made `cwd_unknown` true came from an
    /// unresolved `cd`.
    pub(super) unresolved_cd: Option<UnresolvedCd>,
    pub(super) cwd_paths: Vec<super::cwd::Directory>,
    pub(super) cwd_success: Option<super::cwd::Set>,
    pub(super) cwd_failure: Option<super::cwd::Set>,
    pub(super) filesystem_unknown: bool,
    /// A mutation may have linked, renamed or removed a path. A literal `mkdir`
    /// or an opened output adds only real directories and files.
    pub(super) links_changed: bool,
    /// What first made `links_changed` true, when known.
    pub(super) links_cause: Option<crate::location::FileChangeCause>,
    /// A change behind `filesystem_unknown` may have added, renamed or removed
    /// names other than those in `created`.
    pub(super) names_unknown: bool,
    /// Resolved files that opening a literal output may have created.
    pub(super) created: BTreeSet<PathBuf>,
    /// Canonical destinations of verified literal output redirections, or
    /// unknown once another write occurred.
    pub(super) writes: Writes,
    /// A literal `mkdir` ran, so a missing `cd` target may exist by then.
    pub(super) directories_created: bool,
    /// Every mutation behind `filesystem_unknown` was a literal sed edit in
    /// place that creates nothing: it only renames regular files over names
    /// that exist, so no absent name appears.
    pub(super) edits_only: bool,
    /// What first made `filesystem_unknown` true here.
    pub(super) file_change_cause: Option<crate::location::FileChangeCause>,
    /// An external program ran (or may run concurrently) with a modified
    /// environment, which can redirect lookup, dynamic loading or tool config
    /// without marking ordinary wildcard/cd evidence unknown.
    pub(super) env_program_ran: bool,
    pub(super) environment_unknown: bool,
    pub(super) functions: BTreeMap<String, Vec<FunctionBinding>>,
    pub(super) defined_functions: BTreeSet<String>,
    // None is unknown, not an empty argument list. Individual unknown operands
    // preserve the indices of known operands without guessing field splitting.
    pub(super) positionals: Option<Vec<Option<String>>>,
    pub(super) arg0: Option<String>,
    pub(super) variables: BTreeMap<String, super::provenance::Binding>,
    /// Variables a plain assignment set without an approval of its own, which
    /// therefore cannot name a program.
    pub(super) assigned: BTreeSet<String>,
    pub(super) exported: BTreeSet<String>,
    pub(super) locals: Vec<BTreeMap<String, bindings::Saved>>,
    /// Standard input source established for the next simple command in a
    /// pipeline. Taken by that command, so nested launches and later commands
    /// never inherit it.
    pub(super) stdin: crate::location::StdinSource,
    /// The download feeding the pipe every command here reads unless it
    /// redirects its input, wrapped and nested launches included.
    pub(super) stdin_download: Option<super::download::Download>,
}

#[derive(Clone)]
pub(super) struct FunctionBinding {
    pub(super) body: Rc<Node>,
    pub(super) source_unit: usize,
    pub(super) dialect: Dialect,
}

impl State {
    pub(super) fn for_request(
        cwd: &str,
        spelling: Option<&String>,
        environment: Option<&BTreeMap<String, String>>,
        host_home: Option<&String>,
        dialect: Dialect,
    ) -> Self {
        let mut state = Self::default();
        let reported = environment.and_then(|environment| environment.get("PWD"));
        let logical = match reported {
            Some(reported) => Some(reported).filter(|reported| reported.as_str() == cwd),
            // Cleaning a `..` that follows a link would name another folder.
            None => spelling.filter(|spelling| !super::cwd::has_parent(spelling)),
        };
        state.cwd_paths.push(super::cwd::Directory {
            physical: cwd.into(),
            previous: None,
            // A different PWD may be stale or name this folder through a link.
            aliased: logical.is_none() && (reported.is_some() || spelling.is_some()),
            logical: logical.cloned(),
            after_failed_cd: false,
        });
        // Shells set IFS at startup rather than importing it from the environment.
        state
            .variables
            .insert("IFS".into(), super::expansion::DEFAULT_IFS.into());
        // A reported environment is complete, so it settles HOME by itself. The
        // host's own HOME stands in only when a request reports none.
        if matches!(dialect, Dialect::Posix | Dialect::Bash)
            && let Some(home) = environment
                .map_or(host_home, |environment| environment.get("HOME"))
                .filter(|home| home.starts_with('/') && home.len() <= 4096 && !home.contains('\0'))
        {
            state.variables.insert("HOME".into(), home.clone().into());
            state.exported.insert("HOME".into());
        }
        state
    }

    /// Mark the working directory unknown; keep `cd` attribution only when no
    /// other source already made or now makes the folder unknown.
    pub(super) fn unknown_cwd(&mut self, from_cd: bool) {
        if !from_cd {
            self.unresolved_cd = None;
        } else if !self.cwd_unknown {
            self.unresolved_cd = Some(UnresolvedCd::default());
        }
        self.cwd_unknown = true;
    }

    pub(super) fn join(&mut self, other: &Self) {
        if self.stopped && !other.stopped {
            self.clone_from(other);
            return;
        }
        if other.stopped && !self.stopped {
            return;
        }
        let before = self.directories();
        let other_directories = other.directories();
        let mut success = self.cwd_success.clone().unwrap_or_else(|| before.clone());
        success.join(other.cwd_success.as_ref().unwrap_or(&other_directories));
        let mut failure = self.cwd_failure.clone().unwrap_or_else(|| before.clone());
        failure.join(other.cwd_failure.as_ref().unwrap_or(&other_directories));
        let mut directories = before;
        directories.join(&other_directories);
        self.set_directories(directories);
        self.cwd_success = Some(success);
        self.cwd_failure = Some(failure);
        self.merge_filesystem_effects(other);
        self.assigned.extend(other.assigned.iter().cloned());
        self.edits_only = (self.edits_only || !self.filesystem_unknown)
            && (other.edits_only || !other.filesystem_unknown);
        self.filesystem_unknown |= other.filesystem_unknown;
        self.edits_only &= self.filesystem_unknown;
        self.environment_unknown |= other.environment_unknown;
        if self.brace_expansion != other.brace_expansion {
            self.brace_expansion = BraceExpansion::Unknown;
        }
        self.defined_functions
            .retain(|name| other.defined_functions.contains(name));
        if self.positionals != other.positionals {
            self.positionals = None;
        }
        if self.arg0 != other.arg0 {
            self.arg0 = None;
        }
        self.variables
            .retain(|name, value| other.variables.get(name) == Some(value));
        self.exported.retain(|name| other.exported.contains(name));
        if self.locals.len() == other.locals.len() {
            for (frame, other) in self.locals.iter_mut().zip(&other.locals) {
                for name in frame.keys().chain(other.keys()) {
                    if frame.get(name) != other.get(name) {
                        self.variables.remove(name);
                        self.exported.remove(name);
                    }
                }
                frame.retain(|name, saved| other.get(name) == Some(saved));
            }
        } else {
            self.locals.clear();
        }
        for (name, bindings) in &other.functions {
            let current = self.functions.entry(name.clone()).or_default();
            for binding in bindings {
                if !current
                    .iter()
                    .any(|old| Rc::ptr_eq(&old.body, &binding.body))
                {
                    current.push(binding.clone());
                }
            }
        }
    }
}

pub(super) fn state_effect(executable: &str, arguments: Option<&[String]>, state: &mut State) {
    if let Some(brace_expansion) = brace_expansion_effect(executable, arguments) {
        state.brace_expansion = brace_expansion;
    }
    apply_state_effect(executable, arguments, state);
}

/// The brace expansion setting a command leaves, or None when it keeps it.
fn brace_expansion_effect(
    executable: &str,
    arguments: Option<&[String]>,
) -> Option<BraceExpansion> {
    match (executable, arguments) {
        ("set", Some(arguments)) => match arguments {
            [value] if value == "-B" => Some(BraceExpansion::On),
            [value] if value == "+B" => Some(BraceExpansion::Off),
            [option, value] if value == "braceexpand" && option == "-o" => Some(BraceExpansion::On),
            [option, value] if value == "braceexpand" && option == "+o" => {
                Some(BraceExpansion::Off)
            }
            _ => arguments
                .iter()
                .take_while(|argument| *argument != "--")
                .any(|argument| argument.contains('B') || argument == "braceexpand")
                .then_some(BraceExpansion::Unknown),
        },
        ("set" | "shopt" | "eval" | "source" | ".", _) => Some(BraceExpansion::Unknown),
        _ => None,
    }
}

fn apply_state_effect(executable: &str, arguments: Option<&[String]>, state: &mut State) {
    if executable == "export"
        && let Some(arguments) = arguments
    {
        let arguments = arguments
            .strip_prefix(&["--".to_owned()])
            .unwrap_or(arguments);
        if arguments
            .iter()
            .all(|arg| assignment(arg) || assignment(&format!("{arg}=")))
        {
            for arg in arguments {
                let (name, value) = arg
                    .split_once('=')
                    .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
                if let Some(value) = value {
                    if bindings::dynamic_variable(name) {
                        state.variables.remove(name);
                    } else {
                        state.variables.insert(name.into(), value.into());
                    }
                }
                state.exported.insert(name.into());
            }
            state.environment_unknown = true;
            return;
        }
    }
    if executable == "set"
        && arguments.is_some_and(|args| args.first().is_some_and(|arg| arg == "--"))
    {
        state.positionals = arguments.map(|args| args[1..].iter().cloned().map(Some).collect());
        return;
    }
    if executable == "shift" {
        let count = arguments.and_then(|args| match args {
            [] => Some(1),
            [count] if count.bytes().all(|byte| byte.is_ascii_digit()) => count.parse().ok(),
            _ => None,
        });
        if let (Some(count), Some(positionals)) = (count, state.positionals.as_mut()) {
            if count <= positionals.len() {
                positionals.drain(..count);
            }
        } else {
            state.positionals = None;
        }
        return;
    }
    if matches!(executable, "shift" | "set" | "eval" | "source" | ".") {
        state.positionals = None;
    }
    match executable {
        "cd" => {
            state.unknown_cwd(true);
            state.variables.remove("PWD");
            state.variables.remove("OLDPWD");
        }
        "pushd" | "popd" => {
            state.unknown_cwd(false);
            state.variables.remove("PWD");
            state.variables.remove("OLDPWD");
        }
        "eval" | "source" | "." => {
            state.unknown_cwd(false);
            state.environment_unknown = true;
            state.variables.clear();
            state.exported.clear();
            state.locals.iter_mut().for_each(BTreeMap::clear);
            state.defined_functions.clear();
        }
        name if name.contains('=')
            || bindings::unknown_builtin(name)
            || name == "printf"
            || matches!(
                name,
                "export"
                    | "unset"
                    | "set"
                    | "alias"
                    | "unalias"
                    | "read"
                    | "readonly"
                    | "declare"
                    | "local"
                    | "trap"
            ) =>
        {
            if bindings::unknown_builtin(name) {
                state.unknown_cwd(false);
            }
            state.environment_unknown = true;
            state.variables.clear();
            state.exported.clear();
            state.locals.iter_mut().for_each(BTreeMap::clear);
            state.defined_functions.clear();
        }
        _ => {}
    }
}

/// Prepare the state of a loop body that is visited once: a later pass runs
/// after every step of the earlier one, so their effects apply up front.
pub(super) fn taint(node: &Node, state: &mut State) {
    if may_change_files(node, state) {
        state.filesystem_mutation_by(changing_command(node));
    }
    state.env_program_ran |= may_run_env_program(node, state);
    bindings_effect(node, state);
}

/// [`changes_files`] judges commands by name, which a function can shadow.
pub(super) fn may_change_files(node: &Node, state: &State) -> bool {
    !state.functions.is_empty() || changes_files(node)
}

/// Whether `node` may run an external program with a modified environment.
pub(super) fn may_run_env_program(node: &Node, state: &State) -> bool {
    runs_env_program(node, state.environment_unknown)
}

/// The literal name of the first pipeline stage in `node` that may change files.
/// Groups, loops and other compound stages have no single name.
pub(super) fn changing_stage(node: &Node) -> Option<&str> {
    match node {
        Node::Binary {
            operator,
            left,
            right,
        } if matches!(operator.as_str(), "|" | "|&") => {
            changing_stage(left).or_else(|| changing_stage(right))
        }
        Node::Command { words, .. } if changes_files(node) => words
            .iter()
            .find(|word| !assignment(&word.raw))?
            .literal
            .as_deref(),
        _ => None,
    }
}

/// The literal name of the first simple command in `node` that may change files.
pub(super) fn changing_command(node: &Node) -> Option<&str> {
    match node {
        Node::Command { .. } => changing_stage(node),
        Node::Sequence { children } => children.iter().find_map(changing_command),
        Node::Binary { left, right, .. } => {
            changing_command(left).or_else(|| changing_command(right))
        }
        Node::Group { body, .. }
        | Node::Background { body }
        | Node::Decorated { body, .. }
        | Node::Redirected { body, .. }
        | Node::For { body, .. }
        | Node::ArithmeticLoop { body, .. } => changing_command(body),
        Node::Conditional { condition, yes, no } => changing_command(condition)
            .or_else(|| changing_command(yes))
            .or_else(|| no.as_deref().and_then(changing_command)),
        Node::Loop {
            condition, body, ..
        } => changing_command(condition).or_else(|| changing_command(body)),
        _ => None,
    }
}

/// Whether `node` is one command that only reads files or prints text, so
/// running it in an unexpected folder changes nothing.
pub(super) fn only_reads(node: &Node, state: &State) -> bool {
    let Node::Command { words, .. } = node else {
        return false;
    };
    let Some(name) = words.first().and_then(|word| word.literal.as_deref()) else {
        return false;
    };
    let literals: Option<Vec<_>> = words[1..].iter().map(|word| word.literal.clone()).collect();
    let reads = matches!(name, ":" | "true" | "false" | "pwd" | "echo")
        || crate::location::inspects_only(name, literals.as_deref())
        || literals.is_some_and(|literals| {
            let arguments: Vec<_> = literals.iter().map(String::as_str).collect();
            crate::location::text_read_only(name, &arguments)
        });
    reads && !state.environment_unknown && !may_change_files(node, state)
}

fn variable_reaches_programs(name: &str) -> bool {
    name.bytes().any(|byte| byte.is_ascii_uppercase())
        || bindings::shell_setting(name)
        || bindings::dynamic_variable(name)
}

/// Whether `node` can modify variables that reach later child commands in the
/// same shell scope.
fn sets_environment(node: &Node) -> bool {
    match node {
        Node::Command { words, .. } => {
            let prefix = words
                .iter()
                .take_while(|word| assignment(&word.raw))
                .count();
            if prefix == words.len() {
                return words.iter().any(|word| {
                    word.raw.split_once('=').is_some_and(|(name, _)| {
                        variable_reaches_programs(name.strip_suffix('+').unwrap_or(name))
                    })
                });
            }
            words[prefix].literal.as_deref().is_none_or(|name| {
                matches!(
                    name,
                    "export" | "unset" | "set" | "declare" | "typeset" | "local" | "source" | "."
                ) || (name == "printf"
                    && words[prefix + 1..].iter().any(|word| {
                        word.literal
                            .as_deref()
                            .is_none_or(|arg| arg.starts_with("-v"))
                    }))
            })
        }
        Node::Sequence { children } => children.iter().any(sets_environment),
        Node::Binary {
            operator,
            left,
            right,
        } => {
            !matches!(operator.as_str(), "|" | "|&")
                && (sets_environment(left) || sets_environment(right))
        }
        Node::Group { subshell, body } => !subshell && sets_environment(body),
        Node::Decorated { body, .. } | Node::Redirected { body, .. } => sets_environment(body),
        Node::For { variable, body, .. } => {
            variable_reaches_programs(variable) || sets_environment(body)
        }
        Node::Conditional { condition, yes, no } => {
            sets_environment(condition)
                || sets_environment(yes)
                || no.as_deref().is_some_and(sets_environment)
        }
        Node::Loop {
            condition, body, ..
        } => sets_environment(condition) || sets_environment(body),
        Node::Case { arms, .. } => arms.iter().any(|arm| sets_environment(&arm.body)),
        Node::ArithmeticLoop { .. } | Node::Opaque { .. } | Node::Expression { .. } => true,
        Node::Background { .. } | Node::Function { .. } => false,
    }
}

/// Whether `node` may launch an external program under a changed environment.
fn runs_env_program(node: &Node, env_changed: bool) -> bool {
    match node {
        Node::Command { words, .. } => {
            let launched = &words[words
                .iter()
                .take_while(|word| assignment(&word.raw))
                .count()..];
            let env = env_changed || launched.len() < words.len();
            env && launched.first().is_some_and(|word| {
                word.literal.as_deref().is_none_or(|name| {
                    !matches!(
                        name,
                        ":" | "true" | "false" | "pwd" | "echo" | "printf" | "cd"
                    )
                })
            })
        }
        Node::Redirected { body, .. }
        | Node::Group { body, .. }
        | Node::Background { body }
        | Node::Decorated { body, .. } => runs_env_program(body, env_changed),
        Node::Sequence { children } => {
            let mut env = env_changed;
            for child in children {
                if runs_env_program(child, env) {
                    return true;
                }
                env |= sets_environment(child);
            }
            false
        }
        Node::Binary {
            operator,
            left,
            right,
        } => {
            let right_env =
                env_changed || (!matches!(operator.as_str(), "|" | "|&") && sets_environment(left));
            runs_env_program(left, env_changed) || runs_env_program(right, right_env)
        }
        Node::Loop {
            condition, body, ..
        } => {
            let loop_env = env_changed || sets_environment(condition) || sets_environment(body);
            runs_env_program(condition, loop_env) || runs_env_program(body, loop_env)
        }
        Node::For { variable, body, .. } => {
            let loop_env =
                env_changed || variable_reaches_programs(variable) || sets_environment(body);
            runs_env_program(body, loop_env)
        }
        Node::ArithmeticLoop { body, .. } => runs_env_program(body, true),
        Node::Conditional { condition, yes, no } => {
            let body_env = env_changed || sets_environment(condition);
            runs_env_program(condition, env_changed)
                || runs_env_program(yes, body_env)
                || no
                    .as_deref()
                    .is_some_and(|no| runs_env_program(no, body_env))
        }
        Node::Case { arms, .. } => {
            let mut env = env_changed;
            for arm in arms {
                if runs_env_program(&arm.body, env) {
                    return true;
                }
                env |= sets_environment(&arm.body);
            }
            false
        }
        Node::Opaque { .. } | Node::Function { .. } => env_changed,
        Node::Expression { .. } => false,
    }
}

/// Whether running `node` may create, link, rename or remove a file. Unknown
/// commands and unresolved words count as changes.
fn changes_files(node: &Node) -> bool {
    match node {
        Node::Command {
            words,
            redirections,
            ..
        } => command_changes_files(words, redirections),
        Node::Redirected { body, redirections } => {
            redirections_change(redirections) || changes_files(body)
        }
        Node::Sequence { children } => children.iter().any(changes_files),
        Node::Binary { left, right, .. } => changes_files(left) || changes_files(right),
        Node::Loop {
            condition, body, ..
        } => changes_files(condition) || changes_files(body),
        Node::Group { body, .. } | Node::Background { body } | Node::Decorated { body, .. } => {
            changes_files(body)
        }
        Node::For { values, body, .. }
        | Node::ArithmeticLoop {
            header: values,
            body,
        } => runs_commands(values) || changes_files(body),
        Node::Conditional { condition, yes, no } => {
            changes_files(condition)
                || changes_files(yes)
                || no.as_deref().is_some_and(changes_files)
        }
        Node::Case { subject, arms } => {
            runs_commands(std::slice::from_ref(subject))
                || arms
                    .iter()
                    .any(|arm| runs_commands(&arm.patterns) || changes_files(&arm.body))
        }
        // A function definition runs nothing, but a later name may call it.
        Node::Opaque { .. } | Node::Function { .. } => true,
        Node::Expression { words, .. } => runs_commands(words),
    }
}

fn runs_commands(words: &[super::structure::Word]) -> bool {
    words.iter().any(|word| !word.substitutions.is_empty())
}

/// An output, or a substitution in a target or heredoc, which runs a command.
fn redirections_change(redirections: &[super::structure::Redirection]) -> bool {
    redirections.iter().any(|redirect| {
        (redirect.operator != "<" && super::inert_redirection(redirect).is_none())
            || !redirect.target.substitutions.is_empty()
            || redirect
                .heredoc
                .as_ref()
                .is_some_and(|body| body.expand && body.source.contains(['$', '`']))
    })
}

fn command_changes_files(
    words: &[super::structure::Word],
    redirections: &[super::structure::Redirection],
) -> bool {
    let launched = &words[words
        .iter()
        .take_while(|word| assignment(&word.raw))
        .count()..];
    let assigned = launched.len() < words.len();
    // A wildcard names files, not options, unless a match can start with `-`.
    let operand = |word: &super::structure::Word| {
        word.literal.clone().or_else(|| {
            super::glob::pattern(word)
                .filter(|pattern| !pattern.starts_with(['*', '?', '[', '-']))
                .map(str::to_owned)
        })
    };
    // No operand makes these write, so `--include=*.rs` needs no match.
    let only_reads = launched
        .first()
        .and_then(|word| word.literal.as_deref())
        .is_some_and(|name| {
            matches!(name, ":" | "true" | "false" | "pwd" | "echo")
                || crate::location::inspects_only(name, None)
        });
    redirections_change(redirections)
        || runs_commands(words)
        || !only_reads
            && launched
                .iter()
                .map(operand)
                .collect::<Option<Vec<_>>>()
                .is_none_or(|words| {
                    let shell_syntax = !assigned
                        && !words.is_empty()
                        && crate::location::shell_check_file(
                            &words[0],
                            &words[1..].iter().map(String::as_str).collect::<Vec<_>>(),
                        )
                        .is_some();
                    !words.is_empty()
                        && super::filesystem_may_change(&words, shell_syntax, assigned)
                })
}

fn bindings_effect(node: &Node, state: &mut State) {
    match node {
        Node::Command { words, .. } => {
            if words.is_empty() {
                return;
            }
            for word in words.iter().take_while(|word| assignment(&word.raw)) {
                if let Some((name, _)) = word.raw.split_once('=') {
                    state.variables.remove(name);
                }
            }
            if words[0].literal.is_none() {
                state.brace_expansion = BraceExpansion::Unknown;
                state.unknown_cwd(false);
                state.environment_unknown = true;
                state.variables.clear();
            } else if let Some(name) = words[0].literal.as_deref() {
                state_effect(name, None, state);
            } else {
                state.unknown_cwd(false);
                state.environment_unknown = true;
            }
        }
        Node::Sequence { children } => {
            for child in children {
                bindings_effect(child, state);
            }
        }
        Node::Binary { left, right, .. } => {
            bindings_effect(left, state);
            bindings_effect(right, state);
        }
        Node::Group {
            subshell: false,
            body,
        }
        | Node::Decorated { body, .. }
        | Node::Redirected { body, .. } => bindings_effect(body, state),
        Node::Conditional { condition, yes, no } => {
            bindings_effect(condition, state);
            bindings_effect(yes, state);
            if let Some(no) = no {
                bindings_effect(no, state);
            }
        }
        Node::Loop {
            condition, body, ..
        } => {
            bindings_effect(condition, state);
            bindings_effect(body, state);
        }
        Node::For { body, .. } | Node::ArithmeticLoop { body, .. } => {
            state.environment_unknown = true;
            bindings_effect(body, state);
        }
        Node::Case { arms, .. } => {
            for arm in arms {
                bindings_effect(&arm.body, state);
            }
        }
        Node::Opaque { .. } => {
            state.unknown_cwd(false);
            state.environment_unknown = true;
        }
        Node::Expression { .. } => state.environment_unknown = true,
        Node::Function { .. } | Node::Group { subshell: true, .. } | Node::Background { .. } => {}
    }
    state.command_outcomes();
}
