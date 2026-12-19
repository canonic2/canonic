//! Bounded shell control-flow parsing; words retain raw source and byte boundaries.
//! Callers supply an interruption checkpoint and interpret the returned syntax tree.

use serde::Serialize;
use std::cell::Cell;
mod evidence;
mod lexer;
mod parser;
mod words;
pub use evidence::{SENSITIVE_EVIDENCE_TAG, Sensitive};
use lexer::lex;
pub use lexer::{heredoc_span, heredoc_substitutions};
pub use words::{assignment, identifier, literal_words};

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Dialect {
    /// POSIX quoting for the bounded literal subset.
    Posix,
    /// Bash quoting for the bounded literal subset. `!` is literal: submitted
    /// commands run in noninteractive shells, which expand no history.
    Bash,
    /// Common-version literal native PowerShell invocations and sequences.
    Powershell,
    /// Bounded literal native cmd invocations and command chains.
    Cmd,
    /// A selected shell whose actual dialect has not been established.
    Unsupported,
}

/// Bounded syntax analysis can fail on malformed input, a limit, or interruption.
#[derive(Clone, Copy, Debug)]
pub enum Error {
    Contract(&'static str),
    Limit,
    Interrupted,
}

struct Control<'a> {
    checkpoint: &'a dyn Fn() -> Result<(), Error>,
    steps: Cell<usize>,
}

impl Control<'_> {
    fn tick(&self) -> Result<(), Error> {
        let steps = self.steps.get();
        self.steps.set(steps + 1);
        if steps.is_multiple_of(128) {
            (self.checkpoint)()?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Node {
    Opaque {
        span: Span,
    },
    Command {
        span: Span,
        words: Vec<Word>,
        redirections: Vec<Redirection>,
    },
    Sequence {
        children: Vec<Self>,
    },
    Binary {
        operator: String,
        left: Box<Self>,
        right: Box<Self>,
    },
    Group {
        subshell: bool,
        body: Box<Self>,
    },
    Background {
        body: Box<Self>,
    },
    Decorated {
        operator: String,
        body: Box<Self>,
    },
    Redirected {
        body: Box<Self>,
        redirections: Vec<Redirection>,
    },
    Conditional {
        condition: Box<Self>,
        yes: Box<Self>,
        no: Option<Box<Self>>,
    },
    Loop {
        keyword: String,
        condition: Box<Self>,
        body: Box<Self>,
    },
    For {
        keyword: String,
        variable: String,
        values: Vec<Word>,
        implicit_positionals: bool,
        body: Box<Self>,
    },
    ArithmeticLoop {
        header: Vec<Word>,
        body: Box<Self>,
    },
    Expression {
        syntax: String,
        words: Vec<Word>,
    },
    Function {
        name: String,
        body: Box<Self>,
    },
    Case {
        subject: Word,
        arms: Vec<CaseArm>,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct CaseArm {
    pub patterns: Vec<Word>,
    pub body: Node,
    pub terminator: String,
}

#[derive(Clone, Debug)]
pub struct Word {
    pub span: Span,
    pub raw: String,
    pub literal: Option<String>,
    pub substitutions: Vec<Substitution>,
    pub fragments: Vec<Fragment>,
    pub resolved: bool,
    /// Non-authorizing presentation annotation, set only after analysis ends.
    pub private_evidence: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Fragment {
    pub kind: &'static str,
    span: Span,
    pub raw: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Redirection {
    pub span: Span,
    pub descriptor: Option<String>,
    pub operator: String,
    pub target: Word,
    pub heredoc: Option<HereDoc>,
}

#[derive(Clone, Debug)]
pub struct HereDoc {
    pub span: Span,
    pub source: String,
    pub raw_source: String,
    pub expand: bool,
    pub source_map: Vec<SourceMapping>,
    pub private_evidence: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SourceMapping {
    decoded: Span,
    raw: Span,
}

#[derive(Clone, Debug, Serialize)]
pub struct Substitution {
    pub span: Span,
    pub source: String,
    pub kind: &'static str,
}

#[derive(Debug)]
struct Token {
    span: Span,
    raw: String,
    word: bool,
    heredoc: Option<HereDoc>,
}

/// Parse source into a bounded tree, periodically calling the supplied checkpoint.
///
/// # Errors
/// Reports malformed syntax, exhausted limits, or checkpoint failure.
pub fn parse(
    source: &str,
    dialect: Dialect,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Node, Error> {
    let control = Control {
        checkpoint,
        steps: Cell::new(0),
    };
    let tokens = lex(source, &control)?;
    if tokens.iter().all(|token| token.raw == "\n") {
        return Ok(Node::Sequence {
            children: Vec::new(),
        });
    }
    parser::parse(tokens, dialect, control)
}

// Bound AST depth before recursive state inspection or JSON conversion, including
// left-associated lists/pipelines that do not recurse while being parsed.
fn validate_depth(root: &Node, control: &Control<'_>) -> Result<(), Error> {
    let mut pending = vec![(root, 0)];
    while let Some((node, depth)) = pending.pop() {
        control.tick()?;
        if depth > 32 {
            return Err(Error::Limit);
        }
        match node {
            Node::Command { .. } | Node::Opaque { .. } | Node::Expression { .. } => {}
            Node::Sequence { children } => {
                pending.extend(children.iter().map(|child| (child, depth + 1)));
            }
            Node::Group { body, .. }
            | Node::Background { body }
            | Node::Decorated { body, .. }
            | Node::Redirected { body, .. }
            | Node::For { body, .. }
            | Node::ArithmeticLoop { body, .. }
            | Node::Function { body, .. } => pending.push((body, depth + 1)),
            Node::Binary { left, right, .. } => {
                pending.extend([(left.as_ref(), depth + 1), (right.as_ref(), depth + 1)]);
            }
            Node::Conditional { condition, yes, no } => {
                pending.extend([(condition.as_ref(), depth + 1), (yes.as_ref(), depth + 1)]);
                if let Some(no) = no {
                    pending.push((no, depth + 1));
                }
            }
            Node::Loop {
                condition, body, ..
            } => {
                pending.extend([(condition.as_ref(), depth + 1), (body.as_ref(), depth + 1)]);
            }
            Node::Case { arms, .. } => {
                pending.extend(arms.iter().map(|arm| (&arm.body, depth + 1)));
            }
        }
    }
    Ok(())
}
