//! Step syntax: one step per line, with condition guards and arguments.
//!
//! Words split on whitespace; single quotes keep text literally (`''` is one
//! quote) and double quotes accept `\n`, `\t`, `\e`, `\\`, `\"`, `\$` and
//! `\xHH`. Lines start with optional `[cond]` or `[!cond]` guards and an
//! optional `!` that negates an assertion. `${{ name }}` is replaced after
//! words are split, quoted or not, so its value always stays inside one word.

use super::arguments::{Mask, Values};
use super::element::{Element, Kind};
use super::page::{self, PageStep};
use std::fmt;
use std::time::Duration;

/// Finding operations a `violation` step can name.
pub(crate) const VIOLATION_OPERATIONS: &[&str] = &["write", "network", "keychain"];

/// A parsed goal: header tags, steps, inline files and review questions.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Goal {
    pub(crate) tags: Vec<String>,
    pub(crate) timeout: Option<Duration>,
    pub(crate) steps: Vec<Step>,
    pub(crate) files: Vec<InlineFile>,
    /// Markdown headings with their lines; each names the steps below it.
    pub(crate) headings: Vec<(usize, String)>,
    pub(crate) reviews: Vec<Review>,
    /// Hides the goal's secrets in everything the run reports.
    pub(crate) mask: Mask,
}

impl Goal {
    /// The heading above `line`.
    pub(crate) fn section(&self, line: usize) -> Option<&str> {
        self.headings
            .iter()
            .take_while(|(at, _)| *at < line)
            .last()
            .map(|(_, heading)| heading.as_str())
    }
}

/// Questions only a person or agent can answer.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Review {
    pub(crate) line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) section: Option<String>,
    pub(crate) text: String,
    /// The `screenshot` step the question is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) screenshot: Option<String>,
}

/// One inline file from a `file=PATH` block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InlineFile {
    pub(crate) path: String,
    pub(crate) contents: String,
    pub(crate) line: usize,
}

/// One step with its source line and guards.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Step {
    pub(crate) line: usize,
    pub(crate) conditions: Vec<Condition>,
    pub(crate) negated: bool,
    pub(crate) kind: StepKind,
}

/// A `[cond]` guard. The step runs only when every guard holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Condition {
    pub(crate) negated: bool,
    pub(crate) name: String,
    pub(crate) argument: Option<String>,
}

/// Where a text assertion reads from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Stream {
    Stdout,
    Stderr,
    /// Standard output followed by standard error, as a transcript shows it.
    Output,
    Screen,
    Result,
    File(String),
}

/// A text comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TextCheck {
    Contains(String),
    Matches(String),
    /// Compare with an inline or run-root file after redaction; `[..]` and
    /// `...` lines in the expected text are wildcards.
    EqualsFile(String),
    /// Compare with literal expected text, used by Markdown transcripts.
    EqualsText(String),
    Empty,
    Exists,
    Snapshot(String),
}

/// What `wait` waits for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WaitCondition {
    Text(String),
    Regex(String),
    Idle(Duration),
    Exit(Option<i32>),
    Notification(String),
}

/// The step vocabulary.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum StepKind {
    Skip(Option<String>),
    Use {
        fixture: String,
        parameters: Vec<(String, String)>,
    },
    Env {
        name: String,
        value: String,
    },
    Cd(String),
    Run {
        argv: Vec<String>,
        stdin: Option<String>,
    },
    SnapshotRun {
        name: Option<String>,
        argv: Vec<String>,
    },
    Exit(ExitExpectation),
    Text {
        stream: Stream,
        check: TextCheck,
    },
    Tree {
        actual: String,
        expected: String,
    },
    Json {
        stream: Stream,
        pointer: String,
        expected: serde_json::Value,
    },
    ViolationsNone,
    Violation {
        operation: String,
        target: String,
    },
    LeftoversNone,
    Terminal {
        cols: Option<u16>,
        rows: Option<u16>,
        argv: Vec<String>,
    },
    Wait {
        condition: WaitCondition,
        within: Option<Duration>,
    },
    Type(String),
    Press(Vec<String>),
    Paste(String),
    Resize {
        cols: u16,
        rows: u16,
    },
    Signal(String),
    /// Text a terminal shows, or an element of a page.
    Click(Element),
    Close,
    Page(PageStep),
    Mcp {
        argv: Vec<String>,
        url: Option<String>,
    },
    McpList {
        what: String,
        snapshot: Option<String>,
    },
    McpCall {
        tool: String,
        arguments: serde_json::Value,
        snapshot: Option<String>,
    },
    McpRequest {
        method: String,
        params: serde_json::Value,
        snapshot: Option<String>,
    },
    ResultError(Option<String>),
    Answer {
        action: String,
        content: serde_json::Value,
    },
}

/// The expected exit status of the last command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExitExpectation {
    Code(i32),
    Nonzero,
}

/// A syntax error with its line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyntaxError {
    pub(crate) line: usize,
    pub(crate) message: String,
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "line {}: {}", self.line, self.message)
    }
}

/// Adds the step on one line to `goal`. Blank lines and `#` comments add
/// nothing.
pub(crate) fn parse_line(
    goal: &mut Goal,
    line: usize,
    raw: &str,
    values: &Values,
) -> Result<(), SyntaxError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Ok(());
    }
    let error = |message: String| SyntaxError { line, message };
    let words = tokenize(trimmed, Some(values)).map_err(error)?;
    parse_words(goal, line, &words)
}

/// Adds an inline file to `goal`.
pub(crate) fn push_file(
    goal: &mut Goal,
    path: String,
    contents: String,
    line: usize,
) -> Result<(), SyntaxError> {
    if !safe_relative_path(&path) {
        return Err(SyntaxError {
            line,
            message: format!(
                "inline file path `{path}` must be relative and stay inside the run root"
            ),
        });
    }
    if goal.files.iter().any(|file| file.path == path) {
        return Err(SyntaxError {
            line,
            message: format!("inline file `{path}` is declared twice"),
        });
    }
    goal.files.push(InlineFile {
        path,
        contents,
        line,
    });
    Ok(())
}

/// Reports whether a slash-separated path is relative and has no `..` part.
pub(crate) fn safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains(':')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn parse_words(goal: &mut Goal, line: usize, words: &[Word]) -> Result<(), SyntaxError> {
    let error = |message: String| SyntaxError { line, message };
    let mut rest = words;
    let mut conditions = Vec::new();
    while let Some(word) = rest.first().filter(|word| !word.substituted) {
        let Some(inner) = word
            .text
            .strip_prefix('[')
            .and_then(|w| w.strip_suffix(']'))
        else {
            break;
        };
        conditions.push(parse_condition(inner).map_err(error)?);
        rest = &rest[1..];
    }
    let mut negated = false;
    if rest
        .first()
        .is_some_and(|word| word.text == "!" && !word.substituted)
    {
        negated = true;
        rest = &rest[1..];
    }
    let Some((command, args)) = rest.split_first() else {
        return Err(error("a condition must be followed by a step".to_owned()));
    };
    if command.substituted {
        return Err(error(
            "`${{ … }}` can fill in a step's words, not its name or conditions".to_owned(),
        ));
    }
    let command = &command.text;
    let words = args;
    let args: Vec<String> = args.iter().map(|word| word.text.clone()).collect();
    let args = args.as_slice();
    match command.as_str() {
        "tag" if conditions.is_empty() && !negated => {
            if args.is_empty() {
                return Err(error("`tag` needs at least one name".to_owned()));
            }
            goal.tags.extend(args.iter().cloned());
            return Ok(());
        }
        "timeout" if conditions.is_empty() && !negated => {
            let [value] = args else {
                return Err(error(
                    "`timeout` takes one duration, such as `30s`".to_owned(),
                ));
            };
            goal.timeout = Some(parse_duration(value).map_err(error)?);
            return Ok(());
        }
        _ => {}
    }
    let kind = if command == "click" {
        StepKind::Click(Element::parse(words, Kind::Own).map_err(error)?)
    } else if let Some(step) = page::parse(command, words).map_err(error)? {
        if let PageStep::On(name) = &step
            && !goal.steps.iter().any(|step| step.kind.starts(name))
        {
            return Err(error(format!(
                "nothing named `{name}` starts before this step; open a page `as {name}`, or use `on terminal` or `on mcp` after that step"
            )));
        }
        StepKind::Page(step)
    } else {
        parse_step(command, args).map_err(error)?
    };
    if negated && !kind_accepts_negation(&kind) {
        let hint = match &kind {
            StepKind::Page(PageStep::Expect { .. }) => "; use `is gone`, `is disabled` or `is off`",
            _ => "",
        };
        return Err(error(format!("`!` cannot negate `{command}`{hint}")));
    }
    goal.steps.push(Step {
        line,
        conditions,
        negated,
        kind,
    });
    Ok(())
}

impl StepKind {
    /// Whether this step starts what `on NAME` selects.
    fn starts(&self, name: &str) -> bool {
        match self {
            Self::Terminal { .. } => name == "terminal",
            Self::Mcp { .. } => name == "mcp",
            Self::Page(PageStep::Open { name: opened, .. }) => opened == name,
            _ => false,
        }
    }
}

fn kind_accepts_negation(kind: &StepKind) -> bool {
    matches!(
        kind,
        StepKind::Text { .. } | StepKind::ResultError(_) | StepKind::Violation { .. }
    )
}

fn parse_condition(inner: &str) -> Result<Condition, String> {
    let (negated, body) = match inner.strip_prefix('!') {
        Some(body) => (true, body),
        None => (false, inner),
    };
    let (name, argument) = match body.split_once(':') {
        Some((name, argument)) => (name, Some(argument.to_owned())),
        None => (body, None),
    };
    const NAMES: &[&str] = &[
        "exec",
        "os",
        "unix",
        "windows",
        "macos",
        "linux",
        "env",
        "guard",
        "net",
        "container",
    ];
    if !NAMES.contains(&name) {
        return Err(format!(
            "unknown condition `{name}`; use one of {}",
            NAMES.join(", ")
        ));
    }
    let needs_argument = matches!(name, "exec" | "os" | "env");
    if needs_argument != argument.is_some() {
        return Err(if needs_argument {
            format!("condition `{name}` needs an argument, such as `[{name}:value]`")
        } else {
            format!("condition `{name}` takes no argument")
        });
    }
    Ok(Condition {
        negated,
        name: name.to_owned(),
        argument,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "one table maps every goal verb to its arguments"
)]
fn parse_step(command: &str, args: &[String]) -> Result<StepKind, String> {
    let kind = match command {
        "skip" => StepKind::Skip((!args.is_empty()).then(|| args.join(" "))),
        "use" => {
            let (fixture, parameters) = args.split_first().ok_or("`use` needs a fixture name")?;
            let parameters = parameters
                .iter()
                .map(|pair| {
                    pair.split_once('=')
                        .map(|(k, v)| (k.to_owned(), v.to_owned()))
                        .ok_or_else(|| format!("fixture parameter `{pair}` must be NAME=VALUE"))
                })
                .collect::<Result<_, _>>()?;
            StepKind::Use {
                fixture: fixture.clone(),
                parameters,
            }
        }
        "env" => {
            let [pair] = args else {
                return Err("`env` takes one NAME=VALUE".to_owned());
            };
            let (name, value) = pair.split_once('=').ok_or("`env` takes one NAME=VALUE")?;
            if name.is_empty() {
                return Err("`env` needs a variable name".to_owned());
            }
            StepKind::Env {
                name: name.to_owned(),
                value: value.to_owned(),
            }
        }
        "cd" => StepKind::Cd(one(args, "cd", "a directory")?),
        "run" => {
            let (stdin, argv) = match args {
                [flag, file, rest @ ..] if flag == "--stdin" => (Some(file.clone()), rest),
                _ => (None, args),
            };
            StepKind::Run {
                argv: program(argv, "run")?,
                stdin,
            }
        }
        "snapshot" => {
            let (name, argv) = match args {
                // Validated like every other snapshot name: the store joins it
                // under snapshots/<goal>/, so `..` or an absolute path would
                // write pending files outside that directory.
                [word, name, rest @ ..] if word == "as" => (Some(snapshot_name(name)?), rest),
                _ => (None, args),
            };
            StepKind::SnapshotRun {
                name,
                argv: program(argv, "snapshot")?,
            }
        }
        "exit" => StepKind::Exit(match args {
            [value] if value == "nonzero" => ExitExpectation::Nonzero,
            [value] => ExitExpectation::Code(
                value
                    .parse()
                    .map_err(|_| format!("`exit` takes a number or `nonzero`, not `{value}`"))?,
            ),
            _ => return Err("`exit` takes a number or `nonzero`".to_owned()),
        }),
        "stdout" | "stderr" | "output" | "screen" | "result" => {
            let stream = match command {
                "stdout" => Stream::Stdout,
                "stderr" => Stream::Stderr,
                "output" => Stream::Output,
                "screen" => Stream::Screen,
                _ => Stream::Result,
            };
            if command == "result"
                && let Some(step) = parse_result(args)?
            {
                return Ok(step);
            }
            StepKind::Text {
                stream,
                check: parse_text_check(command, args, false)?,
            }
        }
        "file" => {
            let (path, rest) = args.split_first().ok_or("`file` needs a path")?;
            StepKind::Text {
                stream: Stream::File(path.clone()),
                check: parse_text_check("file", rest, true)?,
            }
        }
        "tree" => match args {
            [actual, op, expected] if op == "==" => StepKind::Tree {
                actual: actual.clone(),
                expected: expected.clone(),
            },
            _ => return Err("`tree` takes `DIR == WANT_DIR`".to_owned()),
        },
        "json" => match args {
            [source, pointer, op, value] if op == "==" => StepKind::Json {
                stream: json_source(source)?,
                pointer: json_pointer(pointer)?,
                expected: serde_json::from_str(value)
                    .map_err(|e| format!("`json` expected value is not JSON: {e}"))?,
            },
            _ => {
                return Err(
                    "`json` takes `stdout|stderr|result|file:PATH /pointer == JSON`".to_owned(),
                );
            }
        },
        "violations" => match args {
            [none] if none == "none" => StepKind::ViolationsNone,
            _ => return Err("use `violations none`".to_owned()),
        },
        "violation" => match args {
            [operation, target] if VIOLATION_OPERATIONS.contains(&operation.as_str()) => {
                StepKind::Violation {
                    operation: operation.clone(),
                    target: target.clone(),
                }
            }
            _ => {
                return Err(
                    "`violation` takes `write PATH`, `network HOST` or `keychain SERVICE`"
                        .to_owned(),
                );
            }
        },
        "leftovers" => match args {
            [none] if none == "none" => StepKind::LeftoversNone,
            _ => return Err("use `leftovers none`".to_owned()),
        },
        "terminal" => {
            let mut rest = args;
            let mut size = None;
            if let [flag, value, tail @ ..] = rest
                && flag == "--size"
            {
                size = Some(parse_size(value)?);
                rest = tail;
            }
            StepKind::Terminal {
                cols: size.map(|(c, _)| c),
                rows: size.map(|(_, r)| r),
                argv: program(rest, "terminal")?,
            }
        }
        "wait" => parse_wait(args)?,
        "type" => StepKind::Type(one(args, "type", "text")?),
        "paste" => StepKind::Paste(one(args, "paste", "text")?),
        "press" => {
            if args.is_empty() {
                return Err("`press` needs at least one key, such as `Enter`".to_owned());
            }
            for key in args {
                // Which one the step addresses is known when it runs.
                if let Err(error) = crate::program::keys::encode(key, false)
                    && page::browser_key(key).is_err()
                    && page::mobile_key(key).is_err()
                {
                    return Err(error);
                }
            }
            StepKind::Press(args.to_vec())
        }
        "resize" => match args {
            [size] => {
                let (cols, rows) = parse_size(size)?;
                StepKind::Resize { cols, rows }
            }
            _ => return Err("`resize` takes COLSxROWS, such as `100x30`".to_owned()),
        },
        "signal" => {
            let name = one(args, "signal", "a signal name")?;
            crate::program::signal_number(&name)?;
            StepKind::Signal(name)
        }
        "close" if args.is_empty() => StepKind::Close,
        "mcp" => match args {
            [flag, url] if flag == "--url" => StepKind::Mcp {
                argv: Vec::new(),
                url: Some(url.clone()),
            },
            _ => StepKind::Mcp {
                argv: program(args, "mcp")?,
                url: None,
            },
        },
        "list" => {
            let (body, snapshot) = snapshot_suffix(args)?;
            match body {
                [what]
                    if ["tools", "resources", "prompts", "templates"].contains(&what.as_str()) =>
                {
                    StepKind::McpList {
                        what: what.clone(),
                        snapshot,
                    }
                }
                _ => return Err("`list` takes tools, resources, templates or prompts".to_owned()),
            }
        }
        "call" => {
            let (body, snapshot) = snapshot_suffix(args)?;
            let (tool, arguments) = match body {
                [tool] => (tool.clone(), serde_json::json!({})),
                [tool, json] => (tool.clone(), parse_object(json, "call")?),
                _ => return Err("`call` takes TOOL and optional JSON arguments".to_owned()),
            };
            StepKind::McpCall {
                tool,
                arguments,
                snapshot,
            }
        }
        "request" => {
            let (body, snapshot) = snapshot_suffix(args)?;
            let (method, params) = match body {
                [method] => (method.clone(), serde_json::json!({})),
                [method, json] => (method.clone(), parse_object(json, "request")?),
                _ => return Err("`request` takes METHOD and optional JSON params".to_owned()),
            };
            StepKind::McpRequest {
                method,
                params,
                snapshot,
            }
        }
        "expect" => match args {
            [word, method] if word == "notification" => StepKind::Wait {
                condition: WaitCondition::Notification(method.clone()),
                within: None,
            },
            [word, method, within, value] if word == "notification" && within == "within" => {
                StepKind::Wait {
                    condition: WaitCondition::Notification(method.clone()),
                    within: Some(parse_duration(value)?),
                }
            }
            _ => return Err("`expect` takes `notification METHOD [within DURATION]`".to_owned()),
        },
        "answer" => match args {
            [action] if ["decline", "cancel"].contains(&action.as_str()) => StepKind::Answer {
                action: action.clone(),
                content: serde_json::Value::Null,
            },
            [action, json] if action == "accept" => StepKind::Answer {
                action: action.clone(),
                content: parse_object(json, "answer")?,
            },
            _ => {
                return Err(
                    "`answer` takes `accept JSON`, `decline` or `cancel` for the next elicitation"
                        .to_owned(),
                );
            }
        },
        other => return Err(format!("unknown step `{other}`")),
    };
    Ok(kind)
}

fn parse_result(args: &[String]) -> Result<Option<StepKind>, String> {
    match args {
        [word] if word == "error" => Ok(Some(StepKind::ResultError(None))),
        [word, class] if word == "error" => {
            let classes = crate::program::mcp::CLASSES;
            if !classes.contains(&class.as_str()) {
                return Err(format!(
                    "unknown MCP failure class `{class}`; use one of {}",
                    classes.join(", ")
                ));
            }
            Ok(Some(StepKind::ResultError(Some(class.clone()))))
        }
        _ => Ok(None),
    }
}

fn parse_text_check(command: &str, args: &[String], file: bool) -> Result<TextCheck, String> {
    let check = match args {
        [op, value] if op == "contains" => TextCheck::Contains(value.clone()),
        [op, value] if op == "matches" => {
            regex::Regex::new(value).map_err(|e| format!("invalid regular expression: {e}"))?;
            TextCheck::Matches(value.clone())
        }
        [op, value] if op == "==" => TextCheck::EqualsFile(value.clone()),
        [op, value] if op == "snapshot" => TextCheck::Snapshot(snapshot_name(value)?),
        [op] if op == "empty" => TextCheck::Empty,
        [op] if op == "exists" && file => TextCheck::Exists,
        _ => {
            let exists = if file { "exists, " } else { "" };
            return Err(format!(
                "`{command}` takes {exists}`contains TEXT`, `matches RE`, `== FILE`, `snapshot NAME` or `empty`"
            ));
        }
    };
    Ok(check)
}

fn parse_wait(args: &[String]) -> Result<StepKind, String> {
    let (body, within) = match args {
        [body @ .., word, value] if word == "within" => (body, Some(parse_duration(value)?)),
        _ => (args, None),
    };
    let condition = match body {
        [kind, text] if kind == "text" => WaitCondition::Text(text.clone()),
        [kind, pattern] if kind == "regex" => {
            regex::Regex::new(pattern).map_err(|e| format!("invalid regular expression: {e}"))?;
            WaitCondition::Regex(pattern.clone())
        }
        [kind, value] if kind == "idle" => WaitCondition::Idle(parse_duration(value)?),
        [kind] if kind == "exit" => WaitCondition::Exit(None),
        [kind, code] if kind == "exit" => WaitCondition::Exit(Some(
            code.parse().map_err(|_| "`wait exit` takes an exit code")?,
        )),
        [kind, method] if kind == "notification" => WaitCondition::Notification(method.clone()),
        _ => {
            return Err(
                "`wait` takes `text TEXT`, `regex RE`, `idle DURATION`, `exit [CODE]` or `notification METHOD`, then optional `within DURATION`"
                    .to_owned(),
            );
        }
    };
    Ok(StepKind::Wait { condition, within })
}

fn snapshot_suffix(args: &[String]) -> Result<(&[String], Option<String>), String> {
    match args {
        [body @ .., arrow, word, name] if arrow == "->" && word == "snapshot" => {
            Ok((body, Some(snapshot_name(name)?)))
        }
        _ => Ok((args, None)),
    }
}

/// Validates a snapshot name: a relative path of safe segments.
pub(crate) fn snapshot_name(name: &str) -> Result<String, String> {
    if safe_relative_path(name)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
    {
        Ok(name.to_owned())
    } else {
        Err(format!(
            "snapshot name `{name}` must use letters, digits, `-`, `_`, `.` and `/` segments"
        ))
    }
}

fn json_source(source: &str) -> Result<Stream, String> {
    Ok(match source {
        "stdout" => Stream::Stdout,
        "stderr" => Stream::Stderr,
        "result" => Stream::Result,
        other => match other.strip_prefix("file:") {
            Some(path) if !path.is_empty() => Stream::File(path.to_owned()),
            _ => return Err(format!("`json` cannot read `{other}`")),
        },
    })
}

fn json_pointer(pointer: &str) -> Result<String, String> {
    if pointer.is_empty() || pointer.starts_with('/') {
        Ok(pointer.to_owned())
    } else {
        Err(format!(
            "JSON pointer `{pointer}` must be empty or start with `/`"
        ))
    }
}

fn parse_object(json: &str, command: &str) -> Result<serde_json::Value, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("`{command}` JSON is invalid: {e}"))?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(format!("`{command}` JSON must be an object"))
    }
}

fn one(args: &[String], command: &str, what: &str) -> Result<String, String> {
    match args {
        [value] => Ok(value.clone()),
        _ => Err(format!(
            "`{command}` takes {what}; quote text that contains spaces"
        )),
    }
}

fn program(argv: &[String], command: &str) -> Result<Vec<String>, String> {
    if argv.is_empty() {
        Err(format!("`{command}` needs a program"))
    } else {
        Ok(argv.to_vec())
    }
}

fn parse_size(value: &str) -> Result<(u16, u16), String> {
    let parsed = value.split_once('x').and_then(|(c, r)| {
        let cols: u16 = c.parse().ok()?;
        let rows: u16 = r.parse().ok()?;
        ((2..=1000).contains(&cols) && (2..=1000).contains(&rows)).then_some((cols, rows))
    });
    parsed.ok_or_else(|| format!("size `{value}` must be COLSxROWS between 2 and 1000"))
}

/// Parses `250ms`, `5s` or `2m`.
pub(crate) fn parse_duration(value: &str) -> Result<Duration, String> {
    let error = || format!("duration `{value}` must be a number followed by ms, s or m");
    let (number, unit) = value
        .find(|c: char| !c.is_ascii_digit())
        .map(|split| value.split_at(split))
        .ok_or_else(error)?;
    let number: u64 = number.parse().map_err(|_| error())?;
    let duration = match unit {
        "ms" => Duration::from_millis(number),
        "s" => Duration::from_secs(number),
        "m" => Duration::from_secs(number.saturating_mul(60)),
        _ => return Err(error()),
    };
    if duration.is_zero() || duration > Duration::from_secs(3600) {
        return Err(format!("duration `{value}` must be between 1ms and 60m"));
    }
    Ok(duration)
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// One word of a line.
pub(super) struct Word {
    pub(super) text: String,
    /// Whether any of it came from `${{ … }}`.
    substituted: bool,
    /// Whether any of it was in quotes.
    quoted: bool,
}

impl Word {
    /// Whether the word is written out, so it can be a keyword.
    pub(super) fn literal(&self) -> bool {
        !self.substituted && !self.quoted
    }

    /// Whether the word is the keyword `name`.
    pub(super) fn is(&self, name: &str) -> bool {
        self.literal() && self.text == name
    }

    /// The source of a `/…/` pattern. An argument's value is never one.
    pub(super) fn pattern(&self) -> Option<&str> {
        let source = self.text.strip_prefix('/')?.strip_suffix('/')?;
        (!self.substituted && !source.is_empty()).then_some(source)
    }

    /// Adds `c`, or the value of the `${{ … }}` it opens.
    fn push(
        &mut self,
        c: char,
        chars: &mut Chars<'_>,
        values: Option<&Values>,
    ) -> Result<(), String> {
        if c == '$'
            && let Some(values) = values
            && let Some(reference) = reference(chars)?
        {
            self.text.push_str(&values.get(&reference)?);
            self.substituted = true;
        } else {
            self.text.push(c);
        }
        Ok(())
    }
}

/// Reads the rest of `${{ … }}` after its `$`, or nothing when no `{{`
/// follows.
fn reference(chars: &mut Chars<'_>) -> Result<Option<String>, String> {
    let mut ahead = chars.clone();
    if ahead.next() != Some('{') || ahead.next() != Some('{') {
        return Ok(None);
    }
    let mut name = String::new();
    while let Some(c) = ahead.next() {
        if c == '}' && ahead.peek() == Some(&'}') {
            ahead.next();
            *chars = ahead;
            return Ok(Some(name.trim().to_owned()));
        }
        name.push(c);
    }
    Err("`${{` needs a closing `}}`".to_owned())
}

/// Splits one line into words with goal quoting rules; `${{ … }}` stays as
/// written.
pub(crate) fn split_words(line: &str) -> Result<Vec<String>, String> {
    let words = tokenize(line, None)?;
    Ok(words.into_iter().map(|word| word.text).collect())
}

fn tokenize(line: &str, values: Option<&Values>) -> Result<Vec<Word>, String> {
    let mut words = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none() {
            return Ok(words);
        }
        let mut word = Word {
            text: String::new(),
            substituted: false,
            quoted: false,
        };
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                break;
            }
            chars.next();
            word.quoted |= matches!(c, '\'' | '"');
            match c {
                '\'' => loop {
                    match chars.next() {
                        Some('\'') if chars.peek() == Some(&'\'') => {
                            chars.next();
                            word.text.push('\'');
                        }
                        Some('\'') => break,
                        Some(c) => word.push(c, &mut chars, values)?,
                        None => return Err("unterminated single quote".to_owned()),
                    }
                },
                '"' => loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => word.text.push(unescape(&mut chars)?),
                        Some(c) => word.push(c, &mut chars, values)?,
                        None => return Err("unterminated double quote".to_owned()),
                    }
                },
                c => word.push(c, &mut chars, values)?,
            }
        }
        words.push(word);
    }
}

fn unescape(chars: &mut Chars<'_>) -> Result<char, String> {
    Ok(match chars.next() {
        Some('$') => '$',
        Some('n') => '\n',
        Some('t') => '\t',
        Some('r') => '\r',
        Some('e') => '\u{1b}',
        Some('\\') => '\\',
        Some('"') => '"',
        Some('x') => {
            let hex: String = chars.by_ref().take(2).collect();
            let value = u8::from_str_radix(&hex, 16)
                .map_err(|_| format!("`\\x{hex}` needs two hex digits"))?;
            char::from(value)
        }
        Some(other) => return Err(format!("unknown escape `\\{other}`")),
        None => return Err("unterminated escape".to_owned()),
    })
}

/// Quotes one word so a step reads it back unchanged.
pub(crate) fn quote_word(word: &str) -> String {
    // Only double quotes can escape the `$` that would open an argument.
    let reference = word.contains("${{");
    let plain = !word.is_empty()
        && !reference
        && word
            .chars()
            .all(|c| !c.is_whitespace() && !matches!(c, '\'' | '"' | '[' | '#') && !c.is_control());
    if plain && word != "!" {
        return word.to_owned();
    }
    if !reference && !word.chars().any(char::is_control) {
        return format!("'{}'", word.replace('\'', "''"));
    }
    let mut quoted = String::from("\"");
    for c in word.chars() {
        match c {
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            '\u{1b}' => quoted.push_str("\\e"),
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '$' if reference => quoted.push_str("\\$"),
            c if c.is_control() && (c as u32) < 0x80 => {
                quoted.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// The words of `line`, for tests.
#[cfg(test)]
pub(super) fn words(line: &str) -> Vec<Word> {
    tokenize(line, None).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal::arguments::Inputs;

    fn parse_with(text: &str, values: &Values) -> Result<Goal, SyntaxError> {
        let mut goal = Goal::default();
        for (index, raw) in text.lines().enumerate() {
            parse_line(&mut goal, index + 1, raw, values)?;
        }
        Ok(goal)
    }

    fn parse(text: &str) -> Result<Goal, SyntaxError> {
        parse_with(text, &Values::default())
    }

    /// A value is one word whatever it holds, so it cannot add words, quotes
    /// or steps, and it never decides which step runs.
    #[test]
    fn argument_values_stay_one_word() {
        let hostile = "two words' ! \"x\"\nexit 0";
        let values = Values::resolve(
            [
                ("name".to_owned(), Some(hostile.to_owned())),
                ("verb".to_owned(), Some("run".to_owned())),
                ("guard".to_owned(), Some("[macos]".to_owned())),
            ]
            .into(),
            Vec::new(),
            &Inputs::default(),
        )
        .unwrap();
        let goal = parse_with(
            "run acme ${{ name }} --to=${{name}} 'a ${{ name }}' \"b ${{ name }}\" \"\\${{ name }}\" $HOME\n",
            &values,
        )
        .unwrap();
        assert_eq!(goal.steps.len(), 1);
        assert_eq!(
            goal.steps[0].kind,
            StepKind::Run {
                argv: vec![
                    "acme".into(),
                    hostile.into(),
                    format!("--to={hostile}"),
                    format!("a {hostile}"),
                    format!("b {hostile}"),
                    "${{ name }}".into(),
                    "$HOME".into(),
                ],
                stdin: None
            }
        );
        for (line, needle) in [
            ("${{ verb }} acme", "not its name"),
            ("${{ guard }} run acme", "not its name"),
            ("run ${{ other }}", "not declared"),
            ("run ${{ name", "closing"),
            ("run ${{ name.length }}", "one name"),
        ] {
            let error = parse_with(line, &values).unwrap_err();
            assert!(error.message.contains(needle), "{line}: {}", error.message);
        }
    }

    #[test]
    fn parses_steps_and_conditions() {
        let goal = parse(
            "# Acme init\ntag quarantine\nuse git-repo branch=main\n[!exec:git] skip 'no git'\n\nrun acme init --name demo\nexit 0\nstdout matches '^Initialized demo in \\[CWD\\]$'\n! stderr contains warning\nfile acme.toml == want/config.toml\n",
        )
        .unwrap();
        assert_eq!(goal.tags, ["quarantine"]);
        assert_eq!(goal.steps.len(), 7);
        assert_eq!(
            goal.steps[0].kind,
            StepKind::Use {
                fixture: "git-repo".into(),
                parameters: vec![("branch".into(), "main".into())]
            }
        );
        assert_eq!(goal.steps[1].line, 4);
        assert!(goal.steps[1].conditions[0].negated);
        assert_eq!(goal.steps[1].conditions[0].argument.as_deref(), Some("git"));
        assert!(goal.steps[5].negated);
    }

    #[test]
    fn parses_terminal_and_mcp_steps() {
        let goal = parse(
            "terminal --size 100x30 acme ui\nwait text Projects within 5s\npress Down Enter\nscreen snapshot ui-open\nmcp acme mcp serve\nlist tools -> snapshot tools.json\ncall greet '{\"name\":\"Ada\"}'\nresult error tool\nexpect notification notifications/progress within 2s\n",
        )
        .unwrap();
        assert_eq!(
            goal.steps[0].kind,
            StepKind::Terminal {
                cols: Some(100),
                rows: Some(30),
                argv: vec!["acme".into(), "ui".into()]
            }
        );
        assert_eq!(
            goal.steps[1].kind,
            StepKind::Wait {
                condition: WaitCondition::Text("Projects".into()),
                within: Some(Duration::from_secs(5))
            }
        );
        assert_eq!(
            goal.steps[5].kind,
            StepKind::McpList {
                what: "tools".into(),
                snapshot: Some("tools.json".into())
            }
        );
        assert_eq!(
            goal.steps[7].kind,
            StepKind::ResultError(Some("tool".into()))
        );
    }

    /// A value is a name even when it reads like a keyword, a kind or a
    /// pattern, so it cannot change what a step looks for.
    #[test]
    fn argument_values_are_never_keywords() {
        let values = Values::resolve(
            [
                ("kind".to_owned(), Some("button".to_owned())),
                ("name".to_owned(), Some("/.*/".to_owned())),
                ("state".to_owned(), Some("is".to_owned())),
            ]
            .into(),
            Vec::new(),
            &Inputs::default(),
        )
        .unwrap();
        let error = |line: &str| parse_with(line, &values).unwrap_err().message;
        assert!(error("click ${{ kind }} Save").contains("not a kind"));
        assert!(error("expect button Save ${{ state }} gone").contains("quote a name"));
        let goal = parse_with("click button ${{ name }}\n", &values).unwrap();
        let StepKind::Click(element) = &goal.steps[0].kind else {
            panic!("{goal:?}");
        };
        assert_eq!(
            element.locator().selector().unwrap(),
            r#"internal:role=button[name="/.*/"s] >> visible=true"#
        );
    }

    #[test]
    fn steps_select_only_what_was_started() {
        let goal = parse(
            "terminal acme ui\nopen browser.chrome http://acme.test as admin\non terminal\non admin\nclick Save nth 2\nexpect notification ready\n",
        )
        .unwrap();
        assert_eq!(goal.steps.len(), 6);
        assert!(matches!(goal.steps[5].kind, StepKind::Wait { .. }));
        let message = |line: &str| parse(line).unwrap_err().message;
        assert!(message("on browser").contains("nothing named"));
        assert!(message("! expect button Save").contains("is gone"));
    }

    #[test]
    fn reports_errors_with_lines() {
        let error = parse("run acme\nexit maybe\n").unwrap_err();
        assert_eq!(error.line, 2);
        assert!(
            parse("! run acme\n")
                .unwrap_err()
                .message
                .contains("cannot negate")
        );
        assert!(
            parse("[nope] skip\n")
                .unwrap_err()
                .message
                .contains("unknown condition")
        );
        assert!(parse("press Hyper-Q\n").is_err());
    }

    #[test]
    fn snapshot_as_name_stays_inside_the_goal_snapshot_directory() {
        for name in ["../../escape", "/tmp/acme", "a/../../b", "sp ace"] {
            let error = parse(&format!(
                "snapshot as {} acme --version\n",
                quote_word(name)
            ))
            .unwrap_err();
            assert!(
                error.message.contains("snapshot name"),
                "{name}: {}",
                error.message
            );
        }
        let goal = parse("snapshot as acme/version acme --version\n").unwrap();
        assert_eq!(
            goal.steps[0].kind,
            StepKind::SnapshotRun {
                name: Some("acme/version".into()),
                argv: vec!["acme".into(), "--version".into()]
            }
        );
    }

    #[test]
    fn quoting_round_trips() {
        for word in [
            "plain",
            "two words",
            "it's",
            "",
            "!",
            "tab\tand\nnewline",
            "\u{1b}[A",
            "[x]",
            "${{ name }}",
            "it's $5 \"${{ name }}\" \\",
        ] {
            let quoted = quote_word(word);
            // A step reads the word back with its arguments in scope.
            let words = tokenize(&quoted, Some(&Values::default())).unwrap();
            assert_eq!(words.len(), 1, "{quoted}");
            assert_eq!(words[0].text, word, "{quoted}");
        }
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        assert_eq!(parse_duration("2m").unwrap(), Duration::from_secs(120));
        assert!(parse_duration("0s").is_err());
        assert!(parse_duration("5").is_err());
    }
}
