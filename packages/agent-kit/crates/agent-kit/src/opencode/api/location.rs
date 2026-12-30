//! Bind requests to the actual location returned by the server. A location
//! does not imply authorization, a sandbox or permission to access the project.
use super::{Api, Error, Request, Response};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn workspace_id(value: &str) -> bool {
    value.strip_prefix("wrk_").is_some_and(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    })
}

/// One resolved server location. Invalidate on shutdown, a lost event stream,
/// a credential change, or a global reload. Clones share invalidation.
#[derive(Clone)]
pub struct Location<'a> {
    pub(super) api: &'a Api<'a>,
    directory: Arc<str>,
    project: Arc<Value>,
    generation: usize,
    current: Arc<AtomicBool>,
}

/// Check a private `debug.location.list` result. This lists loaded
/// services on one server. It does not grant access to their directories.
///
/// # Errors
/// Rejects absent, duplicate or malformed directory names.
pub fn loaded_directories(data: &Value) -> Result<Vec<String>, Error> {
    let mut seen = std::collections::BTreeSet::new();
    data.as_array()
        .ok_or(Error::Response)?
        .iter()
        .map(|item| {
            let path = directory_of(item)?;
            if path.contains('\0') || !seen.insert(path) {
                return Err(Error::Response);
            }
            Ok(path.to_owned())
        })
        .collect()
}

impl<'a> Api<'a> {
    /// Retire every location resolved through this catalog, including any
    /// in-flight discovery. Use one catalog per authenticated server.
    pub fn invalidate_locations(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Reserve a persistent server working directory for a projectless
    /// session. The application decides when to use or clean up this path.
    ///
    /// # Errors
    /// Rejects a missing directory. Reconcile a lost response before retrying.
    pub fn scratch_directory(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<String, Error> {
        let request = self.prepare("experimental.location.scratch", &[], vec![], None)?;
        if request.method != "POST" {
            return Err(Error::Catalog);
        }
        directory_of(&send(request)?.json()?).map(String::from)
    }

    /// Read loaded directory names from an authorized diagnostic endpoint.
    ///
    /// # Errors
    /// Rejects malformed entries and failed responses.
    pub fn loaded_directories(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<String>, Error> {
        let request = self.prepare("debug.location.list", &[], vec![], None)?;
        if request.method != "GET" {
            return Err(Error::Catalog);
        }
        let response = send(request)?;
        if response.status != 200 {
            return Err(Error::Response);
        }
        loaded_directories(&response.body.ok_or(Error::Response)?)
    }

    /// Resolve the selected directory or the server's default. Check the
    /// project identity and actual directory before admitting further work.
    ///
    /// # Errors
    /// Refuses missing identities, an empty directory or incompatible routes.
    pub fn location(
        &'a self,
        directory: Option<&str>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Location<'a>, Error> {
        if directory.is_some_and(str::is_empty) {
            return Err(Error::Parameters);
        }
        let query = directory
            .into_iter()
            .map(|s| ("location[directory]".into(), s.into()))
            .collect();
        let request = self.prepare("location.get", &[], query, None)?;
        if request.method != "GET" {
            return Err(Error::Catalog);
        }
        let generation = self.generation.load(Ordering::Acquire);
        let mut raw = send(request)?.json()?;
        if self.generation.load(Ordering::Acquire) != generation {
            return Err(Error::Transport);
        }
        let project = raw["project"].take();
        let actual = directory_of(&raw)?;
        if ["id", "directory", "canonical"]
            .iter()
            .any(|&k| project[k].as_str().is_none_or(str::is_empty))
        {
            return Err(Error::Response);
        }
        Ok(Location {
            api: self,
            generation,
            directory: Arc::from(actual),
            project: Arc::new(project),
            current: Arc::new(AtomicBool::new(true)),
        })
    }

    /// Prepare a server-wide configuration reload. It cancels pending forms
    /// and permissions across all locations. Invalidate local handles before
    /// dispatch and rediscover each location after the operation settles.
    ///
    /// # Errors
    /// Fails if the selected server lacks the global reload operation.
    pub fn reload_locations(&self) -> Result<Request, Error> {
        let request = self.prepare("location.reload", &[], vec![], None)?;
        if request.method != "POST" {
            return Err(Error::Catalog);
        }
        Ok(request)
    }
}

fn directory_of(value: &Value) -> Result<&str, Error> {
    value["directory"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Response)
}

impl Location<'_> {
    /// Eviction can cancel work. Retire every local copy before sending to
    /// the authorized diagnostics endpoint, including on a lost response.
    ///
    /// # Errors
    /// Rejects stale handles and failed acknowledgements.
    pub fn evict(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let request = self.request("DELETE", "debug.location.evict", &[], vec![], None)?;
        self.invalidate();
        let reply = send(request)?;
        if reply.status != 204 || reply.body.is_some() {
            return Err(Error::Response);
        }
        Ok(())
    }

    #[must_use]
    pub fn directory(&self) -> &str {
        &self.directory
    }

    #[must_use]
    pub fn project(&self) -> &Value {
        &self.project
    }

    pub fn invalidate(&self) {
        self.current.store(false, Ordering::Release);
    }

    /// Retire all copies on shutdown. A shutdown without a directory is
    /// conservatively treated as a global reload.
    pub fn observe(&self, event: &super::events::Event) {
        if event.kind() == "location.shutdown"
            && event.directory().is_none_or(|d| d == self.directory())
        {
            self.invalidate();
        }
    }

    pub(super) fn check(&self) -> Result<(), Error> {
        if self.current.load(Ordering::Acquire)
            && self.api.generation.load(Ordering::Acquire) == self.generation
        {
            Ok(())
        } else {
            Err(Error::Transport)
        }
    }

    pub(super) fn query(
        &self,
        mut query: Vec<(String, String)>,
    ) -> Result<Vec<(String, String)>, Error> {
        self.check()?;
        if query
            .iter()
            .any(|(key, _)| key == "location" || key.starts_with("location["))
        {
            return Err(Error::Parameters);
        }
        query.push(("location[directory]".into(), self.directory().into()));
        Ok(query)
    }

    /// Prepare a location-scoped operation, binding the directory explicitly.
    /// Only routes declaring the location parameter can use this interface.
    ///
    /// # Errors
    /// Refuses stale locations, global routes, duplicate locations and mismatched verbs.
    pub fn request(
        &self,
        verb: &str,
        operation: &str,
        ids: &[(&str, &str)],
        query: Vec<(String, String)>,
        body: Option<Value>,
    ) -> Result<Request, Error> {
        self.supports(verb, operation)?;
        self.api.prepare(operation, ids, self.query(query)?, body)
    }

    pub(super) fn supports(&self, verb: &str, operation: &str) -> Result<(), Error> {
        let op = self.api.operations.get(operation).ok_or(Error::Operation)?;
        if op.method != verb
            || !op.definition["parameters"]
                .as_array()
                .is_some_and(|params| {
                    params.iter().any(|p| {
                        p["in"] == "query"
                            && (p["name"] == "location" || p["name"] == "location[directory]")
                    })
                })
        {
            return Err(Error::Catalog);
        }
        self.check()
    }

    /// Accept a scoped response envelope only for the bound directory.
    ///
    /// # Errors
    /// Missing data, a retired handle or a different location rejects the response.
    pub fn data(&self, response: Response) -> Result<Value, Error> {
        self.check()?;
        let mut envelope = response.json()?;
        if envelope["location"]["directory"] != self.directory() {
            return Err(Error::Response);
        }
        envelope
            .as_object_mut()
            .and_then(|o| o.remove("data"))
            .ok_or(Error::Response)
    }
}
