use super::super::segment;
use super::{Api, Error, Request, Response, Value};
use std::collections::BTreeSet;

/// A single video job. Persist the server identity and job ID together.
pub struct Video<'a> {
    api: &'a Api<'a>,
    job: VideoJob,
}

/// State of one server-side job across SDK connections. Save its ID
/// together with the authenticated server identity and account.
pub struct VideoJob {
    id: String,
    state: Value,
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Status {
    Running,
    Completed,
    Failed,
}

impl<'a> Api<'a> {
    /// Create a job exactly once. On response loss, reconcile with the host
    /// before starting another job. The server has no video cancel endpoint.
    ///
    /// # Errors
    /// Refuses an invalid request or missing running job ID.
    pub fn start_video(
        &'a self,
        body: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Video<'a>, Error> {
        let state = self.global("experimental.generate.video.create", &[], Some(body), send)?;
        Ok(Video {
            api: self,
            job: VideoJob::started(state)?,
        })
    }

    /// Recover the current state by ID against the same server.
    ///
    /// # Errors
    /// Rejects mismatched IDs and unknown states.
    pub fn video(
        &'a self,
        id: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Video<'a>, Error> {
        if !segment(id) {
            return Err(Error::Parameters);
        }
        let state = self.global("experimental.generate.video.get", &[("id", id)], None, send)?;
        Ok(Video {
            api: self,
            job: VideoJob::resume(id, state)?,
        })
    }
}

impl VideoJob {
    /// Bind the unwrapped response to `experimental.generate.video.create`.
    ///
    /// # Errors
    /// Refuses a missing ID or a response outside the running state.
    pub fn started(state: Value) -> Result<Self, Error> {
        let id = state["id"]
            .as_str()
            .filter(|s| segment(s))
            .ok_or(Error::Response)?
            .to_owned();
        if state["status"] != "running" {
            return Err(Error::Response);
        }
        Ok(Self { id, state })
    }

    /// Recover from `experimental.generate.video.get` on the same server.
    /// Check blob type, size and ownership before fetching the content.
    ///
    /// # Errors
    /// Rejects an unrelated job, unknown state, malformed failure or
    /// a completed job without a distinct ID for each result.
    pub fn resume(id: &str, state: Value) -> Result<Self, Error> {
        if !segment(id) || state["id"] != id {
            return Err(Error::Response);
        }
        match state["status"].as_str() {
            Some("running") => {}
            Some("error") if state["reason"].is_string() && state["error"].is_string() => {}
            Some("completed") => {
                let blobs = state["blobs"].as_array().ok_or(Error::Response)?;
                let mut ids = BTreeSet::new();
                if blobs.is_empty()
                    || !blobs.iter().all(|blob| {
                        blob["id"]
                            .as_str()
                            .is_some_and(|key| segment(key) && ids.insert(key))
                    })
                {
                    return Err(Error::Response);
                }
            }
            _ => return Err(Error::Response),
        }
        Ok(Self {
            id: id.to_owned(),
            state,
        })
    }

    /// The next SDK read, if still running. Do not resubmit the creation
    /// request if a read fails.
    #[must_use]
    pub fn poll_input(&self) -> Option<Value> {
        (self.status() == Status::Running).then(|| serde_json::json!({"id":self.id}))
    }

    /// Accept a single unwrapped poll result.
    ///
    /// # Errors
    /// A malformed, late or foreign result leaves the saved state intact.
    pub fn refresh(&mut self, state: Value) -> Result<Status, Error> {
        if self.status() != Status::Running {
            return Err(Error::Parameters);
        }
        *self = Self::resume(&self.id, state)?;
        Ok(self.status())
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Includes completed blob metadata or the provider's private error.
    #[must_use]
    pub fn state(&self) -> &Value {
        &self.state
    }

    #[must_use]
    pub fn status(&self) -> Status {
        match self.state["status"].as_str() {
            Some("running") => Status::Running,
            Some("completed") => Status::Completed,
            _ => Status::Failed,
        }
    }
}

impl Video<'_> {
    #[must_use]
    pub fn id(&self) -> &str {
        self.job.id()
    }

    #[must_use]
    pub fn state(&self) -> &Value {
        self.job.state()
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.job.status()
    }

    /// Perform at most one read. Terminal jobs are stable. The caller owns
    /// polling intervals, cancellation and the deadline.
    ///
    /// # Errors
    /// A lost or malformed poll leaves the previous state intact.
    pub fn poll(
        &mut self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Status, Error> {
        if self.status() == Status::Running {
            self.job = self.api.video(self.id(), send)?.job;
        }
        Ok(self.status())
    }
}
