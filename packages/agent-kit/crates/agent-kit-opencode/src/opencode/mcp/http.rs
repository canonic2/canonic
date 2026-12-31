//! Single-flight Streamable HTTP over an application-owned connection.
//! No ambient credentials, redirects, cookies, implicit retries or automatic sign-in.
use super::{Channel, Delivery, Endpoint, Error, Failure, Mode, Plan};
use crate::{
    mcp::{Changes, Questions},
    relay::FRAME_BYTES,
};
use canonic_mcp_kit::{http, modern, rpc};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::Read,
    time::{Duration, Instant},
};
mod events;
mod headers;
mod listen;
mod retry;
mod stream;
pub use events::EventWatch;
use headers::Mirror;
pub use listen::Watch;
pub use retry::Retry;
use stream::Stream;

const SESSION: &str = "mcp-session-id";
pub type Headers = BTreeMap<String, String>;

/// A private POST to the exact approved endpoint. Authentication and
/// proxy configuration belong to the host.
pub struct Request<'a> {
    pub url: &'a str,
    pub headers: Headers,
    pub body: Vec<u8>,
    pub timeout: Duration,
}

/// Preserve repeated headers for validation. Bound response header bytes
/// and decode HTTP framing before handing the body to this adapter.
pub struct Response<B> {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: B,
}

impl<B> Response<B> {
    fn media(&self) -> Result<&str, Failure> {
        Ok(self
            .header("content-type")?
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim())
    }

    fn header(&self, name: &str) -> Result<Option<&str>, Failure> {
        let mut matches = self
            .headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name));
        let value = matches.next().map(|(_, value)| value.as_str());
        if matches.next().is_some() {
            return Err(Failure::Unavailable);
        }
        Ok(value)
    }
}

pub trait Host {
    /// Close the response stream on drop, including after partial reads.
    type Body: Read;

    /// Enforce the deadline across opening the connection and reading the
    /// body. Never follow redirects or retry. Return the original status.
    ///
    /// # Errors
    /// Fail closed on uncertain delivery or an unapproved destination.
    fn post(&mut self, request: Request<'_>) -> Result<Response<Self::Body>, Failure>;

    /// Return a delay to repeat this read or discovery request, or
    /// `None` to decline. Recheck the caller and endpoint before opting
    /// in. Use [`Retry::opencode_delay`] for the native discovery rules.
    /// The blocking adapter waits within the original deadline.
    fn retry(&mut self, _retry: Retry<'_>) -> Option<Duration> {
        None
    }

    /// Set the absolute deadline for the next event. Blocking readers
    /// should apply it to all reads through the next complete SSE record.
    /// The original request lifetime remains an upper bound.
    ///
    /// # Errors
    /// Refuse a read if the deadline cannot be enforced.
    fn event_deadline(_body: &mut Self::Body, _deadline: Instant) -> Result<(), Failure> {
        Ok(())
    }

    /// Optionally enqueue a DELETE for this exact legacy session on drop.
    /// Do not block during drop or disclose the headers in diagnostics.
    fn release(&mut self, _url: &str, _headers: Headers) {}

    fn notification(&mut self, _: &Delivery<'_>, _: &Value) {}

    fn input_limit(&self) -> u8 {
        0
    }

    /// # Errors
    /// Refuse questions without caller consent.
    fn answer(&mut self, _: Delivery<'_>, _: Questions<'_>) -> Result<Value, Failure> {
        Err(Failure::Unavailable)
    }
}

pub struct Http<H: Host> {
    revision: Option<crate::opencode::config::watch::Revision>,
    host: H,
    mode: Mode,
    url: String,
    headers: Headers,
    version: Option<String>,
    session: Option<String>,
    changes: Changes,
    mirror: Mirror,
    pending: Option<Stream<H::Body>>,
    retried: Option<retry::Correlation>,
    failed: bool,
}

impl<H: Host> Drop for Http<H> {
    fn drop(&mut self) {
        drop(self.pending.take());
        if self.current() && self.session.is_some() {
            self.host.release(&self.url, self.base_headers());
        }
    }
}

fn remaining(start: Instant, timeout: Duration) -> Result<Duration, Failure> {
    timeout
        .checked_sub(start.elapsed())
        .filter(|t| !t.is_zero())
        .ok_or(Failure::Timeout)
}

fn bounded(body: impl Read) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    body.take(FRAME_BYTES as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::Unavailable)?;
    if bytes.len() >= FRAME_BYTES {
        return Err(Failure::Unavailable);
    }
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> Result<Value, Failure> {
    canonic_mcp_kit::json::parse(bytes, FRAME_BYTES).map_err(|_| Failure::Unavailable)
}

fn accepted<B: Read>(mut response: Response<B>) -> Result<(), Failure> {
    if response.status != 202
        || response
            .body
            .read(&mut [0])
            .map_err(|_| Failure::Unavailable)?
            != 0
    {
        return Err(Failure::Http(response.status));
    }
    Ok(())
}

impl<H: Host> Http<H> {
    /// Build a new transport for one admitted connection attempt. The
    /// host must approve the URL, headers and tool parameter disclosure.
    ///
    /// # Errors
    /// Rejects local endpoints and configuration that would override
    /// transport fields or inject invalid bytes.
    pub fn new(plan: &Plan, host: H) -> Result<Self, Error> {
        if !plan.current() {
            return Err(Error::Closed);
        }
        let Endpoint::Remote { headers, .. } = plan.endpoint() else {
            return Err(Error::Settings);
        };
        if headers.iter().any(|(key, value)| {
            headers::reserved(key) || !value.bytes().all(|b| (32..=126).contains(&b))
        }) {
            return Err(Error::Settings);
        }
        Ok(Self {
            revision: plan.revision.clone(),
            host,
            mode: plan.mode,
            url: plan.transport_url().ok_or(Error::Settings)?.to_owned(),
            headers: headers.clone(),
            version: None,
            session: None,
            changes: Changes::default(),
            mirror: Mirror::default(),
            pending: None,
            retried: None,
            failed: false,
        })
    }

    fn current(&self) -> bool {
        self.revision
            .as_ref()
            .is_none_or(crate::opencode::config::watch::Revision::current)
    }

    fn modern(&self) -> bool {
        self.version.as_deref() == Some(modern::PROTOCOL_VERSION)
    }

    fn base_headers(&self) -> Headers {
        let mut headers = self.headers.clone();
        if let Some(version) = &self.version {
            headers.insert(
                http::PROTOCOL_VERSION_HEADER.to_ascii_lowercase(),
                version.clone(),
            );
        }
        if let Some(session) = &self.session {
            headers.insert(SESSION.into(), session.clone());
        }
        headers
    }

    fn post(&mut self, frame: &Value, timeout: Duration) -> Result<Response<H::Body>, Failure> {
        self.post_with(frame, timeout, Headers::new())
    }

    fn post_with(
        &mut self,
        frame: &Value,
        timeout: Duration,
        parameters: Headers,
    ) -> Result<Response<H::Body>, Failure> {
        let mut headers = self.base_headers();
        headers.extend(parameters);
        headers.insert(
            "accept".into(),
            "application/json, text/event-stream".into(),
        );
        headers.insert("content-type".into(), "application/json".into());
        if self.modern() {
            self.mirror.add(frame, &mut headers)?;
        }
        let body =
            canonic_mcp_kit::json::encode(frame, FRAME_BYTES).map_err(|_| Failure::Unavailable)?;
        if !self.current() {
            return Err(Failure::Unavailable);
        }
        let response = self.host.post(Request {
            url: &self.url,
            headers,
            body,
            timeout,
        })?;
        if !self.current() {
            return Err(Failure::Unavailable);
        }
        if let Some(id) = response.header(SESSION)? {
            if frame["method"] == "initialize"
                && response.status == 200
                && !id.is_empty()
                && id.len() <= 4096
                && id.bytes().all(|b| b.is_ascii_graphic())
            {
                self.session = Some(id.to_owned());
            } else if Some(id) != self.session.as_deref() {
                return Err(Failure::Unavailable);
            }
        }
        if !matches!(response.status, 200 | 202 | 400 | 404) {
            return Err(Failure::Http(response.status));
        }
        Ok(response)
    }

    // An expired legacy session cannot be released. Only a correlated
    // method-not-found error distinguishes a live peer's 404.
    fn legacy_error(
        &mut self,
        frame: &Value,
        response: Response<H::Body>,
    ) -> Result<Value, Failure> {
        let status = response.status;
        let session = if status == 404 {
            self.session.take()
        } else {
            None
        };
        let json = response.media()?.eq_ignore_ascii_case("application/json");
        let bytes = bounded(response.body)?;
        let error = Failure::Http(status);
        if status == 400 {
            let text = std::str::from_utf8(&bytes).unwrap_or_default();
            if text.contains("Bad Request: Server not initialized")
                || text.contains("No valid session ID provided")
            {
                self.session = None;
                return Err(error);
            }
        }
        if !json {
            return Err(error);
        }
        let reply = decode(&bytes)?;
        let Some(code) = reply["error"]["code"]
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
        else {
            return Err(error);
        };
        if http::status_for(code) != status
            || frame.get("id").is_none()
            || frame["id"] != reply["id"]
            || !matches!(
                rpc::classify(reply.clone()),
                Ok(rpc::Message::Response {
                    outcome: Some(Err(_)),
                    ..
                })
            )
        {
            return Err(error);
        }
        if status == 404 {
            if code != rpc::METHOD_NOT_FOUND {
                return Err(error);
            }
            self.session = session;
        }
        Ok(reply)
    }

    fn receive(
        &mut self,
        delivery: &Delivery<'_>,
        start: Instant,
        mut stream: Stream<H::Body>,
    ) -> Result<Value, Failure> {
        loop {
            let frame = stream.next()?;
            if !self.current() {
                return Err(Failure::Unavailable);
            }
            let timeout = remaining(start, delivery.timeout)?;
            match rpc::classify(frame.clone()).map_err(|_| Failure::Unavailable)? {
                rpc::Message::Notification { method, .. } => {
                    if crate::mcp::subscription::id(&frame).is_some() {
                        return Err(Failure::Unavailable);
                    }
                    self.changes.record(&method);
                    self.host.notification(delivery, &frame);
                }
                rpc::Message::Request { method, id, .. } if !self.modern() => {
                    match method.as_str() {
                        "ping" => accepted(self.post(&rpc::success(id, json!({})), timeout)?)?,
                        "elicitation/create" => {
                            self.pending = Some(stream);
                            return Ok(frame);
                        }
                        _ => return Err(Failure::Unavailable),
                    }
                }
                rpc::Message::Response { .. } if stream.terminal() => return Ok(frame),
                _ => return Err(Failure::Unavailable),
            }
        }
    }

    fn transfer(
        &mut self,
        delivery: &Delivery<'_>,
        frame: &mut Value,
    ) -> Result<Option<Value>, Failure> {
        let start = Instant::now();
        let method = frame["method"].as_str();
        if self.pending.is_some() != method.is_none() {
            return Err(Failure::Unavailable);
        }
        if matches!(method, Some("server/discover" | "initialize")) != self.version.is_none() {
            return Err(Failure::Unavailable);
        }
        if method == Some("server/discover") {
            self.version = Some(modern::PROTOCOL_VERSION.to_owned());
        }
        let response = self.first_post(frame, delivery, start)?;
        let method = frame["method"].as_str();
        if self.session.is_some() && matches!(response.status, 400 | 404) {
            let reply = self.legacy_error(frame, response)?;
            remaining(start, delivery.timeout)?;
            return Ok(Some(reply));
        }
        if let Some(stream) = self.pending.take() {
            accepted(response)?;
            return self.receive(delivery, start, stream).map(Some);
        }
        if frame.get("id").is_none() {
            accepted(response)?;
            return Ok(None);
        }
        let media = response.media()?;
        let mut reply = if media.eq_ignore_ascii_case("application/json") {
            let reply = decode(&bounded(response.body)?)?;
            if response.status != 200
                && reply["error"]["code"]
                    .as_i64()
                    .and_then(|code| i32::try_from(code).ok())
                    .is_none_or(|code| http::status_for(code) != response.status)
            {
                return Err(Failure::Http(response.status));
            }
            if !matches!(
                rpc::classify(reply.clone()),
                Ok(rpc::Message::Response { .. })
            ) {
                return Err(Failure::Unavailable);
            }
            reply
        } else if response.status == 200 && media.eq_ignore_ascii_case("text/event-stream") {
            self.receive(delivery, start, Stream::new(response.body))?
        } else {
            return Err(Failure::Http(response.status));
        };
        remaining(start, delivery.timeout)?;
        if method == Some("initialize") {
            self.version = Some(
                reply["result"]["protocolVersion"]
                    .as_str()
                    .filter(|version| {
                        canonic_mcp_kit::SUPPORTED_PROTOCOL_VERSIONS.contains(version)
                    })
                    .ok_or(Failure::Unavailable)?
                    .to_owned(),
            );
        }
        if self.modern() && matches!(method, Some("tools/list" | "events/list")) {
            self.mirror.list(frame, &mut reply)?;
        }
        Ok(Some(reply))
    }
}

impl<H: Host> Channel for Http<H> {
    fn exchange(
        &mut self,
        delivery: Delivery<'_>,
        mut frame: Value,
    ) -> Result<Option<Value>, Failure> {
        if !self.current() || self.failed || delivery.timeout.is_zero() {
            return Err(Failure::Unavailable);
        }
        self.failed = true;
        let mut result = self.transfer(&delivery, &mut frame)?;
        if self.pending.is_none()
            && let Some(retry) = self.retried.take()
        {
            retry.restore(result.as_mut().ok_or(Failure::Unavailable)?)?;
        }
        if !self.current() {
            return Err(Failure::Unavailable);
        }
        self.failed = false;
        Ok(result)
    }

    fn input_limit(&self) -> u8 {
        self.host.input_limit()
    }

    fn answer(
        &mut self,
        delivery: Delivery<'_>,
        questions: Questions<'_>,
    ) -> Result<Value, Failure> {
        if !self.current() {
            return Err(Failure::Unavailable);
        }
        self.host.answer(delivery, questions)
    }

    fn take_changes(&mut self) -> Changes {
        std::mem::take(&mut self.changes)
    }
}
