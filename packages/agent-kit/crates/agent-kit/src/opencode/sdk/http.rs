//! Inspect private SDK requests without opening an outgoing connection.
//! The application owns authorization, limits, redirects and transport.
use super::{Error, Headers, Host, Ticket, headers};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

/// A private, single-use HTTP exchange. Do not log its metadata or bytes.
pub struct Request {
    owner: Arc<()>,
    directory: Option<super::directory::Directory>,
    id: String,
    pub method: String,
    pub url: String,
    pub headers: Headers,
    pub body: Option<Vec<u8>>,
}

#[derive(Deserialize)]
struct Wire {
    id: String,
    method: String,
    url: String,
    headers: Headers,
    body: Option<String>,
}

pub enum Body<'a> {
    Empty,
    Bytes(&'a [u8]),
    /// Continue with [`Answer::Chunk`] and [`Answer::End`] or [`Answer::Finish`].
    Stream,
}

pub enum Answer<'a> {
    Respond {
        status: u16,
        headers: &'a Headers,
        body: Body<'a>,
    },
    Chunk(&'a [u8]),
    /// Send the final bytes and close in a single delivery. Useful for SSE
    /// readers which cancel immediately after parsing a terminal event.
    /// On backpressure retry the entire final chunk.
    Finish(&'a [u8]),
    End,
    /// Reject the request or interrupt its response stream.
    Fail,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Delivery {
    Accepted,
    /// The SDK hasn't consumed the buffered chunk yet. Keep the same bytes
    /// and retry when the reader has made progress.
    Backpressure,
}

impl Host {
    /// Claim the next generated HTTP request for this SDK call. Only
    /// available with [`super::Mode::Proxy`]. Poll lazy streams once to
    /// start them. A timeout returns `None` and leaves the call active.
    ///
    /// # Errors
    /// Rejects foreign or retired tickets, invalid waits and broken frames.
    pub async fn take_request(
        &mut self,
        ticket: &Ticket,
        wait_ms: u32,
    ) -> Result<Option<Request>, Error> {
        self.verify(ticket)?;
        ticket.check_binding()?;
        let mut request = self.claim(Some(ticket), wait_ms).await?;
        if let (Some(http), Some((directory, _))) = (&mut request, &ticket.binding) {
            http.directory = Some(directory.clone());
        }
        ticket.check_binding()?;
        Ok(request)
    }

    /// Claim a private fetch made by [`super::Mode::EmbeddedProxy`].
    /// The SDK can schedule work outside the lifetime of any ticket.
    /// Use a separate host for each account and policy. Validate the
    /// destination and request independently before answering.
    ///
    /// # Errors
    /// Rejects other modes, invalid waits and broken frames.
    pub async fn take_host_request(&mut self, wait_ms: u32) -> Result<Option<Request>, Error> {
        self.claim(None, wait_ms).await
    }

    async fn claim(
        &mut self,
        ticket: Option<&Ticket>,
        wait_ms: u32,
    ) -> Result<Option<Request>, Error> {
        if i32::try_from(wait_ms).is_err() {
            return Err(Error::Request);
        }
        let id = ticket.map(|t| &t.id);
        let result = self
            .exchange("request", json!({"ticket":id,"wait":wait_ms}))
            .await?;
        if result.is_null() {
            return Ok(None);
        }
        let wire: Wire = serde_json::from_value(result).map_err(|_| Error::Response)?;
        let body = wire
            .body
            .map(|s| STANDARD.decode(s))
            .transpose()
            .map_err(|_| Error::Response)?;
        Ok(Some(Request {
            owner: Arc::clone(&self.owner),
            directory: None,
            id: wire.id,
            method: wire.method,
            url: wire.url,
            headers: wire.headers,
            body,
        }))
    }

    /// Answer only the claimed request. All data stays on the private pipe.
    /// Each encoded record, including the base64 payload, must fit the
    /// process record limit. An interrupted exchange is never replayed.
    ///
    /// # Errors
    /// Reports foreign, cancelled or settled exchanges, malformed replies,
    /// invalid stream transitions and process failures.
    pub async fn answer(
        &mut self,
        request: &Request,
        answer: Answer<'_>,
    ) -> Result<Delivery, Error> {
        if !Arc::ptr_eq(&self.owner, &request.owner) {
            return Err(Error::Request);
        }
        if let Some(directory) = &request.directory {
            directory.check()?;
        }
        let mut payload = match answer {
            Answer::Respond {
                status,
                headers: fields,
                body,
            } => {
                if !(200..=599).contains(&status) {
                    return Err(Error::Request);
                }
                let (action, bytes) = match body {
                    Body::Empty => ("response", None),
                    Body::Bytes(data) => ("response", Some(STANDARD.encode(data))),
                    Body::Stream => ("stream", None),
                };
                json!({"action":action,"status":status,"headers":headers(fields)?,"body":bytes})
            }
            Answer::Chunk(data) => json!({"action":"chunk","body":STANDARD.encode(data)}),
            Answer::Finish(data) => json!({"action":"end","body":STANDARD.encode(data)}),
            Answer::End => json!({"action":"end"}),
            Answer::Fail => json!({"action":"fail"}),
        };
        payload["id"] = json!(request.id);
        match self.exchange("answer", payload).await?.as_bool() {
            Some(true) => Ok(Delivery::Accepted),
            Some(false) => Ok(Delivery::Backpressure),
            None => Err(Error::Response),
        }
    }
}
