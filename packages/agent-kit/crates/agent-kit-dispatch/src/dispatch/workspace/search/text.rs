use super::invalid;
use crate::relay::Result;
use std::{borrow::Cow, num::NonZeroUsize, ops::Range};

/// A single-line literal. Case folding, when requested, affects ASCII
/// only. Letters, marks, numbers and underscore are word characters.
/// A leading or trailing punctuation mark supplies its own boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match<'a> {
    pub text: &'a str,
    pub ignore_ascii_case: bool,
    pub whole_word: bool,
}

/// One-based line and zero-based half-open UTF-16 columns. Tabs count
/// as one unit. No byte offsets from a folded string cross this boundary.
#[derive(Debug, PartialEq, Eq)]
pub struct Location {
    pub line: usize,
    pub columns: Range<usize>,
}

fn word(c: char) -> bool {
    use unicode_general_category::{GeneralCategory as Category, get_general_category};

    if c.is_ascii() {
        return c == '_' || c.is_ascii_alphanumeric();
    }
    matches!(
        get_general_category(c),
        Category::LowercaseLetter
            | Category::UppercaseLetter
            | Category::TitlecaseLetter
            | Category::ModifierLetter
            | Category::OtherLetter
            | Category::NonspacingMark
            | Category::SpacingMark
            | Category::EnclosingMark
            | Category::DecimalNumber
            | Category::LetterNumber
            | Category::OtherNumber
    )
}

fn fold(text: &str, ignore_ascii_case: bool) -> Cow<'_, str> {
    if ignore_ascii_case {
        Cow::Owned(text.to_ascii_lowercase())
    } else {
        Cow::Borrowed(text)
    }
}

pub(in crate::dispatch) struct Matcher<'a> {
    needle: Cow<'a, str>,
    ignore_ascii_case: bool,
    left_boundary: bool,
    right_boundary: bool,
    units: usize,
}

impl<'a> Match<'a> {
    pub(in crate::dispatch) fn prepare(self) -> Result<Matcher<'a>> {
        if self.text.is_empty() || self.text.len() > 4096 || self.text.contains(['\0', '\r', '\n'])
        {
            return Err(invalid());
        }
        Ok(Matcher {
            needle: fold(self.text, self.ignore_ascii_case),
            ignore_ascii_case: self.ignore_ascii_case,
            left_boundary: self.whole_word && self.text.chars().next().is_some_and(word),
            right_boundary: self.whole_word && self.text.chars().next_back().is_some_and(word),
            units: self.text.encode_utf16().count(),
        })
    }
}

impl Matcher<'_> {
    /// Stop immediately when the visitor has filled its page. For previews,
    /// show matches starting within the visible prefix, or the first valid
    /// one beyond it if there are none in view.
    pub(in crate::dispatch) fn visit(
        &self,
        source: &str,
        preview: Option<NonZeroUsize>,
        mut hit: impl FnMut(Location, usize) -> bool,
    ) -> bool {
        let mut base = 0;
        for (index, segment) in source.split_inclusive('\n').enumerate() {
            let raw = segment
                .strip_suffix("\r\n")
                .or_else(|| segment.strip_suffix('\n'))
                .unwrap_or(segment);
            let line = fold(raw, self.ignore_ascii_case);
            let mut offset = 0;
            let mut prior = 0;
            let mut column = 0;
            let mut bound = line.len();
            while let Some(next) = line[offset..bound].find(self.needle.as_ref()) {
                let start = offset + next;
                let end = start + self.needle.len();
                if (self.left_boundary && line[..start].chars().next_back().is_some_and(word))
                    || (self.right_boundary && line[end..].chars().next().is_some_and(word))
                {
                    // A rejected boundary can overlap a valid occurrence.
                    offset = start + self.needle.chars().next().map_or(1, char::len_utf8);
                    continue;
                }
                column += raw[prior..start].encode_utf16().count();
                if prior != 0 && preview.is_some_and(|limit| column >= limit.get()) {
                    break;
                }
                let location = Location {
                    line: index + 1,
                    columns: column..column + self.units,
                };
                if hit(location, base + start) {
                    return true;
                }
                offset = end;
                prior = end;
                column += self.units;
                if let Some(limit) = preview {
                    if column >= limit.get() {
                        break;
                    }
                    // No UTF-16 unit can cost more than three UTF-8 bytes.
                    // Leave room for a match spanning the preview edge.
                    let bytes = (limit.get() - column).saturating_mul(3);
                    bound = line.floor_char_boundary(
                        end.saturating_add(bytes).saturating_add(self.needle.len()),
                    );
                }
            }
            base += segment.len();
        }
        false
    }
}
