//! Opaque thread references in MCP responses and message bodies.
//! Resolve only against the authorized snapshot for the current tenant.
//! No prompt, navigation or provider instruction is implied by a reference.
mod markdown;
use super::{Error, HOSTED, LIMIT, Url};
pub use markdown::{Mention, mentions, rewrite};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Thread {
    pub environment: String,
    pub id: String,
}

const V1: &str = "t3-thread://v1/";
const V2: &str = "t3-thread://v2/";

/// Two separate fields for an authorized thread listing. Flatten into a
/// product's response alongside any other approved fields.
#[derive(Serialize)]
pub struct Listing<'a> {
    pub title: &'a str,
    link: String,
}

/// A v1 URI omits the environment. Hosted identifiers are already decoded.
#[derive(Clone, PartialEq, Eq)]
pub struct Link {
    pub environment: Option<String>,
    pub id: String,
    pub hosted: bool,
}

fn identifier(id: &str) -> Result<(), Error> {
    super::identifier(id)?;
    if id.trim() != id || matches!(id, "." | "..") {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn decoded(raw: &str) -> Option<String> {
    if !raw.split('%').skip(1).all(|part| {
        part.as_bytes()
            .get(..2)
            .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
    }) {
        return None;
    }
    let id = percent_decode_str(raw).decode_utf8().ok()?;
    identifier(&id).ok()?;
    Some(id.into_owned())
}

fn segment(s: &str, custom: bool) -> bool {
    let word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'%' | b'-' | b'_');
    s.bytes().next().is_some_and(word)
        && s.bytes().next_back().is_some_and(word)
        && s.bytes()
            .all(|b| word(b) || b == b'.' || (custom && b == b':'))
}

fn origin(base: &str) -> Result<Url, Error> {
    let url = super::parse(base)?;
    if !matches!(url.scheme(), "https" | "http") || url.path() != "/" || url.query().is_some() {
        return Err(Error::Route);
    }
    Ok(url)
}

fn escape(id: &str) -> String {
    const ESCAPES: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC.remove(b'_').remove(b'-');
    utf8_percent_encode(id, ESCAPES).to_string()
}

/// Create a bare v2 URI, or a punctuation-safe HTTPS URL for hosted
/// clients and IDs that prose would truncate. Supply a trusted origin.
///
/// # Errors
/// Rejects an invalid identifier or non-HTTPS sharing origin.
pub fn bare(thread: &Thread, hosted: Option<&str>) -> Result<String, Error> {
    identifier(&thread.environment)?;
    identifier(&thread.id)?;
    if hosted.is_none()
        && segment(&thread.environment, true)
        && thread.id.split('/').all(|part| segment(part, true))
    {
        return Ok(format!("{V2}{}/{}", thread.environment, thread.id));
    }
    let base = origin(hosted.unwrap_or(HOSTED))?;
    if base.scheme() != "https" {
        return Err(Error::Route);
    }
    Ok(format!(
        "{base}threads/{}/{}",
        escape(&thread.environment),
        escape(&thread.id)
    ))
}

impl<'a> Listing<'a> {
    /// Build a thread list projection with a plain title and bare link.
    ///
    /// # Errors
    /// Propagates invalid destinations from [bare].
    pub fn new(thread: &Thread, title: &'a str, hosted: Option<&str>) -> Result<Self, Error> {
        Ok(Self {
            title,
            link: bare(thread, hosted)?,
        })
    }

    #[must_use]
    pub fn link(&self) -> &str {
        &self.link
    }

    /// Render a plain title as a single Markdown label.
    #[must_use]
    pub fn markdown(&self) -> String {
        use std::fmt::Write;
        let mut label = String::new();
        for word in self.title.split_whitespace() {
            if !label.is_empty() {
                label.push(' ');
            }
            for c in word.chars().filter(|c| !c.is_control()) {
                if c.is_ascii_punctuation() {
                    let _ = write!(label, "&#{};", u32::from(c));
                } else {
                    label.push(c);
                }
            }
        }
        if label.is_empty() {
            format!("<{}>", self.link)
        } else {
            format!("[{label}]({})", self.link)
        }
    }
}

fn web(raw: &str, apps: &[&str]) -> Result<Link, Error> {
    if raw.contains(['?', '#', '\\']) || raw.contains(char::is_whitespace) {
        return Err(Error::Route);
    }
    let (_, address) = raw.split_once("://").ok_or(Error::Route)?;
    let (authority, path) = address.split_once('/').ok_or(Error::Route)?;
    if authority.is_empty() || authority.contains(['%', '@']) {
        return Err(Error::Route);
    }
    let url = Url::parse(raw).map_err(|_| Error::Route)?;
    if !matches!(url.scheme(), "https" | "http") {
        return Err(Error::Route);
    }
    let pair = if let Some(path) = raw
        .strip_prefix(HOSTED)
        .and_then(|rest| rest.strip_prefix("/threads/"))
    {
        path
    } else {
        if !apps
            .iter()
            .any(|app| origin(app).is_ok_and(|base| base.origin() == url.origin()))
        {
            return Err(Error::Route);
        }
        if let Some(pair) = path.strip_prefix("threads/") {
            pair
        } else {
            let (first, _) = path.split_once('/').ok_or(Error::Route)?;
            if matches!(
                decoded(first).as_deref(),
                Some(
                    "api"
                        | "assets"
                        | "attachments"
                        | "draft"
                        | "mcp"
                        | "oauth"
                        | "projects"
                        | "settings"
                        | "threads"
                )
            ) {
                return Err(Error::Route);
            }
            path
        }
    };
    let (env, id) = pair.split_once('/').ok_or(Error::Route)?;
    if !segment(env, false) || !segment(id, false) {
        return Err(Error::Route);
    }
    Ok(Link {
        environment: Some(decoded(env).ok_or(Error::Invalid)?),
        id: decoded(id).ok_or(Error::Invalid)?,
        hosted: true,
    })
}

/// Read a complete reference, preserving percent escapes in custom URIs.
/// Explicit app origins also allow their direct environment/thread routes.
/// These opaque IDs are never filesystem paths or raw URL path segments.
///
/// # Errors
/// Rejects foreign destinations, reserved app paths and invalid IDs.
pub fn read(raw: &str, apps: &[&str]) -> Result<Link, Error> {
    if raw.len() > LIMIT || raw.contains(char::is_control) {
        return Err(Error::Invalid);
    }
    let (environment, id) = if let Some(id) = raw.strip_prefix(V1) {
        (None, id)
    } else if let Some(pair) = raw.strip_prefix(V2) {
        let (env, id) = pair.split_once('/').ok_or(Error::Route)?;
        identifier(env)?;
        (Some(env.to_owned()), id)
    } else {
        return web(raw, apps);
    };
    identifier(id)?;
    Ok(Link {
        environment,
        id: id.to_owned(),
        hosted: false,
    })
}

impl Link {
    fn ids(&self) -> impl Iterator<Item = String> {
        let alternate = if !self.hosted && self.id.contains('%') {
            decoded(&self.id)
        } else {
            None
        };
        std::iter::once(self.id.clone()).chain(alternate)
    }

    /// Look up the written form first. Only custom links admit a second
    /// spelling. The message environment supplies the scope for v1.
    pub fn candidates(&self, message_environment: &str) -> impl Iterator<Item = Thread> {
        let environment = self
            .environment
            .as_deref()
            .unwrap_or(message_environment)
            .to_owned();
        self.ids().map(move |id| Thread {
            environment: environment.clone(),
            id,
        })
    }

    /// Prefer the message's environment for v1. Only a unique authorized
    /// match may stand in elsewhere. Never retarget an explicit environment.
    #[must_use]
    pub fn resolve<'a>(
        &self,
        message_environment: &str,
        visible: &'a [Thread],
    ) -> Option<&'a Thread> {
        for candidate in self.candidates(message_environment) {
            if let Some(found) = visible.iter().find(|item| **item == candidate) {
                return Some(found);
            }
        }
        if self.environment.is_none() {
            for id in self.ids() {
                let mut matches = visible.iter().filter(|item| item.id == id);
                if let Some(one) = matches.next() {
                    return matches.next().is_none().then_some(one);
                }
            }
        }
        None
    }
}
