//! Client-side upload binding. The application chooses the transport.
use super::{DISCARD, PREPARE, ROUTE, Receipt, SEND, claims, normalize, text, validate};
use crate::{
    Result,
    dispatch::t3::{
        invalid,
        remote::{Remote, Transport},
    },
    relay,
};
use serde_json::{Value, json};
use url::Url;

pub(super) fn check_origin(base: &Url) -> Result<()> {
    if !matches!(base.scheme(), "https" | "http")
        || !base.has_host()
        || base.path() != "/"
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err(super::invalid());
    }
    Ok(())
}

/// Private upload ticket. Never log the URL. Keep this on the same
/// authenticated environment that issued it and disable redirects.
pub struct Upload {
    meta: Value,
    url: Url,
    expires: u64,
}

impl Upload {
    /// Bind both returned URLs to a reviewed origin and one endpoint.
    ///
    /// # Errors
    /// Refuses mismatched URLs, invalid IDs and malformed metadata.
    pub fn bind(base: &Url, mut meta: Value, reply: &Value) -> Result<Self> {
        check_origin(base)?;
        validate(PREPARE, &json!({"upload":meta}))?;
        normalize(&mut meta)?;
        let id = text(&reply["attachmentId"], 128)?;
        if !super::identity::pending(id) {
            return Err(super::invalid());
        }
        meta["id"] = json!(id);
        validate(SEND, &json!({"attachments":[meta]}))?;
        let path = reply["relativeUrl"].as_str().ok_or_else(super::invalid)?;
        let token = path.strip_prefix(ROUTE).ok_or_else(super::invalid)?;
        if path.len() > 4096
            || matches!(token, "" | "." | "..")
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Err(super::invalid());
        }
        let url = base.join(path).map_err(|_| super::invalid())?;
        if reply
            .get("uploadUrl")
            .is_some_and(|returned| returned.as_str() != Some(url.as_str()))
        {
            return Err(super::invalid());
        }
        let expires = reply["expiresAt"].as_u64().ok_or_else(super::invalid)?;
        Ok(Self { meta, url, expires })
    }

    /// Upload the exact bytes with an application-selected HTTP POST.
    /// The callback must check success and refuse redirects. On an uncertain
    /// result, retry the same bytes while the capability remains valid.
    ///
    /// # Errors
    /// Rejects expired tickets, length errors and failed transport.
    pub fn post(
        &self,
        body: &[u8],
        now: u64,
        post: impl FnOnce(&Url, &[u8]) -> Result<()>,
    ) -> Result<Value> {
        if now >= self.expires || self.meta["sizeBytes"].as_u64() != Some(body.len() as u64) {
            return Err(super::invalid());
        }
        post(&self.url, body).map_err(|_| super::invalid())?;
        Ok(self.meta.clone())
    }
}

impl<T: Transport> Remote<T> {
    /// Ask the server for a private upload ticket, bound to its public origin.
    ///
    /// # Errors
    /// Refuses malformed metadata, invalid destinations and failed tool calls.
    pub fn prepare_upload(&mut self, origin: &Url, meta: Value) -> relay::Result<Upload> {
        check_origin(origin).map_err(|_| invalid())?;
        let args = json!({"upload":meta});
        validate(PREPARE, &args).map_err(|_| invalid())?;
        let reply = self.call(PREPARE, args)?;
        Upload::bind(origin, meta, &reply["structuredContent"]).map_err(|_| invalid())
    }

    /// Discard a pending copy on this ticket's original connection.
    ///
    /// # Errors
    /// Refuses unavailable tools or failed calls.
    pub fn discard_upload(&mut self, ticket: &Upload) -> relay::Result<()> {
        self.call(DISCARD, json!({"attachmentId":ticket.meta["id"]}))?;
        Ok(())
    }

    /// Send a reviewed request to an explicit or current thread. Supply
    /// the expected target even when omitted in the wire request. Save a
    /// stable client request ID before sending if retries may be needed.
    ///
    /// # Errors
    /// Refuses invalid requests and unrelated or incomplete receipts.
    pub fn send_attachments(&mut self, thread: &str, args: Value) -> relay::Result<Value> {
        if !super::valid(thread) || args.get("threadId").is_some_and(|v| v != thread) {
            return Err(invalid());
        }
        validate(SEND, &args).map_err(|_| invalid())?;
        let result = self.call(SEND, args)?;
        let row = &result["structuredContent"];
        if row["threadId"] != thread {
            return Err(invalid());
        }
        let field = |name: &str| text(&row[name], 1024).map_err(|_| invalid());
        claims::receipt(
            thread,
            field("messageId")?,
            &Receipt {
                run_id: field("runId")?.to_owned(),
                status: field("status")?.to_owned(),
            },
        )
        .map_err(|_| invalid())
    }
}
