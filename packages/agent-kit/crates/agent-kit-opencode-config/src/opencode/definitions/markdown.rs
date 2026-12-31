//! Read agent and command Markdown with optional frontmatter repair.
//! Never change policy or publish a repaired document implicitly.
use super::{Invalid, Value, frontmatter};
use std::borrow::Cow;

/// A private source for the host to review before calling
/// [`super::Catalog::markdown`] or [`crate::opencode::config::Layer::markdown`].
pub struct Document<'a> {
    pub fields: Value,
    pub body: &'a str,
    pub source: Cow<'a, str>,
}

impl<'a> Document<'a> {
    /// Try the original YAML first. If it fails, protect unquoted text
    /// that starts with an indicator, follows an inline collection or
    /// contains a colon followed by whitespace. Return the original body.
    ///
    /// # Errors
    /// Reject oversized input, malformed metadata and unclosed constructs.
    pub fn parse(text: &'a str) -> Result<Self, Invalid> {
        if text.len() as u64 > crate::storage::LIMIT {
            return Err(Invalid);
        }
        if let Ok((fields, body)) = frontmatter(text) {
            if !fields.is_object() {
                return Err(Invalid);
            }
            return Ok(Self {
                fields,
                body,
                source: Cow::Borrowed(text),
            });
        }
        let (header, body) = super::sections(text)?;
        let mut source = String::from("---\n");
        let mut flow = Flow::default();
        for line in header.lines() {
            if let Some((key, value)) = repair(line, &mut flow)? {
                source.push_str(key);
                source.push_str(": ");
                source.push_str(&serde_json::to_string(value).map_err(|_| Invalid)?);
            } else {
                source.push_str(line);
            }
            source.push('\n');
        }
        source.push_str("---\n");
        source.push_str(body);
        if source.len() as u64 > crate::storage::LIMIT {
            return Err(Invalid);
        }
        let (fields, remaining) = frontmatter(&source)?;
        if !fields.is_object() || remaining != body {
            return Err(Invalid);
        }
        Ok(Self {
            fields,
            body,
            source: Cow::Owned(source),
        })
    }
}

fn repair<'a>(line: &'a str, flow: &mut Flow) -> Result<Option<(&'a str, &'a str)>, Invalid> {
    if !flow.ends.is_empty() {
        flow.scan(line)?;
        return Ok(None);
    }
    let Some((key, value)) = line.split_once(':') else {
        return Ok(None);
    };
    let key = key.trim_end();
    if !key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        return Ok(None);
    }
    let value = value.trim();
    if value.is_empty() || value.starts_with(['\'', '"']) {
        return Ok(None);
    }
    let protect = if value.starts_with(['[', '{']) {
        flow.scan(value)?
    } else {
        serde_saphyr::from_str::<Value>(line).is_err()
    };
    Ok(protect.then_some((key, value)))
}

// Track multiline collections without interpreting keys inside them.
// Only a completed collection followed by prose triggers repair.
#[derive(Default)]
struct Flow {
    ends: Vec<char>,
    quote: Option<char>,
}

impl Flow {
    fn scan(&mut self, line: &str) -> Result<bool, Invalid> {
        let mut chars = line.chars().peekable();
        let mut previous = ' ';
        while let Some(ch) = chars.next() {
            if let Some(quote) = self.quote {
                if (quote == '"' && ch == '\\')
                    || (ch == '\'' && quote == ch && chars.peek() == Some(&ch))
                {
                    chars.next();
                } else if ch == quote {
                    self.quote = None;
                }
            } else {
                match ch {
                    '#' if previous.is_whitespace() => break,
                    '\'' | '"' if previous.is_whitespace() || "[{,:".contains(previous) => {
                        self.quote = Some(ch);
                    }
                    '[' => self.ends.push(']'),
                    '{' => self.ends.push('}'),
                    ']' | '}' => {
                        if self.ends.pop() != Some(ch) {
                            return Err(Invalid);
                        }
                        if self.ends.is_empty() {
                            return Ok(chars
                                .find(|c| !c.is_whitespace())
                                .is_some_and(|c| c != '#'));
                        }
                    }
                    _ => {}
                }
            }
            previous = ch;
        }
        Ok(false)
    }
}
