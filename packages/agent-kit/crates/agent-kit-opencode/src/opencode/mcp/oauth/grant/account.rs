//! One selected account on one reviewed MCP resource. Keep this in the
//! same exclusive lease as the application's confidential account store.
use super::super::Registered;
use super::{Client, Error, Grant, Post, Response, usable};
use std::sync::Arc;

/// Omitting scope requests the original grant. Allow that only if the
/// application still authorizes the full original scope for this account.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScopeRetry {
    Never,
    AllowOriginal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renewal {
    Replaced,
    NeedsAuth,
    /// Early renewal was refused. Only the current access token remains,
    /// subject to the caller's expiry check.
    CurrentOnly,
    /// A newer sign-in or rotation already replaced this presentation.
    Superseded,
}

/// Keep with the outgoing request. Contains no credential.
pub struct Presentation(Arc<()>);

/// Bind one selected principal to a client, even while signed out. No
/// search for another credential or automatic network operation occurs.
pub struct Account<'a> {
    client: &'a Client<'a>,
    current: Option<Grant>,
    generation: Arc<()>,
    presented: bool,
    closing: bool,
    client_rejected: bool,
}

fn rejection(reply: &Response) -> Option<&str> {
    if !matches!(reply.status, 400 | 401)
        || reply.body.get("access_token").is_some()
        || reply.body.get("refresh_token").is_some()
    {
        return None;
    }
    match (reply.body.get("error"), reply.body.get("code")) {
        (Some(e), Some(c)) if e != c => None,
        (Some(e), _) | (None, Some(e)) => e.as_str(),
        (None, None) => None,
    }
}

impl<'a> Account<'a> {
    #[must_use]
    pub fn new(client: &'a Client<'a>) -> Self {
        Self {
            client,
            current: None,
            generation: Arc::new(()),
            presented: false,
            closing: false,
            client_rejected: false,
        }
    }

    /// Stable storage key component. Include server and resource identity
    /// as well. A refusal leaves the application-selected principal intact.
    #[must_use]
    pub fn principal(&self) -> &str {
        self.client.provider.principal
    }

    /// Install a new sign-in or restore a trusted entry. Check grant
    /// lifetime and permissions in the application before use.
    ///
    /// # Errors
    /// Rejects a foreign grant or closing connection without replacing state.
    pub fn install(&mut self, grant: Grant) -> Result<(), Error> {
        self.client.provider.plan.remote_login()?;
        if self.closing || !grant.bound(self.client) || !usable(&grant.access_token) {
            return Err(Error::Settings);
        }
        self.generation = Arc::new(());
        self.current = Some(grant);
        self.presented = false;
        self.client_rejected = false;
        Ok(())
    }

    /// Drop this exact dynamic registration after an explicit client
    /// rejection during renewal. A rejected grant alone leaves it intact.
    /// Call under the account lease and commit the result with [`Self::saved`].
    /// On early refusal the application may defer this until sign-in is
    /// required. Installing a new grant cancels any pending rejection.
    pub fn discard_rejected_registration(&mut self, cached: &mut Option<Registered>) -> bool {
        if self.client.provider.plan.current()
            && self.client_rejected
            && cached
                .as_ref()
                .is_some_and(|entry| self.client.matches_registration(entry))
        {
            *cached = None;
            self.client_rejected = false;
            return true;
        }
        false
    }

    /// Persist this value atomically after each change. An empty value
    /// invalidates the credential in place. Keep the account selected.
    #[must_use]
    pub fn saved(&self) -> Option<&Grant> {
        self.current.as_ref()
    }

    /// Obtain the current token for a request to this exact resource.
    /// The caller checks permissions, expiration and endpoint identity.
    pub fn present(&mut self, resource: &str) -> Option<(&str, Presentation)> {
        self.client.provider.plan.remote_login().ok()?;
        if resource != self.client.provider.resource || self.closing {
            return None;
        }
        let grant = self.current.as_ref()?;
        self.presented = true;
        Some((
            &grant.access_token,
            Presentation(Arc::clone(&self.generation)),
        ))
    }

    /// Mark the connection closing before transport cleanup. Offer only
    /// an already presented, still current token, once. Never refresh here.
    pub fn close(&mut self, resource: &str) -> Option<&str> {
        self.closing = true;
        self.client.provider.plan.remote_login().ok()?;
        if !std::mem::take(&mut self.presented) || resource != self.client.provider.resource {
            return None;
        }
        Some(&self.current.as_ref()?.access_token)
    }

    /// Respond to a resource's 401 using the corresponding presentation.
    /// A late refusal cannot invalidate a replacement or another account.
    ///
    /// # Errors
    /// Refuses a closed connection and propagates exchange failures.
    /// Persist [`Self::saved`] before another operation, even on error.
    pub fn unauthorized(
        &mut self,
        presentation: Presentation,
        policy: ScopeRetry,
        send: impl FnMut(Post<'_>) -> Result<Response, Error>,
    ) -> Result<Renewal, Error> {
        if self.closing {
            return Err(Error::Settings);
        }
        let Presentation(generation) = presentation;
        if !Arc::ptr_eq(&self.generation, &generation) {
            return Ok(Renewal::Superseded);
        }
        self.rotate(false, policy, send)
    }

    /// Refresh ahead of expiry at the caller's chosen time.
    /// A definitive refusal retires the refresh token. The host decides
    /// whether the current access token is still usable.
    /// Retry only an explicit scoped request rejected with invalid scope,
    /// at most once, if the application permits the original grant.
    /// Persist [`Self::saved`] after every outcome, including errors.
    ///
    /// # Errors
    /// Closing prevents dispatch. An ambiguous exchange requires sign-in.
    pub fn refresh(
        &mut self,
        policy: ScopeRetry,
        send: impl FnMut(Post<'_>) -> Result<Response, Error>,
    ) -> Result<Renewal, Error> {
        self.rotate(true, policy, send)
    }

    fn rotate(
        &mut self,
        early: bool,
        policy: ScopeRetry,
        mut send: impl FnMut(Post<'_>) -> Result<Response, Error>,
    ) -> Result<Renewal, Error> {
        self.client.provider.plan.remote_login()?;
        if self.closing {
            return Err(Error::Settings);
        }
        let mut grant = self.current.take().ok_or(Error::Settings)?;
        // A missing replacement (including a lost reply) retires every
        // presentation. Only an early refusal can preserve this generation.
        let previous = std::mem::replace(&mut self.generation, Arc::new(()));
        if grant.refresh_token.is_none() {
            if early {
                self.generation = previous;
                self.current = Some(grant);
                return Ok(Renewal::CurrentOnly);
            }
            return Ok(Renewal::NeedsAuth);
        }
        let (token, mut reply) = grant.renew(self.client, true, &mut send)?;
        if policy == ScopeRetry::AllowOriginal
            && reply.status == 400
            && !grant.scope.is_empty()
            && rejection(&reply) == Some("invalid_scope")
        {
            reply = grant.renew(self.client, false, send)?.1;
        }
        let refused = rejection(&reply);
        self.client_rejected = matches!(refused, Some("invalid_client" | "unauthorized_client"));
        if reply.status == 401 || refused == Some("invalid_grant") || self.client_rejected {
            if early {
                grant.refresh_token = None;
                self.generation = previous;
                self.current = Some(grant);
                return Ok(Renewal::CurrentOnly);
            }
            return Ok(Renewal::NeedsAuth);
        }
        let replacement = self.client.decode(&reply, grant.scope(), Some(token))?;
        self.current = Some(replacement);
        self.presented = false;
        Ok(Renewal::Replaced)
    }
}
