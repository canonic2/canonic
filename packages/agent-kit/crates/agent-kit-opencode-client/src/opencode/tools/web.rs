//! Bounded, text-only retrieval over an application-controlled HTTP client.
//! The transport must disable automatic redirects and ambient credentials,
//! approve the resolved address at connection time, honor the deadline and
//! bound decompression. Returned text is untrusted, including raw HTML.
use super::Error;
use crate::opencode::{approval::Check, definitions::Resource};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::Read,
    time::{Duration, Instant},
};
use url::Url;

mod render;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Markdown,
    Text,
    Html,
}

/// A model-selected target bound to a particular output format and timeout.
pub struct Fetch {
    url: Url,
    site: Option<String>,
    format: Format,
    timeout: Duration,
}

pub struct Limits {
    pub redirects: usize,
    /// Maximum body size after HTTP content decoding.
    pub bytes: usize,
    /// Maximum converted UTF-8 size, including expanded links.
    pub converted: usize,
    /// Maximum prefix to show in the model's immediate context.
    pub preview: usize,
}

/// One transport operation. The host pins the peer address and TLS identity,
/// and applies any stricter network and time limits.
pub struct Hop<'a> {
    pub url: &'a str,
    pub deadline: Instant,
    pub bytes: usize,
}

pub enum Reply<R> {
    Redirect {
        status: u16,
        location: String,
    },
    Content {
        status: u16,
        content_type: String,
        body: R,
    },
}

pub struct Document {
    pub url: String,
    pub content_type: String,
    pub status: u16,
    pub format: Format,
    /// UTF-8 prefix. A shortened result always has a retained document.
    pub text: String,
    pub retained: Option<String>,
}

fn check_url(mut target: Url) -> Result<Url, Error> {
    if !matches!(target.scheme(), "https" | "http")
        || target.host().is_none()
        || !target.username().is_empty()
        || target.password().is_some()
    {
        return Err(Error::Input);
    }
    target.set_fragment(None);
    Ok(target)
}

fn clean(text: &str) -> bool {
    !text.is_empty()
        && text.trim() == text
        && !text.contains('\\')
        && !text.chars().any(char::is_control)
}

fn check_time(deadline: Instant) -> Result<(), Error> {
    if Instant::now() >= deadline {
        return Err(Error::Limit);
    }
    Ok(())
}

fn site(url: &Url) -> Option<String> {
    let origin = url.origin().ascii_serialization();
    (!origin.contains(['*', '?'])).then(|| format!("{origin}/*"))
}

fn permission<'a>(url: &'a Url, proposal: Option<&'a str>) -> Check<'a> {
    Check {
        action: "webfetch",
        resource: Resource::Literal(url.as_str()),
        remember: proposal,
    }
}

impl Fetch {
    /// Select the exact format and time budget. A host can construct a
    /// request without adopting the model-facing preset.
    ///
    /// # Errors
    /// Refuses credentials, unsupported schemes, empty targets and zero time.
    pub fn new(url: &str, format: Format, timeout: Duration) -> Result<Self, Error> {
        if timeout.is_zero() || !clean(url) {
            return Err(Error::Input);
        }
        let url = check_url(Url::parse(url).map_err(|_| Error::Input)?)?;
        Ok(Self {
            site: site(&url),
            url,
            format,
            timeout,
        })
    }

    #[must_use]
    pub fn schema() -> Value {
        json!({"type":"object","required":["url"],"additionalProperties":false,"properties":{
            "url":{"type":"string","minLength":1},
            "format":{"type":"string","enum":["markdown","text","html"]},
            "timeout":{"type":"integer","minimum":1,"maximum":120}
        }})
    }

    /// Apply the optional `OpenCode` tool conventions. The application chooses
    /// the timeout when no value is supplied. The preset caps it at 120 seconds.
    ///
    /// # Errors
    /// Rejects invalid fields, URL, format or timeout.
    pub fn opencode(input: &Value, default_seconds: u64) -> Result<Self, Error> {
        let fields = input.as_object().ok_or(Error::Input)?;
        if fields
            .keys()
            .any(|k| !matches!(k.as_str(), "url" | "format" | "timeout"))
        {
            return Err(Error::Input);
        }
        let format = match input.get("format").map(Value::as_str) {
            None | Some(Some("markdown")) => Format::Markdown,
            Some(Some("html")) => Format::Html,
            Some(Some("text")) => Format::Text,
            _ => return Err(Error::Input),
        };
        let seconds = match input.get("timeout") {
            None => default_seconds,
            Some(value) => value.as_u64().ok_or(Error::Input)?,
        };
        if seconds > 120 {
            return Err(Error::Input);
        }
        Self::new(
            input["url"].as_str().ok_or(Error::Input)?,
            format,
            Duration::from_secs(seconds),
        )
    }

    #[must_use]
    pub fn check(&self) -> Check<'_> {
        permission(&self.url, self.site.as_deref())
    }

    /// Reauthorize every canonical redirect destination. No body is read
    /// until the status and media type are accepted. Private storage receives
    /// the complete converted text before a shortened result can be returned.
    ///
    /// # Errors
    /// Rejects failed requests, denied destinations, loops, nontext bodies,
    /// invalid encodings, exhausted budgets and failed retention.
    pub fn run<R: Read>(
        self,
        limits: &Limits,
        mut approve: impl FnMut(Check<'_>) -> bool,
        mut send: impl FnMut(Hop<'_>) -> Result<Reply<R>, Error>,
        retain: impl FnOnce(&str, &str) -> Result<String, Error>,
    ) -> Result<Document, Error> {
        let deadline = Instant::now()
            .checked_add(self.timeout)
            .ok_or(Error::Limit)?;
        let mut url = self.url;
        let mut seen = BTreeSet::new();
        loop {
            check_time(deadline)?;
            if seen.len() > limits.redirects || !seen.insert(url.clone()) {
                return Err(Error::Limit);
            }
            let proposal = site(&url);
            if !approve(permission(&url, proposal.as_deref())) {
                return Err(Error::Target);
            }
            check_time(deadline)?;
            let reply = send(Hop {
                url: url.as_str(),
                deadline,
                bytes: limits.bytes,
            })?;
            check_time(deadline)?;
            match reply {
                Reply::Redirect { status, location } => {
                    if !matches!(status, 301 | 302 | 303 | 307 | 308) || !clean(&location) {
                        return Err(Error::Backend);
                    }
                    url = check_url(url.join(&location).map_err(|_| Error::Input)?)?;
                }
                Reply::Content {
                    status,
                    content_type,
                    body,
                } => {
                    if !(200..300).contains(&status) || status == 206 {
                        return Err(Error::Backend);
                    }
                    let text =
                        render::read(&url, self.format, &content_type, body, limits, deadline)?;
                    check_time(deadline)?;
                    let mut document = Document {
                        url: url.into(),
                        content_type,
                        status,
                        format: self.format,
                        text,
                        retained: None,
                    };
                    if document.text.len() > limits.preview {
                        let key = retain(&document.url, &document.text)?;
                        if key.trim().is_empty() {
                            return Err(Error::Backend);
                        }
                        document.retained = Some(key);
                        document
                            .text
                            .truncate(document.text.floor_char_boundary(limits.preview));
                    }
                    check_time(deadline)?;
                    return Ok(document);
                }
            }
        }
    }
}
