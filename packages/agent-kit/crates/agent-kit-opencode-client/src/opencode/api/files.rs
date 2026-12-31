//! Native location-scoped file operations and conditional read planning.
//! The host authorizes the server, root, resolved path and content. In
//! particular the server permits writes outside the location.
use super::{Error, Location, Request, Response, binary::Upload, paths};
use serde_json::{Value, json};
pub mod ranges;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
}

impl Kind {
    fn wire(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
        }
    }
}

pub struct Entry {
    /// Server-side path. Never resolve against the local client directory.
    pub path: String,
    pub kind: Kind,
}

/// A server watch lasts 24 hours. Repeat Start to renew it. Invalidate all
/// local observations on a location shutdown or dropped event stream.
#[derive(Clone, Copy)]
pub enum Watch {
    Start,
    Stop,
}

impl Location<'_> {
    /// List one directory. The server accepts both absolute and relative
    /// paths. Leaving the path absent selects the bound location.
    ///
    /// # Errors
    /// Rejects replies from a different location and malformed directory entries.
    pub fn list_files(
        &self,
        path: Option<&str>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Entry>, Error> {
        let query = path
            .into_iter()
            .map(|s| ("path".into(), s.into()))
            .collect();
        let request = self.request("GET", "fs.list", &[], query, None)?;
        entries(self.data(send(request)?)?, None)
    }

    /// Preserve the server's recursive search ranking.
    ///
    /// # Errors
    /// Rejects the wrong location, unexpected entry types or malformed replies.
    pub fn find_files(
        &self,
        search: &str,
        kind: Option<Kind>,
        limit: Option<usize>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Entry>, Error> {
        let mut query = vec![("query".into(), search.into())];
        if let Some(filter) = kind {
            query.push(("type".into(), filter.wire().into()));
        }
        if let Some(max) = limit {
            query.push(("limit".into(), max.to_string()));
        }
        let request = self.request("GET", "fs.find", &[], query, None)?;
        let files = entries(self.data(send(request)?)?, kind)?;
        if limit.is_some_and(|max| files.len() > max) {
            return Err(Error::Response);
        }
        Ok(files)
    }

    /// Prepare a byte stream. Attach the reviewed conditional headers and
    /// response limits in the transport. A 200 response carries the entire
    /// file even if a range was requested.
    ///
    /// # Errors
    /// Rejects absolute paths and traversal.
    pub fn read_file(&self, path: &str) -> Result<Request, Error> {
        self.request("GET", "fs.read", &[("*", path)], vec![], None)
    }

    /// Request or retire an individual file watch. File events are hints.
    /// Re-read the file to establish its current content.
    ///
    /// # Errors
    /// Refuses paths outside the relative read syntax and missing acknowledgements.
    pub fn watch_file(
        &self,
        path: &str,
        watch: Watch,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        paths::append(&mut String::new(), "*", path)?;
        let (verb, op) = match watch {
            Watch::Start => ("POST", "experimental.fs.watch"),
            Watch::Stop => ("DELETE", "experimental.fs.unwatch"),
        };
        let request = self.request(verb, op, &[], vec![], Some(json!({"path":path})))?;
        let response = send(request)?;
        self.check()?;
        if response.status != 204 || response.body.is_some() {
            return Err(Error::Response);
        }
        Ok(())
    }

    /// Write raw bytes after explicit authorization of the location, path
    /// and body. The server creates parents and may resolve an absolute path
    /// outside the location. Apply confinement on the server when required.
    ///
    /// # Errors
    /// Refuses denial, incompatible routes and missing or unrelated replies.
    /// A lost reply may follow a successful write. Never replay automatically.
    pub fn write_file(
        &self,
        path: &str,
        bytes: &[u8],
        allow: impl FnOnce(&Self, &str, &[u8]) -> bool,
        send: impl FnOnce(Upload<'_>) -> Result<Response, Error>,
    ) -> Result<String, Error> {
        if path.is_empty() || path.contains('\0') {
            return Err(Error::Parameters);
        }
        self.supports("POST", "experimental.fs.write")?;
        let query = self.query(vec![("path".into(), path.into())])?;
        let request = self
            .api
            .upload("experimental.fs.write", &[], query, bytes)?;
        if !allow(self, path, bytes) {
            return Err(Error::Parameters);
        }
        self.check()?;
        let result = self.data(send(request)?)?;
        result["path"]
            .as_str()
            .filter(|p| !p.is_empty())
            .map(String::from)
            .ok_or(Error::Response)
    }
}

fn entries(data: Value, filter: Option<Kind>) -> Result<Vec<Entry>, Error> {
    let Value::Array(list) = data else {
        return Err(Error::Response);
    };
    list.into_iter()
        .map(|mut entry| {
            let kind = match entry["type"].as_str() {
                Some("file") => Kind::File,
                Some("directory") => Kind::Directory,
                _ => return Err(Error::Response),
            };
            let Some(Value::String(path)) = entry.as_object_mut().and_then(|o| o.remove("path"))
            else {
                return Err(Error::Response);
            };
            if path.is_empty() || filter.is_some_and(|k| k != kind) {
                return Err(Error::Response);
            }
            Ok(Entry { path, kind })
        })
        .collect()
}
