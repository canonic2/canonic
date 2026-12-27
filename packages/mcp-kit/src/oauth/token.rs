//! The token, revocation and registration endpoints and client authentication.

use super::{
    AuthorizationServer, ClientAuth, RegisteredClient, client,
    client_assertion::Failure as AssertionFailure,
    expiry,
    flow::form_body,
    store::{AccessRecord, CodeTake, FamilyRecord, Rotated, Rotation},
    wire,
};
use crate::{
    content::decode_base64,
    http::{Response, auth},
};
use serde_json::json;
use std::{
    collections::HashMap,
    time::{Duration, SystemTime},
};

/// Fresh tokens for a family generation.
struct Issued {
    access: String,
    access_record: AccessRecord,
    refresh: String,
    refresh_digest: super::Digest,
    refresh_expires_at: SystemTime,
}

impl AuthorizationServer {
    pub(super) fn token(&self, headers: &[(&str, &[u8])], body: &[u8]) -> Response {
        let now = self.now();
        // Retention follows lifetimes, not traffic; a failed purge waits for the next request.
        let _ = self.store.purge_expired(now, super::PURGE_PER_REQUEST);
        let Some(form) = form_body(headers, body) else {
            return invalid_request("The request must be a form without repeated fields");
        };
        let client = match self.authenticate(headers, &form, now) {
            Ok(client) => client,
            Err(response) => return *response,
        };
        let now = self.now();
        if form
            .get("resource")
            .is_some_and(|resource| !self.is_resource(resource))
        {
            return wire::oauth_error(400, "invalid_target", "The token is only for this server");
        }
        match form.get("grant_type").map(String::as_str) {
            Some("authorization_code") => self.exchange_code(&client, &form, now),
            Some("refresh_token") => self.refresh(&client, &form, now),
            Some("client_credentials") => self.client_grant(&client, &form, now),
            Some(super::JWT_BEARER_GRANT) => self.assertion_grant(&client, &form, now),
            _ => unsupported_grant(),
        }
    }

    /// A generation-0 family without a refresh token and its one access
    /// token, for a grant that issues only an access token.
    pub(super) fn single_grant(
        &self,
        client: &client::Client,
        subject: String,
        scopes: &[String],
        now: SystemTime,
    ) -> Result<(String, FamilyRecord, AccessRecord), getrandom::Error> {
        let (family_id, access, unused) =
            (wire::identifier()?, wire::secret("at_")?, wire::secret("")?);
        let expires_at = now + self.lifetimes.access;
        let access_record = AccessRecord {
            digest: wire::digest(&access),
            family_id: family_id.clone(),
            scopes: scopes.to_vec(),
            expires_at,
        };
        // Generation 0 has no refresh token: no presented token can name it.
        let family = FamilyRecord {
            id: family_id,
            subject,
            client_id: client.id.clone(),
            requires_private_key: client.uses_private_key(),
            scopes: scopes.to_vec(),
            resource: self.resource.clone(),
            created_at: now,
            expires_at,
            proof: wire::digest(&format!("rf_{unused}")),
            generation: 0,
            refresh: wire::digest(&format!("rt_{unused}")),
            refresh_expires_at: expires_at,
            previous: None,
            access: access_record.digest,
        };
        Ok((access, family, access_record))
    }

    /// The `client_credentials` grant: an access token for the client itself,
    /// with no user and no refresh token (RFC 6749 §4.4).
    fn client_grant(
        &self,
        client: &client::Client,
        form: &HashMap<String, String>,
        now: SystemTime,
    ) -> Response {
        if !client.machine || !client.confidential() {
            return wire::oauth_error(
                400,
                "unauthorized_client",
                "This client may not use client_credentials",
            );
        }
        let allowed = self.allowed_scopes(client);
        let scopes = match form.get("scope") {
            Some(scope) => {
                let scopes = scope.split(' ').map(str::to_owned).collect::<Vec<_>>();
                let valid = scopes.len() <= super::MAX_REQUESTED_SCOPES
                    && scopes
                        .iter()
                        .all(|scope| auth::valid_scope(scope) && allowed.contains(scope));
                if !valid {
                    return wire::oauth_error(400, "invalid_scope", "The scope is not allowed");
                }
                scopes
            }
            None => self
                .default_scopes
                .iter()
                .filter(|scope| allowed.contains(scope))
                .cloned()
                .collect(),
        };
        let Ok((access, family, access_record)) =
            self.single_grant(client, client.id.clone(), &scopes, now)
        else {
            return unavailable();
        };
        if self
            .store
            .create_client_grant(family, access_record, self.client_grants)
            .is_err()
        {
            return unavailable();
        }
        access_only(&access, &scopes, self.lifetimes.access)
    }

    fn exchange_code(
        &self,
        client: &client::Client,
        form: &HashMap<String, String>,
        now: SystemTime,
    ) -> Response {
        let invalid = |description| wire::oauth_error(400, "invalid_grant", description);
        let (Some(code), Some(redirect_uri), Some(verifier)) = (
            form.get("code"),
            form.get("redirect_uri"),
            form.get("code_verifier"),
        ) else {
            return invalid_request("code, redirect_uri and code_verifier are required");
        };
        let code = wire::digest(code);
        let record = match self
            .store
            .take_code(&code, &client.id, client.uses_private_key(), now)
        {
            Ok(CodeTake::Taken(record)) => record,
            Ok(CodeTake::Reused(family)) => {
                // A second redemption means the code leaked: end what it produced.
                if self.store.revoke_family(&family).is_err() {
                    return unavailable();
                }
                return invalid("The authorization code was already used");
            }
            Ok(CodeTake::Unknown) => return invalid("The authorization code is not valid"),
            Err(_) => return unavailable(),
        };
        let pkce = (43..=128).contains(&verifier.len())
            && wire::unreserved(verifier)
            && wire::challenge(verifier) == record.challenge;
        let allowed = self.allowed_scopes(client);
        if record.client_id != client.id
            || (record.requires_private_key && !client.uses_private_key())
            || record.resource != self.resource
            || !client.redirects_to(redirect_uri)
            || !record.scopes.iter().all(|scope| allowed.contains(scope))
            || record.redirect_uri != *redirect_uri
            || !pkce
        {
            return invalid("The authorization code does not match this request");
        }
        let family_expires = now + self.lifetimes.family;
        let Ok(family_secret) = wire::secret("") else {
            return unavailable();
        };
        let Ok(issued) = self.issue(
            &record.family_id,
            1,
            &family_secret,
            &record.scopes,
            now,
            family_expires,
        ) else {
            return unavailable();
        };
        let family = FamilyRecord {
            id: record.family_id,
            subject: record.subject,
            client_id: record.client_id,
            requires_private_key: record.requires_private_key || client.uses_private_key(),
            scopes: record.scopes,
            resource: record.resource,
            created_at: now,
            expires_at: family_expires,
            proof: proof(&family_secret),
            generation: 1,
            refresh: issued.refresh_digest,
            refresh_expires_at: issued.refresh_expires_at,
            previous: None,
            access: issued.access_record.digest,
        };
        let scopes = issued.access_record.scopes.clone();
        match self
            .store
            .create_family(&code, family, issued.access_record.clone())
        {
            Ok(true) => tokens(&issued, &scopes, now),
            // A replay between redemption and creation revoked this family.
            Ok(false) => invalid("The authorization code was already used"),
            Err(_) => unavailable(),
        }
    }

    fn refresh(
        &self,
        client: &client::Client,
        form: &HashMap<String, String>,
        now: SystemTime,
    ) -> Response {
        let invalid = || wire::oauth_error(400, "invalid_grant", "The refresh token is not valid");
        let Some(token) = form.get("refresh_token") else {
            return invalid_request("refresh_token is required");
        };
        let Some((family_id, generation, family_secret)) = parse_refresh(token) else {
            return invalid();
        };
        let family = match self.store.get_family(family_id, now) {
            Ok(Some(family)) if family.belongs_to(client) && family.resource == self.resource => {
                family
            }
            Ok(_) => return invalid(),
            Err(_) => return unavailable(),
        };
        // A generation the family has not reached was never issued.
        let Some(next) = family
            .generation
            .checked_add(1)
            .filter(|_| generation <= family.generation)
        else {
            return invalid();
        };
        let presented = wire::digest(token);
        let proof = proof(family_secret);
        if let Err(reason) = family.check_refresh(
            generation,
            &presented,
            &proof,
            now,
            self.lifetimes.refresh_grace,
        ) {
            if matches!(reason, Rotated::Reused) && self.store.revoke_family(family_id).is_err() {
                return unavailable();
            }
            return invalid();
        }
        // Stored consent can outlive a change to the client's scope policy.
        let allowed = self.allowed_scopes(client);
        let scopes = match form.get("scope") {
            Some(scope) => {
                let scopes = scope.split(' ').map(str::to_owned).collect::<Vec<_>>();
                if !scopes
                    .iter()
                    .all(|scope| family.scopes.contains(scope) && allowed.contains(scope))
                {
                    return wire::oauth_error(400, "invalid_scope", "Scopes may only narrow");
                }
                scopes
            }
            None => family
                .scopes
                .iter()
                .filter(|scope| allowed.contains(scope))
                .cloned()
                .collect(),
        };
        if scopes.is_empty() && !family.scopes.is_empty() {
            return invalid();
        }
        // The new token carries the presented family secret; it commits only
        // when the presented token checks out, so a forged secret never does.
        let Ok(issued) = self.issue(
            family_id,
            next,
            family_secret,
            &scopes,
            now,
            family.expires_at,
        ) else {
            return unavailable();
        };
        let rotation = Rotation {
            family_id: family_id.to_owned(),
            generation,
            expected: family.generation,
            presented,
            proof,
            refresh: issued.refresh_digest,
            refresh_expires_at: issued.refresh_expires_at,
            access: issued.access_record.clone(),
            grace: self.lifetimes.refresh_grace,
        };
        match self.store.rotate(rotation, now) {
            Ok(Rotated::Rotated(_)) => tokens(&issued, &scopes, now),
            Ok(Rotated::Reused) => {
                if self.store.revoke_family(family_id).is_err() {
                    return unavailable();
                }
                invalid()
            }
            Ok(Rotated::Unknown) => invalid(),
            // A concurrent refresh won; the family and its tokens are unchanged.
            Ok(Rotated::Stale) | Err(_) => unavailable(),
        }
    }

    /// Generates an access token and a refresh token for `generation`.
    fn issue(
        &self,
        family_id: &str,
        generation: u64,
        family_secret: &str,
        scopes: &[String],
        now: SystemTime,
        family_expires: SystemTime,
    ) -> Result<Issued, getrandom::Error> {
        let access = wire::secret("at_")?;
        let refresh = format!(
            "rt_{family_id}.{generation}.{family_secret}.{}",
            wire::secret("")?
        );
        Ok(Issued {
            access_record: AccessRecord {
                digest: wire::digest(&access),
                family_id: family_id.to_owned(),
                scopes: scopes.to_vec(),
                expires_at: expiry(now, self.lifetimes.access, Some(family_expires)),
            },
            access,
            refresh_digest: wire::digest(&refresh),
            refresh,
            refresh_expires_at: expiry(now, self.lifetimes.refresh_idle, Some(family_expires)),
        })
    }

    pub(super) fn revoke(&self, headers: &[(&str, &[u8])], body: &[u8]) -> Response {
        let Some(form) = form_body(headers, body) else {
            return invalid_request("The request must be a form without repeated fields");
        };
        let client = match self.authenticate(headers, &form, self.now()) {
            Ok(client) => client,
            Err(response) => return *response,
        };
        let Some(token) = form.get("token") else {
            return invalid_request("token is required");
        };
        let now = self.now();
        let family = if token.starts_with("at_") {
            match self.store.lookup_access(&wire::digest(token), now) {
                Ok(found) => found.map(|(_, family)| family),
                Err(_) => return unavailable(),
            }
        } else if let Some((family_id, _, _)) = parse_refresh(token) {
            let presented = wire::digest(token);
            match self.store.get_family(family_id, now) {
                Ok(family) => family.filter(|family| {
                    family.refresh.matches(&presented)
                        || family
                            .previous
                            .is_some_and(|(previous, _)| previous.matches(&presented))
                }),
                Err(_) => return unavailable(),
            }
        } else {
            None
        };
        if let Some(family) = family.filter(|family| family.belongs_to(&client))
            && self.store.revoke_family(&family.id).is_err()
        {
            return unavailable();
        }
        wire::json(200, &json!({}))
    }

    pub(super) fn register(&self, headers: &[(&str, &[u8])], body: &[u8]) -> Response {
        let Some(registrar) = &self.registrar else {
            return wire::page(404, "Not found");
        };
        let json = headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("content-type")
                && std::str::from_utf8(value).is_ok_and(|value| {
                    value
                        .split(';')
                        .next()
                        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
                })
        });
        if !json {
            return invalid_request("The registration must be application/json");
        }
        let request = match client::registration(body) {
            Ok(request) => request,
            Err(reason) => return wire::oauth_error(400, "invalid_client_metadata", reason),
        };
        let confidential = request.auth != ClientAuth::None;
        let (Ok(client_id), Ok(secret)) = (wire::identifier(), wire::secret("cs_")) else {
            return unavailable();
        };
        let registered = RegisteredClient {
            client_id: format!("mcp_{client_id}"),
            client_name: request.name,
            redirect_uris: request.redirect_uris,
            auth: request.auth,
            secret: confidential.then(|| wire::digest(&format!("cs_{secret}"))),
        };
        if let Err(reason) = registrar.register(&registered) {
            return wire::oauth_error(400, "invalid_client_metadata", &reason);
        }
        let issued_at = self
            .now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut reply = json!({
            "client_id": registered.client_id,
            "client_id_issued_at": issued_at,
            "redirect_uris": registered.redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": registered.auth.name(),
        });
        if let Some(name) = &registered.client_name {
            reply["client_name"] = json!(name);
        }
        if confidential {
            reply["client_secret"] = json!(secret);
            reply["client_secret_expires_at"] = json!(0);
        }
        wire::json(201, &reply)
    }

    /// Authenticates the client by its registered method.
    fn authenticate(
        &self,
        headers: &[(&str, &[u8])],
        form: &HashMap<String, String>,
        now: SystemTime,
    ) -> Result<client::Client, Box<Response>> {
        let authorization = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"));
        let basic = authorization
            .and_then(|(_, value)| std::str::from_utf8(value).ok())
            .and_then(|value| {
                let (scheme, credentials) = value.split_once(' ')?;
                scheme
                    .eq_ignore_ascii_case("Basic")
                    .then_some(credentials.trim())
            });
        let refuse = |basic: bool| {
            let mut response =
                wire::oauth_error(401, "invalid_client", "Client authentication failed");
            if basic {
                response
                    .headers
                    .push(("WWW-Authenticate", "Basic realm=\"oauth\"".into()));
            }
            Box::new(response)
        };
        if form.contains_key("client_assertion") || form.contains_key("client_assertion_type") {
            if authorization.is_some() {
                return Err(refuse(basic.is_some()));
            }
            return self
                .authenticate_assertion(form, now)
                .map_err(|failure| match failure {
                    AssertionFailure::Invalid => refuse(false),
                    AssertionFailure::Unavailable => Box::new(unavailable()),
                });
        }
        let (client_id, secret, method) = if let Some(credentials) = basic {
            // RFC 6749 §2.3.1: both parts are form-encoded before base64.
            let decoded = decode_base64(credentials, 2048)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok());
            let parts = decoded
                .as_deref()
                .and_then(|text| text.split_once(':'))
                .and_then(|(id, secret)| {
                    Some((wire::decode_component(id)?, wire::decode_component(secret)?))
                });
            let Some((id, secret)) = parts else {
                return Err(refuse(true));
            };
            (id, Some(secret), ClientAuth::SecretBasic)
        } else {
            let Some(id) = form.get("client_id") else {
                return Err(refuse(false));
            };
            match form.get("client_secret") {
                Some(secret) => (id.clone(), Some(secret.clone()), ClientAuth::SecretPost),
                None => (id.clone(), None, ClientAuth::None),
            }
        };
        if form
            .get("client_id")
            .is_some_and(|form_id| *form_id != client_id)
        {
            return Err(refuse(basic.is_some()));
        }
        let client = self
            .client(&client_id)
            .map_err(|_| refuse(basic.is_some()))?;
        // Secret-based clients may send their secret either way.
        let method_fits = match client.auth {
            ClientAuth::None => method == ClientAuth::None,
            ClientAuth::SecretBasic | ClientAuth::SecretPost => method != ClientAuth::None,
            ClientAuth::PrivateKeyJwt => false,
        };
        let authenticated = method_fits
            && secret
                .as_deref()
                .is_none_or(|secret| client.secret_matches(secret));
        if !authenticated {
            return Err(refuse(
                basic.is_some() || client.auth == ClientAuth::SecretBasic,
            ));
        }
        Ok(client)
    }
}

impl FamilyRecord {
    fn belongs_to(&self, client: &client::Client) -> bool {
        self.client_id == client.id && (!self.requires_private_key || client.uses_private_key())
    }
}

/// The family ID, generation and family secret of an
/// `rt_{family}.{generation}.{secret}.{random}` token.
fn parse_refresh(token: &str) -> Option<(&str, u64, &str)> {
    let mut parts = token.strip_prefix("rt_")?.split('.');
    let (Some(family), Some(generation), Some(secret), Some(random), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return None;
    };
    let generation = generation
        .parse()
        .ok()
        .filter(|generation| *generation > 0)?;
    [family, secret, random]
        .iter()
        .all(|part| !part.is_empty())
        .then_some((family, generation, secret))
}

/// The digest of a family secret, as [`FamilyRecord::proof`] holds it.
fn proof(family_secret: &str) -> super::Digest {
    wire::digest(&format!("rf_{family_secret}"))
}

/// The successful token response.
fn tokens(issued: &Issued, scopes: &[String], now: SystemTime) -> Response {
    let expires_in = issued
        .access_record
        .expires_at
        .duration_since(now)
        .unwrap_or_default()
        .as_secs();
    wire::json(
        200,
        &json!({
            "access_token": issued.access,
            "token_type": "Bearer",
            "expires_in": expires_in,
            "refresh_token": issued.refresh,
            "scope": scopes.join(" "),
        }),
    )
}

/// The response of a grant that issues only an access token.
pub(super) fn access_only(access: &str, scopes: &[String], lifetime: Duration) -> Response {
    wire::json(
        200,
        &json!({
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": lifetime.as_secs(),
            "scope": scopes.join(" "),
        }),
    )
}

pub(super) fn unsupported_grant() -> Response {
    wire::oauth_error(
        400,
        "unsupported_grant_type",
        "Use a grant type the metadata lists",
    )
}

pub(super) fn invalid_request(description: &str) -> Response {
    wire::oauth_error(400, "invalid_request", description)
}

pub(super) fn unavailable() -> Response {
    let mut response = Response::empty(503);
    response.headers.push(("Cache-Control", "no-store".into()));
    response
        .headers
        .push(("Access-Control-Allow-Origin", "*".into()));
    response
}
