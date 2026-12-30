use super::{Api, BTreeSet, Error, Request, Response, Value, bind, exchange, json, name_allowed};
use percent_encoding::percent_decode_str;

/// Multi-read, single-path authorization returned by one trusted server.
/// Send only to the issuer, without credentials. Recheck expiration before
/// every range request. A password change can revoke this ticket sooner.
pub struct FileTicket {
    path: String,
    ticket: Option<String>,
    expires: Option<u64>,
    route: String,
}

fn validate(path: &str) -> Result<(), Error> {
    let (machine, local) = path.split_once(':').ok_or(Error::Parameters)?;
    let workspace = crate::opencode::api::location::workspace_id(machine);
    if !workspace && !name_allowed(machine) {
        return Err(Error::Parameters);
    }
    let tail = if local == "~" {
        ""
    } else if let Some(tail) = local.strip_prefix("~/").or_else(|| local.strip_prefix('/')) {
        tail
    } else if !workspace
        && local
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
        && local.get(1..3) == Some(":/")
    {
        &local[3..]
    } else {
        return Err(Error::Parameters);
    };
    if local.chars().any(char::is_control)
        || local.contains('\\')
        || tail
            .trim_end_matches('/')
            .split('/')
            .any(|p| matches!(p, "." | ".."))
        || local.contains("//")
    {
        return Err(Error::Parameters);
    }
    Ok(())
}

fn query(path: &str) -> Vec<(String, String)> {
    vec![("path".into(), path.into())]
}

fn decode(s: &str) -> Result<String, Error> {
    for (pos, _) in s.match_indices('%') {
        if s.get(pos + 1..pos + 3)
            .is_none_or(|v| !v.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(Error::Response);
        }
    }
    let encoded = s.replace('+', " ");
    percent_decode_str(&encoded)
        .decode_utf8()
        .map(std::borrow::Cow::into_owned)
        .map_err(|_| Error::Response)
}

/// One host-reviewed machine or workspace path on an authenticated server.
/// Keep the original spelling for file grants. Directory entries use the
/// absolute path the server reports.
pub struct RemotePath {
    path: String,
    directory: String,
}

impl RemotePath {
    /// Supply a trusted, fully qualified home for a home-relative listing,
    /// e.g. `gpu:/home/demo` for `gpu:~/out`. Review both paths before any
    /// I/O. Without a known home, absolute children cannot be confirmed.
    ///
    /// # Errors
    /// Rejects malformed paths, mismatched homes or denied access.
    pub fn review(
        path: &str,
        home: Option<&str>,
        approve: impl FnOnce(&str, &str) -> bool,
    ) -> Result<Self, Error> {
        validate(path)?;
        let directory = if let Some(home) = home {
            validate(home)?;
            let (name, relative) = path.split_once(":~").ok_or(Error::Parameters)?;
            let (owner, base) = home.split_once(':').ok_or(Error::Parameters)?;
            if owner != name || base.starts_with('~') {
                return Err(Error::Parameters);
            }
            if relative.is_empty() {
                home.to_owned()
            } else {
                format!("{}{relative}", home.trim_end_matches('/'))
            }
        } else {
            path.to_owned()
        };
        if !approve(path, &directory) {
            return Err(Error::Parameters);
        }
        Ok(Self {
            path: path.into(),
            directory,
        })
    }

    /// SDK input for a directory listing, authenticated read or file ticket.
    #[must_use]
    pub fn input(&self) -> Value {
        json!({"path":self.path})
    }

    /// Verify an unwrapped SDK ticket response against the native read
    /// endpoint and original path. Keep the reply private.
    ///
    /// # Errors
    /// Rejects a changed endpoint, path, or ambiguous query.
    pub fn ticket(&self, reply: &Value) -> Result<FileTicket, Error> {
        FileTicket::parse(
            "/api/experimental/machine/file/read".into(),
            &self.path,
            reply,
        )
    }

    /// Validate a directory listing from the same account and server.
    /// Review each child separately before opening it.
    ///
    /// # Errors
    /// Rejects unknown entry types, duplicates and non-children.
    pub fn entries(&self, data: Value) -> Result<Vec<Value>, Error> {
        let Value::Array(rows) = data else {
            return Err(Error::Response);
        };
        let prefix = format!("{}/", self.directory.trim_end_matches('/'));
        let mut seen = BTreeSet::new();
        for row in &rows {
            let child = row["path"].as_str().ok_or(Error::Response)?;
            validate(child).map_err(|_| Error::Response)?;
            let name = child.strip_prefix(&prefix).ok_or(Error::Response)?;
            if name.is_empty()
                || name.contains('/')
                || !seen.insert(name)
                || !matches!(row["type"].as_str(), Some("file" | "directory"))
            {
                return Err(Error::Response);
            }
        }
        Ok(rows)
    }

    /// List this directory with the selected HTTP catalog.
    ///
    /// # Errors
    /// Propagates transport, catalog and entry validation failures.
    pub fn list(
        &self,
        api: &Api<'_>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Value>, Error> {
        let op = "experimental.machine.file.list";
        let request = bind(api, op, "GET", &[], query(&self.path), None)?;
        self.entries(exchange(api, op, request, send)?)
    }
}

impl FileTicket {
    fn parse(endpoint: String, path: &str, reply: &Value) -> Result<Self, Error> {
        let (route, params) = reply["url"]
            .as_str()
            .and_then(|s| s.split_once('?'))
            .ok_or(Error::Response)?;
        if route != endpoint || params.contains('#') {
            return Err(Error::Response);
        }
        let mut seen = false;
        let mut ticket = None;
        for pair in params.split('&') {
            let (key, value) = pair.split_once('=').ok_or(Error::Response)?;
            let value = decode(value)?;
            match key {
                "path" if !seen && value == path => seen = true,
                "ticket"
                    if ticket.is_none()
                        && !value.is_empty()
                        && !value.chars().any(char::is_control) =>
                {
                    ticket = Some(value);
                }
                _ => return Err(Error::Response),
            }
        }
        let expires = reply
            .get("expires")
            .map(|n| {
                n.as_u64()
                    .filter(|&end| end <= 9_007_199_254_740_991)
                    .ok_or(Error::Response)
            })
            .transpose()?;
        if !seen || ticket.is_some() != expires.is_some() {
            return Err(Error::Response);
        }
        Ok(Self {
            path: path.into(),
            ticket,
            expires,
            route: endpoint,
        })
    }

    /// Private SDK input for a read on the issuing server. Use Unix
    /// milliseconds and a transport without credentials or redirects.
    ///
    /// # Errors
    /// Refuses expired grants.
    pub fn input(&self, now: u64) -> Result<Value, Error> {
        self.check(now)?;
        let mut input = json!({"path":self.path});
        if let Some(ticket) = &self.ticket {
            input["ticket"] = json!(ticket);
        }
        Ok(input)
    }

    fn check(&self, now: u64) -> Result<(), Error> {
        if self.expires.is_some_and(|end| now >= end) {
            return Err(Error::Parameters);
        }
        Ok(())
    }

    /// Bind a fresh read for the original path. Apply host deadlines and
    /// validators separately. The timestamp is in Unix milliseconds.
    ///
    /// # Errors
    /// Refuses expired tickets.
    pub fn read(&self, now: u64) -> Result<Request, Error> {
        self.check(now)?;
        let mut params = query(&self.path);
        if let Some(value) = &self.ticket {
            params.push(("ticket".into(), value.clone()));
        }
        Ok(Request {
            method: "GET",
            path: self.route.clone(),
            query: params,
            body: None,
        })
    }
}

impl Api<'_> {
    /// Prepare an authenticated binary read. Review the fully qualified
    /// machine or workspace path first. A read can wake a workspace.
    ///
    /// # Errors
    /// Rejects relative paths and unsupported catalogs.
    pub fn machine_read(&self, path: &str) -> Result<Request, Error> {
        validate(path)?;
        bind(
            self,
            "experimental.machine.file.read",
            "GET",
            &[],
            query(path),
            None,
        )
    }

    /// Obtain an exact-path read grant using an authenticated request.
    ///
    /// # Errors
    /// Rejects a changed path, origin, endpoint or ambiguous query.
    pub fn machine_ticket(
        &self,
        path: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<FileTicket, Error> {
        let read = self.machine_read(path)?;
        let op = "experimental.machine.file.ticket";
        let request = bind(self, op, "POST", &[], query(path), None)?;
        FileTicket::parse(read.path, path, &exchange(self, op, request, send)?)
    }

    /// List a paired directory. Check every returned entry is a distinct
    /// direct child. Resolve symlinks and authorize opens on the worker.
    ///
    /// # Errors
    /// Rejects another machine, unrelated descendants and malformed results.
    pub fn machine_directory(
        &self,
        path: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Value>, Error> {
        RemotePath::review(path, None, |_, _| true)?.list(self, send)
    }
}
