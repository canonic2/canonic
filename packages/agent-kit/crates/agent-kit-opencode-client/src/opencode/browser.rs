//! Common validation for browser attempts. The host owns the callback
//! listener, isolates state per attempt and enforces expiry.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[must_use]
pub fn usable(s: &str) -> bool {
    !s.trim().is_empty() && !s.contains(['\r', '\n', '\0', '\u{fffd}'])
}

#[must_use]
pub fn random() -> Option<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}

#[must_use]
pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// An untrusted denial returned to a matching browser attempt. Keep
/// both fields private. Render only after application review.
pub struct Denial<'a> {
    pub code: &'a str,
    pub description: Option<&'a str>,
}

impl Denial<'_> {
    /// Use the provider error code when the description is absent or empty.
    #[must_use]
    pub fn message(&self) -> &str {
        self.description.unwrap_or(self.code)
    }
}

pub fn code(
    callback: &str,
    redirect: &str,
    state: &str,
    issuer: &str,
    require_issuer: bool,
    denied: impl FnOnce(Denial<'_>),
) -> Option<String> {
    let (target, query) = callback.split_once('?')?;
    if target != redirect || !usable(callback) || query.contains('#') || query.len() > 65_536 {
        return None;
    }
    let mut values = BTreeMap::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        let empty_description = k == "error_description" && v.is_empty();
        if !usable(&k) || (!empty_description && !usable(&v)) || values.insert(k, v).is_some() {
            return None;
        }
    }
    let issuer_ok = values
        .get("iss")
        .map_or(!require_issuer, |s| s.as_ref() == issuer);
    if values.get("state").is_none_or(|v| v.as_ref() != state) || !issuer_ok {
        return None;
    }
    let description = values.get("error_description");
    if let Some(error) = values.get("error") {
        if !values.contains_key("code") {
            denied(Denial {
                code: error,
                description: description.filter(|s| !s.is_empty()).map(AsRef::as_ref),
            });
        }
        return None;
    }
    if description.is_some() {
        return None;
    }
    values.remove("code").map(std::borrow::Cow::into_owned)
}
