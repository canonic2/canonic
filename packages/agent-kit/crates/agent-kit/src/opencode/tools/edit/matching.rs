//! Opt-in matching for native edit proposals. Translate only search keys.
//! Unselected text and the caller's replacement keep their spelling.
use super::Error;
use std::ops::Range;

pub(super) fn charge(work: &mut usize, cost: usize) -> Result<(), Error> {
    *work = work.checked_sub(cost).ok_or(Error::Limit)?;
    Ok(())
}

pub(super) fn equivalent(ch: char) -> char {
    match ch {
        '‘' | '’' | '‚' | '‛' => '\'',
        '“' | '”' | '„' | '‟' => '"',
        '‐' | '‑' | '‒' | '–' | '—' | '―' | '−' => '-',
        '\u{a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
        _ => ch,
    }
}

// Track only the byte positions at which offsets start differing.
#[derive(Default)]
struct View {
    text: String,
    shifts: Vec<(usize, usize)>,
}

impl View {
    fn new(source: &str, fold: bool) -> Self {
        let mut view = Self::default();
        let mut chars = source.char_indices().peekable();
        while let Some((mut index, mut ch)) = chars.next() {
            if ch == '\r' && chars.next_if(|(_, next)| *next == '\n').is_some() {
                index += 1;
                ch = '\n';
            }
            view.text.push(if fold { equivalent(ch) } else { ch });
            let offset = view.text.len();
            let skipped = index + ch.len_utf8() - offset;
            if skipped != view.shifts.last().map_or(0, |p| p.1) {
                view.shifts.push((offset, skipped));
            }
        }
        view
    }

    fn source(&self, index: usize) -> usize {
        let count = self.shifts.partition_point(|(end, _)| *end <= index);
        index + self.shifts[..count].last().map_or(0, |p| p.1)
    }

    fn ranges(&self, needle: &str) -> Vec<Range<usize>> {
        self.text
            .match_indices(needle)
            .map(|(i, _)| self.source(i)..self.source(i + needle.len()))
            .collect()
    }

    fn lines(&self, needle: &str, work: &mut usize) -> Result<Vec<Range<usize>>, Error> {
        let parts: Vec<_> = needle.split_terminator('\n').map(str::trim_end).collect();
        let mut start = 0;
        let mut positions = Vec::new();
        for line in self.text.split_inclusive('\n') {
            positions.push((start, line));
            start += line.len();
        }
        let mut ranges = Vec::new();
        let mut next = 0;
        for group in positions.windows(parts.len()) {
            let (begin, _) = group[0];
            let (end, last) = group[parts.len() - 1];
            if begin < next || (needle.ends_with('\n') && !last.ends_with('\n')) {
                continue;
            }
            let mut same = true;
            for (pattern, (_, line)) in parts.iter().zip(group) {
                charge(work, line.len())?;
                if line.trim_end() != *pattern {
                    same = false;
                    break;
                }
            }
            if same {
                let finish = if needle.ends_with('\n') {
                    last
                } else {
                    last.strip_suffix('\n').unwrap_or(last)
                };
                next = end + finish.len();
                ranges.push(self.source(begin)..self.source(next));
            }
        }
        Ok(ranges)
    }
}

fn matches(source: &str, old: &str, work: &mut usize) -> Result<Vec<Range<usize>>, Error> {
    let needle = old.replace("\r\n", "\n");
    charge(work, source.len())?;
    let plain = View::new(source, false).ranges(&needle);
    if !plain.is_empty() {
        return Ok(plain);
    }
    charge(work, source.len())?;
    let folded = View::new(source, true);
    let key: String = needle.chars().map(equivalent).collect();
    let spans = folded.ranges(&key);
    if spans.is_empty() {
        folded.lines(&key, work)
    } else {
        Ok(spans)
    }
}

fn preferred(text: &str, fallback: &'static str) -> &'static str {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count() - crlf;
    match crlf.cmp(&lf) {
        std::cmp::Ordering::Less => "\n",
        std::cmp::Ordering::Greater => "\r\n",
        std::cmp::Ordering::Equal => fallback,
    }
}

fn endings(region: &str, new: &str, file: &'static str, work: &mut usize) -> Result<String, Error> {
    if !new.contains('\n') {
        return Ok(new.to_owned());
    }
    let default = preferred(region, file);
    if !region.contains("\r\n")
        || region
            .split_inclusive('\n')
            .all(|s| !s.ends_with('\n') || s.ends_with("\r\n"))
    {
        return Ok(new.replace('\n', default));
    }
    let original: Vec<_> = region
        .split_inclusive('\n')
        .filter(|s| s.ends_with('\n'))
        .map(|s| if s.ends_with("\r\n") { "\r\n" } else { "\n" })
        .collect();
    let keys = |s: &str| {
        s.split('\n')
            .map(|line| line.trim_end().chars().map(equivalent).collect::<String>())
            .collect::<Vec<_>>()
    };
    let before = keys(region);
    let after = keys(new);
    let origins = align(&before, &after, work)?;
    let mut output = String::new();
    for (index, line) in new.split('\n').enumerate() {
        output.push_str(line);
        if index + 1 < after.len() {
            output.push_str(
                origins[index]
                    .and_then(|n| original.get(n))
                    .copied()
                    .unwrap_or(default),
            );
        }
    }
    Ok(output)
}

// Align unchanged lines by longest common subsequence. Pair the changed
// lines in each gap from the top. Extra inserted lines use the local style.
fn align(
    before: &[String],
    after: &[String],
    work: &mut usize,
) -> Result<Vec<Option<usize>>, Error> {
    let width = after.len() + 1;
    let cells = (before.len() + 1).checked_mul(width).ok_or(Error::Limit)?;
    charge(
        work,
        cells.checked_mul(size_of::<usize>()).ok_or(Error::Limit)?,
    )?;
    let mut lengths = vec![0usize; cells];
    for (row, a) in before.iter().enumerate().rev() {
        for (col, b) in after.iter().enumerate().rev() {
            charge(work, a.len().min(b.len()))?;
            let n = row * width + col;
            lengths[n] = if a == b {
                1 + lengths[n + width + 1]
            } else {
                lengths[n + width].max(lengths[n + 1])
            };
        }
    }
    let mut origins = vec![None; after.len()];
    let (mut row, mut col) = (0, 0);
    let mut previous = (0, 0);
    while row < before.len() && col < after.len() {
        if before[row] == after[col] {
            for (dest, source) in origins[previous.1..col].iter_mut().zip(previous.0..row) {
                *dest = Some(source);
            }
            origins[col] = Some(row);
            row += 1;
            col += 1;
            previous = (row, col);
        } else if lengths[(row + 1) * width + col] >= lengths[row * width + col + 1] {
            row += 1;
        } else {
            col += 1;
        }
    }
    for (dest, source) in origins[previous.1..]
        .iter_mut()
        .zip(previous.0..before.len())
    {
        *dest = Some(source);
    }
    Ok(origins)
}

pub(super) fn replace(
    source: &str,
    old: &str,
    new: &str,
    all: bool,
    max: usize,
    work: &mut usize,
    report: impl FnOnce(&[Range<usize>], usize),
) -> Result<String, Error> {
    let literal = old
        .chars()
        .filter(|c| *c != '\r')
        .eq(new.chars().filter(|c| *c != '\r'));
    let spans = if literal {
        charge(work, source.len())?;
        source
            .match_indices(old)
            .map(|(i, _)| i..i + old.len())
            .collect()
    } else {
        matches(source, old, work)?
    };
    if spans.is_empty() || (!all && spans.len() != 1) {
        report(&spans, *work);
        return Err(Error::Conflict);
    }
    let fallback = preferred(source, "\n");
    let replacement = if literal {
        new.to_owned()
    } else {
        new.replace("\r\n", "\n")
    };
    let mut result = String::new();
    let mut copy = 0;
    for span in spans {
        let unchanged = &source[copy..span.start];
        let remaining = max
            .checked_sub(result.len())
            .and_then(|n| n.checked_sub(unchanged.len()))
            .ok_or(Error::Limit)?;
        if replacement.len() > remaining {
            return Err(Error::Limit);
        }
        let insert = if literal {
            replacement.clone()
        } else {
            endings(&source[span.clone()], &replacement, fallback, work)?
        };
        if insert.len() > remaining {
            return Err(Error::Limit);
        }
        result.push_str(unchanged);
        result.push_str(&insert);
        copy = span.end;
    }
    if source.len() - copy > max - result.len() {
        return Err(Error::Limit);
    }
    result.push_str(&source[copy..]);
    if result == source {
        return Err(Error::Conflict);
    }
    Ok(result)
}
