//! The local API surface of `OpenCode` 2.7. Each row describes one
//! resource, including its allowed methods. A trailing star covers
//! descendants. A colon segment binds exactly one nonempty identifier.
use super::Error;
use url::Url;

const READ: &[&str] = &["GET"];
const WRITE: &[&str] = &["POST"];
const ALL: &[&str] = &["GET", "POST", "PATCH", "PUT", "DELETE"];

/// Paths accepted by the local adapter. These are eligibility rules,
/// never permission grants. A final slash-star requires a child path.
pub const ROUTES: &[(&str, &[&str])] = &[
    ("/api/agent*", READ),
    ("/api/command", READ),
    ("/api/form", READ),
    ("/api/info", READ),
    ("/api/location*", ALL),
    ("/api/mcp", READ),
    ("/api/mcp/resource", READ),
    ("/api/model*", READ),
    ("/api/permission/request", READ),
    ("/api/plugin", READ),
    ("/api/plugin/check", WRITE),
    ("/api/project*", ALL),
    ("/api/provider*", READ),
    ("/api/reference", READ),
    ("/api/skill", READ),
    ("/api/vcs*", ALL),
    ("/api/worktree*", ALL),
    ("/api/experimental/automation*", ALL),
    ("/api/experimental/blob*", ALL),
    ("/api/experimental/generate/*", ALL),
    ("/api/experimental/job", READ),
    ("/api/experimental/job/:id/cancel", WRITE),
    ("/api/experimental/mcp/:server/connect", WRITE),
    ("/api/experimental/mcp/:server/disconnect", WRITE),
    ("/api/experimental/session/:sessionID/wait", WRITE),
    ("/api/experimental/usage/limits", READ),
    ("/api/session", &["GET", "POST"]),
    ("/api/session/active", READ),
    ("/api/session/:sessionID", &["GET", "PATCH", "DELETE"]),
    ("/api/session/:sessionID/agent", WRITE),
    ("/api/session/:sessionID/command", WRITE),
    ("/api/session/:sessionID/compact", WRITE),
    ("/api/session/:sessionID/context", READ),
    ("/api/session/:sessionID/diff", READ),
    ("/api/session/:sessionID/fork", WRITE),
    ("/api/session/:sessionID/form*", READ),
    ("/api/session/:sessionID/form/:formID/reply", WRITE),
    ("/api/session/:sessionID/generate", WRITE),
    ("/api/session/:sessionID/inbox*", ALL),
    ("/api/session/:sessionID/interrupt", WRITE),
    ("/api/session/:sessionID/message*", READ),
    ("/api/session/:sessionID/model", WRITE),
    ("/api/session/:sessionID/permission*", READ),
    ("/api/session/:sessionID/prompt", WRITE),
    ("/api/session/:sessionID/synthetic", WRITE),
];

fn matches(pattern: &str, path: &str) -> bool {
    let mut parts = path.split('/');
    let base = pattern.trim_end_matches('*').trim_end_matches('/');
    for component in base.split('/') {
        let Some(actual) = parts.next() else {
            return false;
        };
        let same = if component.starts_with(':') {
            !actual.is_empty()
        } else {
            component == actual
        };
        if !same {
            return false;
        }
    }
    let child = parts.next().is_some();
    if child {
        pattern.ends_with('*')
    } else {
        !pattern.ends_with("/*")
    }
}

pub(super) fn permission(method: &str, path: &str) -> Result<String, Error> {
    let (pattern, _) = ROUTES
        .iter()
        .find(|(pattern, methods)| methods.contains(&method) && matches(pattern, path))
        .ok_or(Error::Target)?;
    let mut save = method.to_owned();
    save.push(' ');
    for component in pattern.split('/').skip(1) {
        save.push('/');
        save.push_str(if component.starts_with(':') {
            "*"
        } else {
            component
        });
    }
    Ok(save)
}

fn canonical(path: &str) -> Result<String, Error> {
    if !path.contains('%') {
        return Ok(path.to_owned());
    }
    percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .map_err(|_| Error::Input)?;
    let mut result = String::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            result.push(char::from(byte));
            continue;
        }
        let pair = [
            bytes.next().ok_or(Error::Input)?,
            bytes.next().ok_or(Error::Input)?,
        ];
        let hex = std::str::from_utf8(&pair).map_err(|_| Error::Input)?;
        if !pair.iter().all(u8::is_ascii_hexdigit) {
            return Err(Error::Input);
        }
        let decoded = u8::from_str_radix(hex, 16).map_err(|_| Error::Input)?;
        if decoded.is_ascii_alphanumeric() || b"-._~".contains(&decoded) {
            return Err(Error::Input);
        }
        if b"!$&'()*+,:=@[]|".contains(&decoded) {
            result.push(char::from(decoded));
        } else {
            result.push('%');
            result.push_str(&hex.to_ascii_uppercase());
        }
    }
    Ok(result)
}

pub(super) fn url(raw: &str) -> Result<Url, Error> {
    let path = raw
        .strip_prefix("opencode://")
        .filter(|s| s.starts_with('/'))
        .ok_or(Error::Input)?;
    let raw_path = path.split(['?', '#']).next().ok_or(Error::Input)?;
    if raw_path.contains([';', '\\']) || path.chars().any(char::is_control) {
        return Err(Error::Input);
    }
    let mut url = Url::parse(&format!("http://opencode.local{path}")).map_err(|_| Error::Input)?;
    url.set_fragment(None);
    let path = url.path();
    if !path.starts_with("/api/") || path.contains("//") || path.ends_with('/') {
        return Err(Error::Input);
    }
    url.set_path(&canonical(path)?);
    Ok(url)
}
