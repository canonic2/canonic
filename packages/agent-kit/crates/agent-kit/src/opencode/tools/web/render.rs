use super::{Error, Format, Instant, Limits, Read, Url, check_time, check_url};
use html5gum::{Token, Tokenizer};
use std::borrow::Cow;

fn textual(content_type: &str) -> Result<bool, Error> {
    let mut parts = content_type.split(';').map(str::trim);
    let mime = parts.next().ok_or(Error::Binary)?.to_ascii_lowercase();
    let application = mime.starts_with("application/")
        && (matches!(
            mime.as_str(),
            "application/json" | "application/xml" | "application/javascript"
        ) || mime.ends_with("+json")
            || mime.ends_with("+xml"));
    if !mime.starts_with("text/") && !application {
        return Err(Error::Binary);
    }
    for part in parts {
        if let Some((name, value)) = part.split_once('=')
            && name.trim().eq_ignore_ascii_case("charset")
            && !matches!(
                value.trim().trim_matches('"').to_ascii_lowercase().as_str(),
                "utf-8" | "utf8" | "us-ascii"
            )
        {
            return Err(Error::Binary);
        }
    }
    Ok(matches!(
        mime.as_str(),
        "text/html" | "application/xhtml+xml"
    ))
}

pub(super) fn read(
    url: &Url,
    format: Format,
    mime: &str,
    mut body: impl Read,
    limits: &Limits,
    deadline: Instant,
) -> Result<String, Error> {
    let html = textual(mime)?;
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        check_time(deadline)?;
        let remaining = limits.bytes - bytes.len();
        let amount = remaining.saturating_add(1).min(chunk.len());
        let read = body
            .read(&mut chunk[..amount])
            .map_err(|_| Error::Backend)?;
        if read == 0 {
            break;
        }
        if read > remaining {
            return Err(Error::Limit);
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    if bytes.contains(&0) {
        return Err(Error::Binary);
    }
    let input = String::from_utf8(bytes).map_err(|_| Error::Binary)?;
    if html && format != Format::Html {
        render(
            &input,
            url,
            format == Format::Markdown,
            limits.converted,
            deadline,
        )
    } else if input.len() <= limits.converted {
        Ok(input)
    } else {
        Err(Error::Limit)
    }
}

struct Writer {
    output: String,
    remaining: usize,
    space: bool,
    markdown: bool,
    pre: bool,
    link: Option<String>,
}

impl Writer {
    fn push(&mut self, text: &str) -> Result<(), Error> {
        self.remaining = self.remaining.checked_sub(text.len()).ok_or(Error::Limit)?;
        self.output.push_str(text);
        Ok(())
    }

    fn line(&mut self) -> Result<(), Error> {
        self.space = false;
        if !self.output.is_empty() && !self.output.ends_with('\n') {
            self.push("\n")?;
        }
        Ok(())
    }

    fn word(&mut self, value: &str) -> Result<(), Error> {
        if self.space && !self.output.is_empty() && !self.output.ends_with(['\n', ' ']) {
            self.push(" ")?;
        }
        self.space = false;
        self.push(value)
    }

    fn text(&mut self, text: &str) -> Result<(), Error> {
        if self.pre {
            return self.push(text);
        }
        for part in text.split_inclusive(char::is_whitespace) {
            let value = part.trim_end();
            if !value.is_empty() {
                self.word(value)?;
            }
            if value.len() != part.len() {
                self.space = true;
            }
        }
        Ok(())
    }

    fn tag(&mut self, name: &str, start: bool, href: Option<&str>, url: &Url) -> Result<(), Error> {
        if name == "pre" {
            self.line()?;
            self.pre = start;
            if self.markdown {
                self.push("```\n")?;
            }
            return Ok(());
        }
        if matches!(
            name,
            "p" | "div"
                | "li"
                | "br"
                | "hr"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "article"
                | "section"
                | "tr"
                | "blockquote"
                | "header"
                | "footer"
                | "main"
        ) {
            self.line()?;
        }
        if matches!(name, "td" | "th") {
            self.space = true;
        }
        if self.pre || !self.markdown {
            return Ok(());
        }
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if start => {
                self.push(&"#".repeat(usize::from(name.as_bytes()[1] - b'0')))?;
                self.push(" ")?;
            }
            "li" if start => self.push("- ")?,
            "blockquote" if start => self.push("> ")?,
            "b" | "strong" => self.word("**")?,
            "i" | "em" => self.word("*")?,
            "code" => self.word("`")?,
            "a" if start => {
                self.link = href
                    .and_then(|s| url.join(s).ok())
                    .and_then(|u| check_url(u).ok())
                    .map(String::from);
                if self.link.is_some() {
                    self.word("[")?;
                }
            }
            "a" => {
                if let Some(target) = self.link.take() {
                    self.push("](<")?;
                    self.push(&target)?;
                    self.push(">)")?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn utf8(bytes: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

fn render(
    input: &str,
    url: &Url,
    markdown: bool,
    limit: usize,
    deadline: Instant,
) -> Result<String, Error> {
    let mut writer = Writer {
        output: String::new(),
        remaining: limit,
        space: false,
        markdown,
        pre: false,
        link: None,
    };
    let mut hidden = None;
    for token in Tokenizer::new(input) {
        check_time(deadline)?;
        match token.map_err(|_| Error::Backend)? {
            Token::StartTag(tag) if hidden.is_none() => {
                let name = utf8(&tag.name);
                if matches!(
                    name.as_ref(),
                    "script" | "style" | "head" | "noscript" | "template"
                ) {
                    hidden = Some(name.into_owned());
                    continue;
                }
                let href = tag
                    .attributes
                    .iter()
                    .find_map(|(key, value)| (&key[..] == b"href").then(|| utf8(value)));
                writer.tag(&name, true, href.as_deref(), url)?;
            }
            Token::EndTag(tag) => {
                let name = utf8(&tag.name);
                if hidden.as_deref() == Some(name.as_ref()) {
                    hidden = None;
                } else if hidden.is_none() {
                    writer.tag(&name, false, None, url)?;
                }
            }
            Token::String(s) if hidden.is_none() => writer.text(&utf8(&s))?,
            _ => {}
        }
    }
    Ok(writer.output.trim().to_owned())
}
