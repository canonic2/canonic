use super::Error;
use std::{iter::Peekable, str::Lines};

pub(super) enum Section<'a> {
    Add(&'a str, String),
    Update(&'a str, Option<&'a str>, Vec<Hunk<'a>>),
    Delete(&'a str),
}

pub(super) struct Hunk<'a> {
    anchor: Option<&'a str>,
    old: Vec<&'a str>,
    new: Vec<&'a str>,
    end: bool,
}

pub(super) fn parse(source: &str) -> Result<Vec<Section<'_>>, Error> {
    let mut lines = source.lines().peekable();
    if lines.next() != Some("*** Begin Patch") {
        return Err(Error::Patch);
    }
    let mut result = vec![];
    while let Some(header) = lines.next() {
        if header == "*** End Patch" {
            if result.is_empty() || lines.next().is_some() {
                return Err(Error::Patch);
            }
            return Ok(result);
        }
        if let Some(name) = header.strip_prefix("*** Add File: ") {
            let mut content = String::new();
            while let Some(line) = lines.next_if(|s| s.starts_with('+')) {
                content.push_str(&line[1..]);
                content.push('\n');
            }
            result.push(Section::Add(name, content));
        } else if let Some(name) = header.strip_prefix("*** Delete File: ") {
            result.push(Section::Delete(name));
        } else if let Some(name) = header.strip_prefix("*** Update File: ") {
            let to = lines
                .next_if(|s| s.starts_with("*** Move to: "))
                .and_then(|s| s.strip_prefix("*** Move to: "));
            let mut hunks = Vec::new();
            while lines.peek().is_some_and(|s| !s.starts_with("*** ")) {
                let hunk = parse_hunk(&mut lines)?;
                let end = hunk.end;
                hunks.push(hunk);
                if end {
                    break;
                }
            }
            if hunks.is_empty() && to.is_none() {
                return Err(Error::Patch);
            }
            result.push(Section::Update(name, to, hunks));
        } else {
            return Err(Error::Patch);
        }
    }
    Err(Error::Patch)
}

fn parse_hunk<'a>(lines: &mut Peekable<Lines<'a>>) -> Result<Hunk<'a>, Error> {
    let anchor = match lines.next_if(|s| s.starts_with("@@")) {
        Some("@@") | None => None,
        Some(header) => Some(
            header
                .strip_prefix("@@ ")
                .filter(|v| !v.is_empty())
                .ok_or(Error::Patch)?,
        ),
    };
    let mut old = vec![];
    let mut new = vec![];
    while let Some(line) = lines.next_if(|s| !s.starts_with("@@") && !s.starts_with("*** ")) {
        match line.as_bytes().first() {
            Some(b'+') => new.push(&line[1..]),
            Some(b'-') => old.push(&line[1..]),
            Some(b' ') | None => {
                let context = line.strip_prefix(' ').unwrap_or_default();
                old.push(context);
                new.push(context);
            }
            _ => return Err(Error::Patch),
        }
    }
    let end = lines.next_if_eq(&"*** End of File").is_some();
    if old == new {
        return Err(Error::Patch);
    }
    Ok(Hunk {
        anchor,
        old,
        new,
        end,
    })
}

fn line_text(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

fn equal(line: &str, expected: &str, work: &mut usize) -> Result<bool, Error> {
    let actual = line_text(line);
    let cost = if actual.len() == expected.len() {
        actual.len().saturating_add(1)
    } else {
        1
    };
    *work = work.checked_sub(cost).ok_or(Error::Limit)?;
    Ok(actual == expected)
}

fn position(
    lines: &[&str],
    start: usize,
    old: &[&str],
    end: bool,
    work: &mut usize,
) -> Result<usize, Error> {
    let last = lines.len().checked_sub(old.len()).ok_or(Error::Conflict)?;
    if old.is_empty() && start != last && !end {
        return Err(Error::Conflict);
    }
    let mut found = None;
    'scan: for index in (if end { last.max(start) } else { start })..=last {
        for (line, expected) in lines[index..].iter().zip(old) {
            if !equal(line, expected, work)? {
                continue 'scan;
            }
        }
        if found.replace(index).is_some() {
            return Err(Error::Conflict);
        }
    }
    found.ok_or(Error::Conflict)
}

fn append(out: &mut String, piece: &str, max: usize) -> Result<(), Error> {
    if piece.len() > max.saturating_sub(out.len()) {
        return Err(Error::Limit);
    }
    out.push_str(piece);
    Ok(())
}

pub(super) fn apply(
    source: &str,
    hunks: &[Hunk<'_>],
    max: usize,
    work: &mut usize,
) -> Result<String, Error> {
    let lines: Vec<_> = source.split_inclusive('\n').collect();
    let eol = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut cursor = 0;
    let mut out = String::new();
    for hunk in hunks {
        let start = if let Some(anchor) = hunk.anchor {
            position(&lines, cursor, &[anchor], false, work)? + 1
        } else {
            cursor
        };
        let index = if hunk.old.is_empty() && hunk.anchor.is_some() && !hunk.end {
            start
        } else {
            position(&lines, start, &hunk.old, hunk.end, work)?
        };
        for line in &lines[cursor..index] {
            append(&mut out, line, max)?;
        }
        cursor = index + hunk.old.len();
        if !hunk.new.is_empty() && !out.is_empty() && !out.ends_with('\n') {
            append(&mut out, eol, max)?;
        }
        for (i, line) in hunk.new.iter().enumerate() {
            append(&mut out, line, max)?;
            if cursor != lines.len()
                || i + 1 < hunk.new.len()
                || source.is_empty()
                || source.ends_with('\n')
            {
                append(&mut out, eol, max)?;
            }
        }
    }
    for line in &lines[cursor..] {
        append(&mut out, line, max)?;
    }
    Ok(out)
}
