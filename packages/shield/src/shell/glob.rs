//! Bounded shell syntax for file operands of simple, modeled readers.

use super::{
    Dialect, Error, Request,
    structure::{Node, Span, Word},
};
use std::{collections::BTreeMap, path::Path};

pub(super) struct ReaderArguments {
    pub(super) span: Span,
    pub(super) words: Vec<String>,
    pub(super) first_glob: usize,
    pub(super) order_can_vary: bool,
}

fn reader(word: &Word) -> bool {
    let name = word.literal.as_deref().unwrap_or_default();
    let leaf = name
        .strip_prefix("/usr/bin/")
        .or_else(|| name.strip_prefix("/bin/"))
        .unwrap_or(name);
    matches!(leaf, "cat" | "head" | "tail" | "wc")
}

fn pattern(word: &Word) -> Option<&str> {
    let raw = &word.raw;
    (word.literal.is_none()
        && matches!(word.fragments.as_slice(), [fragment] if fragment.kind == "unquoted")
        && raw.len() <= 256
        && raw.contains(['*', '?', '['])
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-/*?[]".contains(&byte)))
    .then_some(raw)
}

pub(super) fn unresolved_reader_pattern(words: &[Word]) -> Option<String> {
    let (command, operands) = words.split_first()?;
    if !reader(command) {
        return None;
    }
    operands.iter().find_map(pattern).map(str::to_owned)
}

pub(super) fn reader_arguments(
    tree: &Node,
    dialect: Dialect,
    context: &Request,
    environment: Option<&BTreeMap<String, String>>,
    working_files: Option<&crate::location::WorkingFiles>,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Option<ReaderArguments>, Error> {
    let Node::Command {
        span,
        words,
        redirections,
    } = tree
    else {
        return Ok(None);
    };
    if !cfg!(unix)
        || dialect != Dialect::Bash
        || !redirections.is_empty()
        || !words.first().is_some_and(reader)
        || !words.iter().any(|word| pattern(word).is_some())
        || environment.is_some_and(glob_settings)
    {
        return Ok(None);
    }
    let mut arguments = Vec::new();
    let mut budget = 1024;
    let mut first_glob = None;
    let mut order_can_vary = false;
    for (position, word) in words.iter().enumerate() {
        if let Some(value) = &word.literal {
            arguments.push(value.clone());
        } else {
            let Some((directory, prefix, suffix)) = pattern(word).and_then(operand) else {
                return Ok(None);
            };
            let Some(paths) = crate::location::glob::reader_matches(
                Path::new(&context.cwd),
                Path::new(&context.project),
                directory,
                (prefix, suffix),
                working_files,
                &mut budget,
                checkpoint,
            )?
            else {
                return Ok(None);
            };
            first_glob.get_or_insert(position - 1);
            order_can_vary |= paths.len() > 1;
            arguments.extend(paths);
        }
        if arguments.len() > 257 {
            return Ok(None);
        }
    }
    Ok(first_glob
        .filter(|_| {
            Request::validate_parts(
                &arguments[0],
                &arguments[1..],
                &context.cwd,
                &context.project,
            )
            .is_ok()
                && crate::location::container_read(&arguments[0], &arguments[1..])
        })
        .map(|first_glob| ReaderArguments {
            span: *span,
            words: arguments,
            first_glob,
            order_can_vary,
        }))
}

fn operand(pattern: &str) -> Option<(&str, &str, &str)> {
    let (directory, basename) = pattern.rsplit_once('/')?;
    let (prefix, suffix) = basename.split_once('*')?;
    (!directory.is_empty()
        && !directory.starts_with(['/', '-'])
        && !directory
            .split('/')
            .any(|component| component.is_empty() || component == "..")
        && !directory.contains(['*', '?', '[', ']'])
        && !basename.starts_with('.')
        && !basename.contains(['?', '[', ']'])
        && !suffix.contains('*'))
    .then_some((directory, prefix, suffix))
}

fn glob_settings(environment: &BTreeMap<String, String>) -> bool {
    ["BASH_ENV", "GLOBIGNORE", "GLOBSORT"].iter().any(|name| {
        environment
            .get(*name)
            .is_some_and(|value| !value.is_empty())
    }) || environment
        .get("SHELLOPTS")
        .is_some_and(|options| options.split(':').any(|option| option == "noglob"))
        || environment.get("BASHOPTS").is_some_and(|options| {
            options
                .split(':')
                .any(|option| matches!(option, "failglob" | "nullglob"))
        })
}
