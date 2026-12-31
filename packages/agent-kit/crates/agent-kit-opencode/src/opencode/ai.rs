//! Native provider protocols through the optional `opencode-ai` SDK.
//! The application constructs every request and supplies the network client.
//! SDK values, including events and errors, can contain private content.

use super::{
    api::catalog::Catalog,
    models::{Resolved, Selection},
    policy::Policies,
};
use std::sync::Arc;
mod connection;
pub use connection::{Connection, Revocation};
pub mod gemini;
pub mod media;

/// The same provider, account and catalog selection works for language
/// and non-language models. Each operation checks its own modality.
pub type Route<'a> = Language<'a>;

/// Full provider, media, tools, streaming, catalog and custom API surface.
/// Provider handles can read environment credentials at dispatch. Explicitly
/// configure authentication or opt out before sending a request.
pub use opencode_ai as sdk;

/// A public, content-free failure. Use the SDK directly for private diagnostics.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum Error {
    #[error("the provider selection is unavailable")]
    Unavailable,
    #[error("the application declined this request")]
    Declined,
    #[error("the native provider or model does not match the selected route")]
    Route,
    #[error("the native provider request failed")]
    Provider { retryable: bool },
}

fn failure(error: &sdk::AiError) -> Error {
    Error::Provider {
        retryable: error.is_retryable()
            && !error
                .body()
                .is_some_and(super::api::session::failure::spend_limit),
    }
}

/// Build a client using the application's explicit HTTP transport. For
/// additional transports, use the SDK builder directly.
///
/// # Errors
/// Returns a redacted SDK failure if client construction fails.
pub fn client(transport: Arc<dyn sdk::Transport>) -> Result<sdk::Client, Error> {
    sdk::Client::builder()
        .transport(transport)
        .build()
        .map_err(|e| failure(&e))
}

/// Bind a server alias to the application's chosen native SDK provider ID.
/// The account ID is metadata. The application is responsible for supplying
/// matching credentials and authorizing the final URL, headers and body.
pub struct Language<'a> {
    pub catalog: &'a Catalog<'a>,
    pub choice: Selection<'a>,
    pub policies: &'a Policies,
    pub native_provider: &'a str,
}

impl Language<'_> {
    /// Resolve again for each call, then let the application build a private
    /// request. No prompts, tools, endpoint or variant settings are injected.
    /// Use the result immediately, for example with `Client::generate`.
    ///
    /// # Errors
    /// Refuses a stale account or location, denied policy, missing approval
    /// or a request targeting a different native model or provider.
    pub fn prepare(
        &self,
        authorize: impl FnOnce(&Resolved<'_>) -> Option<sdk::Request>,
    ) -> Result<sdk::Request, Error> {
        let resolved = self
            .catalog
            .select(&self.choice, "chat", self.policies)
            .map_err(|_| Error::Unavailable)?;
        let mut request = authorize(&resolved).ok_or(Error::Declined)?;
        self.catalog.snapshot().map_err(|_| Error::Unavailable)?;
        let model_id: &str = request.model.id();
        if self.native_provider.trim().is_empty()
            || request.model.kind() != sdk::ApiKind::Language
            || request.model.provider() != self.native_provider
            || resolved.model["modelID"] != model_id
        {
            return Err(Error::Route);
        }
        gemini::apply_cache_policy(&mut request);
        Ok(request)
    }

    /// Collect only the text. No automatic resubmission on error.
    ///
    /// # Errors
    /// Reports selection, authorization, routing or provider failures.
    pub async fn text(
        &self,
        client: &sdk::Client,
        authorize: impl FnOnce(&Resolved<'_>) -> Option<sdk::Request>,
    ) -> Result<String, Error> {
        let output = client.text(self.prepare(authorize)?).await;
        self.catalog.snapshot().map_err(|_| Error::Unavailable)?;
        output.map_err(|e| failure(&e))
    }

    /// Return native typed events including reasoning, tool calls and usage.
    /// Stream errors are private SDK data. The caller decides when to close,
    /// resume or discard the stream and how to handle incomplete output.
    ///
    /// # Errors
    /// Reports selection, authorization, routing or stream startup failures.
    pub async fn stream(
        &self,
        client: &sdk::Client,
        authorize: impl FnOnce(&Resolved<'_>) -> Option<sdk::Request>,
    ) -> Result<sdk::EventStream, Error> {
        let stream = client.stream(self.prepare(authorize)?).await;
        self.catalog.snapshot().map_err(|_| Error::Unavailable)?;
        stream.map_err(|e| failure(&e))
    }

    /// Keep checking the selected location while consuming native events.
    /// Drop the returned stream to stop waiting for an unresponsive peer.
    ///
    /// # Errors
    /// Returns the same failures as [`Self::stream`].
    pub async fn checked_stream(
        &self,
        client: &sdk::Client,
        authorize: impl FnOnce(&Resolved<'_>) -> Option<sdk::Request>,
    ) -> Result<CheckedStream<'_>, Error> {
        let mut gemini = None;
        let stream = self
            .stream(client, |resolved| {
                let request = authorize(resolved)?;
                gemini = gemini::Finish::for_request(&request);
                Some(request)
            })
            .await?;
        Ok(CheckedStream {
            catalog: self.catalog,
            inner: Some(stream),
            gemini,
            revocation: None,
        })
    }
}

/// Native events bound to a catalog. Invalidate its location on credential
/// changes. No events are delivered after observed invalidation or failure.
pub struct CheckedStream<'a> {
    catalog: &'a Catalog<'a>,
    inner: Option<sdk::EventStream>,
    gemini: Option<gemini::Finish>,
    revocation: Option<Revocation>,
}

/// Fill the missing reasoning subtotal on a native Mistral Chat usage
/// record. This is part of output, so leave all totals and native data
/// unchanged. Checked streams apply this projection automatically.
pub fn mistral_usage(usage: &mut sdk::Usage) {
    if usage.reasoning_tokens.is_none()
        && let Some(raw) = usage.native.as_ref().and_then(|m| m.get("mistral"))
    {
        usage.reasoning_tokens = raw
            .get("completion_tokens_details")
            .and_then(|details| details.get("reasoning_tokens"))
            .and_then(serde_json::Value::as_u64);
    }
}

impl CheckedStream<'_> {
    /// Wait for one event. A closed stream keeps returning `None`.
    ///
    /// # Errors
    /// Reports invalidation before or during the read, or a redacted SDK
    /// failure. Neither condition retries the request.
    pub async fn next(&mut self) -> Result<Option<sdk::StreamEvent>, Error> {
        let Some(inner) = &mut self.inner else {
            return Ok(None);
        };
        let result = if self.catalog.snapshot().is_err() {
            Err(Error::Unavailable)
        } else {
            let next = match &self.revocation {
                Some(lifetime) => lifetime.wait(inner.next()).await,
                None => Ok(inner.next().await),
            };
            self.catalog
                .snapshot()
                .map_err(|_| Error::Unavailable)
                .and_then(|_| next?.transpose().map_err(|e| failure(&e)))
        };
        match result {
            Ok(Some(mut event)) => {
                if let Some(projection) = &mut self.gemini
                    && let Err(error) = projection.project(&mut event)
                {
                    self.inner = None;
                    self.gemini = None;
                    return Err(error);
                }
                let usage = match &mut event {
                    sdk::StreamEvent::StepFinish(step) => step.usage.as_mut(),
                    sdk::StreamEvent::Finish(done) => done.usage.as_mut(),
                    _ => None,
                };
                if let Some(usage) = usage {
                    mistral_usage(usage);
                }
                Ok(Some(event))
            }
            end => {
                self.inner = None;
                self.gemini = None;
                end
            }
        }
    }
}
