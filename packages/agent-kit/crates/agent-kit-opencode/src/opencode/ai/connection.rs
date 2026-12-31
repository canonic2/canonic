//! A native provider client bound to one approved account and catalog.
use super::{Catalog, CheckedStream, Error, Language, Resolved, failure, sdk};
use crate::opencode::models::Binding;
use std::{
    future::{Future, poll_fn},
    pin::pin,
    task::Poll,
};
use tokio::sync::watch;

/// A one-way revocation handle. Clones target only this connection.
/// Keep it with the authority that can retire this account.
#[derive(Clone)]
pub struct Revocation(watch::Sender<bool>);

impl Revocation {
    /// Wake outstanding calls and reads. Never re-enable a retired account.
    pub fn revoke(&self) {
        self.0.send_replace(true);
    }

    pub(super) fn check(&self) -> Result<(), Error> {
        if *self.0.borrow() {
            Err(Error::Unavailable)
        } else {
            Ok(())
        }
    }

    // Subscribe before the first poll. Dropping the unfinished SDK future
    // stops waiting locally. The host must cancel any separate transport work.
    pub(super) async fn wait<F: IntoFuture>(&self, future: F) -> Result<F::Output, Error> {
        let mut receiver = self.0.subscribe();
        let mut retired = pin!(receiver.wait_for(|value| *value));
        let mut work = pin!(future.into_future());
        poll_fn(|cx| {
            if retired.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(Error::Unavailable));
            }
            work.as_mut()
                .poll(cx)
                .map(|output| self.check().map(|()| output))
        })
        .await
    }
}

/// The host supplies a private client and the initially approved route.
/// Other models may use it only within that catalog, alias, account and
/// native provider. Recheck product permissions and credentials on each call.
pub struct Connection<'a> {
    pub(super) client: sdk::Client,
    pub(super) catalog: &'a Catalog<'a>,
    alias: &'a str,
    binding: Binding<'a>,
    native: &'a str,
    api: Option<&'a str>,
    retirement: Retirement,
}

// Retire detached streams even when their owner forgets explicit shutdown.
struct Retirement(Revocation);
impl Drop for Retirement {
    fn drop(&mut self) {
        self.0.revoke();
    }
}

impl<'a> Connection<'a> {
    #[must_use]
    pub fn new(client: sdk::Client, route: &Language<'a>) -> Self {
        Self {
            client,
            catalog: route.catalog,
            alias: route.choice.provider,
            binding: route.choice.binding,
            native: route.native_provider,
            api: None,
            retirement: Retirement(Revocation(watch::channel(false).0)),
        }
    }

    /// Restrict every model on this connection to an exact wire API name.
    /// The SDK still resolves the model. The host still reviews the final
    /// endpoint and headers before forwarding the request.
    #[must_use]
    pub fn for_api(client: sdk::Client, route: &Language<'a>, api: &'a str) -> Self {
        Self {
            api: Some(api),
            ..Self::new(client, route)
        }
    }

    #[must_use]
    pub fn revocation(&self) -> Revocation {
        self.retirement.0.clone()
    }

    pub(super) fn check_route(&self, route: &Language<'_>) -> Result<(), Error> {
        self.retirement.0.check()?;
        if !std::ptr::eq(self.catalog, route.catalog)
            || self.alias != route.choice.provider
            || self.binding != route.choice.binding
            || self.native != route.native_provider
            || self.native.trim().is_empty()
        {
            return Err(Error::Route);
        }
        Ok(())
    }

    pub(super) fn verify_api(&self, model: &sdk::Model) -> Result<(), Error> {
        self.retirement.0.check()?;
        self.catalog.snapshot().map_err(|_| Error::Unavailable)?;
        if self
            .api
            .is_some_and(|api| api.is_empty() || model.api().name() != api)
        {
            return Err(Error::Route);
        }
        Ok(())
    }

    fn request(
        &self,
        route: &Language<'_>,
        authorize: impl FnOnce(&Resolved<'_>) -> Option<sdk::Request>,
    ) -> Result<sdk::Request, Error> {
        self.check_route(route)?;
        let request = route.prepare(authorize)?;
        self.verify_api(&request.model)?;
        Ok(request)
    }

    pub(super) async fn finish<T>(
        &self,
        work: impl IntoFuture<Output = sdk::Result<T>>,
    ) -> Result<T, Error> {
        let result = self.retirement.0.wait(work).await?;
        self.catalog.snapshot().map_err(|_| Error::Unavailable)?;
        result.map_err(|error| failure(&error))
    }

    /// Submit one reviewed request. Revocation drops a stalled call.
    ///
    /// # Errors
    /// Refuses another connection, a denied or stale request and provider failures.
    pub async fn text(
        &self,
        route: &Language<'_>,
        authorize: impl FnOnce(&Resolved<'_>) -> Option<sdk::Request>,
    ) -> Result<String, Error> {
        let request = self.request(route, authorize)?;
        self.finish(self.client.text(request)).await
    }

    /// Start a revocable stream. Revocation also interrupts a stalled read.
    ///
    /// # Errors
    /// Reports the same admission and dispatch failures as [`Self::text`].
    pub async fn stream(
        &self,
        route: &Language<'_>,
        authorize: impl FnOnce(&Resolved<'_>) -> Option<sdk::Request>,
    ) -> Result<CheckedStream<'a>, Error> {
        let request = self.request(route, authorize)?;
        let gemini = super::gemini::Finish::for_request(&request);
        let stream = self.finish(self.client.stream(request)).await?;
        Ok(CheckedStream {
            gemini,
            catalog: self.catalog,
            inner: Some(stream),
            revocation: Some(self.revocation()),
        })
    }

    /// Revoke all pending use and close the owned SDK client.
    pub async fn close(self) {
        self.retirement.0.revoke();
        self.client.close().await;
    }
}
