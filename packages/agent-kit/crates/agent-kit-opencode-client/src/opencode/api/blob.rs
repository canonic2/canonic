//! Stored attachments belong to a server. A session label does not give
//! them the lifetime or access controls of that session. Check both.
use super::{Api, Error, Request, Response, binary::Upload};
use serde_json::Value;

pub struct Blob<'a> {
    api: &'a Api<'a>,
    record: Record,
}

/// An SDK or HTTP attachment record. Keep it bound to the approved
/// server and account. A session label is not proof of access.
pub struct Record {
    id: String,
    metadata: Value,
}

fn valid_id(id: &str) -> bool {
    let Some(suffix) = id.strip_prefix("blob_") else {
        return false;
    };
    suffix.len() == 26
        && suffix.bytes().enumerate().all(|(i, b)| {
            if i < 12 {
                b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
            } else {
                b.is_ascii_alphanumeric()
            }
        })
}

impl Record {
    /// Check an unwrapped upload receipt against the original byte count
    /// and session label, without retaining a copy of the private payload.
    ///
    /// # Errors
    /// Rejects malformed records, incorrect byte counts and different labels.
    pub fn uploaded(metadata: Value, bytes: usize, session: Option<&str>) -> Result<Self, Error> {
        let record = Self::checked(metadata, None)?;
        record.check_upload(bytes, session)?;
        Ok(record)
    }

    fn check_upload(&self, bytes: usize, session: Option<&str>) -> Result<(), Error> {
        if self.metadata["bytes"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            != Some(bytes)
            || self.metadata["sessionID"].as_str() != session
        {
            return Err(Error::Response);
        }
        Ok(())
    }

    /// Check an unwrapped result of a metadata lookup.
    ///
    /// # Errors
    /// Refuses a malformed record or another attachment ID.
    pub fn bind(expected: &str, metadata: Value) -> Result<Self, Error> {
        Self::checked(metadata, Some(expected))
    }

    fn checked(metadata: Value, expected: Option<&str>) -> Result<Self, Error> {
        let id = metadata["id"]
            .as_str()
            .filter(|s| valid_id(s))
            .ok_or(Error::Response)?;
        if expected.is_some_and(|v| v != id)
            || metadata
                .get("sessionID")
                .is_some_and(|s| s.as_str().is_none_or(|id| !super::segment(id)))
            || metadata.get("name").is_some_and(|name| !name.is_string())
            || metadata.get("metadata").is_some_and(|v| !v.is_object())
            || !metadata["bytes"].is_u64()
            || !metadata["mime"].is_string()
            || !matches!(
                metadata["type"].as_str(),
                Some("file" | "image" | "audio" | "video")
            )
        {
            return Err(Error::Response);
        }
        Ok(Self {
            id: id.to_owned(),
            metadata,
        })
    }

    #[must_use]
    pub fn info(&self) -> &Value {
        &self.metadata
    }

    /// Arguments for an SDK metadata read, download or approved removal.
    #[must_use]
    pub fn key(&self) -> Value {
        serde_json::json!({"blobID":self.id})
    }

    /// Bind a name or metadata patch to the current record.
    ///
    /// # Errors
    /// Rejects invalid name and metadata values, metadata larger than
    /// 100 KiB as JSON and other fields, including a second attachment ID.
    pub fn edit(&self, mut body: Value) -> Result<Value, Error> {
        Self::validate_patch(&body)?;
        body["blobID"] = self.id.clone().into();
        Ok(body)
    }

    fn validate_patch(body: &Value) -> Result<(), Error> {
        let patch = body.as_object().ok_or(Error::Parameters)?;
        if patch
            .keys()
            .any(|s| !matches!(s.as_str(), "name" | "metadata"))
            || patch.get("name").is_some_and(|name| !name.is_string())
            || patch.get("metadata").is_some_and(|v| {
                !v.is_object() || serde_json::to_vec(v).map_or(true, |data| data.len() > 100 * 1024)
            })
        {
            return Err(Error::Parameters);
        }
        Ok(())
    }

    /// Accept the metadata returned by the SDK after an edit.
    ///
    /// # Errors
    /// A changed ID, owner label or content property keeps the original
    /// record intact. Read the server state again before deciding to retry.
    pub fn refresh(&mut self, metadata: Value) -> Result<(), Error> {
        let next = Self::bind(&self.id, metadata)?;
        for key in ["sessionID", "bytes", "type", "mime", "size", "durationMs"] {
            if self.metadata[key] != next.metadata[key] {
                return Err(Error::Response);
            }
        }
        self.metadata = next.metadata;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    Deleted,
    Referenced,
}

impl<'a> Api<'a> {
    /// Store raw bytes, optionally labeled with a session and display name.
    /// Inspect the returned media type and dimensions before using the content.
    ///
    /// # Errors
    /// Fails on malformed responses, unrelated labels or a byte count mismatch.
    /// Reconcile an uncertain write before trying another upload.
    pub fn store_blob(
        &'a self,
        bytes: &[u8],
        name: Option<&str>,
        session: Option<&str>,
        send: impl FnOnce(Upload<'_>) -> Result<Response, Error>,
    ) -> Result<Blob<'a>, Error> {
        let mut query = vec![];
        if let Some(name) = name {
            query.push(("name".into(), name.into()));
        }
        if let Some(id) = session {
            query.push(("sessionID".into(), id.into()));
        }
        let upload = self.upload("experimental.blob.create", &[], query, bytes)?;
        if upload.request.method != "POST" {
            return Err(Error::Catalog);
        }
        let blob = Blob::confirmed(self, send(upload)?, None)?;
        blob.record.check_upload(bytes.len(), session)?;
        Ok(blob)
    }

    /// Fetch current metadata without reading attachment bytes.
    ///
    /// # Errors
    /// Rejects unrelated IDs or unexpected responses.
    pub fn blob(
        &'a self,
        id: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Blob<'a>, Error> {
        if !valid_id(id) {
            return Err(Error::Parameters);
        }
        let request = self.prepare("experimental.blob.get", &[("blobID", id)], vec![], None)?;
        if request.method != "GET" {
            return Err(Error::Catalog);
        }
        Blob::confirmed(self, send(request)?, Some(id))
    }
}

impl<'a> Blob<'a> {
    fn confirmed(
        api: &'a Api<'a>,
        response: Response,
        expected: Option<&str>,
    ) -> Result<Self, Error> {
        let mut reply = response.json()?;
        Self::from_info(api, reply["data"].take(), expected)
    }

    fn from_info(api: &'a Api<'a>, metadata: Value, expected: Option<&str>) -> Result<Self, Error> {
        Ok(Self {
            api,
            record: Record::checked(metadata, expected)?,
        })
    }

    #[must_use]
    pub fn info(&self) -> &Value {
        self.record.info()
    }

    fn request(&self, name: &str, verb: &str, body: Option<Value>) -> Result<Request, Error> {
        let request = self
            .api
            .prepare(name, &[("blobID", &self.record.id)], vec![], body)?;
        if request.method != verb {
            return Err(Error::Catalog);
        }
        Ok(request)
    }

    /// Prepare a raw content request. Add range and caching headers at the transport.
    ///
    /// # Errors
    /// Rejects an absent or incompatible content route.
    pub fn content(&self) -> Result<Request, Error> {
        self.request("experimental.blob.content", "GET", None)
    }

    /// Replace the display name or metadata. Omitted properties stay unchanged.
    ///
    /// # Errors
    /// Rejects modifications to content properties. On failure retain the
    /// previous snapshot and reconcile with a fresh metadata read.
    pub fn update(
        &mut self,
        body: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        Record::validate_patch(&body)?;
        let request = self.request("experimental.blob.update", "PATCH", Some(body))?;
        let mut reply = send(request)?.json()?;
        self.record.refresh(reply["data"].take())
    }

    /// Delete an authorized blob. A referenced blob is never force-deleted.
    ///
    /// # Errors
    /// Unconfirmed writes require reconciliation.
    pub fn remove(
        self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Removal, Error> {
        let request = self.request("experimental.blob.remove", "DELETE", None)?;
        let response = send(request)?;
        match response.status {
            204 if response.body.is_none() => Ok(Removal::Deleted),
            409 => Ok(Removal::Referenced),
            _ => Err(Error::Response),
        }
    }
}

/// Filtered, bounded metadata traversal. A server cursor carries the original
/// filters. Check every page against them before handing content to a caller.
pub struct List<'a> {
    api: &'a Api<'a>,
    pages: super::Pages,
    session: Option<String>,
    mime: Option<String>,
    limit: usize,
    done: bool,
}

impl<'a> List<'a> {
    /// Fetch at most the supplied number of pages, in server order.
    ///
    /// # Errors
    /// Requires nonzero page and entry limits and a matching listing route.
    pub fn new(
        api: &'a Api<'a>,
        session: Option<&str>,
        mime: Option<&str>,
        limit: usize,
        pages: usize,
    ) -> Result<Self, Error> {
        if limit == 0 {
            return Err(Error::Parameters);
        }
        let mut query = vec![("limit".into(), limit.to_string())];
        if let Some(id) = session {
            query.push(("sessionID".into(), id.into()));
        }
        if let Some(prefix) = mime {
            query.push(("mime".into(), prefix.into()));
        }
        let pages = super::Pages::new(
            api,
            "experimental.blob.list",
            &[],
            query,
            super::Direction::Next,
            pages,
        )?;
        Ok(Self {
            api,
            pages,
            session: session.map(String::from),
            mime: mime.map(String::from),
            limit,
            done: false,
        })
    }

    /// Fetch one page. Each returned handle can prepare a separate content read.
    ///
    /// # Errors
    /// A bad continuation, transport failure or mismatched entry ends this traversal.
    pub fn next(
        &mut self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<Vec<Blob<'a>>>, Error> {
        if self.done {
            return Ok(None);
        }
        self.done = true;
        let Some(page) = self.pages.next(send)? else {
            return Ok(None);
        };
        if page.len() > self.limit {
            return Err(Error::Response);
        }
        let mut handles = Vec::with_capacity(page.len());
        for entry in page {
            let blob = Blob::from_info(self.api, entry, None)?;
            if self
                .session
                .as_ref()
                .is_some_and(|id| blob.info()["sessionID"].as_str() != Some(id.as_str()))
                || self.mime.as_ref().is_some_and(|prefix| {
                    blob.info()["mime"]
                        .as_str()
                        .is_none_or(|mime| !mime.starts_with(prefix.as_str()))
                })
            {
                return Err(Error::Response);
            }
            handles.push(blob);
        }
        self.done = false;
        Ok(Some(handles))
    }
}
