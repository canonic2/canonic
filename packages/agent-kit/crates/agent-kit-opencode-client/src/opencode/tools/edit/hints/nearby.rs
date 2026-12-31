//! Resolve a bounded line window without changing the replacement matcher.
use super::{Error, Hint, Range, charge, equivalent, excerpt, space};
use std::collections::HashMap;

fn folded(line: &str) -> String {
    line.chars().map(equivalent).collect()
}

fn key(line: &str) -> String {
    let mut result = String::new();
    let mut pending = false;
    for ch in line.chars().map(equivalent) {
        if space(ch) {
            pending = !result.is_empty();
        } else {
            if pending {
                result.push(' ');
            }
            pending = false;
            result.push(ch);
        }
    }
    result
}

fn meaningful(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric)
}

pub(super) fn find(
    source: &str,
    old: &str,
    new: &str,
    work: &mut usize,
) -> Result<Option<Hint>, Error> {
    let original = source.replace("\r\n", "\n");
    let replacement = new.replace("\r\n", "\n");
    if replacement.trim_matches(space).encode_utf16().count() >= 20
        && folded(&original).contains(&folded(&replacement))
    {
        return Ok(Some(Hint::PossiblyApplied));
    }
    let search = old.replace("\r\n", "\n");
    let lines: Vec<_> = original.split('\n').collect();
    let wanted: Vec<_> = search.split('\n').collect();
    let keys: Vec<_> = lines.iter().map(|s| key(s)).collect();
    let patterns: Vec<_> = wanted.iter().map(|s| key(s)).collect();
    let window = if let Some(anchor) = align(&keys, &patterns, work)? {
        context(&lines, &wanted, &patterns, anchor)
    } else {
        similar(&keys, &patterns, search.ends_with('\n'), work)?
    };
    Ok(window.map(|span| Hint::Nearby(span.map(|i| excerpt(i + 1, lines[i], 200)).collect())))
}

/// Index by line minus search offset, shifted up by the pattern length
/// to retain candidates that would begin before the first file line.
fn align(keys: &[String], patterns: &[String], work: &mut usize) -> Result<Option<usize>, Error> {
    let mut positions = HashMap::<&str, Vec<usize>>::new();
    for (i, line) in keys.iter().enumerate().filter(|(_, line)| meaningful(line)) {
        positions.entry(line).or_default().push(i);
    }
    let mut votes = HashMap::<usize, (usize, usize)>::new();
    let mut total = 0;
    for (offset, line) in patterns
        .iter()
        .enumerate()
        .filter(|(_, line)| meaningful(line))
    {
        total += 1;
        if let Some(rows) = positions.get(line.as_str()) {
            charge(work, rows.len())?;
            for row in rows {
                let order = votes.len();
                votes
                    .entry(row + patterns.len() - offset)
                    .or_insert((0, order))
                    .0 += 1;
            }
        }
    }
    Ok(votes
        .into_iter()
        .max_by_key(|(_, (count, order))| (*count, std::cmp::Reverse(*order)))
        .filter(|(_, (count, _))| count * 2 >= total)
        .map(|(anchor, _)| anchor))
}

fn context(
    lines: &[&str],
    wanted: &[&str],
    patterns: &[String],
    anchor: usize,
) -> Option<Range<usize>> {
    let first = patterns.iter().position(|line| !line.is_empty())?;
    let last = patterns.iter().rposition(|line| !line.is_empty())?;
    let length = wanted.len();
    let start = (anchor + first).saturating_sub(length);
    let end = (anchor + last + 1).saturating_sub(length).min(lines.len());
    if end <= start {
        return None;
    }
    let mut focus = start;
    for (index, line) in wanted.iter().enumerate().take(last + 1).skip(first) {
        let Some(row) = (anchor + index).checked_sub(length) else {
            break;
        };
        if row >= lines.len()
            || folded(lines[row].trim_end_matches(space)) != folded(line.trim_end_matches(space))
        {
            focus = row.min(end - 1);
            break;
        }
    }
    let from = focus
        .saturating_sub(3)
        .min(end.saturating_sub(12))
        .max(start);
    Some(from..end.min(from + 12))
}

fn similar(
    keys: &[String],
    patterns: &[String],
    newline: bool,
    work: &mut usize,
) -> Result<Option<Range<usize>>, Error> {
    let count = patterns.len() - usize::from(newline);
    if !(1..=3).contains(&count) {
        return Ok(None);
    }
    let join = |rows: &[String]| rows.join(" ").trim_matches(space).to_owned();
    let text = join(&patterns[..count]);
    let needle: Vec<_> = text.encode_utf16().collect();
    if !(6..=400).contains(&needle.len()) || !meaningful(&text) {
        return Ok(None);
    }
    let mut available = HashMap::new();
    for pair in needle.windows(2) {
        *available.entry(pair).or_insert(0usize) += 1;
    }
    let mut best = None;
    let mut threshold = (3, 5);
    for (index, rows) in keys[..keys.len().min(20_000)].windows(count).enumerate() {
        let size = rows.iter().map(String::len).sum::<usize>();
        charge(work, size + 1)?;
        if size > 1200 {
            continue;
        }
        let candidate: Vec<_> = join(rows).encode_utf16().collect();
        let n = candidate.len();
        if n > 400 || n * 5 < needle.len() * 2 || n * 2 > needle.len() * 5 {
            continue;
        }
        // Dice overlap with multiplicity. Compare fractions exactly and
        // retain the earlier candidate on a tie.
        charge(work, available.len())?;
        let mut remaining = available.clone();
        let mut shared = 0;
        for pair in candidate.windows(2) {
            if let Some(left) = remaining.get_mut(pair)
                && *left > 0
            {
                *left -= 1;
                shared += 1;
            }
        }
        let denominator = n + needle.len() - 2;
        let score = 2 * shared * threshold.1;
        let prior = threshold.0 * denominator;
        if score > prior || (best.is_none() && score == prior) {
            best = Some(index..index + count);
            threshold = (2 * shared, denominator);
        }
    }
    Ok(best)
}
