//! Durable execution. Only small receipts enter the workflow log.
use super::{Error, Kind, Path, Plan, Request, Response, Role, Value, json};
use crate::{
    dispatch::workflow::{
        Definition, Kind as StepKind, Outcome, Run, Status, Step, Store, Trigger,
    },
    opencode::api::generate::{self, Task},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

/// Aggregate reference limit and maximum decoded output, both in bytes.
#[derive(Clone, Copy)]
pub struct Limits {
    pub references: usize,
    pub output: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Enqueue,
    Submit,
    Publish,
    Notify,
}

/// A verified identity, never a model-supplied path. Check media formats,
/// byte counts and digests again before exposing content.
pub enum Artifact<'a> {
    Image {
        token: &'a str,
        sha256: &'a str,
        mime: &'a str,
        bytes: usize,
    },
    Video {
        blob: &'a str,
        mime: &'a str,
        bytes: usize,
    },
}

/// Bind one private store to a single server and account context. Each
/// effect gets a durable operation ID. Make downstream writes idempotent
/// or reconcile them explicitly before settling an interrupted claim.
pub trait Host {
    /// Review the complete record, account, prompt and permission checks.
    /// Revalidate current path identities and provider policy at each stage.
    fn approve(&mut self, plan: &Plan<'_>, stage: Stage) -> bool;
    /// Read at most the requested bytes from an approved reference.
    ///
    /// # Errors
    /// Reject drift, unsupported media, overlong reads and IO failures.
    fn read(&mut self, path: &Path, limit: usize) -> Result<(String, Vec<u8>), Error>;
    /// Enforce the origin, actual global account binding and byte limits.
    ///
    /// # Errors
    /// Reject cancellation, transport failure and account changes.
    fn send(&mut self, operation: &str, request: Request) -> Result<Response, Error>;
    /// Return a durable private storage token for an image.
    ///
    /// # Errors
    /// Reject an invalid image or storage failure.
    fn retain(&mut self, operation: &str, mime: &str, bytes: &[u8]) -> Result<String, Error>;
    /// Verify and write the content to the exact destination. Retrieve
    /// video blobs only from the authenticated server.
    ///
    /// # Errors
    /// Reject missing or changed data, path drift and publication failure.
    fn publish(
        &mut self,
        operation: &str,
        path: &Path,
        artifact: Artifact<'_>,
    ) -> Result<(), Error>;
    /// Deliver the result to the originating session. An absent path
    /// reports a terminal video failure without the provider's raw error.
    ///
    /// # Errors
    /// Propagate uncertain delivery for explicit reconciliation.
    fn notify(&mut self, operation: &str, session: &str, path: Option<&Path>) -> Result<(), Error>;
}

fn mime_type(value: &str, kind: &str) -> bool {
    value.split_once('/').is_some_and(|(major, sub)| {
        major == kind
            && !sub.is_empty()
            && sub
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".+-".contains(&c))
    })
}

fn bytes(value: &Value, limit: usize) -> Result<usize, Error> {
    value["bytes"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0 && *n <= limit)
        .ok_or(Error::Response)
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, Error> {
    value[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
        .ok_or(Error::Response)
}

fn definition() -> Definition {
    let steps = ["submit", "publish", "notify"].map(|name| Step {
        name: name.into(),
        kind: StepKind::Code,
        arguments: Value::Null,
    });
    Definition {
        name: "opencode.media".into(),
        version: "1".into(),
        steps: steps.into(),
    }
}

impl Plan<'_> {
    /// Create or reopen the same job by an application-assigned tool call
    /// key. Return the receipt immediately and drive it in a host worker.
    ///
    /// # Errors
    /// Refuses unavailable scopes, denied admission and conflicting reuse.
    pub fn enqueue(&self, store: &Store, key: &str, host: &mut impl Host) -> Result<Run, Error> {
        self.authorize(host, Stage::Enqueue)?;
        store
            .start(definition(), key, Trigger::Manual, self.record.clone(), 0)
            .map_err(|_| Error::Parameters)
    }

    fn authorize(&self, host: &mut impl Host, stage: Stage) -> Result<(), Error> {
        self.location.check()?;
        if !host.approve(self, stage) {
            return Err(Error::Parameters);
        }
        self.location.check()
    }

    fn body(&self, mut remaining: usize, host: &mut impl Host) -> Result<Value, Error> {
        let mut body = self.record["body"].clone();
        for source in &self.sources {
            let (mime, data) = host.read(&source.path, remaining)?;
            if data.is_empty() || !mime_type(&mime, "image") {
                return Err(Error::Parameters);
            }
            remaining = remaining.checked_sub(data.len()).ok_or(Error::Parameters)?;
            let file = json!({"mime":mime,"data":STANDARD.encode(data)});
            let key = source.role.field();
            match source.role {
                Role::Image | Role::Reference => {
                    if body.get(key).is_none() {
                        body[key] = json!([]);
                    }
                    body[key]
                        .as_array_mut()
                        .ok_or(Error::Parameters)?
                        .push(file);
                }
                Role::Start | Role::End => body[key] = file,
            }
        }
        Ok(body)
    }

    fn submit(
        &self,
        operation: &str,
        body: Value,
        limit: usize,
        host: &mut impl Host,
    ) -> Result<Value, Error> {
        let api = self.location.api;
        let send = |request| host.send(operation, request);
        if self.input.kind() == Kind::Video {
            let video = api.start_video(body, send)?;
            return Ok(json!({"video":video.id()}));
        }
        let result = api.generate(Task::Image, body, send)?;
        if result["images"]
            .as_array()
            .is_none_or(|images| images.len() != 1)
        {
            return Err(Error::Response);
        }
        let data = generate::image(&result, 0, limit)?;
        let mime = text(&result["images"][0], "mime")?;
        if data.is_empty() || !mime_type(mime, "image") {
            return Err(Error::Response);
        }
        let digest = crate::storage::hex(&Sha256::digest(&data));
        let token = host.retain(operation, mime, &data)?;
        if token.trim().is_empty() || token.chars().any(char::is_control) {
            return Err(Error::Response);
        }
        Ok(json!({"token":token,"mime":mime,"bytes":data.len(),"sha256":digest}))
    }

    fn publish(
        &self,
        store: &Store,
        run: &Run,
        limit: usize,
        host: &mut impl Host,
    ) -> Result<Run, Error> {
        let receipt = run.outputs().first().ok_or(Error::Parameters)?;
        let video;
        let content = if self.input.kind() == Kind::Video {
            let id = text(receipt, "video")?;
            video = self
                .location
                .api
                .video(id, |r| host.send(&run.operation_id(), r))?;
            match video.status() {
                generate::Status::Running => return Ok(run.clone()),
                generate::Status::Failed => None,
                generate::Status::Completed => {
                    let [blob] = video.state()["blobs"]
                        .as_array()
                        .map(Vec::as_slice)
                        .ok_or(Error::Response)?
                    else {
                        return Err(Error::Response);
                    };
                    let mime = text(blob, "mime")?;
                    let id = text(blob, "id")?;
                    if blob["type"] != "video"
                        || !mime_type(mime, "video")
                        || !id.starts_with("blob_")
                        || !super::super::super::segment(id)
                        || (!blob["sessionID"].is_null()
                            && blob["sessionID"] != self.record["session"])
                    {
                        return Err(Error::Response);
                    }
                    Some(Artifact::Video {
                        blob: id,
                        mime,
                        bytes: bytes(blob, limit)?,
                    })
                }
            }
        } else {
            let mime = text(receipt, "mime")?;
            if !mime_type(mime, "image") {
                return Err(Error::Response);
            }
            Some(Artifact::Image {
                token: text(receipt, "token")?,
                sha256: text(receipt, "sha256")?,
                mime,
                bytes: bytes(receipt, limit)?,
            })
        };
        self.location.check()?;
        let claim = store.claim(run).map_err(|_| Error::Parameters)?;
        let saved = content.is_some();
        if let Some(artifact) = content {
            host.publish(&claim.operation_id(), &self.output, artifact)?;
        }
        finish(store, &claim, json!({"saved":saved}))
    }

    /// Advance once, polling a running video at most once. The host chooses
    /// when to poll. Apply cancellation with the workflow store between steps.
    /// Stopping a local video job does not stop remote billing.
    ///
    /// # Errors
    /// Rejects mismatched plans, expired scopes, pending reconciliation and
    /// invalid media. After an error reload the receipt. A running claim
    /// must be reconciled before retrying any effect.
    pub fn advance(
        &self,
        store: &Store,
        run: &Run,
        limits: Limits,
        host: &mut impl Host,
    ) -> Result<Run, Error> {
        if run.status() != &Status::Ready
            || run.input() != self.record()
            || run.definition() != &definition()
            || limits.output == 0
            || store
                .load("opencode.media", run.key())
                .map_err(|_| Error::Parameters)?
                != *run
        {
            return Err(Error::Parameters);
        }
        match run.outputs().len() {
            0 => {
                self.authorize(host, Stage::Submit)?;
                let body = self.body(limits.references, host)?;
                self.location.check()?;
                let claim = store.claim(run).map_err(|_| Error::Parameters)?;
                let output = self.submit(&claim.operation_id(), body, limits.output, host)?;
                finish(store, &claim, output)
            }
            1 => {
                self.authorize(host, Stage::Publish)?;
                self.publish(store, run, limits.output, host)
            }
            2 => {
                self.authorize(host, Stage::Notify)?;
                let saved = run.outputs()[1]["saved"].as_bool().ok_or(Error::Response)?;
                let session = text(&self.record, "session")?;
                let claim = store.claim(run).map_err(|_| Error::Parameters)?;
                host.notify(
                    &claim.operation_id(),
                    session,
                    saved.then_some(&self.output),
                )?;
                finish(store, &claim, Value::Null)
            }
            _ => Err(Error::Parameters),
        }
    }
}

fn finish(store: &Store, claim: &Run, result: Value) -> Result<Run, Error> {
    store
        .finish(claim, Outcome::Complete(result), 0)
        .map_err(|_| Error::Transport)
}
