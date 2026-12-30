//! Opt-in local Code Mode requests. These use a separate host callback,
//! never the web transport. All paths are relative to the host's own API.
use super::{Cancel, Check, Error, Instant, Reply, Resource, Value, json};
use std::{collections::BTreeMap, path::Path};
mod routes;
pub use routes::ROUTES;

/// A validated local request. Treat the entire request as private.
pub struct Request {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Option<String>,
    directories: Vec<String>,
    resource: String,
    pattern: String,
    redirect_error: bool,
}

/// A bounded text reply with only headers safe to disclose to the script.
pub struct Response {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

pub trait Api {
    /// Resolve each absolute path in the target environment, including
    /// symlinks. Authorize external access before allowing the API call.
    fn directory(&mut self, path: &Path) -> bool;
    /// Apply the active role and product policy to the entire request.
    /// Use [`Request::check`] for the resource and suggested pattern.
    fn approve(&mut self, request: &Request) -> bool;
    /// Handle the exact approved path and query on the bound instance.
    /// Supply any implicit working directory from trusted host state.
    /// Never follow redirects. Honor cancellation and bound the reply.
    ///
    /// # Errors
    /// Report an indeterminate outcome without replaying the request.
    fn dispatch(
        &mut self,
        request: &Request,
        deadline: Instant,
        cancel: &Cancel,
    ) -> Result<Response, Error>;
}

pub(super) fn headers(value: &Value) -> Result<BTreeMap<String, String>, Error> {
    let mut items = BTreeMap::new();
    let mut insert = |name: &str, value: &Value| -> Result<(), Error> {
        let name = name.to_ascii_lowercase();
        let value = value.as_str().ok_or(Error::Input)?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || value.contains(['\r', '\n', '\0'])
        {
            return Err(Error::Input);
        }
        if matches!(
            name.as_str(),
            "authorization"
                | "cookie"
                | "origin"
                | "host"
                | "proxy-authorization"
                | "content-length"
                | "transfer-encoding"
        ) {
            return Ok(());
        }
        if items.insert(name, value.trim().to_owned()).is_some() {
            return Err(Error::Input);
        }
        Ok(())
    };
    match value {
        Value::Null => {}
        Value::Object(map) => {
            for (key, val) in map {
                insert(key, val)?;
            }
        }
        Value::Array(entries) => {
            for entry in entries {
                let [key, val] = entry.as_array().ok_or(Error::Input)?.as_slice() else {
                    return Err(Error::Input);
                };
                insert(key.as_str().ok_or(Error::Input)?, val)?;
            }
        }
        _ => return Err(Error::Input),
    }
    Ok(items)
}

fn single(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

// Re-encode inspected documents so dispatch and review cannot disagree
// about duplicate keys, whitespace or a leading byte order mark.
fn inspect(method: &str, path: &str, body: &mut String) -> Result<Option<String>, Error> {
    let session = (method == "POST" && path == "/api/session")
        || (method == "PATCH" && single(path, "/api/session/"));
    let pointer = if session {
        "/location/directory"
    } else if matches!(method, "POST" | "DELETE") && path == "/api/worktree" {
        "/directory"
    } else if method == "PATCH" && single(path, "/api/project/") {
        "/canonical"
    } else {
        return Ok(None);
    };
    let json: Value = serde_json::from_str(body.strip_prefix('\u{feff}').unwrap_or(body))
        .map_err(|_| Error::Input)?;
    if !json.is_object() {
        return Err(Error::Input);
    }
    if session && json.get("permissions").is_some() {
        return Err(Error::Target);
    }
    let dir = json
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::to_owned);
    *body = json.to_string();
    Ok(dir)
}

fn option<'a>(init: &'a Value, key: &str, default: &'a str) -> Result<&'a str, Error> {
    match init.get(key) {
        None => Ok(default),
        Some(v) => v.as_str().ok_or(Error::Input),
    }
}

impl Request {
    /// Prepare an `opencode:///api/...` fetch with a JSON options object.
    /// Supports text bodies and string headers. No implicit I/O.
    ///
    /// # Errors
    /// Rejects unsupported routes, malformed requests, session permission
    /// changes, auth tokens and relative directories.
    pub fn prepare(raw: &str, init: &Value) -> Result<Self, Error> {
        if !init.is_object() {
            return Err(Error::Input);
        }
        let url = routes::url(raw)?;
        let method = option(init, "method", "GET")?.to_ascii_uppercase();
        let pattern = routes::permission(&method, url.path())?;
        let mut headers = headers(&init["headers"])?;
        let mut directories = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut add = |dir: String| -> Result<(), Error> {
            if dir.is_empty() {
                return Ok(());
            }
            if dir.contains('\0') || !Path::new(&dir).is_absolute() {
                return Err(Error::Input);
            }
            if seen.insert(dir.clone()) {
                directories.push(dir);
            }
            Ok(())
        };
        for (name, value) in url.query_pairs() {
            match name.as_ref() {
                "auth_token" => return Err(Error::Target),
                "location[directory]" => add(value.into_owned())?,
                _ => {}
            }
        }
        if let Some(value) = headers.get("x-opencode-directory") {
            add(percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .map_err(|_| Error::Input)?
                .into_owned())?;
        }
        let body = if method == "GET" || init["body"].is_null() {
            None
        } else {
            let mut text = init["body"].as_str().ok_or(Error::Input)?.to_owned();
            headers
                .entry("content-type".into())
                .or_insert_with(|| "application/json".into());
            if let Some(dir) = inspect(&method, url.path(), &mut text)? {
                add(dir)?;
            }
            Some(text)
        };
        let redirect_error = match option(init, "redirect", "follow")? {
            "error" => true,
            "manual" | "follow" => false,
            _ => return Err(Error::Input),
        };
        let resource = format!("{method} {}", url.path());
        Ok(Self {
            method,
            resource,
            pattern,
            headers,
            body,
            directories,
            redirect_error,
            target: url[url::Position::BeforePath..].to_owned(),
        })
    }

    #[must_use]
    pub fn method(&self) -> &str {
        &self.method
    }
    /// Path and query with no authority or fragment.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }
    #[must_use]
    pub fn headers(&self) -> &BTreeMap<String, String> {
        &self.headers
    }
    #[must_use]
    pub fn body(&self) -> Option<&str> {
        self.body.as_deref()
    }
    #[must_use]
    pub fn directories(&self) -> &[String] {
        &self.directories
    }
    #[must_use]
    pub fn check(&self) -> Check<'_> {
        Check {
            action: "opencode_api",
            resource: Resource::Literal(&self.resource),
            remember: Some(&self.pattern),
        }
    }

    /// Authorize all directories and the concrete operation before dispatch.
    /// A refusal or disallowed redirect produces a failed fetch reply.
    ///
    /// # Errors
    /// Reports interrupted work and invalid or indeterminate responses.
    pub fn send(
        &self,
        api: &mut dyn Api,
        deadline: Instant,
        cancel: &Cancel,
    ) -> Result<Reply, Error> {
        let active = || {
            if cancel.stopped() || Instant::now() >= deadline {
                Err(Error::Limit)
            } else {
                Ok(())
            }
        };
        for dir in &self.directories {
            active()?;
            if !api.directory(Path::new(dir)) {
                return Ok(Reply::Failed);
            }
        }
        active()?;
        if !api.approve(self) {
            return Ok(Reply::Failed);
        }
        active()?;
        let response = api.dispatch(self, deadline, cancel)?;
        active()?;
        if !(100..600).contains(&response.status) {
            return Err(Error::Backend);
        }
        let mut headers = BTreeMap::new();
        for (key, value) in response.headers {
            headers.insert(key.to_ascii_lowercase(), value);
        }
        if self.redirect_error
            && matches!(response.status, 301 | 302 | 303 | 307 | 308)
            && headers.contains_key("location")
        {
            return Ok(Reply::Failed);
        }
        Ok(Reply::Value(
            json!({"url":format!("opencode://{}",self.target),"status":response.status,"headers":headers,"body":response.body}),
        ))
    }
}
