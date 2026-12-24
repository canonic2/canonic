//! Bind SDK requests to the observed process. Scope every local call
//! to the same current directory and every persistent call to the same
//! server instance. Discard handles after losing track of either.
use super::{Error, Snapshot, Value, identity};
use serde_json::json;

/// A reviewed local or session-owned terminal, without a socket ticket.
pub struct Record {
    info: Value,
}

fn valid_size(size: &Value) -> bool {
    ["rows", "cols"].iter().all(|k| {
        size[*k]
            .as_u64()
            .is_some_and(|n| (1..=9_007_199_254_740_991).contains(&n))
    })
}

impl Record {
    /// Check an unwrapped terminal record. Use `None` for a local PTY
    /// and the expected owning session for a persistent one.
    ///
    /// # Errors
    /// Rejects another owner, malformed ID or missing process identity.
    pub fn bind(session: Option<&str>, info: Value) -> Result<Self, Error> {
        let id = identity(&info)?;
        if !id.starts_with("pty")
            || !super::super::segment(id)
            || info["pid"].as_u64().is_none()
            || !info["command"].is_string()
            || !info["cwd"].is_string()
            || !info["title"].is_string()
            || info["args"]
                .as_array()
                .is_none_or(|args| args.iter().any(|v| !v.is_string()))
            || !matches!(info["status"].as_str(), Some("running" | "exited"))
            || match session {
                Some(s) => {
                    !s.starts_with("ses") || info["sessionID"] != s || !valid_size(&info["size"])
                }
                None => info.get("sessionID").is_some(),
            }
        {
            return Err(Error::Response);
        }
        Ok(Self { info })
    }

    #[must_use]
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// Input for a lookup or an authorized checkpoint read.
    #[must_use]
    pub fn key(&self) -> Value {
        json!({"ptyID":self.info["id"]})
    }

    fn check(&self, latest: &Value) -> Result<(), Error> {
        for key in ["id", "sessionID", "command", "args", "cwd", "pid"] {
            if self.info.get(key) != latest.get(key) {
                return Err(Error::Response);
            }
        }
        Ok(())
    }

    /// Bind a title or size change to the process seen in a fresh
    /// lookup. The caller owns control of the terminal attachment.
    ///
    /// # Errors
    /// Refuses conflicting fields, invalid dimensions or a stale review.
    pub fn edit(&self, latest: &Value, mut patch: Value) -> Result<Value, Error> {
        self.review(latest)?;
        let persistent = self.info.get("sessionID").is_some();
        let fields = patch.as_object().ok_or(Error::Parameters)?;
        if !fields.contains_key("size") && !fields.contains_key("title") {
            return Err(Error::Parameters);
        }
        for (key, value) in fields {
            let ok = match key.as_str() {
                "title" => value.is_string() || (persistent && value.is_null()),
                "attachmentID" => persistent && value.as_str().is_some_and(|s| !s.is_empty()),
                "size" => valid_size(value),
                _ => false,
            };
            if !ok {
                return Err(Error::Parameters);
            }
        }
        patch["ptyID"] = self.info["id"].clone();
        Ok(patch)
    }

    fn review(&self, latest: &Value) -> Result<(), Error> {
        self.check(latest)?;
        for key in ["status", "title", "size", "userTitle"] {
            if self.info.get(key) != latest.get(key) {
                return Err(Error::Response);
            }
        }
        Ok(())
    }

    /// Confirm an approved removal against the latest lookup. Authorize
    /// interruption separately and reconcile the inventory after dispatch.
    ///
    /// # Errors
    /// Refuses a changed process, title, status, size or owner.
    pub fn removal(self, latest: &Value) -> Result<Value, Error> {
        self.review(latest)?;
        Ok(self.key())
    }

    /// Install a fresh read or update result for this process.
    ///
    /// # Errors
    /// Keeps the previous record on malformed or mismatched input.
    pub fn refresh(&mut self, info: Value) -> Result<(), Error> {
        self.check(&info)?;
        *self = Self::bind(self.info["sessionID"].as_str(), info)?;
        Ok(())
    }

    /// Decode a persistent terminal snapshot and update the record once.
    /// Bound the encoded reply in the host before decoding.
    ///
    /// # Errors
    /// Refuses local terminals, replaced processes and invalid checkpoints.
    pub fn snapshot(&mut self, result: Value, max_bytes: usize) -> Result<Snapshot, Error> {
        if self.info.get("sessionID").is_none() {
            return Err(Error::Parameters);
        }
        self.check(&result["info"])?;
        let (info, snapshot) = Snapshot::decode(result, max_bytes)?;
        self.refresh(info)?;
        Ok(snapshot)
    }
}
