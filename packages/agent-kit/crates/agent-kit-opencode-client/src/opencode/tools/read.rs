//! Bounded model input from an authorized snapshot. The caller owns path
//! resolution, access checks, media processing and the model's context budget.
use super::Error;
use std::fmt::Write;

pub mod native;

#[derive(Clone, Copy)]
pub struct Limits {
    pub lines: usize,
    pub bytes: usize,
    pub characters_per_line: usize,
    pub media_bytes: usize,
}

pub struct Page {
    /// Display text with one-based numbers. Includes the cost of numbering.
    pub text: String,
    /// First unreturned line. Shortened lines count as returned.
    pub next: Option<usize>,
    /// Absolute line numbers of shortened entries, for host disclosure.
    pub shortened: Vec<usize>,
}

pub enum Content<'a> {
    Text(Page),
    Media { mime: &'static str, bytes: &'a [u8] },
}

impl Limits {
    #[must_use]
    pub const fn opencode() -> Self {
        Self {
            lines: 2000,
            bytes: 50 * 1024,
            characters_per_line: 2000,
            media_bytes: 20 * 1024 * 1024,
        }
    }

    /// Classify an already bounded, authorized file. A media signature only
    /// selects a decoder. Validate untrusted media before use.
    ///
    /// # Errors
    /// Rejects unknown binaries, invalid pages and oversized attachments.
    pub fn read<'a>(
        &self,
        source: &'a [u8],
        offset: usize,
        limit: usize,
    ) -> Result<Content<'a>, Error> {
        if offset == 0 || limit == 0 {
            return Err(Error::Input);
        }
        if let Some(mime) = media(source) {
            if source.len() > self.media_bytes {
                return Err(Error::Limit);
            }
            return Ok(Content::Media {
                mime,
                bytes: source,
            });
        }
        if source.contains(&0) {
            return Err(Error::Binary);
        }
        let text = std::str::from_utf8(source).map_err(|_| Error::Binary)?;
        self.page(text.lines(), offset, limit).map(Content::Text)
    }

    /// Page a stream of text lines or names from a nonrecursive listing.
    /// The host chooses the visible names and ordering.
    ///
    /// # Errors
    /// Rejects zero limits, non-line entries and a page too small for any row.
    pub fn page<'a>(
        &self,
        lines: impl IntoIterator<Item = &'a str>,
        offset: usize,
        limit: usize,
    ) -> Result<Page, Error> {
        let count = limit.min(self.lines);
        if count == 0 || offset == 0 || self.characters_per_line == 0 || self.bytes == 0 {
            return Err(Error::Input);
        }
        let mut page = Page {
            text: String::new(),
            next: None,
            shortened: Vec::new(),
        };
        for (index, line) in lines.into_iter().skip(offset - 1).enumerate() {
            let number = offset.checked_add(index).ok_or(Error::Limit)?;
            if index >= count {
                page.next = Some(number);
                break;
            }
            if line.contains(['\n', '\0']) {
                return Err(Error::Input);
            }
            let short = line
                .char_indices()
                .nth(self.characters_per_line)
                .map(|(byte, _)| byte);
            let visible = &line[..short.unwrap_or(line.len())];
            let previous = page.text.len();
            if visible.len() <= self.bytes - previous {
                writeln!(page.text, "{number}\t{visible}").map_err(|_| Error::Limit)?;
                if page.text.len() <= self.bytes {
                    if short.is_some() {
                        page.shortened.push(number);
                    }
                    continue;
                }
                page.text.truncate(previous);
            }
            if previous == 0 {
                return Err(Error::Limit);
            }
            page.next = Some(number);
            break;
        }
        Ok(page)
    }
}

pub(in crate::opencode) fn media(bytes: &[u8]) -> Option<&'static str> {
    // The read tool's native contract is narrower than attachment admission.
    crate::opencode::media::detect(bytes).filter(|kind| {
        matches!(
            *kind,
            "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "application/pdf"
        )
    })
}
