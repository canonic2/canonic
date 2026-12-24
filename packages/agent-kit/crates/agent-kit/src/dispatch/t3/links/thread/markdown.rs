//! Discover text ranges without following links or activating content.
use super::{HOSTED, Link, V1, V2, read, segment};
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use std::ops::Range;

/// Byte offsets include the original Markdown syntax. The label contains
/// untrusted display text, never HTML or a destination to follow.
pub struct Mention {
    pub bytes: Range<usize>,
    pub link: Link,
    pub label: Option<String>,
}

fn begins(before: &str) -> bool {
    let mut chars = before.chars().rev();
    let Some(last) = chars.next() else {
        return true;
    };
    if last == '(' {
        return !chars.next().is_some_and(|c| "]/?#=&\\".contains(c));
    }
    !last.is_ascii_alphanumeric() && !"%/?#=&@+<\\-".contains(last)
}

fn ends(mut rest: &str) -> bool {
    const PUNCTUATION: &str = "?!.,:;*_~'\")";
    while let Some(c) = rest.chars().next() {
        if PUNCTUATION.contains(c) {
            rest = &rest[1..];
        } else if let Some(escaped) = rest.strip_prefix('\\') {
            if !escaped.starts_with(|c: char| PUNCTUATION.contains(c)) {
                return false;
            }
            rest = escaped;
        } else if let Some(entity) = rest.strip_prefix('&') {
            let letters = entity.trim_start_matches(|c: char| c.is_ascii_alphabetic());
            if letters.len() == entity.len() || !letters.starts_with(';') {
                return false;
            }
            rest = &letters[1..];
        } else {
            return !c.is_ascii_alphanumeric() && !"%/#+=@$(-".contains(c);
        }
    }
    true
}

fn bare(text: &str) -> Option<(&str, Link)> {
    let custom = text.starts_with("t3-thread://");
    let path = if custom {
        text.strip_prefix(V1).or_else(|| text.strip_prefix(V2))?
    } else {
        text.strip_prefix(HOSTED)?.strip_prefix("/threads/")?
    };
    let body = path
        .split(|c: char| {
            !(c.is_ascii_alphanumeric() || "_%./-".contains(c) || (custom && c == ':'))
        })
        .next()?
        .trim_end_matches(['.', ':']);
    let rest = &path[body.len()..];
    if !body.split('/').all(|part| segment(part, custom)) || !ends(rest) {
        return None;
    }
    let href = &text[..text.len() - rest.len()];
    Some((href, read(href, &[]).ok()?))
}

fn prose(source: &str, range: Range<usize>, end: usize, out: &mut Vec<Mention>) {
    for (offset, _) in source[range.clone()].match_indices(['t', 'h']) {
        let start = range.start + offset;
        if start >= end || out.last().is_some_and(|span| span.bytes.end > start) {
            continue;
        }
        let text = &source[start..end];
        if begins(&source[..start])
            && let Some((href, link)) = bare(text)
        {
            out.push(Mention {
                bytes: start..start + href.len(),
                link,
                label: None,
            });
        }
    }
}

fn anchor(html: &str) -> Option<bool> {
    let tag = html.strip_prefix('<')?;
    let name = tag
        .trim_start_matches('/')
        .split([' ', '>', '\t', '\n', '\r'])
        .next()?;
    name.eq_ignore_ascii_case("a")
        .then_some(!tag.starts_with('/'))
}

fn append_label(event: Event<'_>, label: &mut Option<String>) {
    let Some(s) = label else { return };
    match event {
        Event::Text(text) | Event::Code(text) => s.push_str(&text),
        Event::SoftBreak | Event::HardBreak => s.push(' '),
        _ => {}
    }
}

/// Locate bare thread URIs and existing thread links once, in source order.
/// Excludes code, math, images and the text of other Markdown and HTML links.
/// For app-specific routes in existing markup, use [read] directly.
#[must_use]
pub fn mentions(source: &str) -> Vec<Mention> {
    let mut out = Vec::new();
    if !source.contains("t3-thread://") && !source.contains(HOSTED) {
        return out;
    }
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_MATH
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_TASKLISTS;
    let mut skip_until = 0;
    let mut limits = Vec::new();
    let mut anchored = false;
    let mut label = None::<Mention>;
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        if range.start < skip_until {
            continue;
        }
        if let Some(item) = &mut label {
            if matches!(event, Event::End(TagEnd::Link)) {
                out.extend(label.take());
            } else {
                append_label(event, &mut item.label);
            }
            continue;
        }
        match event {
            Event::Start(Tag::Link {
                dest_url,
                link_type,
                ..
            }) if !anchored => {
                if let Ok(link) = read(&dest_url, &[]) {
                    label = Some(Mention {
                        bytes: range,
                        link,
                        label: (link_type != LinkType::Autolink).then(String::new),
                    });
                } else {
                    skip_until = range.end;
                }
            }
            Event::Start(Tag::CodeBlock(_) | Tag::Image { .. } | Tag::Link { .. }) => {
                skip_until = range.end;
            }
            Event::Start(Tag::Emphasis) => limits.push(range.end.saturating_sub(1)),
            Event::Start(Tag::Strong) => limits.push(range.end.saturating_sub(2)),
            Event::End(TagEnd::Emphasis | TagEnd::Strong) => {
                limits.pop();
            }
            Event::InlineHtml(value) | Event::Html(value) => {
                if let Some(open) = anchor(&value) {
                    anchored = open;
                }
            }
            Event::Text(_) if !anchored => {
                // Read across underscores inside an ID, but preserve
                // emphasis that surrounds the entire URI.
                let end = limits.last().copied().unwrap_or(source.len());
                prose(source, range, end, &mut out);
            }
            _ => {}
        }
    }
    out
}

/// Replace just the mentions selected by the host. Keep every other byte
/// intact. Return trusted Markdown, or use [`super::Listing::markdown`] for
/// plain titles. Missing threads can be rendered with a local placeholder.
#[must_use]
pub fn rewrite(source: &str, mut render: impl FnMut(&Mention) -> Option<String>) -> String {
    let mut output = String::new();
    let mut previous = 0;
    for item in mentions(source) {
        if let Some(replacement) = render(&item) {
            output.push_str(&source[previous..item.bytes.start]);
            output.push_str(&replacement);
            previous = item.bytes.end;
        }
    }
    output.push_str(&source[previous..]);
    output
}
