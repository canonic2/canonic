//! Optional native replacement diagnostics. Keep excerpts out of errors
//! and logs. Showing an excerpt needs independent read permission.
use super::{
    Error, Path, Target,
    matching::{charge, equivalent},
};
use std::ops::Range;

mod nearby;

pub enum Issue<'a> {
    Identical(&'a str),
    Empty(&'a str),
}

/// Offered only after an authorized native replacement fails to select
/// the requested text. Unrelated file errors carry no diagnostics.
pub struct Conflict<'a> {
    pub(super) path: &'a Path,
    pub(super) target: &'a Target,
    pub(super) source: &'a str,
    pub(super) old: &'a str,
    pub(super) new: &'a str,
    pub(super) spans: &'a [Range<usize>],
    pub(super) budget: usize,
}

pub struct Line {
    pub number: usize,
    pub text: String,
}

pub struct Occurrences {
    pub line: Line,
    pub count: usize,
}

pub enum Hint {
    /// The new text occurs somewhere. This alone cannot confirm success.
    PossiblyApplied,
    Nearby(Vec<Line>),
    Multiple {
        shown: Vec<Occurrences>,
        omitted_lines: usize,
    },
}

impl Conflict<'_> {
    #[must_use]
    pub fn path(&self) -> &Path {
        self.path
    }

    /// Zero for a miss, otherwise the number of non-overlapping matches.
    #[must_use]
    pub fn count(&self) -> usize {
        self.spans.len()
    }

    /// Request excerpts once. Check every `target.checks("read")` and
    /// any aliases before permitting disclosure. A refusal returns no
    /// snippets, offsets or indication that the new text already exists.
    /// Escape file content before displaying or forwarding to a model.
    ///
    /// # Errors
    /// Returns a limit error if the remaining comparison budget runs out.
    /// The underlying edit still failed with a conflict.
    pub fn hint(mut self, readable: impl FnOnce(&Target) -> bool) -> Result<Option<Hint>, Error> {
        if !readable(self.target) {
            return Ok(None);
        }
        charge(&mut self.budget, self.source.len())?;
        if self.spans.is_empty() {
            charge(&mut self.budget, self.old.len())?;
            charge(&mut self.budget, self.new.len())?;
            nearby::find(self.source, self.old, self.new, &mut self.budget)
        } else {
            Ok(Some(duplicates(self.source, self.spans)))
        }
    }
}

fn space(c: char) -> bool {
    c == '\u{feff}' || (c != '\u{85}' && c.is_whitespace())
}

fn excerpt(number: usize, line: &str, limit: usize) -> Line {
    let mut units = 0;
    for (index, ch) in line.char_indices() {
        units += ch.len_utf16();
        if units > limit {
            return Line {
                number,
                text: format!("{}…", &line[..index]),
            };
        }
    }
    Line {
        number,
        text: line.to_owned(),
    }
}

fn duplicates(source: &str, matches: &[Range<usize>]) -> Hint {
    // Both spans and line boundaries are in original byte coordinates.
    // Advance one cursor, even for many occurrences on the same line.
    let mut number = 1;
    let mut cursor = 0;
    let mut start = 0;
    let mut previous = 0;
    let mut omitted_lines = 0;
    let mut shown: Vec<Occurrences> = Vec::new();
    for span in matches {
        let raw = &source[span.clone()];
        let text = raw.trim_start_matches(['\r', '\n']);
        let anchor = if text.is_empty() {
            span.start
        } else {
            span.end - text.len()
        };
        for (offset, _) in source[cursor..anchor].match_indices('\n') {
            number += 1;
            start = cursor + offset + 1;
        }
        cursor = anchor;
        if previous == number {
            if let Some(last) = shown.last_mut()
                && omitted_lines == 0
            {
                last.count += 1;
            }
            continue;
        }
        previous = number;
        if shown.len() == 5 {
            omitted_lines += 1;
            continue;
        }
        let line = source[start..]
            .split('\n')
            .next()
            .unwrap_or_default()
            .trim_matches(space);
        shown.push(Occurrences {
            line: excerpt(number, line, 120),
            count: 1,
        });
    }
    Hint::Multiple {
        shown,
        omitted_lines,
    }
}
