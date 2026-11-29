//! Hub argument and error adaptation for MCP Kit's shared pagination contract.

use crate::workspaces::{Error, Result};
use canonic_mcp_kit::page::{self, Builder, Casing, Limits, Position, Request, Scope};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const PROCESS_LIMITS: Limits = Limits {
    default: 10,
    max_bytes: 24 * 1024,
    ..Limits::STANDARD
};

/// The same optional arguments on every Hub list command and wire request.
#[derive(Clone, Debug, Default, PartialEq, Eq, clap::Args, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Arguments {
    /// Opaque continuation; reuse with the same selectors and filters.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Maximum items (normally 50, valid 1–100).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=100))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) limit: Option<u64>,
}

impl Arguments {
    pub(crate) fn from_json(value: &Value) -> Self {
        Self {
            cursor: value["cursor"].as_str().map(str::to_owned),
            limit: value["limit"].as_u64(),
        }
    }
}

pub(crate) fn scope(name: &str, query: &(impl Serialize + ?Sized)) -> Result<Scope> {
    Ok(Scope::new(name, page::digest(&serde_json::to_vec(query)?)))
}

pub(crate) fn start(scope: &Scope, arguments: &Arguments) -> Result<Option<Vec<u8>>> {
    let request = Request::from_cli(
        arguments.cursor.as_deref(),
        arguments.limit,
        Limits::STANDARD,
    )?;
    request
        .cursor
        .as_deref()
        .map(|cursor| match scope.decode(cursor)? {
            Position::Keyset(key) => Ok(key),
            Position::Offset(_) => Err(page::Error::InvalidCursor),
        })
        .transpose()
        .map_err(Into::into)
}

/// Iterates ordered keys lazily, serializing only admitted candidates and one
/// possible byte-budget lookahead. Callers seek their stores before this call.
pub(crate) fn collect<T>(
    scope: &Scope,
    arguments: &Arguments,
    rows: impl Iterator<Item = (Vec<u8>, T)>,
    view: impl FnMut(T) -> Result<Value>,
    read_tool: &str,
) -> Result<Value> {
    collect_with_limits(scope, arguments, rows, view, read_tool, Limits::STANDARD)
}

pub(crate) fn collect_with_limits<T>(
    scope: &Scope,
    arguments: &Arguments,
    rows: impl Iterator<Item = (Vec<u8>, T)>,
    mut view: impl FnMut(T) -> Result<Value>,
    read_tool: &str,
    limits: Limits,
) -> Result<Value> {
    let request = Request::from_cli(arguments.cursor.as_deref(), arguments.limit, limits)?;
    let mut builder = Builder::new(scope, request.limit, limits, 1024 * 1024, read_tool)?;
    let mut more = false;
    for (key, row) in rows {
        if builder.is_full() || !builder.push(view(row)?, &Position::Keyset(key))? {
            more = true;
            break;
        }
    }
    Ok(builder.finish(more).render(Casing::Snake))
}

impl From<page::Error> for Error {
    fn from(error: page::Error) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

/// Preserves the literal invocation and filters, replacing only its cursor.
pub(crate) fn next_command(arguments: impl IntoIterator<Item = String>, cursor: &str) -> String {
    let mut output = vec!["hub".to_owned()];
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        if argument == "--cursor" {
            arguments.next();
            continue;
        }
        if argument.starts_with("--cursor=") {
            continue;
        }
        if argument == "--" {
            output.extend(["--cursor".into(), cursor.into(), argument]);
            output.extend(arguments);
            return output
                .iter()
                .map(|word| crate::interface::output::shell_quote(word))
                .collect::<Vec<_>>()
                .join(" ");
        }
        output.push(argument);
    }
    output.extend(["--cursor".into(), cursor.into()]);
    output
        .iter()
        .map(|word| crate::interface::output::shell_quote(word))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Bound a UTF-8 text read even when JSON escapes every byte.
pub(crate) fn text_chunk(text: &str, offset: usize) -> Result<(&str, Option<usize>)> {
    if !text.is_char_boundary(offset) {
        return Err(Error::new(
            "invalid_arguments",
            "offset must be a UTF-8 byte boundary within the selected text",
        ));
    }
    let end = text.floor_char_boundary(offset.saturating_add(16 * 1024).min(text.len()));
    Ok((&text[offset..end], (end < text.len()).then_some(end)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    #[test]
    fn keysets_survive_boundary_deletion_and_build_only_page_views() {
        let scope = scope("records", &"filter").unwrap();
        let arguments = Arguments {
            limit: Some(2),
            ..Default::default()
        };
        let views = Cell::new(0);
        let first = collect(
            &scope,
            &arguments,
            [1_u64, 3, 5, 7]
                .into_iter()
                .map(|id| (id.to_be_bytes().to_vec(), id)),
            |id| {
                views.set(views.get() + 1);
                Ok(json!(id))
            },
            "show",
        )
        .unwrap();
        assert_eq!(first["items"], json!([1, 3]));
        assert_eq!(views.get(), 2);
        let next = Arguments {
            cursor: Some(first["next_cursor"].as_str().unwrap().into()),
            ..arguments
        };
        let start = start(&scope, &next).unwrap().unwrap();
        let second = collect(
            &scope,
            &next,
            [1_u64, 2, 4, 5, 7]
                .into_iter()
                .filter(|id| id.to_be_bytes().as_slice() > start.as_slice())
                .map(|id| (id.to_be_bytes().to_vec(), id)),
            |id| Ok(json!(id)),
            "show",
        )
        .unwrap();
        assert_eq!(second["items"], json!([4, 5]));
        assert!(
            scope
                .decode(second["next_cursor"].as_str().unwrap())
                .is_ok()
        );
        assert!(super::start(&super::scope("other", &"filter").unwrap(), &next).is_err());
    }

    #[test]
    fn invalid_limits_cursors_and_budget_stops_follow_shared_contract() {
        let scope = scope("rows", &()).unwrap();
        for limit in [0, 101, u64::MAX] {
            assert_eq!(
                start(
                    &scope,
                    &Arguments {
                        limit: Some(limit),
                        cursor: None
                    }
                )
                .unwrap_err()
                .code,
                "invalid_arguments"
            );
        }
        assert_eq!(
            start(
                &scope,
                &Arguments {
                    cursor: Some("bad".into()),
                    limit: None
                }
            )
            .unwrap_err()
            .code,
            "invalid_cursor"
        );
        let mut actual = Vec::new();
        let mut arguments = Arguments::default();
        loop {
            let start = start(&scope, &arguments).unwrap();
            let result = collect(
                &scope,
                &arguments,
                (0_u64..9)
                    .filter(|id| {
                        start
                            .as_ref()
                            .is_none_or(|start| id.to_be_bytes().as_slice() > start.as_slice())
                    })
                    .map(|id| (id.to_be_bytes().to_vec(), id)),
                |id| Ok(json!({"id":id,"text":"x".repeat(100_000)})),
                "show",
            )
            .unwrap();
            assert!(
                serde_json::to_vec(&result["items"]).unwrap().len() <= Limits::STANDARD.max_bytes
            );
            actual.extend(
                result["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|item| item["id"].as_u64().unwrap()),
            );
            arguments.cursor = result["next_cursor"].as_str().map(str::to_owned);
            if arguments.cursor.is_none() {
                break;
            }
        }
        assert_eq!(actual, (0..9).collect::<Vec<_>>());
        let alone = collect(
            &scope,
            &Arguments::default(),
            std::iter::once((vec![1], ())),
            |()| Ok(json!("x".repeat(300_000))),
            "show",
        )
        .unwrap();
        assert_eq!(alone["items"].as_array().unwrap().len(), 1);
        assert!(alone["next_cursor"].is_null());
    }

    #[test]
    fn next_command_preserves_filters_and_quotes_exactly() {
        let command = next_command(
            [
                "--project",
                "/acme project",
                "workspace",
                "list",
                "--label",
                "a'b",
                "--cursor",
                "old",
                "--limit",
                "2",
            ]
            .map(str::to_owned),
            "new",
        );
        assert!(command.contains("'/acme project'"));
        assert!(command.contains("a'\\''b"));
        assert!(!command.contains("old"));
        assert!(command.ends_with("--cursor new"));
    }
}
