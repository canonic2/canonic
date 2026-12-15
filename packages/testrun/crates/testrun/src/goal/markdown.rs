//! Goals in Markdown: prose for people and agents, with blocks Testrun runs.
//!
//! - ` ```goal ` blocks hold one step per line (see [`super::syntax`]).
//! - ` ```LANG file=PATH ` blocks are files placed in the working directory
//!   before the first step, exactly as written.
//! - ` ```review ` blocks are questions for a person or agent.
//! - ` ```console ` blocks are transcripts, so documentation examples stay
//!   true: a `$ ` line is a command; the lines after it, up to the next
//!   command or the end of the block, are its expected combined output, with
//!   `[..]` and `...` wildcards. A `? CODE` line right after the command sets
//!   the expected exit code (default 0); `? nonzero` accepts any failure.
//! - `<!-- testrun: STEP -->` comments add any step without showing it.
//!
//! A heading names the steps below it in reports. `,ignore` after a block's
//! language turns it back into text. Files with a `goal` block may start with
//! front matter declaring `use`, `args`, `secrets` and `tags`; other files
//! keep whatever front matter their own tools read.

use super::arguments::{Inputs, Values};
use super::page::PageStep;
use super::syntax::{
    ExitExpectation, Goal, Review, Step, StepKind, Stream, SyntaxError, TextCheck, parse_line,
    push_file, quote_word, split_words,
};
use serde::Deserialize;
use serde_saphyr::Spanned;
use std::collections::BTreeMap;

/// An open code fence: its marker character, length and indentation.
#[derive(Clone, Copy)]
struct Fence {
    marker: char,
    length: usize,
    indent: usize,
}

impl Fence {
    /// The fence a line opens, with its info string.
    fn open(raw: &str) -> Option<(Self, &str)> {
        // Nested list items indent their blocks by any amount, and a block
        // missed for its indentation would silently not run.
        let trimmed = raw.trim_start_matches([' ', '\t']);
        let indent = raw.len() - trimmed.len();
        let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let length = trimmed.chars().take_while(|c| *c == marker).count();
        let info = trimmed[length..].trim();
        // Backticks after a backtick fence make the line inline code.
        (length >= 3 && !(marker == '`' && info.contains('`'))).then_some((
            Self {
                marker,
                length,
                indent,
            },
            info,
        ))
    }
    /// Whether `raw` closes this fence: the same marker, at least as long,
    /// with nothing after it. A shorter or different fence is content.
    fn closes(self, raw: &str) -> bool {
        let trimmed = raw.trim();
        let length = trimmed.chars().take_while(|c| *c == self.marker).count();
        length >= self.length && length == trimmed.chars().count()
    }
    /// A content line without the fence's indentation.
    fn content(self, raw: &str) -> &str {
        let spaces = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        &raw[spaces.min(self.indent)..]
    }
}

/// What a block is for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Purpose {
    Goal,
    Console,
    /// A question, with the screenshot it is about.
    Review(Option<String>),
    Script,
    File(String),
    /// Text for readers.
    Text,
}

impl Purpose {
    fn of(info: &str) -> Self {
        // `,ignore` belongs to the language: `js,ignore` or `js, ignore`.
        let info = info.replace(", ", ",");
        let (first, attributes) = info.split_once(char::is_whitespace).unwrap_or((&info, ""));
        let mut parts = first.split(',');
        let language = parts.next().unwrap_or_default();
        if parts.any(|part| part == "ignore") {
            return Self::Text;
        }
        // Other attributes, such as a title, never turn a goal into text.
        match language {
            "goal" => return Self::Goal,
            "review" => {
                let screenshot = split_words(attributes)
                    .unwrap_or_default()
                    .iter()
                    .find_map(|word| word.strip_prefix("screenshot="))
                    .map(str::to_owned);
                return Self::Review(screenshot);
            }
            _ => {}
        }
        // Other tools' info strings need not follow goal quoting.
        let words = split_words(&info).unwrap_or_default();
        if let Some(path) = words.iter().find_map(|word| word.strip_prefix("file=")) {
            return Self::File(path.to_owned());
        }
        match language {
            "js" => Self::Script,
            "console" if attributes.is_empty() => Self::Console,
            _ => Self::Text,
        }
    }
}

/// A fenced block with its content lines.
struct Block<'a> {
    line: usize,
    purpose: Purpose,
    lines: Vec<(usize, &'a str)>,
    closed: bool,
}

impl Block<'_> {
    /// Refuses a block the end of the file cut short.
    fn require_closed(&self) -> Result<(), SyntaxError> {
        if self.closed {
            return Ok(());
        }
        Err(SyntaxError {
            line: self.line,
            message: "this block is not closed".into(),
        })
    }
    fn text(&self) -> String {
        self.lines
            .iter()
            .flat_map(|(_, line)| [line, "\n"])
            .collect()
    }
}

enum Item<'a> {
    Line(usize, &'a str),
    Block(Block<'a>),
}

/// A Markdown file split into its front matter, text lines and blocks.
struct Document<'a> {
    /// The front matter between its `---` lines; `Err` when it never ends.
    front: Option<Result<String, ()>>,
    items: Vec<Item<'a>>,
}

impl<'a> Document<'a> {
    fn read(text: &'a str) -> Self {
        // Some editors start a file with a byte-order mark.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut lines = text
            .lines()
            .enumerate()
            .map(|(index, raw)| (index + 1, raw));
        let mut front = None;
        if text.lines().next().is_some_and(|l| l.trim_end() == "---") {
            let body: Vec<&str> = text
                .lines()
                .skip(1)
                .take_while(|line| line.trim_end() != "---")
                .collect();
            if body.len() + 1 < text.lines().count() {
                lines.by_ref().nth(body.len() + 1);
                front = Some(Ok(body.join("\n")));
            } else {
                front = Some(Err(()));
            }
        }
        let mut items = Vec::new();
        let mut open: Option<(Fence, Block<'a>)> = None;
        let mut comment = false;
        for (line, raw) in lines {
            if let Some((fence, block)) = &mut open {
                if fence.closes(raw) {
                    block.closed = true;
                    items.extend(open.take().map(|(_, block)| Item::Block(block)));
                } else {
                    block.lines.push((line, fence.content(raw)));
                }
            } else if comment {
                comment = !raw.contains("-->");
            } else if let Some((fence, info)) = Fence::open(raw) {
                let block = Block {
                    line,
                    purpose: Purpose::of(info),
                    lines: Vec::new(),
                    closed: false,
                };
                open = Some((fence, block));
            } else {
                // A block inside a comment is not part of the document.
                comment = raw.trim_start().starts_with("<!--") && !raw.contains("-->");
                items.push(Item::Line(line, raw));
            }
        }
        items.extend(open.map(|(_, block)| Item::Block(block)));
        Self { front, items }
    }

    fn has(&self, purpose: &Purpose) -> bool {
        self.items
            .iter()
            .any(|item| matches!(item, Item::Block(block) if block.purpose == *purpose))
    }

    /// The front matter of a goal file; other files own theirs.
    fn header(&self) -> Result<Header, SyntaxError> {
        let error = |line, message| SyntaxError { line, message };
        if !self.has(&Purpose::Goal) {
            return Ok(Header::default());
        }
        match &self.front {
            None => Ok(Header::default()),
            Some(Err(())) => Err(error(1, "the front matter needs a closing `---`".into())),
            Some(Ok(text)) if text.trim().is_empty() => Ok(Header::default()),
            Some(Ok(text)) => {
                let options = serde_saphyr::options! {
                    duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
                    strict_booleans: true, reject_unsupported_tags: true, with_snippet: false,
                    budget: serde_saphyr::budget! { max_depth:8, max_documents:1, max_nodes:2_000, max_aliases:0, max_anchors:0, max_total_scalar_bytes:262_144 },
                };
                serde_saphyr::from_str_with_options(text, options).map_err(|e| {
                    let line = e.location().map_or(1, |at| at.line() as usize + 1);
                    error(line, format!("invalid front matter: {e}"))
                })
            }
        }
    }

    /// Every step line outside transcripts: `goal` blocks and directives.
    fn steps(&self) -> impl Iterator<Item = (usize, &str)> {
        self.items.iter().flat_map(|item| match item {
            Item::Block(block) if block.purpose == Purpose::Goal => block.lines.clone(),
            Item::Line(line, raw) => directive(raw)
                .map(|step| (*line, step))
                .into_iter()
                .collect(),
            Item::Block(_) => Vec::new(),
        })
    }
}

/// The step of a `<!-- testrun: STEP -->` line.
fn directive(raw: &str) -> Option<&str> {
    let step = raw.trim().strip_prefix("<!-- testrun:")?;
    Some(step.strip_suffix("-->")?.trim())
}

/// The text of a `# Heading` line.
fn heading(raw: &str) -> Option<&str> {
    let text = raw.trim_start_matches('#');
    let level = raw.len() - text.len();
    ((1..=6).contains(&level) && text.starts_with([' ', '\t']))
        .then(|| text.trim().trim_end_matches('#').trim_end())
        .filter(|text| !text.is_empty())
}

/// What a goal's front matter declares.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    /// Fixtures, each written as after a `use` step: `repo branch=dev`.
    #[serde(default, rename = "use")]
    fixtures: Vec<Spanned<String>>,
    /// Argument defaults; an empty one makes the argument required.
    #[serde(default)]
    args: BTreeMap<String, Option<String>>,
    #[serde(default)]
    secrets: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
}

/// Whether a Markdown file holds anything to run.
pub(crate) fn is_goal(text: &str) -> bool {
    let document = Document::read(text);
    document.has(&Purpose::Goal) || document.has(&Purpose::Console)
}

/// The goal's tags, readable even when a step is invalid or an argument has
/// no value, so selection and quarantine still apply to it. `None` when the
/// front matter is invalid.
pub(crate) fn tags(text: &str) -> Option<Vec<String>> {
    let document = Document::read(text);
    let mut tags = document.header().ok()?.tags;
    for (_, step) in document.steps() {
        if let Ok([verb, names @ ..]) = split_words(step).as_deref()
            && verb == "tag"
        {
            tags.extend(names.iter().cloned());
        }
    }
    Some(tags)
}

/// The names of the arguments a goal declares. `None` when the front matter
/// is invalid.
pub(crate) fn arguments(text: &str) -> Option<Vec<String>> {
    let header = Document::read(text).header().ok()?;
    Some(header.args.into_keys().collect())
}

/// Parses a Markdown file as one goal.
pub(crate) fn parse(text: &str, inputs: &Inputs) -> Result<Goal, SyntaxError> {
    let document = Document::read(text);
    let is_goal = document.has(&Purpose::Goal);
    let header = document.header()?;
    let at = |line: usize| move |message: String| SyntaxError { line, message };
    let values = Values::resolve(header.args, header.secrets, inputs).map_err(at(1))?;
    let mask = values.mask();
    let mut goal = Goal {
        tags: header.tags,
        mask: mask.clone(),
        ..Goal::default()
    };
    read(&mut goal, &document, &header.fixtures, is_goal, &values).map_err(|error| {
        // Messages quote the words they refuse, which may be secrets.
        SyntaxError {
            message: mask.apply(&error.message),
            ..error
        }
    })?;
    Ok(goal)
}

fn read(
    goal: &mut Goal,
    document: &Document<'_>,
    fixtures: &[Spanned<String>],
    is_goal: bool,
    values: &Values,
) -> Result<(), SyntaxError> {
    for fixture in fixtures {
        // The front matter starts on the file's second line.
        let line = fixture.referenced.line() as usize + 1;
        parse_line(goal, line, &format!("use {}", fixture.value), values)?;
    }
    for item in &document.items {
        match item {
            Item::Line(line, raw) => {
                if let Some(text) = heading(raw) {
                    goal.headings.push((*line, text.to_owned()));
                } else if let Some(step) = directive(raw) {
                    parse_line(goal, *line, step, values)?;
                }
            }
            Item::Block(block) => match &block.purpose {
                // An unclosed block of any kind hides the steps after it.
                Purpose::Text if is_goal => block.require_closed()?,
                // A page of transcripts shows its other blocks to readers.
                Purpose::Text | Purpose::File(_) if !is_goal => {}
                Purpose::Text => {}
                Purpose::Goal => {
                    block.require_closed()?;
                    for (line, raw) in &block.lines {
                        parse_line(goal, *line, raw, values)?;
                    }
                }
                Purpose::Console => {
                    block.require_closed()?;
                    transcript(goal, block)?;
                }
                Purpose::File(path) => {
                    block.require_closed()?;
                    push_file(goal, path.clone(), block.text(), block.line)?;
                }
                Purpose::Review(screenshot) => {
                    block.require_closed()?;
                    let review = Review {
                        line: block.line,
                        section: goal.section(block.line).map(str::to_owned),
                        text: block.text().trim().to_owned(),
                        screenshot: screenshot.clone(),
                    };
                    goal.reviews.push(review);
                }
                // Documentation may show JavaScript; a goal that holds it
                // must not pass as if it had run.
                Purpose::Script if is_goal => {
                    return Err(SyntaxError {
                        line: block.line,
                        message: "goals cannot run `js` blocks; write `js,ignore` to keep this one as text".into(),
                    });
                }
                Purpose::Script => {}
            },
        }
    }
    for step in &goal.steps {
        if let StepKind::Use { parameters, .. } = &step.kind
            && parameters.iter().any(|(_, v)| values.exposes_secret(v))
        {
            return Err(SyntaxError {
                line: step.line,
                message: "prepared fixtures are kept on disk, so they cannot take a secret; pass it with `env` instead".into(),
            });
        }
    }
    if goal.steps.is_empty() {
        return Err(SyntaxError {
            line: 1,
            message: "this file has no steps; add a `goal` block".into(),
        });
    }
    for review in &goal.reviews {
        let Some(name) = &review.screenshot else {
            continue;
        };
        let taken = goal.steps.iter().any(|step| {
            matches!(&step.kind, StepKind::Page(PageStep::Screenshot(shot)) if shot.eq_ignore_ascii_case(name))
        });
        if !taken {
            return Err(SyntaxError {
                line: review.line,
                message: format!(
                    "this review asks about screenshot `{name}`, but no step takes it; add `screenshot {name}`"
                ),
            });
        }
    }
    Ok(())
}

/// One command of a transcript with its expected result.
struct Expected {
    line: usize,
    argv: Vec<String>,
    exit: ExitExpectation,
    output: String,
}

impl Expected {
    fn push_steps(self, goal: &mut Goal) {
        let step = |kind| Step {
            line: self.line,
            conditions: Vec::new(),
            negated: false,
            kind,
        };
        goal.steps.extend([
            step(StepKind::Run {
                argv: self.argv,
                stdin: None,
            }),
            step(StepKind::Exit(self.exit)),
            step(StepKind::Text {
                stream: Stream::Output,
                check: TextCheck::EqualsText(self.output),
            }),
        ]);
    }
}

/// Adds the commands of a `console` block to `goal`.
fn transcript(goal: &mut Goal, block: &Block<'_>) -> Result<(), SyntaxError> {
    let mut current: Option<Expected> = None;
    // Only the line right after a command can set its exit code.
    let mut exit_line = false;
    for (line, raw) in &block.lines {
        let error = |message: String| SyntaxError {
            line: *line,
            message,
        };
        if let Some(command) = raw.strip_prefix("$ ") {
            if let Some(done) = current.take() {
                done.push_steps(goal);
            }
            let argv = split_words(command).map_err(error)?;
            if argv.is_empty() {
                return Err(error("a `$` line needs a command".into()));
            }
            current = Some(Expected {
                line: *line,
                argv,
                exit: ExitExpectation::Code(0),
                output: String::new(),
            });
            exit_line = true;
        } else if let Some(expected) = current.as_mut() {
            match raw.strip_prefix("? ").map(str::trim) {
                Some("nonzero") if exit_line => expected.exit = ExitExpectation::Nonzero,
                Some(code) if exit_line => {
                    expected.exit =
                        ExitExpectation::Code(code.parse().map_err(|_| {
                            error(format!("`? {code}` must be a code or `nonzero`"))
                        })?);
                }
                _ => {
                    expected.output.push_str(raw);
                    expected.output.push('\n');
                }
            }
            exit_line = false;
        } else if !raw.trim().is_empty() {
            return Err(error(
                "a console block must start with a `$` command".into(),
            ));
        }
    }
    if let Some(done) = current {
        done.push_steps(goal);
    }
    Ok(())
}

/// Writes a goal file: `fixture` in front matter, then `title`, `intro`, the
/// `steps` in one block and each file in its own.
pub(crate) fn render(
    fixture: Option<&str>,
    title: &str,
    intro: &str,
    steps: &[String],
    files: &[(&str, &str)],
) -> String {
    let mut text = String::new();
    if let Some(fixture) = fixture {
        let item = serde_json::json!(quote_word(fixture));
        text.push_str(&format!("---\nuse: [{item}]\n---\n\n"));
    }
    text.push_str(&format!(
        "# {title}\n\n{intro}\n\n```goal\n{}\n```\n",
        steps.join("\n")
    ));
    for (path, contents) in files {
        // A fence longer than any in the contents keeps them whole.
        let longest = contents
            .split(|c| c != '`')
            .map(str::len)
            .max()
            .unwrap_or_default();
        let fence = "`".repeat(longest.max(2) + 1);
        let newline = if contents.ends_with('\n') { "" } else { "\n" };
        text.push_str(&format!(
            "\n{fence}text file={path}\n{contents}{newline}{fence}\n"
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Goal, SyntaxError> {
        super::parse(text, &Inputs::default())
    }

    const GOAL: &str = "---
use:
  - repo branch=${{ branch }}
args:
  branch: main
  version: 1.10
  name:
secrets: [token]
tags: [cli]
---

# Initialize a project

Why this matters, for people.

```toml file=want/config.toml
name = \"${{ name }}\"
```

## First run

```goal
tag smoke
# Comments are fine.
run acme init ${{ name }} --at ${{ version }}
env TOKEN=${{ secrets.token }}
```

```js,ignore
not run
```

<!--
```goal
run never
```
-->

## Judge the help

```review
Does the help say what to do next?
```
";

    #[test]
    fn a_review_names_the_screenshot_it_is_about() {
        let goal = |review: &str| {
            format!(
                "```goal\nopen browser.chrome http://127.0.0.1:4317\nscreenshot members\n```\n\n```{review}\nIs every row aligned?\n```\n"
            )
        };
        let parsed = super::parse(&goal("review screenshot=Members"), &Inputs::default()).unwrap();
        assert_eq!(parsed.reviews[0].screenshot.as_deref(), Some("Members"));
        let error =
            super::parse(&goal("review screenshot=billing"), &Inputs::default()).unwrap_err();
        assert_eq!(error.line, 6);
        assert!(
            error.message.contains("add `screenshot billing`"),
            "{}",
            error.message
        );
    }

    #[test]
    fn parses_a_goal_document() {
        let inputs = Inputs::fixed(&[("name", "a b")], &[("TESTRUN_SECRET_TOKEN", "hunter2")]);
        let goal = super::parse(GOAL, &inputs).unwrap();
        assert_eq!(goal.tags, ["cli", "smoke"]);
        let kinds: Vec<_> = goal.steps.iter().map(|step| &step.kind).collect();
        assert_eq!(
            kinds,
            [
                &StepKind::Use {
                    fixture: "repo".into(),
                    parameters: vec![("branch".into(), "main".into())]
                },
                &StepKind::Run {
                    // A number keeps the digits the author wrote.
                    argv: ["acme", "init", "a b", "--at", "1.10"]
                        .map(str::to_owned)
                        .into(),
                    stdin: None
                },
                &StepKind::Env {
                    name: "TOKEN".into(),
                    value: "hunter2".into()
                },
            ]
        );
        // Lines are the file's own, so reports and annotations point at them.
        let line = goal.steps[1].line;
        assert!(GOAL.lines().nth(line - 1).unwrap().starts_with("run acme"));
        assert_eq!(goal.section(line), Some("First run"));
        // Files are placed exactly as written.
        assert_eq!(goal.files[0].path, "want/config.toml");
        assert_eq!(goal.files[0].contents, "name = \"${{ name }}\"\n");
        assert_eq!(goal.reviews.len(), 1);
        assert_eq!(goal.reviews[0].section.as_deref(), Some("Judge the help"));
        assert_eq!(goal.reviews[0].text, "Does the help say what to do next?");
        assert_eq!(goal.mask.apply("got hunter2"), "got [SECRET]");
    }

    /// Selection reads tags and argument names before any value exists.
    #[test]
    fn tags_and_arguments_need_no_values() {
        assert_eq!(tags(GOAL).unwrap(), ["cli", "smoke"]);
        assert_eq!(arguments(GOAL).unwrap(), ["branch", "name", "version"]);
        assert_eq!(arguments("---\narg: 1\n---\n```goal\n```\n"), None);
        let missing = parse(GOAL).unwrap_err();
        assert!(missing.message.contains("--arg name=VALUE"), "{missing}");
    }

    #[test]
    fn refuses_what_would_silently_not_run() {
        let with = |front: &str, steps: &str| format!("---\n{front}\n---\n```goal\n{steps}\n```\n");
        for (text, line, needle) in [
            (with("arg: {a: b}", "run acme"), 2, "arg"),
            (with("args: [a]", "run acme"), 2, "front matter"),
            (
                "---\nuse: [a]\n```goal\nrun acme\n```\n".into(),
                1,
                "closing `---`",
            ),
            (
                "```goal\nrun acme\n```\n```js\nx\n```\n".into(),
                4,
                "`js` blocks",
            ),
            ("```goal\nrun acme\n".into(), 1, "not closed"),
            (
                "```goal\nrun acme\n```\n````text\n```goal\nrun acme\n```\n".into(),
                4,
                "not closed",
            ),
            (
                with("tags: [a]\nuse:\n  - '${{ missing }}'", "run acme"),
                4,
                "not declared",
            ),
            ("```goal\n```\n".into(), 1, "no steps"),
            ("# Notes\n".into(), 1, "no steps"),
            ("```goal\nrun acme\nexit maybe\n```\n".into(), 3, "nonzero"),
            (
                "```x file=../a\n```\n```goal\nrun acme\n```\n".into(),
                1,
                "inside the run root",
            ),
            (
                "```x file=a\n```\n```x file=a\n```\n```goal\nrun acme\n```\n".into(),
                3,
                "declared twice",
            ),
        ] {
            let error = parse(&text).unwrap_err();
            assert_eq!(error.line, line, "{text}\n{error}");
            assert!(error.message.contains(needle), "{text}\n{error}");
        }
    }

    #[test]
    fn secrets_stay_out_of_errors_and_prepared_fixtures() {
        let inputs = Inputs::fixed(&[], &[("TESTRUN_SECRET_TOKEN", "hunter2")]);
        let error = |step: &str| {
            let text = format!("---\nsecrets: [token]\n---\n```goal\n{step}\n```\n");
            super::parse(&text, &inputs).unwrap_err().message
        };
        let message = error("exit ${{ secrets.token }}");
        assert!(message.contains("[SECRET]"), "{message}");
        assert!(!message.contains("hunter2"), "{message}");
        let message = error("use repo token=x-${{ secrets.token }}");
        assert!(message.contains("cannot take a secret"), "{message}");
    }

    #[test]
    fn parses_console_blocks() {
        // Front matter of a page that is not a goal belongs to its own tools.
        let goal = parse(
            "---\ntitle: Acme\n---\n<!-- testrun: use acme-repo -->\n\n```console\n$ acme status\nclean\n$ acme push\n? 2\nerror: no remote [..]\n```\n\n```console,ignore\n$ acme deploy\n```\n\n```js\nnot a goal, so only an example\n```\n",
        )
        .unwrap();
        assert!(matches!(goal.steps[0].kind, StepKind::Use { .. }));
        assert_eq!(goal.steps.len(), 7);
        assert_eq!(goal.steps[2].kind, StepKind::Exit(ExitExpectation::Code(0)));
        assert_eq!(
            goal.steps[3].kind,
            StepKind::Text {
                stream: Stream::Output,
                check: TextCheck::EqualsText("clean\n".into())
            }
        );
        assert_eq!(goal.steps[5].kind, StepKind::Exit(ExitExpectation::Code(2)));
        assert_eq!(goal.steps[4].line, 9);
        assert!(parse("```console\nhello\n```\n").is_err());
        assert!(parse("```console\n$ x\n").is_err());
    }

    /// README examples sit in list items and in longer fences; both must run
    /// as written.
    #[test]
    fn honors_fence_indentation_and_length() {
        let goal = parse("1. Check:\n\n   ```console\n   $ acme --version\n   acme 1.0\n   ```\n")
            .unwrap();
        assert_eq!(goal.steps.len(), 3);
        assert_eq!(
            goal.steps[2].kind,
            StepKind::Text {
                stream: Stream::Output,
                check: TextCheck::EqualsText("acme 1.0\n".into())
            }
        );
        // A longer fence quotes an inner console block as text.
        let quoted = parse("````markdown\n```console\n$ acme deploy\n```\n````\n\n```console\n$ acme status\n```\n").unwrap();
        assert_eq!(quoted.steps.len(), 3);
        assert!(matches!(&quoted.steps[0].kind, StepKind::Run { argv, .. } if argv[1] == "status"));
        assert!(!is_goal("````markdown\n```goal\nrun acme\n```\n````\n"));
        // `~~~` fences work too, and a shorter fence does not close a longer one.
        let tilde = parse("~~~~console\n$ acme status\n```\nclean\n~~~~\n").unwrap();
        assert_eq!(
            tilde.steps[2].kind,
            StepKind::Text {
                stream: Stream::Output,
                check: TextCheck::EqualsText("```\nclean\n".into())
            }
        );
    }

    #[test]
    fn finds_every_goal_block() {
        // A byte-order mark, a nested list and inline code at a line start.
        let goal = parse("\u{feff}---\ntags: [a]\n---\n```goal``` blocks hold steps.\n\n10. First\n    - Then\n\n      ```goal\n      run acme\n      ```\n\n```goal file=x\nrun acme\n```\n").unwrap();
        assert_eq!(goal.tags, ["a"]);
        assert_eq!(goal.steps.len(), 2);
        assert_eq!(goal.steps[0].line, 10);
        assert!(goal.files.is_empty());
        // `,ignore` wins over `file=`, and only beside the language.
        let goal =
            parse("```goal title=\"a, ignore\"\nrun acme\n```\n```toml,ignore file=a\n```\n")
                .unwrap();
        assert_eq!(goal.steps.len(), 1);
        assert!(goal.files.is_empty());
        // A page of transcripts may show one file twice.
        let page = "```js file=/a.js\n```\n```js file=/a.js\n```\n```console\n$ acme\n```\n";
        assert!(parse(page).unwrap().files.is_empty());
    }

    #[test]
    fn rendered_goals_read_back() {
        let contents = "a\n```\n````goal\n# b\n";
        let text = render(
            Some("repo"),
            "Recorded",
            "Review it.",
            &["run --stdin stdin.txt acme".into(), "exit 0".into()],
            &[("stdin.txt", contents)],
        );
        let goal = parse(&text).unwrap();
        assert_eq!(goal.steps.len(), 3, "{text}");
        assert_eq!(goal.files[0].contents, contents, "{text}");
    }
}
