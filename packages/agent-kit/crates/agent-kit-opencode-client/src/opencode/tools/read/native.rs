//! Optional `OpenCode` pagination on approved, bounded snapshots.
//! Content and offsets stay separate from the host's model presentation.
use super::{Error, Limits};
use std::{borrow::Cow, collections::VecDeque};

/// One-based file offset, or a negative distance from the end. A missing
/// offset or zero selects the first line. Omit both fields to retain the
/// original line endings on an unpaged small file.
#[derive(Clone, Copy, Default)]
pub struct Range {
    pub offset: Option<i64>,
    pub limit: Option<usize>,
}

/// An over-budget row takes its own page. Code execution hosts may instead
/// return a size error and suggest a narrower query.
#[derive(Debug, PartialEq, Eq)]
pub struct Oversized {
    pub line: usize,
    pub bytes: usize,
    pub excerpt: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Text {
    pub offset: usize,
    pub line_count: usize,
    pub content: String,
    pub next: Option<usize>,
    pub oversized: Option<Oversized>,
}

pub struct Directory<'a> {
    pub entries: Vec<&'a str>,
    pub next: Option<usize>,
}

impl Range {
    fn count(self, limits: &Limits) -> Result<usize, Error> {
        let count = self.limit.unwrap_or(limits.lines).min(limits.lines);
        if count == 0 {
            return Err(Error::Input);
        }
        Ok(count)
    }

    /// Select from reviewed basenames, with `/` on child directories.
    /// Directories sort first. Provide a locale comparator for the names.
    ///
    /// # Errors
    /// Refuses negative offsets, zero limits and invalid basenames.
    pub fn directory<'a>(
        self,
        names: &'a [String],
        limits: &Limits,
        mut compare: impl FnMut(&str, &str) -> std::cmp::Ordering,
    ) -> Result<Directory<'a>, Error> {
        let start = usize::try_from(self.offset.unwrap_or(1))
            .map_err(|_| Error::Input)?
            .saturating_sub(1);
        let limit = self.count(limits)?;
        let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
        for entry in &names {
            let base = entry.strip_suffix('/').unwrap_or(entry);
            if matches!(base, "" | "." | "..") || base.contains(['/', '\r', '\n', '\0']) {
                return Err(Error::Input);
            }
        }
        names.sort_by(|a, b| {
            b.ends_with('/')
                .cmp(&a.ends_with('/'))
                .then_with(|| compare(a, b))
        });
        let end = start.saturating_add(limit).min(names.len());
        let next = (end < names.len()).then(|| end + 1);
        Ok(Directory {
            entries: names[start.min(end)..end].to_vec(),
            next,
        })
    }

    /// Select text after media detection. Byte limits apply to unnumbered
    /// text, with a separate excerpt limit for a single oversized line.
    /// A positive offset beyond EOF returns at most the last 100 rows.
    ///
    /// # Errors
    /// Refuses invalid limits, decoded rows beyond the budget and a NUL
    /// byte within the consumed range.
    pub fn text(self, source: &[u8], limits: &Limits) -> Result<Text, Error> {
        let limit = self.count(limits)?;
        if limits.bytes == 0 || limits.characters_per_line == 0 {
            return Err(Error::Input);
        }
        let lines = || source.split_inclusive(|byte| *byte == b'\n');
        let total = lines().count();
        if self.offset.is_none()
            && self.limit.is_none()
            && source.len() <= limits.bytes
            && total <= limit
        {
            if source.contains(&0) {
                return Err(Error::Binary);
            }
            let content =
                String::from_utf8_lossy(source.strip_prefix(b"\xef\xbb\xbf").unwrap_or(source));
            if content.len() <= limits.bytes {
                return Ok(Text {
                    offset: 1,
                    line_count: total,
                    content: content.into_owned(),
                    next: None,
                    oversized: None,
                });
            }
        }
        let requested = self.offset.unwrap_or(1);
        let distance = usize::try_from(requested.unsigned_abs()).unwrap_or(usize::MAX);
        let tail = requested >= 0 && distance.max(1) > total;
        let skip = if tail {
            total.saturating_sub(limit.min(100))
        } else if requested < 0 {
            total.saturating_sub(distance)
        } else {
            distance.saturating_sub(1)
        };
        let mut page = Buffer::new(skip + 1);
        let mut consumed = 0;
        for (index, raw) in lines().enumerate() {
            let number = index + 1;
            if index < skip {
                consumed += raw.len();
                continue;
            }
            let part = raw.strip_suffix(b"\n").unwrap_or(raw);
            let bytes = part.len();
            let oversized = bytes > limits.bytes;
            if !tail
                && (page.rows.len() >= limit
                    || page.bytes >= limits.bytes
                    || (oversized && !page.rows.is_empty()))
            {
                page.next = Some(number);
                break;
            }
            let strip = index == 0 || (!tail && index == skip && source.len() > 256 * 1024);
            let data = if strip {
                part.strip_prefix(b"\xef\xbb\xbf").unwrap_or(part)
            } else {
                part
            };
            if oversized {
                let bound = limits.characters_per_line.saturating_mul(4).min(data.len());
                let excerpt = String::from_utf8_lossy(&data[..bound])
                    .chars()
                    .take(limits.characters_per_line)
                    .collect();
                page = Buffer::new(number + 1);
                page.large = Some(Oversized {
                    line: number,
                    bytes,
                    excerpt,
                });
                consumed += raw.len();
                if !tail {
                    page.next = (number < total).then(|| number + 1);
                    break;
                }
                continue;
            }
            let text = String::from_utf8_lossy(data.strip_suffix(b"\r").unwrap_or(data));
            if text.len() > limits.bytes {
                return Err(Error::Limit);
            }
            if !page.push(text, limits.bytes, tail) {
                page.next = Some(number);
                break;
            }
            consumed += raw.len();
        }
        if source[..consumed].contains(&0) {
            return Err(Error::Binary);
        }
        Ok(page.finish())
    }
}

struct Buffer<'a> {
    offset: usize,
    rows: VecDeque<Cow<'a, str>>,
    bytes: usize,
    next: Option<usize>,
    large: Option<Oversized>,
}

impl<'a> Buffer<'a> {
    fn new(offset: usize) -> Self {
        Self {
            offset,
            rows: VecDeque::new(),
            bytes: 0,
            next: None,
            large: None,
        }
    }
    fn push(&mut self, text: Cow<'a, str>, limit: usize, tail: bool) -> bool {
        let incoming = self.bytes + text.len() + usize::from(!self.rows.is_empty());
        if !tail && !self.rows.is_empty() && incoming > limit {
            return false;
        }
        self.bytes = incoming;
        self.rows.push_back(text);
        while self.bytes > limit && self.rows.len() > 1 {
            if let Some(removed) = self.rows.pop_front() {
                self.bytes -= removed.len() + 1;
                self.offset += 1;
            }
        }
        self.large = None;
        true
    }
    fn finish(self) -> Text {
        let mut content = String::with_capacity(self.bytes);
        for (index, row) in self.rows.iter().enumerate() {
            if index > 0 {
                content.push('\n');
            }
            content.push_str(row);
        }
        Text {
            offset: self.large.as_ref().map_or(self.offset, |row| row.line),
            line_count: self.rows.len(),
            content,
            next: self.next,
            oversized: self.large,
        }
    }
}
