//! Admission for literal Node invocations explicitly trusted by an Allow rule
//! that exports their Codex prefix. Scripts, tests and imports execute as code.

use super::structure::{Node, Span};
use crate::{
    configuration::CandidateEvaluation,
    policy::{
        Decision, Request,
        rules::agent_outputs::{CodexPrefix, project_node_script_path},
    },
};
use std::{collections::BTreeMap, fs, path::Path};

pub(super) fn direct(tree: &Node, environment: Option<&BTreeMap<String, String>>) -> Option<Span> {
    let span = super::literal_command_span(tree)?;
    let Node::Command { words, .. } = tree else {
        return None;
    };
    (words.first().and_then(|word| word.literal.as_deref()) == Some("node")
        && words
            .get(1)
            .and_then(|word| word.literal.as_deref())
            .is_some_and(|arg| arg == "--test" || project_node_script_path(arg).is_some())
        && environment
            .and_then(|env| env.get("NODE_OPTIONS"))
            .is_none_or(String::is_empty))
    .then_some(span)
}

pub(super) fn allowed(
    request: &Request,
    result: &CandidateEvaluation,
    prefixes: &[CodexPrefix],
) -> bool {
    if result.decision != Decision::Allow {
        return false;
    }
    let arguments: Vec<_> = request.arguments.iter().map(String::as_str).collect();
    let test = arguments.first() == Some(&"--test");
    let authorized = prefixes.iter().any(|prefix| {
        let trusted = if test {
            prefix.trust_project_node_tests
        } else {
            prefix.trust_project_node_scripts
        };
        trusted
            && prefix.covers(&request.executable, &arguments)
            && result.evaluation().matches.iter().any(|matched| {
                matched.applied
                    && matched.decision == Decision::Allow
                    // Custom documents merge by rule ID before compilation.
                    && (matched.source == prefix.owner
                        || prefix.owner == "custom"
                            && matches!(matched.source.as_str(), "custom:project" | "custom:local"))
                    && matched.rule_id == prefix.rule
            })
    });
    if !authorized {
        return false;
    }
    let (Ok(project), Ok(cwd)) = (
        fs::canonicalize(&request.project),
        fs::canonicalize(&request.cwd),
    ) else {
        return false;
    };
    if test {
        project_test_inputs(&project, &cwd, &arguments)
    } else {
        project_script(&project, &cwd, &arguments)
    }
}

fn project_script(project: &Path, cwd: &Path, arguments: &[&str]) -> bool {
    let Some(script) = arguments
        .first()
        .and_then(|argument| project_node_script_path(argument))
    else {
        return false;
    };
    if cwd != project {
        return false;
    }
    let path = project.join(script);
    fs::canonicalize(&path).is_ok_and(|canonical| canonical == path && canonical.is_file())
}

fn project_test_inputs(project: &Path, cwd: &Path, arguments: &[&str]) -> bool {
    if !cwd.starts_with(project) || !cwd.is_dir() {
        return false;
    }
    let Some(mut arguments) = arguments.strip_prefix(&["--test"]) else {
        return false;
    };
    while let Some((&option, tail)) = arguments.split_first() {
        if option == "--" {
            arguments = tail;
            break;
        }
        if !option.starts_with('-') {
            break;
        }
        let (name, inline) = option
            .split_once('=')
            .map_or((option, None), |(name, value)| (name, Some(value)));
        if inline.is_none()
            && matches!(
                name,
                "--test-only" | "--test-force-exit" | "--experimental-test-coverage"
            )
        {
            arguments = tail;
            continue;
        }
        let (value, rest) = if let Some(value) = inline {
            (value, tail)
        } else if let Some((&value, rest)) = tail.split_first() {
            (value, rest)
        } else {
            return false;
        };
        let supported = match name {
            "--test-concurrency" => value.parse::<std::num::NonZeroU32>().is_ok(),
            "--test-name-pattern" | "--test-skip-pattern" => {
                !value.is_empty() && !value.starts_with('-')
            }
            "--test-isolation" => matches!(value, "process" | "none"),
            _ => false,
        };
        if !supported {
            return false;
        }
        arguments = rest;
    }
    arguments.iter().all(|file| {
        !file.is_empty()
            && !file.starts_with('-')
            && !file.starts_with('!')
            && !file.contains(['*', '?', '[', ']', '{', '}', '(', ')'])
            && fs::canonicalize(cwd.join(Path::new(file)))
                .is_ok_and(|path| path.starts_with(project) && path.is_file())
    })
}
