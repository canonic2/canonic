//! JWT access tokens using a locally trusted issuer, algorithm and public keys.

use super::{SigningAlgorithm, jose};
use crate::http::{
    BearerToken, Grant, Rejection, ResourceServer, TokenVerifier, auth::MAX_TOKEN_BYTES,
};
use serde_json::Value;
use std::time::SystemTime;

/// Invalid JWT verifier configuration.
#[derive(Debug, thiserror::Error)]
pub enum JwtError {
    /// The configured issuer must be a listed authorization server.
    #[error("JWT issuer is not configured for this resource")]
    Issuer,
    /// Invalid key set or no usable verification key.
    #[error("expected a bounded public key set with a key for the selected algorithm")]
    Keys,
}

/// A signed RFC 9068 access-token verifier for one resource and issuer.
/// Key rotation and revocation policy belong to the application. The verifier
/// never fetches keys, follows token-supplied URLs or accepts identity tokens.
pub struct JwtVerifier {
    issuer: String,
    audience: String,
    algorithm: SigningAlgorithm,
    keys: Vec<jose::Key>,
}

impl JwtVerifier {
    /// Pins the exact issuer, resource URI, algorithm and trusted public JWKS.
    ///
    /// # Errors
    /// Refuses unlisted issuers and invalid or unusable key sets.
    pub fn new(
        resource: &ResourceServer,
        issuer: &str,
        algorithm: SigningAlgorithm,
        jwks: &[u8],
    ) -> Result<Self, JwtError> {
        if !resource
            .authorization_servers()
            .iter()
            .any(|url| url == issuer)
        {
            return Err(JwtError::Issuer);
        }
        let mut keys = jose::key_set(jwks).map_err(|_| JwtError::Keys)?;
        keys.retain(|key| key.algorithm() == algorithm);
        if keys.is_empty() {
            return Err(JwtError::Keys);
        }
        Ok(Self {
            issuer: issuer.into(),
            audience: resource.resource().into(),
            algorithm,
            keys,
        })
    }

    fn checked(&self, token: &str, now: SystemTime) -> Option<Grant> {
        let compact = jose::parse(token, MAX_TOKEN_BYTES)?;
        let header = &compact.header;
        let typ = header.get("typ")?.as_str()?;
        if !(typ.eq_ignore_ascii_case("at+jwt") || typ.eq_ignore_ascii_case("application/at+jwt"))
            || header.get("alg")?.as_str()? != self.algorithm.name()
            || ["crit", "b64", "jku", "jwk", "x5u", "x5c"]
                .iter()
                .any(|key| header.contains_key(*key))
        {
            return None;
        }
        let kid = match header.get("kid") {
            None => None,
            Some(value) => Some(value.as_str()?),
        };
        if !compact.verify_with(&self.keys, self.algorithm, kid)? {
            return None;
        }
        let claims = &compact.claims;
        let expires = jose::time(claims.get("exp"))?;
        if claims.get("iss")?.as_str()? != self.issuer
            || expires <= now
            || jose::time(claims.get("iat"))? > now
            || (claims.contains_key("nbf") && jose::time(claims.get("nbf"))? > now)
            || claims.get("jti")?.as_str()?.is_empty()
            || claims.contains_key("cnf")
        {
            return None;
        }
        let audiences = match claims.get("aud")? {
            Value::String(aud) => vec![aud.clone()],
            Value::Array(items) => items
                .iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?,
            _ => return None,
        };
        if !audiences.contains(&self.audience) || audiences.iter().any(String::is_empty) {
            return None;
        }
        let mut grant = Grant::new(audiences)
            .with_subject(claims.get("sub")?.as_str()?)
            .with_client_id(claims.get("client_id")?.as_str()?)
            .with_expiry(expires);
        if let Some(scope) = claims.get("scope") {
            grant = grant.with_scopes(scope.as_str()?.split(' '));
        }
        grant.within_bounds().then_some(grant)
    }
}

impl TokenVerifier for JwtVerifier {
    fn verify(&self, token: BearerToken<'_>, resource: &str) -> Result<Grant, Rejection> {
        if resource != self.audience {
            return Err(Rejection::invalid());
        }
        self.checked(token.as_str(), SystemTime::now())
            .ok_or_else(Rejection::invalid)
    }
}
