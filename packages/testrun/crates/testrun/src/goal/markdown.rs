//! Markdown transcripts: the `console` code blocks of a Markdown file run as
//! a goal, so documentation examples stay true.
//!
//! In a block, a `$ ` line is a command; the lines after it, up to the next
//! command or the end of the block, are its expected combined output, with
//! `[..]` and `...` wildcards. A `? CODE` line right after the command sets
//! the expected exit code (default 0); `? nonzero` accepts any failure.
//! Blocks marked `console,ignore` are skipped. HTML comments of the form
//! `<!-- testrun: STEP -->` add any goal step, such as `use FIXTURE`.

use super::syntax::{
    ExitExpectation, Goal, Step, StepKind, Stream, SyntaxError, TextCheck, split_words,
};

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
        let trimmed = raw.trim_start_matches(' ');
        let indent = raw.len() - trimmed.len();
        let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let length = trimmed.chars().take_while(|c| *c == marker).count();
        // Markdown allows up to three spaces before a fence.
        (length >= 3 && indent <= 3).then(|| {
            (
                Self {
                    marker,
                    length,
                    indent,
                },
                trimmed[length..].trim(),
            )
        })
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
        let spaces = raw.len() - raw.trim_start_matches(' ').len();
        &raw[spaces.min(self.indent)..]
    }
}

/// Whether a fence's info string marks a transcript.
fn is_transcript(info: &str) -> bool {
    let mut parts = info.split(',').map(str::trim);
    parts.next() == Some("console") && !parts.any(|part| part == "ignore")
}

/// Whether a line opens a transcript block.
pub(crate) fn opens_transcript(line: &str) -> bool {
    Fence::open(line).is_some_and(|(_, info)| is_transcript(info))
}

struct Pending {
    line: usize,
    argv: Vec<String>,
    exit: ExitExpectation,
    output: Vec<String>,
    exit_line: bool,
}

fn flush(goal: &mut Goal, pending: Option<Pending>) {
    let Some(pending) = pending else { return };
    let line = pending.line;
    let step = |kind| Step {
        line,
        conditions: Vec::new(),
        negated: false,
        kind,
    };
    goal.steps.push(step(StepKind::Run {
        argv: pending.argv,
        stdin: None,
    }));
    goal.steps.push(step(StepKind::Exit(pending.exit)));
    let mut expected = pending.output.join("\n");
    if !expected.is_empty() {
        expected.push('\n');
    }
    goal.steps.push(step(StepKind::Text {
        stream: Stream::Output,
        check: TextCheck::EqualsText(expected),
    }));
}

/// Parses the transcripts of a Markdown file as one goal.
pub(crate) fn parse(text: &str) -> Result<Goal, SyntaxError> {
    let mut goal = Goal::default();
    // The open transcript fence, or another open fence whose lines are text.
    let mut transcript: Option<Fence> = None;
    let mut other: Option<Fence> = None;
    let mut pending: Option<Pending> = None;
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let trimmed = raw.trim();
        let error = |message: String| SyntaxError { line, message };
        if let Some(fence) = transcript {
            let raw = fence.content(raw);
            if fence.closes(raw) {
                flush(&mut goal, pending.take());
                transcript = None;
            } else if let Some(command) = raw.strip_prefix("$ ") {
                flush(&mut goal, pending.take());
                let argv = split_words(command).map_err(error)?;
                if argv.is_empty() {
                    return Err(error("a `$` line needs a command".into()));
                }
                pending = Some(Pending {
                    line,
                    argv,
                    exit: ExitExpectation::Code(0),
                    output: Vec::new(),
                    exit_line: true,
                });
            } else if let Some(current) = pending.as_mut() {
                match raw.strip_prefix("? ") {
                    Some(code) if current.exit_line => {
                        current.exit = match code.trim() {
                            "nonzero" => ExitExpectation::Nonzero,
                            number => ExitExpectation::Code(number.parse().map_err(|_| {
                                error(format!("`? {number}` must be a code or `nonzero`"))
                            })?),
                        };
                    }
                    _ => current.output.push(raw.to_owned()),
                }
                current.exit_line = false;
            } else if !trimmed.is_empty() {
                return Err(error(
                    "a console block must start with a `$` command".into(),
                ));
            }
            continue;
        }
        if let Some(fence) = other {
            if fence.closes(raw) {
                other = None;
            }
            continue;
        }
        if let Some((fence, info)) = Fence::open(raw) {
            if is_transcript(info) {
                transcript = Some(fence);
            } else {
                other = Some(fence);
            }
            continue;
        }
        if let Some(step) = trimmed
            .strip_prefix("<!-- testrun:")
            .and_then(|rest| rest.strip_suffix("-->"))
        {
            let directive = super::syntax::parse(step.trim()).map_err(|e| error(e.message))?;
            goal.tags.extend(directive.tags);
            goal.timeout = directive.timeout.or(goal.timeout);
            goal.steps.extend(directive.steps.into_iter().map(|mut s| {
                s.line = line;
                s
            }));
        }
    }
    if transcript.is_some() {
        return Err(SyntaxError {
            line: text.lines().count(),
            message: "a console block is not closed".into(),
        });
    }
    Ok(goal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_console_blocks() {
        let goal = parse(
            "# Acme\n<!-- testrun: use acme-repo -->\n\n```console\n$ acme status\nclean\n$ acme push\n? 2\nerror: no remote [..]\n```\n\n```console,ignore\n$ acme deploy\n```\n\n```sh\n$ not a step\n```\n",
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
        assert_eq!(goal.steps[4].line, 7);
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
}
