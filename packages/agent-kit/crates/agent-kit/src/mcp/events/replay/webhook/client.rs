//! Negotiated, application-reviewed subscription operations.
use super::{Headers, MAX_NUMBER, Result, Secret, Value, endpoint, invalid, json};
use crate::mcp::{
    Client, Connection, PreparedSchema, Wire,
    events::{Fault, Notice, Record, Request, feed},
};
use std::sync::Arc;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// A requested lifetime. The server's returned expiry is authoritative.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lifetime {
    Default,
    Milliseconds(u64),
    NoExpiry,
}

/// One reviewed lease request. Use a unique secret per callback and scope.
#[derive(Clone, Copy)]
pub struct Subscribe<'a> {
    pub event: Request<'a>,
    pub url: &'a str,
    pub secret: &'a Secret,
    pub lifetime: Lifetime,
}

#[derive(serde::Deserialize, Debug, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    ConnectionRefused,
    Timeout,
    TlsError,
    #[serde(rename = "http_4xx")]
    Http4xx,
    #[serde(rename = "http_5xx")]
    Http5xx,
    ChallengeFailed,
}

/// Reported server health. Never includes a remote response body.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub active: bool,
    pub last_error: Option<Failure>,
    pub last_delivery_at: Option<String>,
    pub failed_since: Option<String>,
    pub throttled: Option<bool>,
    pub retry_after_ms: Option<u64>,
}

pub enum Envelope {
    Event(Record),
    Gap(Option<String>),
    Terminated(Fault),
}

/// A grant and the reviewed schema for validating incoming deliveries.
pub struct Receipt {
    id: String,
    name: String,
    arguments: Arc<Value>,
    payload: PreparedSchema,
    pub refresh_before: Option<String>,
    pub cursor: Option<String>,
    pub truncated: bool,
    pub status: Option<Status>,
}

fn date(value: &str) -> bool {
    value.len() <= 128 && OffsetDateTime::parse(value, &Rfc3339).is_ok()
}

impl Receipt {
    fn read(
        mut result: Value,
        event: Request<'_>,
        payload: PreparedSchema,
        lifetime: Lifetime,
    ) -> Result<Self> {
        if result
            .get("resultType")
            .is_some_and(|kind| kind != "complete")
        {
            return Err(invalid());
        }
        let id = result["id"]
            .as_str()
            .filter(|id| {
                !id.is_empty() && id.len() <= 512 && id.bytes().all(|b| b.is_ascii_graphic())
            })
            .ok_or_else(invalid)?
            .to_owned();
        let refresh_before = match result.get("refreshBefore") {
            Some(Value::Null) if lifetime == Lifetime::NoExpiry => None,
            Some(Value::String(date_time)) if date(date_time) => Some(date_time.clone()),
            _ => return Err(invalid()),
        };
        let status = if let Some(raw) = result.get_mut("deliveryStatus") {
            let status: Status = serde_json::from_value(raw.take()).map_err(|_| invalid())?;
            if status.last_delivery_at.as_deref().is_some_and(|s| !date(s))
                || status.failed_since.as_deref().is_some_and(|s| !date(s))
                || status.retry_after_ms.is_some_and(|n| n > MAX_NUMBER)
            {
                return Err(invalid());
            }
            Some(status)
        } else {
            None
        };
        Ok(Self {
            id,
            name: event.name.into(),
            arguments: Arc::new(event.arguments.clone()),
            payload,
            refresh_before,
            cursor: feed::cursor(&result).map_err(|_| invalid())?,
            truncated: result["truncated"].as_bool().ok_or_else(invalid)?,
            status,
        })
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Authenticate the raw body, then check the reviewed event name and
    /// payload. Persist deliveries and deduplicate before acknowledging.
    ///
    /// # Errors
    /// Rejects wrong routing, stale or altered deliveries, and bad payloads.
    pub fn receive(
        &self,
        key: &Secret,
        headers: Headers<'_>,
        body: &[u8],
        unix_seconds: u64,
        tolerance: u64,
    ) -> Result<Envelope> {
        let mut value = key.verify(&self.id, headers, body, unix_seconds, tolerance)?;
        match value.get("type") {
            Some(kind) if kind == "gap" => {
                Ok(Envelope::Gap(feed::cursor(&value).map_err(|_| invalid())?))
            }
            Some(kind) if kind == "terminated" => Ok(Envelope::Terminated(
                serde_json::from_value(value["error"].take()).map_err(|_| invalid())?,
            )),
            Some(_) => Err(invalid()),
            None => {
                let Notice::Event(record) =
                    Record::decode(&self.name, &self.arguments, &self.payload, value)
                        .map_err(|_| invalid())?
                else {
                    return Err(invalid());
                };
                Ok(Envelope::Event(record))
            }
        }
    }
}

impl<W: Wire> Client<Connection<W>> {
    /// Subscribe or refresh after reviewing the current definition, event
    /// inputs, destination and lifetime. Use only over a private channel.
    ///
    /// # Errors
    /// Refuses an invalid delivery, stale catalog, denied scope, inconsistent
    /// grant or failed exchange. Does not retry an uncertain operation.
    pub fn event_subscribe(
        &mut self,
        request: Subscribe<'_>,
        approve: impl FnOnce(&Value, Request<'_>, &str, Lifetime) -> bool,
    ) -> Result<Receipt> {
        endpoint(request.url)?;
        if let Lifetime::Milliseconds(ms) = request.lifetime
            && !(1..=MAX_NUMBER).contains(&ms)
        {
            return Err(invalid());
        }
        let (mut params, payload) =
            self.review_event(request.event, "webhook", |definition, event| {
                approve(definition, event, request.url, request.lifetime)
            })?;
        match request.lifetime {
            Lifetime::Default => {}
            Lifetime::Milliseconds(ms) => params["ttlMs"] = ms.into(),
            Lifetime::NoExpiry => params["ttlMs"] = Value::Null,
        }
        params["delivery"] =
            json!({"mode":"webhook","url":request.url,"secret":request.secret.expose()});
        let result = self.request("events/subscribe", params)?;
        Receipt::read(result, request.event, payload, request.lifetime)
    }

    /// Stop the exact reviewed subscription without transmitting a secret.
    ///
    /// # Errors
    /// Rejects replay options, invalid input, withheld consent and failures.
    pub fn event_unsubscribe(
        &mut self,
        event: Request<'_>,
        url: &str,
        approve: impl FnOnce(&Value, Request<'_>, &str) -> bool,
    ) -> Result<()> {
        endpoint(url)?;
        if event.cursor.is_some() || event.max_age_ms.is_some() {
            return Err(invalid());
        }
        let (mut params, _) = self.review_event(event, "webhook", |definition, request| {
            approve(definition, request, url)
        })?;
        params["delivery"] = json!({"url":url});
        let result = self.request("events/unsubscribe", params)?;
        if !result.is_object()
            || result
                .get("resultType")
                .is_some_and(|kind| kind != "complete")
        {
            return Err(invalid());
        }
        Ok(())
    }
}
