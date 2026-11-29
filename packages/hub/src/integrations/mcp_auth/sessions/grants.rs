//! Tokens Hub issues to agents for a session through the passthrough, and the
//! remote login an agent's native login starts when no usable session exists.
//! Records keep only digests of local tokens.

use super::{Completed, Session, Sessions, lock};
use crate::integrations::mcp_auth::key::SessionKey;
use crate::integrations::mcp_auth::record::{Grant, State};
use crate::integrations::mcp_auth::store::StoreError;
use crate::integrations::mcp_auth::{oauth, record};
use std::{sync::Arc, time::Instant};

/// Local grants kept per session; the oldest is dropped beyond this.
const GRANTS_PER_SESSION: usize = 64;
/// Lifetime of a local access token when the remote one has no expiry.
const UNBOUNDED_ACCESS: u64 = 60 * 60;

pub(crate) use super::super::private_wire::{GrantError, Issued, Remote, RemoteData, token};

/// The SHA-256 digest of a token, in hex.
pub(crate) fn digest(token: &str) -> String {
    crate::interface::hash::digest(token.as_bytes())
}

impl Sessions {
    /// Index a loaded session's unexpired local access tokens.
    pub(super) fn index(&self, session: &Session) {
        let record = lock(&session.record);
        let mut index = lock(&self.grant_index);
        for grant in &record.grants {
            index.insert(grant.access.clone(), session.id.clone());
        }
    }

    pub(super) fn unindex(&self, grants: &[Grant]) {
        let mut index = lock(&self.grant_index);
        for grant in grants {
            index.remove(&grant.access);
        }
    }

    /// Whether an agent's login for `key` can reuse the current remote login
    /// without a consent page: it serves requests now, and the server has not
    /// asked for more scopes since. A step-up challenge, kept until the next
    /// remote login completes, sends the agent's login to remote consent.
    pub(crate) fn reusable(&self, key: &SessionKey) -> bool {
        let id = key.id();
        !lock(&self.challenges).contains_key(&id)
            && self.session(&id).is_some_and(|session| {
                lock(&session.record).state == State::Ready && lock(&session.secret).is_some()
            })
    }

    /// The session a local access token belongs to, if it is current.
    pub(crate) fn authorize(&self, access_token: &str) -> Option<SessionKey> {
        let access = digest(access_token);
        let id = lock(&self.grant_index).get(&access).cloned()?;
        let session = self.session(&id)?;
        let record = lock(&session.record);
        let now = record::now();
        // Store availability is checked separately after validating the local
        // grant. A locked store does not invalidate the client's credentials.
        let current = record.state != State::NeedsLogin
            && record
                .grants
                .iter()
                .any(|grant| grant.access == access && grant.access_expires_at > now);
        current.then(|| record.key.clone())
    }

    /// Issue new local tokens for `client_id` on `key`'s session.
    pub(crate) fn issue(&self, key: &SessionKey, client_id: &str) -> Result<Issued, GrantError> {
        self.grant(key, client_id, None)
    }

    /// Exchange a local refresh token for new local tokens. The remote login
    /// is not refreshed for it; reusing a replaced refresh token revokes the
    /// grant it belonged to.
    pub(crate) fn refresh_grant(
        &self,
        refresh_token: &str,
        client_id: &str,
    ) -> Result<Issued, GrantError> {
        let _writer = self
            .authority
            .enter()
            .map_err(|_| GrantError::Unavailable("Credential authority is changing".into()))?;
        let presented = digest(refresh_token);
        let sessions: Vec<_> = lock(&self.table).values().cloned().collect();
        for session in sessions {
            let transaction = self.transaction(&session.id);
            let changing = lock(&transaction);
            if !self.current(&session) {
                continue;
            }
            let refreshing = lock(&session.refreshing);
            let mut record = lock(&session.record);
            if let Some(index) = record.grants.iter().position(|grant| {
                grant.previous.as_deref() == Some(presented.as_str())
                    && grant.client_id == client_id
            }) {
                let mut next = record.clone();
                next.grants.remove(index);
                self.commit_grants(&session, &mut record, next)?;
                return Err(GrantError::InvalidGrant);
            }
            let Some(_) = record
                .grants
                .iter()
                .position(|grant| grant.refresh == presented && grant.client_id == client_id)
            else {
                continue;
            };
            let key = record.key.clone();
            drop(record);
            drop(refreshing);
            drop(changing);
            return self.grant(&key, client_id, Some(presented));
        }
        Err(GrantError::InvalidGrant)
    }

    /// Revoke the local grant a token belongs to. Unknown tokens are ignored,
    /// as RFC 7009 asks.
    pub(crate) fn revoke_grant(&self, token: &str) -> Result<(), GrantError> {
        let _writer = self
            .authority
            .enter()
            .map_err(|_| GrantError::Unavailable("Credential authority is changing".into()))?;
        let presented = digest(token);
        let sessions: Vec<_> = lock(&self.table).values().cloned().collect();
        for session in sessions {
            let transaction = self.transaction(&session.id);
            let _transaction = lock(&transaction);
            if !self.current(&session) {
                continue;
            }
            let _changing = lock(&session.refreshing);
            let mut record = lock(&session.record);
            let mut next = record.clone();
            next.grants
                .retain(|grant| grant.access != presented && grant.refresh != presented);
            if next.grants.len() != record.grants.len() {
                return self.commit_grants(&session, &mut record, next);
            }
        }
        Ok(())
    }

    fn grant(
        &self,
        key: &SessionKey,
        client_id: &str,
        previous: Option<String>,
    ) -> Result<Issued, GrantError> {
        let _writer = self
            .authority
            .enter()
            .map_err(|_| GrantError::Unavailable("Credential authority is changing".into()))?;
        // Make sure the remote token is current, so the local one can match its lifetime.
        match self.bearer(key) {
            Ok(_) => {}
            Err(super::Need::Unavailable(reason)) => return Err(GrantError::Unavailable(reason)),
            Err(_) => return Err(GrantError::InvalidGrant),
        }
        let transaction = self.transaction(&key.id());
        let _transaction = lock(&transaction);
        let session = self.session(&key.id()).ok_or(GrantError::InvalidGrant)?;
        let _changing = lock(&session.refreshing);
        let access_token = token()?;
        let refresh_token = token()?;
        let now = record::now();
        let mut record = lock(&session.record);
        if record.state != State::Ready {
            return Err(GrantError::InvalidGrant);
        }
        let mut next = record.clone();
        if let Some(previous) = &previous {
            let Some(index) = next
                .grants
                .iter()
                .position(|grant| grant.refresh == *previous && grant.client_id == client_id)
            else {
                return Err(GrantError::InvalidGrant);
            };
            next.grants.remove(index);
        }
        let expires_at = record
            .expires_at
            .filter(|at| *at > now)
            .unwrap_or(now + UNBOUNDED_ACCESS);
        let grant = Grant {
            client_id: client_id.to_owned(),
            access: digest(&access_token),
            access_expires_at: expires_at,
            refresh: digest(&refresh_token),
            previous,
            issued_at: now,
        };
        next.grants.push(grant);
        if next.grants.len() > GRANTS_PER_SESSION {
            next.grants.remove(0);
        }
        let scope = (!record.scopes.is_empty()).then(|| record.scopes.join(" "));
        self.commit_grants(&session, &mut record, next)?;
        Ok(Issued {
            access_token,
            refresh_token,
            expires_in: expires_at - now,
            scope,
        })
    }

    /// Publish grant authority only after its record is durable. An interrupted
    /// publication remains unusable in memory and on reopening, instead of
    /// restoring a grant the source may already have revoked.
    fn commit_grants(
        &self,
        session: &Session,
        record: &mut crate::integrations::mcp_auth::record::Record,
        next: crate::integrations::mcp_auth::record::Record,
    ) -> Result<(), GrantError> {
        use crate::integrations::mcp_auth::record::Intent;
        self.records
            .begin(&session.id, Intent::Grants)
            .and_then(|()| self.records.save(&next))
            .and_then(|()| self.records.finish(&session.id, Intent::Grants))
            .map_err(|_| {
                // Publication may already have revoked/rotated grants. Match
                // interrupted-intent recovery before releasing the record lock;
                // neither access nor refresh may use the old live authority.
                self.unindex(&record.grants);
                record.grants.clear();
                // Local grants do not consume the remote OAuth credential.
                // Preserve it so another native login can reuse it safely.
                let _ = self
                    .records
                    .save(record)
                    .and_then(|()| self.records.finish(&session.id, Intent::Grants));
                GrantError::Unavailable("The local grant change could not be committed".into())
            })?;
        self.unindex(&record.grants);
        let mut index = lock(&self.grant_index);
        for grant in &next.grants {
            index.insert(grant.access.clone(), session.id.clone());
        }
        *record = next;
        Ok(())
    }

    /// Start a remote login for `key` through Hub's own client, returning to
    /// `redirect_uri`. The caller sends the browser to [`Remote::url`].
    pub(crate) fn begin_remote(
        self: &Arc<Self>,
        key: &SessionKey,
        redirect_uri: &str,
    ) -> Result<Remote, String> {
        let _writer = self
            .authority
            .enter()
            .map_err(|_| "Credential authority is changing".to_owned())?;
        let id = key.id();
        let transaction = self.transaction(&id);
        let _transaction = lock(&transaction);
        match self.store.read(&id) {
            Err(StoreError::Unavailable(reason)) => {
                return Err(format!(
                    "No usable credential store ({reason}). Hub keeps MCP logins only in the operating system's credential store."
                ));
            }
            Err(StoreError::Locked) => {
                return Err("The credential store is locked; unlock it and try again".into());
            }
            _ => {}
        }
        let hold = self
            .operation_hold()
            .map_err(|_| "Hub's manager is stopping; try again".to_owned())?;
        let challenge = lock(&self.challenges).get(&id).cloned();
        let discovery = oauth::discover(&self.http, &key.resource, challenge.as_ref())
            .map_err(|error| error.to_string())?;
        let client = match &key.client_id {
            Some(client_id) => oauth::Client {
                client_id: client_id.clone(),
                client_secret: None,
                redirect_uri: redirect_uri.to_owned(),
            },
            None => self.registered_client(
                self.session(&id).as_deref(),
                &discovery,
                redirect_uri.to_owned(),
            )?,
        };
        let pkce = oauth::Pkce::new().map_err(|error| error.to_string())?;
        let state = oauth::random_state().map_err(|error| error.to_string())?;
        let url = oauth::authorization_url(
            &discovery.authorization,
            &client,
            &pkce,
            &state,
            &key.resource,
            &discovery.scopes,
        )
        .map_err(|error| error.to_string())?;
        Ok(Remote {
            key: key.clone(),
            url,
            state,
            started: Instant::now(),
            client,
            discovery,
            pkce,
            _hold: hold,
        })
    }

    /// Finish a remote login with the code the browser brought back.
    pub(crate) fn finish_remote(&self, remote: &Remote, code: &str) -> Result<(), String> {
        let _writer = self
            .authority
            .enter()
            .map_err(|_| "Credential authority is changing".to_owned())?;
        let transaction = self.transaction(&remote.key.id());
        let _transaction = lock(&transaction);
        let tokens = oauth::exchange(
            &self.http,
            &remote.discovery.authorization,
            &remote.client,
            code,
            &remote.pkce,
            &remote.key.resource,
        )
        .map_err(|error| error.to_string())?;
        let id = remote.key.id();
        let created = self
            .session(&id)
            .map(|session| lock(&session.record).created_at);
        self.store_login_locked(&Completed {
            registered: remote.key.client_id.is_none(),
            key: &remote.key,
            client: &remote.client,
            discovery: &remote.discovery,
            tokens: &tokens,
            created,
        })?;
        lock(&self.challenges).remove(&id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_are_stable_hex_and_tokens_differ() {
        assert_eq!(digest("acme").len(), 64);
        assert_eq!(digest("acme"), digest("acme"));
        assert_ne!(digest("acme"), digest("acme2"));
        let (a, b) = (token().unwrap(), token().unwrap());
        assert_ne!(*a, *b);
        assert_eq!(a.len(), 43);
    }
}
